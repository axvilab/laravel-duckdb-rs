//! Migrations, in the shape of Laravel Rust's: files with a `migrate` function, compiled into
//! the binary by [`migrations!`](crate::migrations!), run forward only, in name order, and
//! recorded in the `duckdb_migrations` table with a batch number per run.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::Pin;
use std::sync::Arc;

use crate::database::{Database, Lane};
use crate::query::Connection;
use crate::transaction::{Transaction, run_once};
use crate::{Error, Result};

/// The table that records the migrations that ran.
const TABLE: &str = "duckdb_migrations";

/// The migrations an application runs on its default DuckDB connection, in name order.
///
/// Build a set with [`migrations!`](crate::migrations!), and register it with
/// [`DuckDb::migrations`](crate::DuckDb::migrations). If two registered migrations have the same
/// name, the application fails to start.
#[derive(Debug, Clone, Default)]
pub struct Migrations {
    migrations: Vec<Migration>,
}

impl Migrations {
    #[doc(hidden)]
    #[must_use]
    pub const fn __new(migrations: Vec<Migration>) -> Self {
        Self { migrations }
    }

    /// Adds the migrations of another set, such as a package's.
    pub fn add(&mut self, migrations: Self) -> &mut Self {
        self.migrations.extend(migrations.migrations);

        self
    }

    /// Whether the set has no migrations.
    pub(crate) const fn is_empty(&self) -> bool {
        self.migrations.is_empty()
    }

    /// The names registered more than once, in name order.
    pub(crate) fn duplicates(&self) -> Vec<&'static str> {
        let mut names = BTreeSet::new();
        let duplicates: BTreeSet<_> = self
            .migrations
            .iter()
            .map(|migration| migration.name)
            .filter(|name| !names.insert(*name))
            .collect();

        duplicates.into_iter().collect()
    }

    /// Every migration, by name.
    pub(crate) fn by_name(&self) -> BTreeMap<&'static str, &Migration> {
        self.migrations
            .iter()
            .map(|migration| (migration.name, migration))
            .collect()
    }
}

/// One migration, which [`migrations!`](crate::migrations!) creates.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    name: &'static str,
    step: Step,
}

impl Migration {
    #[doc(hidden)]
    #[must_use]
    pub const fn __new(name: &'static str, step: Step) -> Self {
        Self { name, step }
    }
}

#[doc(hidden)]
pub type StepFuture<'a> = Pin<Box<dyn Future<Output = laravel::Result<()>> + Send + 'a>>;

/// How a migration's `migrate` function runs, which its parameter decides.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub enum Step {
    /// `migrate(tx: &mut duck::Transaction)` runs in a transaction, which also records it.
    Transaction(for<'a> fn(&'a mut Transaction) -> StepFuture<'a>),
    /// `migrate(db: &duck::Connection)` runs without one; it's recorded once it succeeds.
    Connection(for<'a> fn(&'a Connection) -> StepFuture<'a>),
}

/// A row of the `duckdb_migrations` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Ran {
    pub(crate) name: String,
    pub(crate) batch: i64,
}

/// Runs the pending migrations of `migrations` on `database`, the connection named `connection`,
/// in one new batch, and returns how many ran. `starting` gets each one's name before it runs.
///
/// # Errors
///
/// Returns [`Error::Migration`] for the first migration that fails; the ones before it stay
/// applied.
pub(crate) async fn migrate(
    database: &Arc<Database>,
    connection: &str,
    migrations: &Migrations,
    mut starting: impl FnMut(&str) + Send,
) -> Result<usize> {
    database.run(Lane::Writer, create_table).await?;
    let ran = database.run(Lane::Writer, ran).await?;
    let ran_names: BTreeSet<_> = ran.iter().map(|ran| ran.name.as_str()).collect();
    let pending: Vec<_> = migrations
        .by_name()
        .into_values()
        .filter(|migration| !ran_names.contains(migration.name))
        .collect();
    let batch = ran.iter().map(|ran| ran.batch).max().unwrap_or(0) + 1;
    for migration in &pending {
        starting(migration.name);
        apply(database, connection, migration, batch)
            .await
            .map_err(|error| Error::Migration {
                name: migration.name.to_owned(),
                message: error.to_string(),
            })?;
    }

    Ok(pending.len())
}

/// Runs a migration and records it in `batch`. In a transaction, both commit together.
async fn apply(database: &Arc<Database>, connection: &str, migration: &Migration, batch: i64) -> laravel::Result<()> {
    let name = migration.name;
    match migration.step {
        Step::Transaction(step) => {
            run_once(Arc::clone(database), async |tx| {
                step(tx).await?;
                Ok(record(tx, name, batch).await?)
            })
            .await
        }
        Step::Connection(step) => {
            step(&Connection::named(connection)).await?;
            run_once(Arc::clone(database), async |tx| Ok(record(tx, name, batch).await?)).await
        }
    }
}

