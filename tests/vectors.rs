//! Vectors: `Vec<f32>` and `[f32; N]` as DuckDB `FLOAT[N]` arrays, nearest neighbours, and HNSW
//! indexes, which DuckDB keeps safely only in memory.

mod common;

use laravel::testing::prelude::*;
use laravel_duckdb::{self as duck, ConnectionConfig, DuckDbConfig, Error, Extension};

#[derive(Debug, PartialEq, duck::FromRow, duck::IntoRow)]
struct Document {
    id: i64,
    embedding: Vec<f32>,
}

async fn documents() {
    duck::query!(
        "CREATE TABLE documents (id BIGINT NOT NULL, embedding FLOAT[3] NOT NULL);
         INSERT INTO documents VALUES (1, [1, 0, 0]), (2, [0, 1, 0]), (3, [0.9, 0.1, 0]);"
    )
    .unprepared()
    .await
    .unwrap();
}

#[laravel::test]
async fn vectors_bind_and_read_as_float_arrays() {
    let app = common::memory();

    let (typed, vector, array) = app
        .scope(async || {
            let embedding = vec![0.5_f32, 0.25, 0.125];
            let fixed = [1.0_f32, 2.0, 3.0];
            let typed = duck::query!("SELECT typeof({embedding})").scalar::<String>().await?;
            let vector = duck::query!("SELECT {embedding}::FLOAT[3]")
                .scalar::<Vec<f32>>()
                .await?;
            let array = duck::query!("SELECT {fixed}").scalar::<[f32; 3]>().await?;
            Ok::<_, duck::Error>((typed, vector, array))
        })
        .await
        .unwrap();

    assert_eq!(typed.as_deref(), Some("FLOAT[3]"));
    assert_eq!(vector, Some(vec![0.5, 0.25, 0.125]));
    assert_eq!(array, Some([1.0, 2.0, 3.0]));
}

#[laravel::test]
async fn embeddings_append_and_read_back_into_structs() {
    let app = common::memory();

    let read = app
        .scope(async || {
            duck::query!("CREATE TABLE documents (id BIGINT NOT NULL, embedding FLOAT[2] NOT NULL)")
                .statement()
                .await?;
            duck::append(
                "documents",
                [
                    Document {
                        id: 1,
                        embedding: vec![0.5, 0.5],
                    },
                    Document {
                        id: 2,
                        embedding: vec![1.0, 0.0],
                    },
                ],
            )
            .await?;
            duck::flush().await?;
            duck::query!("SELECT id, embedding FROM documents ORDER BY id")
                .select_as::<Document>()
                .await
        })
        .await
        .unwrap();

    assert_eq!(
        read[1],
        Document {
            id: 2,
            embedding: vec![1.0, 0.0]
        }
    );
}

#[laravel::test]
async fn nearest_neighbours_come_from_the_distance_functions() {
    let app = common::memory();

    let (cosine, euclidean, inner) = app
        .scope(async || {
            documents().await;
            let near = vec![1.0_f32, 0.05, 0.0];
            let cosine =
                duck::query!("SELECT id FROM documents ORDER BY array_cosine_distance(embedding, {near}) LIMIT 2")
                    .select_as::<i64>()
                    .await?;
            let euclidean = duck::query!("SELECT id FROM documents ORDER BY array_distance(embedding, {near}) LIMIT 1")
                .select_as::<i64>()
                .await?;
            let inner = duck::query!(
                "SELECT id FROM documents ORDER BY array_negative_inner_product(embedding, {near}) LIMIT 1"
            )
            .select_as::<i64>()
            .await?;
            Ok::<_, duck::Error>((cosine, euclidean, inner))
        })
        .await
        .unwrap();

    assert_eq!(cosine, [1, 3]);
    assert_eq!(euclidean, [1]);
    assert_eq!(inner, [1]);
}

