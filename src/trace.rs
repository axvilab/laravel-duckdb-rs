//! What the application sees of its DuckDB queries: each runs in the framework's `db_query`
//! span, and [`listen`] callbacks hear of each one that succeeds.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use laravel::time::ExactDuration;
use tracing::Instrument as _;
use tracing::field::Empty;

use crate::database::Database;
use crate::job::lock;
use crate::{Error, Result};

/// The tracing target of the framework's database spans: its logs leave them out, and its
/// traces export them.
const TARGET: &str = "laravel::db";

/// `db.system.name`, and the span's name until its operation is known.
const SYSTEM: &str = "duckdb";

/// A query that ran, as [`listen`] callbacks see it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryInfo {
    /// The name of the connection the query ran on.
    pub connection: String,
    /// The SQL as sent, with `?` for each bound value and without the values.
    pub sql: String,
    /// Whether a read method, such as `select`, ran the query.
    pub read: bool,
    /// How long DuckDB took to run the query, not counting the wait for its thread.
    pub elapsed: ExactDuration,
}

type Listener = Arc<dyn Fn(&QueryInfo) + Send + Sync>;

/// The application's [`listen`] callbacks, shared by its databases. They're kept in a config
/// section, so `listen` reaches them without waiting.
#[derive(Clone, Default)]
pub(crate) struct Listeners(Arc<Mutex<Vec<Listener>>>);

impl fmt::Debug for Listeners {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Listeners").field(&lock(&self.0).len()).finish()
    }
}

impl Listeners {
    fn add(&self, listener: Listener) {
        lock(&self.0).push(listener);
    }

    /// Calls every listener with `info`, which is built only when there's a listener.
    fn notify(&self, info: impl FnOnce() -> QueryInfo) {
        let listeners = lock(&self.0).clone();
        if listeners.is_empty() {
            return;
        }
        let info = info();
        for listener in listeners {
            listener(&info);
        }
    }
}

/// Calls `callback` after each successful query on every DuckDB connection of the application,
/// in the shape of Laravel Rust's `db::listen`:
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// # fn example() {
/// duck::listen(|query| {
///     if query.elapsed.as_millis() > 500 {
///         tracing::warn!(connection = %query.connection, sql = %query.sql, "a slow DuckDB query");
///     }
/// });
/// # }
/// ```
///
/// It hears the queries [`query!`](crate::query!) builds, those of [`export`](crate::export),
/// and the `BEGIN TRANSACTION`, `COMMIT` and `ROLLBACK` of [`transaction`](crate::transaction)s.
/// Appended rows, migrations' bookkeeping, retention and compaction aren't queries it hears.
/// The callback runs on the task that awaited the query, so keep it quick.
///
/// # Panics
///
/// Panics outside an application, as `laravel::config()` does, and in an application without
/// [`duckdb(..)`](crate::RegistersDuckDb::duckdb) on its builder.
pub fn listen(callback: impl Fn(&QueryInfo) + Send + Sync + 'static) {
    let config = laravel::config();
    let Some(listeners) = config.get::<Listeners>() else {
        panic!("`duck::listen` needs `.duckdb(..)` on the application's builder");
    };

    listeners.add(Arc::new(callback));
}

/// `work`, timed on the thread that runs it.
pub(crate) fn timed<T>(
    work: impl FnOnce(&duckdb::Connection) -> Result<T>,
) -> impl FnOnce(&duckdb::Connection) -> Result<(T, Duration)> {
    move |connection| {
        let started = Instant::now();
        work(connection).map(|value| (value, started.elapsed()))
    }
}

/// Awaits `run`, which runs `sql` on `database` and times it, in a `db_query` span, and tells
/// the listeners once it succeeds; a failure marks the span as failed.
pub(crate) async fn traced<T>(
    database: &Database,
    sql: &str,
    read: bool,
    run: impl Future<Output = Result<(T, Duration)>>,
) -> Result<T> {
    let span = span(sql);
    let (value, elapsed) = run.instrument(span.clone()).await.inspect_err(|_: &Error| {
        span.record("otel.status_code", "error");
    })?;
    database.listeners().notify(|| QueryInfo {
        connection: database.name().to_owned(),
        sql: sql.to_owned(),
        read,
        elapsed: elapsed.into(),
    });

    Ok(value)
}

