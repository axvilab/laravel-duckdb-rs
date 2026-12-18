//! The console commands: `duckdb:migrate`, `duckdb:migrate:status`, `duckdb:migrate:fresh` and
//! `make:duckdb-migration`, in the shapes of Laravel Rust's `migrate` commands, and
//! `duckdb:status`, `duckdb:summarize`, `duckdb:compact`, `duckdb:extensions:install` and
//! `duckdb:search:rebuild`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use laravel::ErrorContext as _;
use laravel::console::{Commands, Console, clap};
use laravel::str::Str as _;

use crate::database::{Lane, blocking, standalone};
use crate::maintenance::{size, wal};
use crate::manager::manager;
use crate::query::read_rows;
use crate::sql::{self, is_table_name};
use crate::{Error, Result, extension};

/// What a migration command that another process's lock stopped prints after the error.
const LOCKED_HINT: &str = "The server runs the pending DuckDB migrations itself as it opens the file, so \
                           restarting it runs them. To run this command, stop the server first.";

/// What another command that the lock stopped prints after the error.
const HELD_HINT: &str = "The server holds the DuckDB file, so only it can work on it. To run this command, stop \
                         the server first.";

/// What `duckdb:search:rebuild` prints when the lock stopped it.
const SEARCH_HINT: &str = "The server keeps the search indexes current itself, and rebuilds an index every \
                           `rebuild_every` when it's set. To run this command, stop the server first.";

/// What `duckdb:compact` prints when the lock stopped it.
const COMPACT_HINT: &str = "The server compacts the file itself when `compaction` is set on its DuckDB builder. \
                            To run this command, stop the server first.";

pub(crate) fn register(commands: &mut Commands) {
    commands
        .add::<Migrate>()
        .add::<MigrateStatus>()
        .add::<Fresh>()
        .add::<MakeMigration>()
        .add::<Status>()
        .add::<Summarize>()
        .add::<Compact>()
        .add::<InstallExtensions>()
        .add::<RebuildSearch>();
    #[cfg(feature = "app-database")]
    commands.add::<crate::archive::Archive>();
}

/// Run the pending DuckDB migrations.
#[derive(clap::Parser)]
#[command(name = "duckdb:migrate")]
struct Migrate {
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
}

#[laravel::console::command]
impl Migrate {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if !console.confirm_to_proceed(self.force).await? {
            return Ok(1);
        }

        let ran = manager()
            .await?
            .migrate(|name| console.step(format!("Migrating `{name}`...")))
            .await;
        report(console, ran)
    }
}

/// Drop everything in the DuckDB database and run every migration.
#[derive(clap::Parser)]
#[command(name = "duckdb:migrate:fresh")]
struct Fresh {
    /// Run without asking for confirmation in production.
    #[arg(long)]
    force: bool,
}

#[laravel::console::command]
impl Fresh {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if !console.confirm_to_proceed(self.force).await? {
            return Ok(1);
        }

        console.step("Dropping everything...");
        let ran = manager()
            .await?
            .fresh(|name| console.step(format!("Migrating `{name}`...")))
            .await;
        report(console, ran)
    }
}

/// Prints how many migrations ran, or the hint for a file another process holds.
fn report(console: &mut Console, ran: crate::Result<usize>) -> laravel::Result<u8> {
    match ran {
        Ok(0) => console.info("No pending migrations found."),
        Ok(1) => console.success("1 migration ran."),
        Ok(ran) => console.success(format!("{ran} migrations ran.")),
        Err(error @ Error::Locked { .. }) => return Ok(locked(console, &error, LOCKED_HINT)),
        Err(error) => return Err(error.into()),
    }

    Ok(0)
}

/// Prints the error of a file another process holds, and `hint`; the command's exit code.
fn locked(console: &mut Console, error: &Error, hint: &str) -> u8 {
    console.error(error.to_string());
    console.info(hint);

    1
}

/// List the DuckDB migrations and whether they ran.
#[derive(clap::Parser)]
#[command(name = "duckdb:migrate:status")]
struct MigrateStatus;

#[laravel::console::command]
impl MigrateStatus {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let manager = manager().await?;
        let ran = match manager.ran().await {
            Ok(ran) => ran,
            Err(error @ Error::Locked { .. }) => return Ok(locked(console, &error, LOCKED_HINT)),
            Err(error) => return Err(error.into()),
        };
        let latest = ran.iter().map(|ran| ran.name.as_str()).max();

