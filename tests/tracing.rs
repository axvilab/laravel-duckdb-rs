//! The `db_query` spans and `duck::listen`. On its own binary: it installs a global collector
//! of spans, since DuckDB's work runs on threads of its own.

mod common;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, OnceLock};

use laravel_duckdb::{self as duck, ConnectionConfig, DuckDbConfig, Error, QueryInfo};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

/// A span with its target and every field it recorded.
#[derive(Debug, Clone, Default)]
struct Span {
    target: String,
    fields: BTreeMap<String, String>,
}

/// The spans open now, and those that closed, in the order they closed.
#[derive(Clone, Default)]
struct Spans {
    open: Arc<Mutex<BTreeMap<u64, Span>>>,
    closed: Arc<Mutex<Vec<Span>>>,
}

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl Visit for Fields<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let mut text = String::new();
        let _ = write!(text, "{value:?}");
        self.0.insert(field.name().to_owned(), text);
    }
}

impl<S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>> Layer<S> for Spans {
    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        let mut span = Span {
            target: attributes.metadata().target().to_owned(),
            fields: BTreeMap::new(),
        };
        span.fields
            .insert("name".to_owned(), attributes.metadata().name().to_owned());
        attributes.record(&mut Fields(&mut span.fields));
        self.open.lock().unwrap().insert(id.into_u64(), span);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        if let Some(span) = self.open.lock().unwrap().get_mut(&id.into_u64()) {
            values.record(&mut Fields(&mut span.fields));
        }
    }

    fn on_close(&self, id: Id, _: Context<'_, S>) {
        if let Some(span) = self.open.lock().unwrap().remove(&id.into_u64()) {
            self.closed.lock().unwrap().push(span);
        }
    }
}

/// The `db_query` spans closed so far whose SQL contains `text`.
fn spans(text: &str) -> Vec<Span> {
    static SPANS: OnceLock<Spans> = OnceLock::new();
    let spans = SPANS.get_or_init(|| {
        let spans = Spans::default();
        tracing::subscriber::set_global_default(Registry::default().with(spans.clone())).unwrap();
        spans
    });

    spans
        .closed
        .lock()
        .unwrap()
        .iter()
        .filter(|span| span.fields["name"] == "db_query")
        .filter(|span| span.fields.get("db.query.text").is_some_and(|sql| sql.contains(text)))
        .cloned()
        .collect()
}

#[laravel::test]
async fn each_query_runs_in_a_db_query_span_without_its_values() {
    spans("");
    let app = common::memory();
    let secret = "s3cret-value";

    let failed = app
        .scope(async || {
            duck::query!("CREATE TABLE traced_events (path VARCHAR, hits INTEGER)")
                .statement()
                .await
                .unwrap();
            duck::query!("INSERT INTO traced_events VALUES ({secret}, 42), ('/literal', 7)")
                .execute()
                .await
                .unwrap();
            duck::query!("SELECT count(*) FROM traced_events WHERE hits > 5")
                .scalar::<i64>()
                .await
                .unwrap();
            duck::query!("SELECT * FROM traced_missing").select().await
        })
        .await;

    let insert = spans("INSERT INTO traced_events");
    let select = spans("FROM traced_events WHERE");
    let missing = spans("traced_missing");
    assert!(failed.is_err());
    assert_eq!(insert.len(), 1, "{insert:?}");
    let insert = &insert[0];
    assert_eq!(insert.target, "laravel::db");
    assert_eq!(insert.fields["db.system.name"], "duckdb");
    assert_eq!(insert.fields["db.operation.name"], "INSERT");
    assert_eq!(insert.fields["db.collection.name"], "traced_events");
    assert_eq!(insert.fields["otel.name"], "INSERT traced_events");
    assert_eq!(insert.fields["otel.kind"], "client");
    assert_eq!(
        insert.fields["db.query.text"],
        "INSERT INTO traced_events VALUES (?, ?), (?, ?)"
    );
    assert!(!format!("{insert:?}").contains(secret), "{insert:?}");
    assert!(!format!("{insert:?}").contains("/literal"), "{insert:?}");
    assert_eq!(
        select[0].fields["db.query.text"],
        "SELECT count(*) FROM traced_events WHERE hits > ?"
    );
    assert!(!select[0].fields.contains_key("otel.status_code"));
    assert_eq!(
        missing[0].fields["otel.status_code"], "error",
        "a failed query marks its span"
    );
}

