//! The console commands: `duckdb:migrate`, `duckdb:migrate:status`, `duckdb:migrate:fresh` and
//! `make:duckdb-migration`, in the shapes of Laravel Rust's `migrate` commands.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use laravel::ErrorContext as _;
use laravel::console::{Commands, Console, clap};
use laravel::str::Str as _;

use crate::Error;
use crate::manager::manager;

/// What a command that another process's lock stopped prints after the error.
const LOCKED_HINT: &str = "The server runs the pending DuckDB migrations itself as it opens the file, so \
                           restarting it runs them. To run this command, stop the server first.";

pub(crate) fn register(commands: &mut Commands) {
    commands
        .add::<Migrate>()
        .add::<Status>()
        .add::<Fresh>()
        .add::<MakeMigration>();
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
        Err(error @ Error::Locked { .. }) => return Ok(locked(console, &error)),
        Err(error) => return Err(error.into()),
    }

    Ok(0)
}

fn locked(console: &mut Console, error: &Error) -> u8 {
    console.error(error.to_string());
    console.info(LOCKED_HINT);

    1
}

/// List the DuckDB migrations and whether they ran.
#[derive(clap::Parser)]
#[command(name = "duckdb:migrate:status")]
struct Status;

#[laravel::console::command]
impl Status {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let manager = manager().await?;
        let ran = match manager.ran().await {
            Ok(ran) => ran,
            Err(error @ Error::Locked { .. }) => return Ok(locked(console, &error)),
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
