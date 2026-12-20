mod common;

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, ConnectionConfig, DuckDbConfig, Error};

async fn events() {
    duck::query!("CREATE TABLE events (id BIGINT, path VARCHAR, status INTEGER, tags JSON)")
        .statement()
        .await
        .unwrap();
    duck::query!("INSERT INTO events VALUES (1, '/a', 200, '[\"x\"]'), (2, '/a', 500, NULL), (3, '/b', NULL, '[]')")
        .execute()
        .await
        .unwrap();
}

#[derive(Debug, PartialEq, duck::FromRow)]
struct Event {
    id: i64,
    #[db(rename = "path")]
    url: String,
    status: Option<i32>,
    #[db(json)]
    tags: Option<Vec<String>>,
}

#[laravel::test(app = common::memory)]
async fn rows_map_into_structs_by_column_name() {
    events().await;

    let rows = duck::query!("SELECT * FROM events ORDER BY id")
        .select_as::<Event>()
        .await
        .unwrap();

    assert_eq!(
        rows,
        [
            Event {
                id: 1,
                url: "/a".into(),
                status: Some(200),
                tags: Some(vec!["x".into()])
            },
            Event {
                id: 2,
                url: "/a".into(),
                status: Some(500),
                tags: None
            },
            Event {
                id: 3,
                url: "/b".into(),
                status: None,
                tags: Some(vec![])
            },
        ]
    );
}

struct Filter {
    path: &'static str,
}

#[laravel::test(app = common::memory)]
async fn bindings_capture_variables_fields_and_lists() {
    events().await;
    let filter = Filter { path: "/a" };
    let ids = [1_i64, 3];

    let by_path = duck::query!("SELECT id FROM events WHERE path = {filter.path} ORDER BY id")
        .select_as::<i64>()
        .await
        .unwrap();
    let by_ids = duck::query!("SELECT id FROM events WHERE id IN ({...ids}) ORDER BY id")
        .select_as::<i64>()
        .await
        .unwrap();
    let tricky = "'; DROP TABLE events; --";
    let none = duck::query!("SELECT count(*) FROM events WHERE path = {tricky}")
        .scalar::<i64>()
        .await
        .unwrap();

    assert_eq!(by_path, [1, 2]);
    assert_eq!(by_ids, [1, 3]);
    assert_eq!(none, Some(0));
}

#[laravel::test(app = common::memory)]
async fn an_empty_list_fails_instead_of_matching_nothing() {
    let ids: Vec<i64> = Vec::new();

    let error = duck::query!("SELECT 1 WHERE 1 IN ({...ids})")
        .select()
        .await
        .unwrap_err();

    assert!(
        matches!(error, Error::Query(ref message) if message.contains("empty list")),
        "{error}"
    );
}

#[laravel::test(app = common::memory)]
async fn select_one_and_scalar_read_the_first_row() {
    events().await;

    let first = duck::query!("SELECT id, path FROM events ORDER BY id")
        .select_one()
        .await
        .unwrap()
        .unwrap();
    let missing = duck::query!("SELECT id FROM events WHERE id = 99")
        .select_one()
        .await
        .unwrap();
    let count = duck::query!("SELECT count(*) FROM events")
        .scalar::<i64>()
        .await
        .unwrap();
    let null = duck::query!("SELECT status FROM events WHERE id = 3")
        .scalar::<Option<i32>>()
        .await
        .unwrap();
    let pair = duck::query!("SELECT id, path FROM events WHERE id = 2")
        .select_one_as::<(i64, String)>()
        .await
        .unwrap();

    assert_eq!(first.column_names(), ["id", "path"]);
    assert_eq!(first.try_get::<i64>("id").unwrap(), 1);
    assert_eq!(first.try_get::<String>(1).unwrap(), "/a");
    assert_eq!(missing, None);
    assert_eq!(count, Some(3));
    assert_eq!(null, Some(None));
    assert_eq!(pair, Some((2, "/a".to_owned())));
}