#[laravel::test]
async fn transactions_run_their_statements_in_spans_too() {
    spans("");
    let app = common::memory();

    app.scope(async || {
        duck::transaction(async |tx| {
            duck::query!(tx, "CREATE TABLE traced_totals (x INTEGER)")
                .statement()
                .await?;
            Ok(())
        })
        .await
    })
    .await
    .unwrap();

    let created = spans("CREATE TABLE traced_totals");
    assert_eq!(created[0].fields["otel.name"], "CREATE traced_totals");
    assert!(!spans("BEGIN TRANSACTION").is_empty());
    assert!(!spans("COMMIT").is_empty());
}

/// Listens on the current application, and returns what it hears.
fn heard() -> Arc<Mutex<Vec<QueryInfo>>> {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&heard);
    duck::listen(move |query| sink.lock().unwrap().push(query.clone()));

    heard
}

fn sql(heard: &Mutex<Vec<QueryInfo>>) -> Vec<String> {
    heard.lock().unwrap().iter().map(|query| query.sql.clone()).collect()
}

#[laravel::test]
async fn listen_hears_each_query_that_succeeds() {
    let app = common::memory();
    let path = "/secret-path";

    let heard = app
        .scope(async || {
            let heard = heard();
            duck::query!("CREATE TABLE events (path VARCHAR)")
                .statement()
                .await
                .unwrap();
            duck::query!("INSERT INTO events VALUES ({path})")
                .execute()
                .await
                .unwrap();
            duck::query!("SELECT * FROM events").select().await.unwrap();
            let _ = duck::query!("SELECT * FROM missing").select().await;
            heard
        })
        .await;

    let heard = heard.lock().unwrap();
    assert_eq!(
        heard
            .iter()
            .map(|query| (query.sql.as_str(), query.read))
            .collect::<Vec<_>>(),
        [
            ("CREATE TABLE events (path VARCHAR)", false),
            ("INSERT INTO events VALUES (?)", false),
            ("SELECT * FROM events", true),
        ],
        "a failed query isn't heard"
    );
    assert!(heard.iter().all(|query| query.connection == "default"));
    assert!(heard.iter().all(|query| !format!("{query:?}").contains(path)));
}

#[laravel::test]
async fn listen_hears_how_a_transaction_begins_and_ends() {
    let app = common::memory();

    let heard = app
        .scope(async || {
            let heard = heard();
            duck::transaction(async |tx| {
                duck::query!(tx, "CREATE TABLE totals (x INTEGER)").statement().await?;
                Ok(())
            })
            .await
            .unwrap();
            let failed: laravel::Result<()> = duck::transaction(async |tx| {
                duck::query!(tx, "INSERT INTO totals VALUES (1)").execute().await?;
                Err(laravel::Error::msg("changed my mind"))
            })
            .await;
            assert!(failed.is_err());
            heard
        })
        .await;

    assert_eq!(
        sql(&heard),
        [
            "BEGIN TRANSACTION",
            "CREATE TABLE totals (x INTEGER)",
            "COMMIT",
            "BEGIN TRANSACTION",
            "INSERT INTO totals VALUES (1)",
            "ROLLBACK",
        ]
    );
}

#[laravel::test]
async fn listen_names_the_connection_and_hears_only_its_application() {
    let app = common::configure([("DUCKDB_PATH", ":memory:")])
        .with_config(|config, _| {
            config
                .section_mut::<DuckDbConfig>()
                .add_connection("archive", ConnectionConfig::memory());
        })
        .create();
    let other = common::memory();

    let heard = app
        .scope(async || {
            let heard = heard();
            duck::query!(duck::connection("archive")?, "SELECT 1").select().await?;
            Ok::<_, Error>(heard)
        })
        .await
        .unwrap();
    other
        .scope(async || duck::query!("SELECT 2").select().await)
        .await
        .unwrap();

    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert_eq!(heard[0].connection, "archive");
    assert_eq!(heard[0].sql, "SELECT 1");
}