/// The span of one statement, with the fields of the framework's `db_query` span: the
/// operation and table, such as `SELECT events`, as its name, and the SQL with every literal
/// replaced by `?`, or without it when the SQL can't be read.
fn span(sql: &str) -> tracing::Span {
    let span = tracing::debug_span!(
        target: TARGET,
        "db_query",
        otel.name = SYSTEM,
        otel.kind = "client",
        sentry.name = SYSTEM,
        sentry.op = "db",
        otel.status_code = Empty,
        db.system.name = SYSTEM,
        db.operation.name = Empty,
        db.collection.name = Empty,
        db.query.text = Empty,
    );
    if span.is_disabled() {
        return span;
    }
    let Some(text) = sanitize(sql) else {
        return span;
    };
    span.record("db.query.text", text.as_str());
    let Some((operation, collection)) = statement_target(&text) else {
        return span;
    };
    span.record("db.operation.name", operation.as_str());
    let name = match collection {
        Some(collection) => {
            span.record("db.collection.name", collection.as_str());
            format!("{operation} {collection}")
        }
        None => operation,
    };
    span.record("otel.name", name.as_str());
    span.record("sentry.name", name.as_str());

    span
}

/// `sql` with each quoted string, dollar-quoted string and number replaced by `?`, and comments
/// removed. Quoted identifiers and `?` stay. `None` when a quote or comment doesn't end, so the
/// span leaves the text out rather than export a literal.
fn sanitize(sql: &str) -> Option<String> {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut at = 0;
    while at < bytes.len() {
        let rest = &sql[at..];
        let follows_word = at > 0 && is_word(bytes[at - 1]);
        match bytes[at] {
            b'\'' => {
                at = quote_end(bytes, at, b'\'', false)?;
                out.push('?');
            }
            b'e' | b'E' if !follows_word && bytes.get(at + 1) == Some(&b'\'') => {
                at = quote_end(bytes, at + 1, b'\'', true)?;
                out.push('?');
            }
            b'"' => {
                let end = quote_end(bytes, at, b'"', false)?;
                out.push_str(&sql[at..end]);
                at = end;
            }
            b'-' if rest.starts_with("--") => at += rest.find('\n').unwrap_or(rest.len()),
            b'/' if rest.starts_with("/*") => {
                at += 2 + rest[2..].find("*/")? + 2;
                out.push(' ');
            }
            b'$' if !follows_word => {
                let tag = rest[1..].bytes().take_while(|byte| is_word(*byte)).count();
                if bytes.get(at + 1 + tag) != Some(&b'$') {
                    out.push('$');
                    at += 1;
                    continue;
                }
                let tag = &rest[..tag + 2];
                at += tag.len() + rest[tag.len()..].find(tag)? + tag.len();
                out.push('?');
            }
            b'0'..=b'9' if !follows_word => {
                at += number_length(&bytes[at..]);
                out.push('?');
            }
            b'.' if !follows_word && bytes.get(at + 1).is_some_and(u8::is_ascii_digit) => {
                at += number_length(&bytes[at..]);
                out.push('?');
            }
            _ => {
                let length = rest.chars().next().map_or(1, char::len_utf8);
                out.push_str(&rest[..length]);
                at += length;
            }
        }
    }

    Some(out)
}

/// Where the text quoted by `quote` at `start` ends, after its closing quote. A doubled quote
/// goes on, and so does a backslash escape when `backslashes` allows it.
fn quote_end(bytes: &[u8], start: usize, quote: u8, backslashes: bool) -> Option<usize> {
    let mut at = start + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' if backslashes => at += 2,
            byte if byte == quote && bytes.get(at + 1) == Some(&quote) => at += 2,
            byte if byte == quote => return Some(at + 1),
            _ => at += 1,
        }
    }

    None
}

/// The length of the number at the start of `bytes`: digits with underscores, a fraction and an
/// exponent, or a `0x` or `0b` literal.
fn number_length(bytes: &[u8]) -> usize {
    let digits = |from: usize| {
        bytes[from.min(bytes.len())..]
            .iter()
            .take_while(|byte| byte.is_ascii_digit() || **byte == b'_')
            .count()
    };
    if bytes.len() > 2 && bytes[0] == b'0' && matches!(bytes[1], b'x' | b'X' | b'b' | b'B') {
        return 2 + bytes[2..].iter().take_while(|byte| byte.is_ascii_hexdigit()).count();
    }
    let mut length = digits(0);
    if bytes.get(length) == Some(&b'.') {
        length += 1 + digits(length + 1);
    }
    if matches!(bytes.get(length), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(length + 1), Some(b'+' | b'-')));
        let exponent = digits(length + 1 + sign);
        if exponent > 0 {
            length += 1 + sign + exponent;
        }
    }

    length
}

const fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

