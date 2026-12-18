//! Attaching the application's own database, from Laravel Rust's `database` config, so DuckDB
//! queries can read its tables as `app.orders`.
//!
//! PostgreSQL and MySQL credentials go into a DuckDB secret, which lives in memory and which
//! `duckdb_secrets()` shows redacted; they never appear in the attached database's path, in a
//! log line, or in an error.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use laravel::config::database::Source;

use crate::database::Lane;
use crate::extension;
use crate::manager::manager;
use crate::sql::literal;
use crate::{AccessMode, Error, Extension, Result};

/// The name the application's database is attached under.
pub(crate) const ALIAS: &str = "app";

/// Attaches the application's own database to the default DuckDB connection as `app`,
/// read-only, so a query can join DuckDB's tables with the application's:
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// # async fn report() -> laravel::Result<()> {
/// duck::attach_app_database().await?;
///
/// let rows = duck::query!("SELECT status, count(*) AS orders FROM app.orders GROUP BY status")
///     .heavy()
///     .select()
///     .await?;
/// # Ok(())
/// # }
/// ```
///
/// It reads the default connection of Laravel Rust's `database` config (`DATABASE_URL`):
/// PostgreSQL through DuckDB's `postgres` extension, SQLite through `sqlite`, MySQL and MariaDB
/// through `mysql`. The extension must be enabled on the DuckDB connection with
/// [`ConnectionConfig::extension`](crate::ConnectionConfig::extension) or `DUCKDB_EXTENSIONS`,
/// and installed with `duckdb:extensions:install`. Attaching twice does nothing.
///
/// Once a database is open, DuckDB attaches nothing more unless the connection
/// [allows external access](crate::ConnectionConfig::allow_external_access). Attach the
/// application's database as the file opens instead, with `DUCKDB_ATTACH_APP_DATABASE=true` or
/// [`ConnectionConfig::attach_app_database`](crate::ConnectionConfig::attach_app_database);
/// then this call finds it attached and does nothing.
///
/// # Errors
///
/// Returns [`Error::ExtensionNotEnabled`] when the connection doesn't load the extension the
/// database needs; [`Error::AppDatabase`] when the application's database can't be read from
/// the config, or isn't attached yet on a connection without external access; or DuckDB's
/// error when it can't connect.
pub async fn attach_app_database() -> Result<()> {
    // The config is read first: a database DuckDB can't attach is the error to report, whatever
    // the state of the DuckDB file or its extensions.
    let app = AppDatabase::from_config()?;
    let manager = manager().await?;
    let name = manager.default_connection();
    let config = manager.connection_config(name)?;
    let extensions = config.extensions.clone();
    let external_access = config.external_access;
    let database = manager.database(name).await?;

    database
        .run(Lane::Writer, move |connection| {
            require_extension(&app, &extensions)?;
            if !external_access && !is_attached(connection)? {
                return Err(Error::AppDatabase(
                    "the DuckDB connection has no external access, so it attaches the application's database only as \
                     it opens: set `DUCKDB_ATTACH_APP_DATABASE=true`"
                        .to_owned(),
                ));
            }
            attach(connection, &app, &extensions, AccessMode::ReadOnly)
        })
        .await
}

/// Attaches `app` to `connection` as `app`, unless something is attached under that name
/// already. `enabled` are the extensions the connection loads.
pub(crate) fn attach(
    connection: &duckdb::Connection,
    app: &AppDatabase,
    enabled: &BTreeSet<Extension>,
    access: AccessMode,
) -> Result<()> {
    require_extension(app, enabled)?;
    if is_attached(connection)? {
        return Ok(());
    }

    let read_only = match access {
        AccessMode::ReadOnly => ", READ_ONLY",
        AccessMode::ReadWrite => "",
    };
    let sql = match app {
        AppDatabase::Sqlite(path) => format!(
            "ATTACH {} AS {ALIAS} (TYPE sqlite{read_only})",
            literal(&path.to_string_lossy())
        ),
        AppDatabase::Server { kind, server } => {
            create_secret(connection, *kind, server)?;
            format!(
                "ATTACH {} AS {ALIAS} (TYPE {}, SECRET {SECRET}{read_only})",
                literal(&server.options()),
                kind.duckdb_type()
            )
        }
    };

    connection
        .execute_batch(&sql)
        .map_err(|error| Error::Query(app.redact(&error.to_string())))
}

/// Fails with [`Error::ExtensionNotEnabled`] unless `enabled` has the extension `app` needs.
fn require_extension(app: &AppDatabase, enabled: &BTreeSet<Extension>) -> Result<()> {
    let extension = app.extension();
    if !enabled.contains(&extension) {
        return Err(Error::ExtensionNotEnabled(extension));
    }

    Ok(())
}