        let mut rows: BTreeMap<&str, (String, &str)> = manager
            .migrations()
            .by_name()
            .into_keys()
            .map(|name| {
                let status = if latest.is_some_and(|latest| latest > name) {
                    "pending, out of order"
                } else {
                    "pending"
                };
                (name, (String::new(), status))
            })
            .collect();
        for ran in &ran {
            let status = if rows.contains_key(ran.name.as_str()) {
                "ran"
            } else {
                "ran, not registered"
            };
            rows.insert(&ran.name, (ran.batch.to_string(), status));
        }

        if rows.is_empty() {
            console.info("No migrations found.");
            return Ok(0);
        }
        console.table(
            ["Migration", "Batch", "Status"],
            rows.iter()
                .map(|(name, (batch, status))| [*name, batch.as_str(), *status]),
        );

        Ok(0)
    }
}

/// Show the DuckDB version, the file and its write-ahead log, the tables and their rows, and the
/// pending migrations.
#[derive(clap::Parser)]
#[command(name = "duckdb:status")]
struct Status {
    /// The connection, instead of the default one.
    #[arg(long)]
    connection: Option<String>,
}

/// What `duckdb:status` reads from an open database.
struct Inside {
    version: String,
    tables: Vec<(String, i64)>,
    ran: BTreeSet<String>,
}

#[laravel::console::command]
impl Status {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let manager = manager().await?;
        let name = self.connection.as_deref().unwrap_or(manager.default_connection());
        let mut rows = vec![["Connection".to_owned(), name.to_owned()]];
        if let Some(path) = manager.file(name)? {
            rows.push([
                "File".to_owned(),
                format!("{} ({})", path.display(), bytes(size(&path))),
            ]);
            rows.push(["Write-ahead log".to_owned(), bytes(size(&wal(&path)))]);
        } else {
            rows.push(["File".to_owned(), "none: in memory".to_owned()]);
        }

        let inside = match manager.inspect(name, read_inside).await {
            Ok(inside) => inside,
            Err(error @ Error::Locked { .. }) => {
                console.table(["", ""], rows);
                return Ok(locked(console, &error, HELD_HINT));
            }
            Err(error) => return Err(error.into()),
        };
        rows.insert(0, ["DuckDB".to_owned(), inside.version]);
        if name == manager.default_connection() {
            let pending = manager
                .migrations()
                .by_name()
                .into_keys()
                .filter(|migration| !inside.ran.contains(*migration))
                .count();
            rows.push(["Pending migrations".to_owned(), pending.to_string()]);
        }
        if let Some(queued) = manager.queued_rows(name) {
            rows.push(["Appended rows waiting".to_owned(), queued.to_string()]);
        }
        console.table(["", ""], rows);

        if inside.tables.is_empty() {
            console.info("No tables.");
            return Ok(0);
        }
        console.table(
            ["Table", "Rows"],
            inside.tables.into_iter().map(|(name, rows)| [name, rows.to_string()]),
        );

        Ok(0)
    }
}

fn read_inside(connection: &duckdb::Connection) -> Result<Inside> {
    let version = connection.query_row("SELECT version()", [], |row| row.get(0))?;
    let mut statement = connection.prepare(
        "SELECT schema_name, table_name FROM duckdb_tables() \
         WHERE database_name = current_database() AND NOT internal ORDER BY schema_name, table_name",
    )?;
    let names = statement
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut tables = Vec::with_capacity(names.len());
    for (schema, name) in names {
        let label = if schema == "main" {
            name.clone()
        } else {
            format!("{schema}.{name}")
        };
        let rows = connection.query_row(
            &format!("SELECT count(*) FROM {}", sql::table(&format!("{schema}.{name}"))),
            [],
            |row| row.get(0),
        )?;
        tables.push((label, rows));
    }
    let ran = crate::migrations::ran(connection)?
        .into_iter()
        .map(|ran| ran.name)
        .collect();

    Ok(Inside { version, tables, ran })
}

/// `bytes` for people, such as `12.3 MB`.
fn bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    #[expect(clippy::cast_precision_loss, reason = "one decimal is shown")]
    let mut amount = bytes as f64 / 1000.0;
    let mut unit = 0;
    while amount >= 1000.0 && unit < UNITS.len() - 1 {
        amount /= 1000.0;
        unit += 1;
    }

    format!("{amount:.1} {}", UNITS[unit])
}

/// Print DuckDB's summary of a table or a query: each column's type, range, distinct values,
/// average, quartiles, count and nulls.
#[derive(clap::Parser)]
#[command(name = "duckdb:summarize")]
struct Summarize {
    /// A table, such as `events`, or a query that starts with SELECT, FROM or WITH.
    target: String,
    /// The connection, instead of the default one.
    #[arg(long)]
    connection: Option<String>,
}