/// The operation of a sanitized statement, such as `SELECT`, and the table it works on when
/// one stands out, such as `events` in `SELECT * FROM events`.
fn statement_target(sql: &str) -> Option<(String, Option<String>)> {
    let mut tokens = Tokens { sql, at: 0 };
    let mut token = tokens.next();
    while token == Token::Open {
        token = tokens.next();
    }
    let Token::Word(word) = token else {
        return None;
    };
    if !word.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    let mut operation = word.to_ascii_uppercase();
    if operation == "WITH" {
        let Some(main) = tokens.main_statement() else {
            return Some((operation, None));
        };
        operation = main;
    }
    // DuckDB's `FROM events SELECT ...`, or `FROM events` alone, is a select.
    if operation == "FROM" {
        return Some(("SELECT".to_owned(), tokens.source()));
    }
    let collection = tokens.collection(&operation);

    Some((operation, collection))
}

/// A token of sanitized SQL, which holds no strings, numbers or comments.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token<'a> {
    Word(&'a str),
    Quoted(String),
    Open,
    Close,
    Dot,
    Semicolon,
    Other,
    End,
}

impl Token<'_> {
    fn is(&self, keyword: &str) -> bool {
        matches!(self, Token::Word(word) if word.eq_ignore_ascii_case(keyword))
    }
}

/// Words that can't be a table's name where one may stand.
const NOT_TABLES: [&str; 5] = ["SELECT", "VALUES", "WHERE", "SET", "LATERAL"];

#[derive(Clone)]
struct Tokens<'a> {
    sql: &'a str,
    at: usize,
}

impl<'a> Tokens<'a> {
    fn next(&mut self) -> Token<'a> {
        let rest = &self.sql[self.at..];
        let trimmed = rest.trim_start();
        self.at += rest.len() - trimmed.len();
        let Some(first) = trimmed.chars().next() else {
            return Token::End;
        };
        let simple = match first {
            '(' => Some(Token::Open),
            ')' => Some(Token::Close),
            '.' => Some(Token::Dot),
            ';' => Some(Token::Semicolon),
            _ => None,
        };
        if let Some(token) = simple {
            self.at += 1;
            return token;
        }
        if first == '"' {
            let Some(end) = quote_end(trimmed.as_bytes(), 0, b'"', false) else {
                self.at = self.sql.len();
                return Token::End;
            };
            self.at += end;
            return Token::Quoted(trimmed[1..end - 1].replace("\"\"", "\""));
        }
        let word = trimmed.bytes().take_while(|byte| is_word(*byte)).count();
        if word == 0 {
            self.at += first.len_utf8();
            return Token::Other;
        }
        self.at += word;

        Token::Word(&trimmed[..word])
    }

    fn peek(&self) -> Token<'a> {
        self.clone().next()
    }

    /// Skips the words of `keywords`, in any order, and returns the token after them.
    fn skip(&mut self, keywords: &[&str]) -> Token<'a> {
        let mut token = self.next();
        while keywords.iter().any(|keyword| token.is(keyword)) {
            token = self.next();
        }

        token
    }

    /// The statement after `WITH`'s common table expressions: the first `SELECT`, `INSERT`,
    /// `UPDATE` or `DELETE` outside parentheses.
    fn main_statement(&mut self) -> Option<String> {
        let mut depth = 0_usize;
        loop {
            match self.next() {
                Token::End | Token::Semicolon => return None,
                Token::Open => depth += 1,
                Token::Close => depth = depth.saturating_sub(1),
                Token::Word(word) if depth == 0 => {
                    let word = word.to_ascii_uppercase();
                    if ["SELECT", "INSERT", "UPDATE", "DELETE", "FROM"].contains(&word.as_str()) {
                        return Some(word);
                    }
                }
                _ => {}
            }
        }
    }

    /// The table `operation` works on.
    fn collection(&mut self, operation: &str) -> Option<String> {
        match operation {
            "SELECT" | "DELETE" => self.after_from(),
            "INSERT" => {
                let token = self.skip(&["OR", "REPLACE", "IGNORE", "INTO"]);
                self.table(token)
            }
            "UPDATE" => {
                let token = self.next();
                self.table(token)
            }
            "CREATE" | "DROP" | "ALTER" => {
                let token = self.skip(&["OR", "REPLACE", "TEMP", "TEMPORARY"]);
                if !token.is("TABLE") {
                    return None;
                }
                let token = self.skip(&["IF", "NOT", "EXISTS"]);
                self.table(token)
            }
            "COPY" => self.source(),
            _ => None,
        }
    }

    /// The table after the first `FROM` outside parentheses.
    fn after_from(&mut self) -> Option<String> {
        let mut depth = 0_usize;
        loop {
            match self.next() {
                Token::End | Token::Semicolon => return None,
                Token::Open => depth += 1,
                Token::Close => depth = depth.saturating_sub(1),
                token if depth == 0 && token.is("FROM") => return self.source(),
                _ => {}
            }
        }
    }

    /// The table that comes next, unless it's a function such as `read_parquet(..)`.
    fn source(&mut self) -> Option<String> {
        let token = self.next();
        let table = self.table(token)?;
        if self.peek() == Token::Open {
            return None;
        }

        Some(table)
    }

    /// The table named from `first` on, such as `analytics.events`.
    fn table(&mut self, first: Token<'a>) -> Option<String> {
        let mut name = part(first)?;
        while self.peek() == Token::Dot {
            self.next();
            let token = self.next();
            name.push('.');
            name.push_str(&part(token)?);
        }

        Some(name)
    }
}