async fn record(tx: &mut Transaction, name: &'static str, batch: i64) -> Result<()> {
    tx.run(move |connection| {
        connection.execute(
            &format!("INSERT INTO {TABLE} (migration, batch) VALUES (?, ?)"),
            duckdb::params![name, batch],
        )?;
        Ok(())
    })
    .await
}

fn create_table(connection: &duckdb::Connection) -> Result<()> {
    connection.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS {TABLE} (migration VARCHAR PRIMARY KEY, batch INTEGER NOT NULL)"
    ))?;

    Ok(())
}

/// The recorded migrations, oldest first; none when the table doesn't exist yet.
pub(crate) fn ran(connection: &duckdb::Connection) -> Result<Vec<Ran>> {
    let exists: bool = connection.query_row(
        "SELECT count(*) > 0 FROM duckdb_tables() \
         WHERE database_name = current_database() AND schema_name = 'main' AND table_name = ?",
        [TABLE],
        |row| row.get(0),
    )?;
    if !exists {
        return Ok(Vec::new());
    }

    let mut statement = connection.prepare(&format!(
        "SELECT migration, batch FROM {TABLE} ORDER BY batch, migration"
    ))?;
    let rows = statement.query_map([], |row| {
        Ok(Ran {
            name: row.get(0)?,
            batch: row.get(1)?,
        })
    })?;

    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// What `drop_all` drops, in an order where nothing still depends on what's dropped: other
/// schemas with everything in them, then the views, macros, tables, sequences and types of
/// `main`. `drop_objects` orders the tables by their foreign keys.
const OBJECTS: &str = "
    SELECT 0 AS position, 'SCHEMA' AS kind, schema_name AS name FROM duckdb_schemas()
        WHERE database_name = current_database() AND NOT internal AND schema_name <> 'main'
    UNION ALL SELECT 1, 'VIEW', view_name FROM duckdb_views()
        WHERE database_name = current_database() AND schema_name = 'main' AND NOT internal
    UNION ALL SELECT DISTINCT 2, CASE function_type WHEN 'table_macro' THEN 'MACRO TABLE' ELSE 'MACRO' END, function_name
        FROM duckdb_functions()
        WHERE database_name = current_database() AND schema_name = 'main' AND NOT internal
            AND function_type IN ('macro', 'table_macro')
    UNION ALL SELECT 3, 'TABLE', table_name FROM duckdb_tables()
        WHERE database_name = current_database() AND schema_name = 'main' AND NOT internal
    UNION ALL SELECT 4, 'SEQUENCE', sequence_name FROM duckdb_sequences()
        WHERE database_name = current_database() AND schema_name = 'main'
    UNION ALL SELECT 5, 'TYPE', type_name FROM duckdb_types()
        WHERE database_name = current_database() AND schema_name = 'main' AND NOT internal
    ORDER BY position, name
";

/// Drops every schema, table, view, macro, sequence and type in the database, whatever created
/// them, in one transaction.
pub(crate) async fn drop_all(database: &Arc<Database>) -> Result<()> {
    database
        .run(Lane::Writer, |connection| {
            connection.execute_batch("BEGIN TRANSACTION")?;
            let dropped = drop_objects(connection).and_then(|()| Ok(connection.execute_batch("COMMIT")?));
            if dropped.is_err() {
                let _ = connection.execute_batch("ROLLBACK");
            }
            dropped
        })
        .await
}

fn drop_objects(connection: &duckdb::Connection) -> Result<()> {
    let mut statement = connection.prepare(OBJECTS)?;
    let mut objects = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, i32>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let references = foreign_keys(connection)?;
    // A table goes before the tables its foreign keys reference, or DuckDB refuses to drop them.
    objects.sort_by_cached_key(|(position, _, name)| (*position, depth(name, &references, references.len())));

    for (_, kind, name) in objects {
        let cascade = if kind == "SCHEMA" { " CASCADE" } else { "" };
        connection.execute_batch(&format!("DROP {kind} {}{cascade}", identifier(&name)))?;
    }

    Ok(())
}

/// The foreign keys between the tables of `main`, as `(table, referenced table)`.
fn foreign_keys(connection: &duckdb::Connection) -> Result<Vec<(String, String)>> {
    let mut statement = connection.prepare(
        "SELECT table_name, referenced_table FROM duckdb_constraints() \
         WHERE database_name = current_database() AND schema_name = 'main' AND constraint_type = 'FOREIGN KEY'",
    )?;
    let references = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;

    Ok(references.collect::<std::result::Result<_, _>>()?)
}

/// How far down chains of foreign keys `table` is: 0 when no other table references it, else
/// one more than the deepest table that does. `limit` stops a cycle.
fn depth(table: &str, references: &[(String, String)], limit: usize) -> usize {
    if limit == 0 {
        return 0;
    }

    references
        .iter()
        .filter(|(from, to)| to == table && from != table)
        .map(|(from, _)| 1 + depth(from, references, limit - 1))
        .max()
        .unwrap_or(0)
}

/// `name` quoted as an identifier.
fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}