/// The columns of `SUMMARIZE` and their headers.
const SUMMARY: [(&str, &str); 12] = [
    ("column_name", "Column"),
    ("column_type", "Type"),
    ("min", "Min"),
    ("max", "Max"),
    ("approx_unique", "Unique"),
    ("avg", "Average"),
    ("std", "Std. dev."),
    ("q25", "25%"),
    ("q50", "50%"),
    ("q75", "75%"),
    ("count", "Count"),
    ("null_percentage", "Null %"),
];

#[laravel::console::command]
impl Summarize {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let target = self.target.trim();
        let first = target.split_whitespace().next().unwrap_or_default();
        let is_query = ["SELECT", "FROM", "WITH"]
            .iter()
            .any(|keyword| first.eq_ignore_ascii_case(keyword));
        let sql = if is_query {
            format!("SUMMARIZE {}", target.trim_end_matches(';'))
        } else if is_table_name(target) {
            format!("SUMMARIZE {}", sql::table(target))
        } else {
            return Err(laravel::Error::msg(format!(
                "`{target}` is neither a table name nor a query that starts with SELECT, FROM or WITH"
            )));
        };

        let database = match crate::query::database(self.connection.as_deref()).await {
            Ok(database) => database,
            Err(error @ Error::Locked { .. }) => return Ok(locked(console, &error, HELD_HINT)),
            Err(error) => return Err(error.into()),
        };
        let rows = database
            .run(Lane::Heavy, move |connection| {
                read_rows(connection, &sql, Vec::new(), None)
            })
            .await?;
        console.table(
            SUMMARY.map(|(_, header)| header),
            rows.iter().map(|row| SUMMARY.map(|(column, _)| row.text(column))),
        );

        Ok(0)
    }
}

/// Copy the DuckDB file into a new one without the space deleted rows left, and put it in place.
#[derive(clap::Parser)]
#[command(name = "duckdb:compact")]
struct Compact {
    /// The connection, instead of the default one.
    #[arg(long)]
    connection: Option<String>,
}

#[laravel::console::command]
impl Compact {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let manager = manager().await?;
        let name = self.connection.as_deref().unwrap_or(manager.default_connection());
        console.step("Compacting...");
        let compacted = match manager.compact(name).await {
            Ok(compacted) => compacted,
            Err(error @ Error::Locked { .. }) => return Ok(locked(console, &error, COMPACT_HINT)),
            Err(error) => return Err(error.into()),
        };
        console.success(format!(
            "Compacted from {} to {}.",
            bytes(compacted.before),
            bytes(compacted.after)
        ));

        Ok(0)
    }
}

/// Download the DuckDB extensions the connections load, ahead of time, such as at deploy.
#[derive(clap::Parser)]
#[command(name = "duckdb:extensions:install")]
struct InstallExtensions;

#[laravel::console::command]
impl InstallExtensions {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let manager = manager().await?;
        let extensions = manager.config().extensions();
        if extensions.is_empty() {
            console.info("No DuckDB extensions are enabled.");
            return Ok(0);
        }

        for extension in extensions {
            let directory = manager.extension_directory();
            let installed = blocking(move || {
                let connection = standalone(directory.as_deref())?;
                extension::install(&connection, extension)
            })
            .await?;
            if installed {
                console.success(format!("Installed `{extension}`."));
            } else {
                console.info(format!("`{extension}` is installed already."));
            }
        }

        Ok(0)
    }
}

/// Rebuild the DuckDB search indexes from their tables' rows, such as after updates.
#[derive(clap::Parser)]
#[command(name = "duckdb:search:rebuild")]
struct RebuildSearch {
    /// The table whose index to rebuild, instead of every index.
    table: Option<String>,
}

#[laravel::console::command]
impl RebuildSearch {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let manager = manager().await?;
        let tables = self.table.map_or_else(|| manager.search_tables(), |table| vec![table]);
        if tables.is_empty() {
            console.info("No DuckDB search indexes are registered.");
            return Ok(0);
        }

        for table in &tables {
            console.step(format!("Rebuilding the search index of `{table}`..."));
            match manager.rebuild_search_index(table).await {
                Ok(()) => {}
                Err(error @ Error::Locked { .. }) => return Ok(locked(console, &error, SEARCH_HINT)),
                Err(error) => return Err(error.into()),
            }
        }
        match tables.len() {
            1 => console.success("1 search index rebuilt."),
            count => console.success(format!("{count} search indexes rebuilt.")),
        }

        Ok(0)
    }
}