/// One part of a table's name.
fn part(token: Token<'_>) -> Option<String> {
    match token {
        Token::Word(word) if !NOT_TABLES.iter().any(|keyword| word.eq_ignore_ascii_case(keyword)) => {
            Some(word.to_owned())
        }
        Token::Quoted(name) if !name.is_empty() => Some(name),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_become_placeholders_and_placeholders_stay() {
        for (sql, sanitized) in [
            (
                r#"SELECT "path" FROM events WHERE path = '/a''b' AND hits > 41 AND id = ?"#,
                r#"SELECT "path" FROM events WHERE path = ? AND hits > ? AND id = ?"#,
            ),
            (
                "SELECT 1.5e3, .5, 1_000, 0xff, E'it\\'s', $$secret$$, $tag$x$tag$",
                "SELECT ?, ?, ?, ?, ?, ?, ?",
            ),
            (
                "SELECT x -- the secret\nFROM t /* 'and this' */ WHERE y2 = 3",
                "SELECT x \nFROM t   WHERE y2 = ?",
            ),
            ("SELECT {'a': 1}", "SELECT {?: ?}"),
        ] {
            assert_eq!(sanitize(sql).as_deref(), Some(sanitized), "{sql}");
        }
        assert_eq!(sanitize("SELECT 'unterminated"), None);
        assert_eq!(sanitize("SELECT 1 /* open"), None);
    }

    #[test]
    fn the_operation_and_its_table_are_read() {
        let target = |sql: &str| statement_target(&sanitize(sql).expect("readable SQL"));
        let named = |operation: &str, table: &str| Some((operation.to_owned(), Some(table.to_owned())));

        assert_eq!(target("select * from events where x = 1"), named("SELECT", "events"));
        assert_eq!(
            target("SELECT * FROM analytics.\"Page Views\""),
            named("SELECT", "analytics.Page Views")
        );
        assert_eq!(target("FROM events SELECT count(*)"), named("SELECT", "events"));
        assert_eq!(target("(SELECT * FROM events)"), named("SELECT", "events"));
        assert_eq!(
            target("SELECT * FROM read_parquet('a/*.parquet')"),
            Some(("SELECT".to_owned(), None))
        );
        assert_eq!(
            target("SELECT (SELECT 1 FROM x) FROM events"),
            named("SELECT", "events")
        );
        assert_eq!(
            target("INSERT OR REPLACE INTO totals (day) VALUES (1)"),
            named("INSERT", "totals")
        );
        assert_eq!(target("UPDATE events SET x = 1"), named("UPDATE", "events"));
        assert_eq!(target("DELETE FROM events WHERE id = ?"), named("DELETE", "events"));
        assert_eq!(
            target("CREATE OR REPLACE TABLE daily AS SELECT 1"),
            named("CREATE", "daily")
        );
        assert_eq!(
            target("CREATE TABLE IF NOT EXISTS events (x INT)"),
            named("CREATE", "events")
        );
        assert_eq!(target("DROP TABLE IF EXISTS events"), named("DROP", "events"));
        assert_eq!(target("CREATE VIEW v AS SELECT 1"), Some(("CREATE".to_owned(), None)));
        assert_eq!(
            target("WITH recent AS (SELECT * FROM events) SELECT * FROM recent"),
            named("SELECT", "recent")
        );
        assert_eq!(target("COPY events TO 'a.csv'"), named("COPY", "events"));
        assert_eq!(target("COPY (SELECT 1) TO 'a.csv'"), Some(("COPY".to_owned(), None)));
        assert_eq!(target("CHECKPOINT"), Some(("CHECKPOINT".to_owned(), None)));
        assert_eq!(target("SELECT 1"), Some(("SELECT".to_owned(), None)));
        assert_eq!(target("?"), None);
    }
}