#[laravel::test(app = common::memory)]
async fn execute_counts_changed_rows_and_unprepared_runs_several_statements() {
    events().await;
    let path = "/a";

    let deleted = duck::query!("DELETE FROM events WHERE path = {path}")
        .execute()
        .await
        .unwrap();
    duck::query!("CREATE TABLE a (x INTEGER); CREATE TABLE b (x INTEGER); INSERT INTO b VALUES (1)")
        .unprepared()
        .await
        .unwrap();
    let in_b = duck::query!("SELECT count(*) FROM b").scalar::<i64>().await.unwrap();
    let with_binding = duck::query!("SELECT {path}").unprepared().await.unwrap_err();

    assert_eq!(deleted, 2);
    assert_eq!(in_b, Some(1));
    assert!(matches!(with_binding, Error::Query(ref message) if message.contains("bindings")));
}

#[laravel::test(app = common::memory)]
async fn reading_a_column_wrongly_names_the_column() {
    events().await;
    let row = duck::query!("SELECT id, status FROM events WHERE id = 3")
        .select_one()
        .await
        .unwrap()
        .unwrap();

    let null = row.try_get::<i32>("status").unwrap_err();
    let missing = row.try_get::<i32>("nope").unwrap_err();
    let wrong_type = row.try_get::<String>("id").unwrap_err();
    let too_wide = duck::query!("SELECT 300").scalar::<u8>().await.unwrap_err();
    let two_columns = duck::query!("SELECT 1, 2").scalar::<i32>().await.unwrap_err();

    assert!(
        matches!(null, Error::Decode { ref column, ref message } if column == "status" && message.contains("NULL"))
    );
    assert!(matches!(missing, Error::Decode { ref column, .. } if column == "nope"));
    assert!(
        matches!(wrong_type, Error::Decode { ref message, .. } if message.contains("integer")),
        "{wrong_type}"
    );
    assert!(
        matches!(too_wide, Error::Decode { ref message, .. } if message.contains("u8")),
        "{too_wide}"
    );
    assert!(matches!(two_columns, Error::Decode { .. }));
}

#[laravel::test(app = common::memory)]
async fn sql_errors_carry_duckdbs_message() {
    let error = duck::query!("SELECT * FROM nowhere").select().await.unwrap_err();

    assert!(
        matches!(error, Error::Query(ref message) if message.contains("nowhere")),
        "{error}"
    );
}

#[laravel::test(app = common::memory)]
async fn writes_are_visible_to_reads_right_away() {
    duck::query!("CREATE TABLE counter (n INTEGER)")
        .statement()
        .await
        .unwrap();
    for n in 0..20 {
        duck::query!("INSERT INTO counter VALUES ({n})")
            .execute()
            .await
            .unwrap();
        let seen = duck::query!("SELECT count(*) FROM counter")
            .scalar::<i64>()
            .await
            .unwrap();
        assert_eq!(seen, Some(n + 1));
    }
}

fn with_archive() -> Application {
    common::configure([("DUCKDB_PATH", ":memory:")])
        .with_config(|config, _| {
            config
                .section_mut::<DuckDbConfig>()
                .add_connection("archive", ConnectionConfig::memory());
        })
        .create()
}

#[laravel::test(app = with_archive)]
async fn named_connections_are_separate_databases() {
    duck::query!("CREATE TABLE t AS SELECT 1 AS x")
        .statement()
        .await
        .unwrap();
    let archive = duck::connection("archive").unwrap();
    duck::query!(archive.clone(), "CREATE TABLE t AS SELECT 2 AS x")
        .statement()
        .await
        .unwrap();

    let default = duck::query!("SELECT x FROM t").scalar::<i32>().await.unwrap();
    let archived = duck::query!(archive, "SELECT x FROM t").scalar::<i32>().await.unwrap();
    let unknown = duck::connection("nope").unwrap_err();

    assert_eq!(default, Some(1));
    assert_eq!(archived, Some(2));
    assert_eq!(unknown, Error::UnknownConnection("nope".into()));
}