/// Whether something is attached as `app`.
fn is_attached(connection: &duckdb::Connection) -> Result<bool> {
    let attached = connection.query_row(
        "SELECT count(*) > 0 FROM duckdb_databases() WHERE database_name = ?",
        [ALIAS],
        |row| row.get(0),
    )?;

    Ok(attached)
}

/// The secret that holds the credentials.
const SECRET: &str = "app_database";

fn create_secret(connection: &duckdb::Connection, kind: ServerKind, server: &Server) -> Result<()> {
    let mut parameters = vec![
        format!("TYPE {}", kind.duckdb_type()),
        format!("HOST {}", literal(&server.host)),
        format!("DATABASE {}", literal(&server.database)),
        format!("USER {}", literal(&server.user)),
    ];
    if let Some(port) = server.port {
        parameters.push(format!("PORT {port}"));
    }
    if let Some(password) = &server.password {
        parameters.push(format!("PASSWORD {}", literal(password)));
    }
    let sql = format!("CREATE OR REPLACE SECRET {SECRET} ({})", parameters.join(", "));

    connection
        .execute_batch(&sql)
        .map_err(|error| Error::Query(server.redact(&error.to_string())))
}

/// The application's database, as DuckDB attaches it.
pub(crate) enum AppDatabase {
    /// A SQLite file, by its absolute path.
    Sqlite(PathBuf),
    /// A PostgreSQL or MySQL server.
    Server { kind: ServerKind, server: Server },
}

/// Which server, and so which DuckDB extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServerKind {
    Postgres,
    MySql,
}

impl ServerKind {
    const fn duckdb_type(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::MySql => "mysql",
        }
    }
}

/// Where a server is and how to log in.
pub(crate) struct Server {
    host: String,
    port: Option<u16>,
    database: String,
    user: String,
    password: Option<String>,
    /// The URL's other settings, such as `sslmode`, in the order it gave them.
    options: Vec<(String, String)>,
}

/// Leaves the password out.
impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("database", &self.database)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// The settings that aren't credentials, as `key=value` pairs separated by spaces, the way
    /// libpq and DuckDB's MySQL extension read them.
    fn options(&self) -> String {
        self.options
            .iter()
            .map(|(key, value)| format!("{key}={}", quote_option(value)))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `message` with the password replaced.
    fn redact(&self, message: &str) -> String {
        match &self.password {
            Some(password) if !password.is_empty() => message.replace(password.as_str(), "***"),
            _ => message.to_owned(),
        }
    }
}

impl AppDatabase {
    /// The default connection of the application's `database` config.
    pub(crate) fn from_config() -> Result<Self> {
        let config = laravel::config();
        let database = &config.database;
        let connection = database.connections.get(&database.default).ok_or_else(|| {
            Error::AppDatabase(format!(
                "the default database connection `{}` isn't configured; set `DATABASE_URL`",
                database.default
            ))
        })?;

        Self::from_source(&connection.source, &config.app.base_path)
    }

    fn from_source(source: &Source, base_path: &Path) -> Result<Self> {
        match source {
            Source::Url(url) => Self::from_url(url, base_path),
            #[cfg(feature = "sqlite")]
            Source::Sqlite(options) => sqlite(options.in_memory, &options.filename, base_path),
            _ => Err(Error::AppDatabase(
                "only a connection set with a URL, such as `DATABASE_URL`, can be attached".to_owned(),
            )),
        }
    }

    /// Reads `postgres://`, `postgresql://`, `mysql://`, `mariadb://` and `sqlite:` URLs.
    fn from_url(url: &str, base_path: &Path) -> Result<Self> {
        let scheme = url.split_once(':').map_or("", |(scheme, _)| scheme);
        match scheme {
            "sqlite" => sqlite_url(url, base_path),
            "postgres" | "postgresql" => server_url(url, ServerKind::Postgres),
            "mysql" | "mariadb" => server_url(url, ServerKind::MySql),
            _ => Err(Error::AppDatabase(format!(
                "a `{scheme}` database can't be attached; DuckDB attaches PostgreSQL, MySQL, MariaDB and SQLite"
            ))),
        }
    }

    /// The extension DuckDB attaches it with.
    pub(crate) const fn extension(&self) -> Extension {
        match self {
            Self::Sqlite(_) => Extension::Sqlite,
            Self::Server {
                kind: ServerKind::Postgres,
                ..
            } => Extension::Postgres,
            Self::Server {
                kind: ServerKind::MySql,
                ..
            } => Extension::MySql,
        }
    }

    /// `message` with any password replaced.
    pub(crate) fn redact(&self, message: &str) -> String {
        match self {
            Self::Sqlite(_) => message.to_owned(),
            Self::Server { server, .. } => server.redact(message),
        }
    }

