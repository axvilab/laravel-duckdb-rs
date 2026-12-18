mod common;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use laravel_duckdb::{self as duck, Decode, Encode, Json, Param, Row};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Payload {
    status: u16,
    tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, duck::FromRow, duck::IntoRow)]
struct Everything {
    tiny: i8,
    small: i16,
    int: i32,
    big: i64,
    huge: i128,
    ubig: u64,
    real: f32,
    double: f64,
    flag: bool,
    text: String,
    bytes: Vec<u8>,
    at: Timestamp,
    local: DateTime,
    day: Date,
    clock: Time,
    id: Uuid,
    doc: serde_json::Value,
    #[db(json)]
    payload: Payload,
    missing: Option<String>,
}

async fn everything_table() {
    duck::query!(
        "CREATE TABLE everything (
            tiny TINYINT, small SMALLINT, int INTEGER, big BIGINT, huge HUGEINT, ubig UBIGINT,
            real FLOAT, double DOUBLE, flag BOOLEAN, text VARCHAR, bytes BLOB,
            \"at\" TIMESTAMPTZ, local TIMESTAMP, day DATE, clock TIME, id UUID, doc JSON,
            payload JSON, missing VARCHAR
        )"
    )
    .statement()
    .await
    .unwrap();
}

fn everything() -> Everything {
    Everything {
        tiny: -8,
        small: -16_000,
        int: -2_000_000_000,
        big: -9_000_000_000_000,
        huge: i128::from(i64::MAX) * 4,
        ubig: u64::MAX,
        real: 1.5,
        double: -2.25,
        flag: true,
        text: "Привіт, DuckDB".into(),
        bytes: vec![0, 1, 254, 255],
        at: "2026-12-18T10:20:30.123456Z".parse().unwrap(),
        local: "2026-12-18T10:20:30.5".parse().unwrap(),
        day: "1969-07-20".parse().unwrap(),
        clock: "23:59:59.999999".parse().unwrap(),
        id: Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap(),
        doc: serde_json::json!({"a": [1, 2], "b": null}),
        payload: Payload {
            status: 200,
            tags: vec!["x".into()],
        },
        missing: None,
    }
}

#[laravel::test(app = common::memory)]
async fn every_type_round_trips_through_a_table() {
    everything_table().await;
    let row = everything();
    let r = row.clone();
    let payload = Json(r.payload);

    duck::query!(
        "INSERT INTO everything VALUES (
            {r.tiny}, {r.small}, {r.int}, {r.big}, {r.huge}, {r.ubig}, {r.real}, {r.double}, {r.flag},
            {r.text}, {r.bytes}, {r.at}, {r.local}, {r.day}, {r.clock}, {r.id}, {r.doc}, {payload},
            {r.missing}
        )"
    )
    .execute()
    .await
    .unwrap();
    let read = duck::query!("SELECT * FROM everything")
        .select_one_as::<Everything>()
        .await
        .unwrap();

    assert_eq!(read, Some(row));
}

#[laravel::test(app = common::memory)]
async fn every_type_round_trips_through_an_append() {
    everything_table().await;
    let row = everything();
    let with_values = Everything {
        missing: Some("here".into()),
        ..everything()
    };

    duck::append("everything", [&row, &with_values]).await.unwrap();
    duck::flush().await.unwrap();
    let read = duck::query!("SELECT * FROM everything ORDER BY missing NULLS FIRST")
        .select_as::<Everything>()
        .await
        .unwrap();

    assert_eq!(read, [row, with_values]);
}

#[derive(Debug, PartialEq, duck::FromRow, duck::IntoRow)]
struct Tagged {
    name: String,
    #[db(json)]
    tags: Option<Vec<String>>,
}

#[laravel::test(app = common::memory)]
async fn an_absent_json_field_appends_as_null() {
    duck::query!("CREATE TABLE tagged (name VARCHAR, tags JSON)")
        .statement()
        .await
        .unwrap();
    let rows = [
        Tagged {
            name: "none".into(),
            tags: None,
        },
        Tagged {
            name: "some".into(),
            tags: Some(vec!["a".into()]),
        },
    ];

    duck::append("tagged", &rows).await.unwrap();
    duck::flush().await.unwrap();
    let nulls = duck::query!("SELECT count(*) FROM tagged WHERE tags IS NULL")
        .scalar::<i64>()
        .await
        .unwrap();
    let read = duck::query!("SELECT * FROM tagged ORDER BY name")
        .select_as::<Tagged>()
        .await
        .unwrap();

    assert_eq!(nulls, Some(1));
    assert_eq!(read, rows);
}

#[laravel::test(app = common::memory)]
async fn bound_values_compare_with_columns_of_their_type() {
    let id = Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap();
    let since: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
    duck::query!("CREATE TABLE seen (id UUID, seen_at TIMESTAMP)")
        .statement()
        .await
        .unwrap();
    duck::query!("INSERT INTO seen VALUES ('550e8400-e29b-41d4-a716-446655440000', TIMESTAMP '2026-06-01 12:00:00')")
        .execute()
        .await
        .unwrap();

    let found = duck::query!("SELECT count(*) FROM seen WHERE id = {id} AND seen_at > {since}")
        .scalar::<i64>()
        .await
        .unwrap();

    assert_eq!(found, Some(1));
}

#[laravel::test(app = common::memory)]
async fn numbers_read_across_widths_when_they_fit() {
    let row = duck::query!("SELECT 7::TINYINT AS a, sum(x) AS b, avg(x) AS c, 1.25 AS d FROM range(4) t(x)")
        .select_one()
        .await
        .unwrap()
        .unwrap();

    assert_eq!(row.try_get::<i64>("a").unwrap(), 7);
    assert_eq!(row.try_get::<u8>("b").unwrap(), 6);
    assert!((row.try_get::<f64>("c").unwrap() - 1.5).abs() < f64::EPSILON);
    assert!((row.try_get::<f64>("d").unwrap() - 1.25).abs() < f64::EPSILON);
    assert!(row.try_get::<i8>(1).is_ok());
}

struct OrderId(i64);

impl Encode for OrderId {
    fn encode(&self) -> Param {
        self.0.encode()
    }
}

impl Decode for OrderId {
    fn decode(row: &Row, index: usize) -> duck::Result<Self> {
        i64::decode(row, index).map(OrderId)
    }
}

#[laravel::test(app = common::memory)]
async fn types_of_your_own_encode_and_decode_through_existing_ones() {
    let id = OrderId(42);

    let read = duck::query!("SELECT {id} + 1").scalar::<OrderId>().await.unwrap();

    assert_eq!(read.map(|id| id.0), Some(43));
}

#[laravel::test(app = common::memory)]
async fn json_that_does_not_serialize_fails_the_query() {
    let map: std::collections::HashMap<(i32, i32), i32> = [((1, 2), 3)].into();
    let json = Json(map);

    let error = duck::query!("SELECT {json}").select().await.unwrap_err();

    assert!(
        matches!(error, duck::Error::Query(ref message) if message.contains("JSON")),
        "{error}"
    );
}