#[laravel::test]
async fn in_memory_databases_belong_to_their_application() {
    let first = common::memory();
    let second = common::memory();

    first
        .scope(async || duck::query!("CREATE TABLE t (x INTEGER)").statement().await)
        .await
        .unwrap();
    let in_second = second
        .scope(async || duck::query!("SELECT count(*) FROM t").select().await)
        .await;

    assert!(matches!(in_second, Err(Error::Query(ref message)) if message.contains("Table with name t ")));
}

#[test]
fn errors_become_laravel_errors_with_status_500() {
    let error: laravel::Error = Error::Closed.into();

    assert_eq!(error.status().as_u16(), 500);
    assert!(error.to_string().contains("closed"));
}

#[test]
fn a_query_shows_its_sql_but_not_its_values() {
    let secret = "hunter2";

    let shown = format!("{:?}", duck::query!("SELECT {secret}"));

    assert!(shown.contains("SELECT ?"), "{shown}");
    assert!(!shown.contains("hunter2"), "{shown}");
}

/// The events with `status` at least `min_status` when it's set, and a path among `paths` when
/// there are any, sorted by `sort`.
fn filtered(min_status: Option<i32>, paths: &[&str], sort: &str) -> duck::Result<duck::Query<'static>> {
    let mut query = duck::QueryBuilder::new("SELECT * FROM events WHERE true");
    if let Some(min_status) = min_status {
        query.push(" AND status >= ").push_bind(min_status);
    }
    if !paths.is_empty() {
        query.push(" AND path IN (").push_bind_list(paths).push(")");
    }
    query
        .push(" ORDER BY ")
        .push_column(sort, &["id", "status"])?
        .push(" DESC");

    Ok(query.build())
}

#[laravel::test(app = common::memory)]
async fn a_built_query_binds_its_filters_and_sorts_by_an_allowed_column() {
    events().await;

    let all: Vec<i64> = filtered(None, &[], "id")
        .unwrap()
        .select_as::<Event>()
        .await
        .unwrap()
        .into_iter()
        .map(|event| event.id)
        .collect();
    let failing = filtered(Some(500), &[], "status")
        .unwrap()
        .select_as::<Event>()
        .await
        .unwrap();
    let by_path = filtered(None, &["/b", "/c"], "id")
        .unwrap()
        .select_as::<Event>()
        .await
        .unwrap();
    let injected = filtered(None, &["/a' OR '1' = '1"], "id")
        .unwrap()
        .select()
        .await
        .unwrap();

    assert_eq!(all, [3, 2, 1]);
    assert_eq!(failing.len(), 1);
    assert_eq!(failing[0].id, 2);
    assert_eq!(by_path.len(), 1);
    assert_eq!(by_path[0].id, 3);
    assert_eq!(injected.len(), 0);
    assert!(matches!(
        filtered(None, &[], "id; DROP TABLE events"),
        Err(Error::ColumnNotAllowed(ref name)) if name == "id; DROP TABLE events"
    ));
}

#[laravel::test(app = common::memory)]
async fn a_built_query_runs_with_every_method() {
    events().await;

    let mut count = duck::QueryBuilder::new("SELECT count(*) FROM events WHERE status = ");
    count.push_bind(200);
    let mut delete = duck::QueryBuilder::new("DELETE FROM events WHERE ");
    delete.push_column("id", &["id"]).unwrap().push(" = ").push_bind(1_i64);

    assert_eq!(count.build().scalar::<i64>().await.unwrap(), Some(1));
    assert_eq!(delete.build().execute().await.unwrap(), 1);
}

#[laravel::test(app = common::memory)]
async fn a_built_query_with_an_empty_list_fails_instead_of_matching_nothing() {
    let mut query = duck::QueryBuilder::new("SELECT 1 WHERE 1 IN (");
    query.push_bind_list(Vec::<i64>::new()).push(")");

    let error = query.build().select().await.unwrap_err();

    assert!(
        matches!(error, Error::Query(ref message) if message.contains("empty list")),
        "{error}"
    );
}