    /// Loads the extension it needs into a database of its own, and attaches it.
    pub(crate) fn attach_standalone(&self, connection: &duckdb::Connection, access: AccessMode) -> Result<()> {
        let extension = self.extension();
        extension::load(connection, extension)?;

        attach(connection, self, &BTreeSet::from([extension]), access)
    }
}

/// `sqlite:path?options`, `sqlite://path` or `sqlite::memory:`, as Laravel Rust reads them.
fn sqlite_url(url: &str, base_path: &Path) -> Result<AppDatabase> {
    let rest = url.strip_prefix("sqlite:").unwrap_or(url);
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let path = path.strip_prefix("//").unwrap_or(path);
    let in_memory = path.is_empty()
        || path == ":memory:"
        || url::form_urlencoded::parse(query.as_bytes()).any(|(key, value)| key == "mode" && value == "memory");
    let path = percent_encoding::percent_decode_str(path).decode_utf8_lossy();

    sqlite(in_memory, Path::new(path.as_ref()), base_path)
}

fn sqlite(in_memory: bool, path: &Path, base_path: &Path) -> Result<AppDatabase> {
    if in_memory {
        return Err(Error::AppDatabase(
            "a SQLite database in memory belongs to the connection that made it".to_owned(),
        ));
    }

    Ok(AppDatabase::Sqlite(base_path.join(path)))
}

fn server_url(raw: &str, kind: ServerKind) -> Result<AppDatabase> {
    // The parser's error never contains the URL, so it can't leak the password.
    let url = url::Url::parse(raw).map_err(|error| Error::AppDatabase(format!("the URL is invalid: {error}")))?;
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(text)
            .decode_utf8_lossy()
            .into_owned()
    };
    let server = Server {
        host: url.host_str().map_or_default(decode),
        port: url.port(),
        database: decode(url.path().trim_start_matches('/')),
        user: decode(url.username()),
        password: url.password().map(decode),
        options: url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect(),
    };

    Ok(AppDatabase::Server { kind, server })
}

/// A value for a `key=value` connection string, quoted when it has spaces, quotes or
/// backslashes.
fn quote_option(value: &str) -> String {
    if !value.is_empty() && !value.contains([' ', '\'', '\\']) {
        return value.to_owned();
    }

    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(url: &str) -> (ServerKind, Server) {
        match AppDatabase::from_url(url, Path::new("/srv/app")) {
            Ok(AppDatabase::Server { kind, server }) => (kind, server),
            Ok(AppDatabase::Sqlite(path)) => panic!("expected a server, got SQLite at {}", path.display()),
            Err(error) => panic!("{error}"),
        }
    }

    #[test]
    fn a_postgres_url_splits_into_credentials_and_options() {
        let (kind, server) = server("postgres://app%40prod:p%40ss%20word@db.internal:6432/shop?sslmode=require");

        assert_eq!(kind, ServerKind::Postgres);
        assert_eq!(server.host, "db.internal");
        assert_eq!(server.port, Some(6432));
        assert_eq!(server.database, "shop");
        assert_eq!(server.user, "app@prod");
        assert_eq!(server.password.as_deref(), Some("p@ss word"));
        assert_eq!(server.options(), "sslmode=require");
        assert!(!format!("{server:?}").contains("p@ss"), "Debug leaves the password out");
        assert_eq!(server.redact("failed with p@ss word"), "failed with ***");
    }

    #[test]
    fn mysql_and_mariadb_urls_use_the_mysql_extension() {
        let (kind, server) = server("mariadb://root@127.0.0.1/shop");

        assert_eq!(kind, ServerKind::MySql);
        assert_eq!(server.password, None);
        assert_eq!(server.port, None);
    }

    #[test]
    fn sqlite_urls_resolve_from_the_applications_root() {
        let base = Path::new("/srv/app");
        let sqlite = |url| match AppDatabase::from_url(url, base) {
            Ok(AppDatabase::Sqlite(path)) => Ok(path),
            Ok(AppDatabase::Server { .. }) => panic!("expected SQLite"),
            Err(error) => Err(error),
        };

        assert_eq!(
            sqlite("sqlite://storage/app.sqlite?mode=rwc"),
            Ok(PathBuf::from("/srv/app/storage/app.sqlite"))
        );
        assert_eq!(
            sqlite("sqlite:/var/db/app.sqlite"),
            Ok(PathBuf::from("/var/db/app.sqlite"))
        );
        assert!(matches!(sqlite("sqlite::memory:"), Err(Error::AppDatabase(_))));
        assert!(matches!(
            AppDatabase::from_url("redis://localhost", base),
            Err(Error::AppDatabase(_))
        ));
    }

    #[test]
    fn option_values_are_quoted_when_needed() {
        assert_eq!(quote_option("require"), "require");
        assert_eq!(quote_option("a b"), "'a b'");
        assert_eq!(quote_option("it's"), "'it\\'s'");
        assert_eq!(quote_option(""), "''");
    }
}