#[laravel::test]
async fn a_vector_of_the_wrong_length_or_none_is_an_error() {
    let app = common::memory();

    let (short, empty, wide) = app
        .scope(async || {
            documents().await;
            let short = vec![1.0_f32, 0.0];
            let empty: Vec<f32> = Vec::new();
            (
                duck::query!("SELECT id FROM documents ORDER BY array_cosine_distance(embedding, {short})")
                    .select()
                    .await,
                duck::query!("SELECT {empty}").select().await,
                duck::query!("SELECT embedding FROM documents")
                    .scalar::<[f32; 4]>()
                    .await,
            )
        })
        .await;

    assert!(
        matches!(&short, Err(Error::Query(message)) if message.contains("Array arguments must be of the same size")),
        "{short:?}"
    );
    assert!(
        matches!(&empty, Err(Error::Query(message)) if message.contains("an empty vector can't bind")),
        "{empty:?}"
    );
    assert!(
        matches!(&wide, Err(Error::Decode { message, .. }) if message == "the array has 3 elements, not 4"),
        "{wide:?}"
    );
}

/// A test application whose default connection lives in memory and loads `vss`.
fn in_memory_with_vss() -> Application {
    common::install("vss");
    common::with_default(ConnectionConfig::memory().extension(Extension::Vss)).create()
}

#[laravel::test]
async fn an_hnsw_index_serves_nearest_neighbours_in_memory() {
    let app = in_memory_with_vss();

    let (plan, nearest) = app
        .scope(async || {
            documents().await;
            duck::query!(
                "CREATE INDEX documents_embedding ON documents USING HNSW (embedding) WITH (metric = 'cosine')"
            )
            .statement()
            .await?;
            let near = [1.0_f32, 0.05, 0.0];
            let plan = duck::query!(
                "EXPLAIN SELECT id FROM documents ORDER BY array_cosine_distance(embedding, {near}) LIMIT 2"
            )
            .select()
            .await?;
            let nearest =
                duck::query!("SELECT id FROM documents ORDER BY array_cosine_distance(embedding, {near}) LIMIT 2")
                    .select_as::<i64>()
                    .await?;
            Ok::<_, duck::Error>((plan, nearest))
        })
        .await
        .unwrap();

    let plan: String = plan.iter().map(|row| row.try_get::<String>(1).unwrap()).collect();
    assert!(plan.contains("Hnsw Index Scan"), "{plan}");
    assert_eq!(nearest, [1, 3]);
}

#[laravel::test]
async fn an_hnsw_index_is_refused_in_a_file() {
    common::install("vss");
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("app.duckdb");
    let app = common::configure([("DUCKDB_PATH", file.to_str().unwrap()), ("DUCKDB_EXTENSIONS", "vss")]).create();

    let (created, unlocked) = app
        .scope(async || {
            documents().await;
            (
                duck::query!("CREATE INDEX documents_embedding ON documents USING HNSW (embedding)")
                    .statement()
                    .await,
                duck::query!("SET hnsw_enable_experimental_persistence = true")
                    .statement()
                    .await,
            )
        })
        .await;

    assert!(
        matches!(&created, Err(Error::Query(message)) if message.contains("HNSW indexes can only be created in in-memory databases")),
        "{created:?}"
    );
    assert!(
        matches!(&unlocked, Err(Error::Query(message)) if message.contains("the configuration has been locked")),
        "{unlocked:?}"
    );
    app.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn vss_not_enabled_leaves_hnsw_out() {
    let app = common::configure([])
        .with_config(|config, _| {
            config
                .section_mut::<DuckDbConfig>()
                .add_connection("default", ConnectionConfig::memory());
        })
        .create();

    let created = app
        .scope(async || {
            documents().await;
            duck::query!("CREATE INDEX documents_embedding ON documents USING HNSW (embedding)")
                .statement()
                .await
        })
        .await;

    assert!(matches!(&created, Err(Error::Query(_))), "{created:?}");
}