/// Create a DuckDB migration.
#[derive(clap::Parser)]
#[command(name = "make:duckdb-migration")]
struct MakeMigration {
    /// What the migration does, such as `create_events_table`.
    name: String,
    /// The table to create.
    #[arg(long, value_name = "TABLE", conflicts_with = "table")]
    create: Option<String>,
    /// The table to change.
    #[arg(long, value_name = "TABLE")]
    table: Option<String>,
}

#[laravel::console::command]
impl MakeMigration {
    #[allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "a command's `handle` is async"
    )]
    async fn handle(self, console: &mut Console) -> laravel::Result<()> {
        let name = self.name.snake();
        if !is_word(&name) {
            return Err(laravel::Error::msg(format!(
                "migration name `{}` can only have letters, digits, and underscores",
                self.name
            )));
        }
        let stub = match (self.table, self.create) {
            (None, Some(table)) => Stub::Create(table),
            (Some(table), _) => Stub::Alter(table),
            (None, None) => Stub::guess(&name),
        };
        if let Stub::Create(table) | Stub::Alter(table) = &stub
            && !table.split('.').all(is_word)
        {
            return Err(laravel::Error::msg(format!(
                "table name `{table}` can only have letters, digits, underscores, and a dot after the schema"
            )));
        }

        let path = format!(
            "database/duckdb/{}_{name}.rs",
            laravel::now().strftime("%Y_%m_%d_%H%M%S")
        );
        write_new(&laravel::config().app.base_path.join(&path), &stub.contents())
            .with_context(|| format!("failed to write `{path}`"))?;
        console.success(format!("Migration created at `{path}`."));

        Ok(())
    }
}

/// Whether `text` is a non-empty run of ASCII letters, digits and underscores.
fn is_word(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Writes `contents` to a new file at `path`; an existing file is an error, never replaced.
fn write_new(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }

    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(contents.as_bytes())
}

/// The migration `make:duckdb-migration` writes, from the table it creates or changes.
#[derive(Debug, PartialEq, Eq)]
enum Stub {
    Create(String),
    Alter(String),
    Blank,
}

impl Stub {
    /// Guesses the table from a name such as `create_events_table` or `add_path_to_events_table`.
    fn guess(name: &str) -> Self {
        if let Some(table) = name.strip_prefix("create_").and_then(table) {
            return Self::Create(table.to_owned());
        }
        let changed = ["_to_", "_from_", "_in_"]
            .into_iter()
            .filter_map(|separator| name.rfind(separator).map(|at| (at, separator)))
            .filter(|(at, _)| *at > 0)
            .max_by_key(|(at, _)| *at)
            .and_then(|(at, separator)| table(&name[at + separator.len()..]));

        changed.map_or(Self::Blank, |table| Self::Alter(table.to_owned()))
    }

    fn contents(&self) -> String {
        let (parameter, body) = match self {
            Self::Create(table) => (
                "tx",
                format!(
                    "    duck::query!(
        tx,
        \"CREATE TABLE {table} (
            id BIGINT NOT NULL,
            created_at TIMESTAMP NOT NULL
        )\"
    )
    .statement()
    .await?;

    Ok(())"
                ),
            ),
            Self::Alter(table) => (
                "_tx",
                format!(
                    "    // duck::query!(tx, \"ALTER TABLE {table} ADD COLUMN ...\").statement().await?;

    Ok(())"
                ),
            ),
            Self::Blank => ("_tx", "    Ok(())".to_owned()),
        };

        format!(
            "use laravel_duckdb as duck;

pub async fn migrate({parameter}: &mut duck::Transaction) -> laravel::Result<()> {{
{body}
}}
"
        )
    }
}

/// The table in the rest of a migration name, such as `events` in `events_table` or `events`.
fn table(rest: &str) -> Option<&str> {
    let table = rest
        .strip_suffix("_table")
        .filter(|table| !table.is_empty())
        .unwrap_or(rest);

    is_word(table).then_some(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_is_guessed_from_the_name() {
        assert_eq!(Stub::guess("create_events_table"), Stub::Create("events".to_owned()));
        assert_eq!(Stub::guess("create_page_views"), Stub::Create("page_views".to_owned()));
        assert_eq!(
            Stub::guess("add_path_to_events_table"),
            Stub::Alter("events".to_owned())
        );
        assert_eq!(Stub::guess("drop_path_from_events"), Stub::Alter("events".to_owned()));
        assert_eq!(
            Stub::guess("fix_dates_in_page_views_table"),
            Stub::Alter("page_views".to_owned())
        );
        assert_eq!(Stub::guess("backfill_totals"), Stub::Blank);
        assert_eq!(Stub::guess("create_"), Stub::Blank);
    }
}
