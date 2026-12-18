//! DuckDB extensions: the ones a connection loads, and installing them ahead of time. DuckDB
//! never downloads one by itself here: a database whose extension isn't installed doesn't open.

use std::fmt;
use std::str::FromStr;

use crate::{Error, Result};

/// A DuckDB extension that isn't compiled into the binary, so it's downloaded from DuckDB's
/// extension repository by `duckdb:extensions:install`, ahead of time, such as at deploy.
///
/// Parquet and JSON are compiled in and need nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Extension {
    /// `postgres`: attaches PostgreSQL databases.
    Postgres,
    /// `sqlite`: attaches SQLite databases.
    Sqlite,
    /// `mysql`: attaches MySQL and MariaDB databases.
    MySql,
    /// `icu`: time zones and collations, such as for `TIMESTAMPTZ` arithmetic.
    Icu,
    /// `httpfs`: reads and writes files over HTTP and S3.
    Httpfs,
    /// `fts`: full-text search, for [`SearchIndex`](crate::SearchIndex) and [`search`](crate::search).
    Fts,
    /// `vss`: vector similarity search, for HNSW indexes on a database in memory.
    Vss,
}

impl Extension {
    /// Every extension, in name order.
    pub(crate) const ALL: [Self; 7] = [
        Self::Fts,
        Self::Httpfs,
        Self::Icu,
        Self::MySql,
        Self::Postgres,
        Self::Sqlite,
        Self::Vss,
    ];

    /// The name `INSTALL` and `LOAD` take, and the one `duckdb_extensions()` lists.
    pub(crate) const fn duckdb_name(self) -> &'static str {
        match self {
            Self::Postgres => "postgres_scanner",
            Self::Sqlite => "sqlite_scanner",
            Self::MySql => "mysql_scanner",
            Self::Icu => "icu",
            Self::Httpfs => "httpfs",
            Self::Fts => "fts",
            Self::Vss => "vss",
        }
    }

    /// The short name, as `DUCKDB_EXTENSIONS` takes it.
    const fn name(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Sqlite => "sqlite",
            Self::MySql => "mysql",
            Self::Icu => "icu",
            Self::Httpfs => "httpfs",
            Self::Fts => "fts",
            Self::Vss => "vss",
        }
    }
}

impl fmt::Display for Extension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Reads `postgres`, `sqlite`, `mysql`, `icu`, `httpfs`, `fts` or `vss`, in any letter case.
impl FromStr for Extension {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|extension| extension.name().eq_ignore_ascii_case(value.trim()))
            .ok_or_else(|| {
                format!("`{value}` isn't an extension; use postgres, sqlite, mysql, icu, httpfs, fts or vss")
            })
    }
}

/// Whether `extension` is installed where `connection` looks for extensions.
pub(crate) fn is_installed(connection: &duckdb::Connection, extension: Extension) -> Result<bool> {
    let installed = connection.query_row(
        "SELECT count(*) > 0 FROM duckdb_extensions() WHERE extension_name = ? AND installed",
        [extension.duckdb_name()],
        |row| row.get(0),
    )?;

    Ok(installed)
}

/// Loads `extension` into `connection`'s database, or fails with
/// [`Error::ExtensionNotInstalled`].
pub(crate) fn load(connection: &duckdb::Connection, extension: Extension) -> Result<()> {
    if !is_installed(connection, extension)? {
        return Err(Error::ExtensionNotInstalled(extension));
    }

    Ok(connection.execute_batch(&format!("LOAD {}", extension.duckdb_name()))?)
}

/// Downloads and installs `extension`; `false` when it was installed already.
pub(crate) fn install(connection: &duckdb::Connection, extension: Extension) -> Result<bool> {
    if is_installed(connection, extension)? {
        return Ok(false);
    }
    connection.execute_batch(&format!("INSTALL {}", extension.duckdb_name()))?;

    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extensions_read_their_short_names() {
        assert_eq!("postgres".parse(), Ok(Extension::Postgres));
        assert_eq!(" SQLite ".parse(), Ok(Extension::Sqlite));
        assert_eq!("mysql".parse(), Ok(Extension::MySql));
        assert!("postgres_scanner".parse::<Extension>().is_err());
        assert_eq!("FTS".parse(), Ok(Extension::Fts));
        assert_eq!("vss".parse(), Ok(Extension::Vss));
        assert_eq!(Extension::MySql.to_string(), "mysql");
        assert_eq!(Extension::Fts.to_string(), "fts");
    }
}
