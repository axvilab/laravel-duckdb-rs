---
title: Vector search
summary: Store embeddings as FLOAT arrays, find the nearest ones with DuckDB's distance functions, and when an HNSW index is safe to use.
order: 12
---

# Vector search

Vector search finds the rows whose embedding is nearest to another one: the documents most like
a question, the products most like the one on the page. An embedding is a list of floats that a
model makes from a text or an image; texts that mean the same get embeddings that lie close.
DuckDB stores them as `FLOAT[N]` arrays and measures how far apart they are.

laravel-duckdb doesn't make embeddings. The application gets them from the model it uses,
through its provider's API or a model it runs itself, and stores them beside its rows. The same
model makes the stored embeddings and the ones searched with, and its size, such as 384 or 1536
floats, is the `N` of the column.

```rust
pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(
        tx,
        "CREATE TABLE document_embeddings (
            document_id BIGINT NOT NULL,
            embedding FLOAT[384] NOT NULL
        )"
    )
    .statement()
    .await?;

    Ok(())
}
```

## Store

A `Vec<f32>` or `[f32; N]` binds as a `FLOAT[N]` array of its length, and a field of that type
writes one with `duck::append`:

```rust
#[derive(Debug, duck::FromRow, duck::IntoRow)]
pub struct DocumentEmbedding {
    pub document_id: i64,
    pub embedding: Vec<f32>,
}

pub async fn store(document_id: i64, embedding: Vec<f32>) -> duck::Result<()> {
    duck::append("document_embeddings", [DocumentEmbedding { document_id, embedding }]).await
}
```

A `FLOAT[N]` column reads back as a `Vec<f32>`, or as `[f32; N]` when the length is fixed.

## Nearest neighbours

The nearest rows are those with the smallest distance, `ORDER BY` it with a `LIMIT`:

```rust
#[derive(Debug, PartialEq, duck::FromRow)]
pub struct Similar {
    pub document_id: i64,
    pub distance: f32,
}

pub async fn similar(embedding: Vec<f32>) -> duck::Result<Vec<Similar>> {
    duck::query!(
        "SELECT document_id, array_cosine_distance(embedding, {embedding}) AS distance
         FROM document_embeddings
         ORDER BY distance
         LIMIT 10"
    )
    .heavy()
    .select_as::<Similar>()
    .await
}
```

and the rows nearest to one already stored, with a join:

```rust
pub async fn similar_to_document(document_id: i64) -> duck::Result<Vec<Similar>> {
    duck::query!(
        "SELECT other.document_id, array_cosine_distance(other.embedding, this.embedding) AS distance
         FROM document_embeddings this
         JOIN document_embeddings other ON other.document_id <> this.document_id
         WHERE this.document_id = {document_id}
         ORDER BY distance
         LIMIT 10"
    )
    .heavy()
    .select_as::<Similar>()
    .await
}
```

| Function | Distance | Nearest |
| --- | --- | --- |
| `array_cosine_distance(a, b)` | 1 minus the cosine of the angle, from 0 to 2 | smallest; the usual one for text embeddings |
| `array_distance(a, b)` | the straight-line (euclidean) distance | smallest |
| `array_negative_inner_product(a, b)` | minus the dot product | smallest; for normalized embeddings, the same order as cosine |
| `array_inner_product(a, b)`, `array_cosine_similarity(a, b)` | the dot product, the cosine | largest: `ORDER BY .. DESC` |

They're built into DuckDB and need no extension. DuckDB reads every row to find the nearest
ones, which is exact and fast enough for most applications: about 50 milliseconds for a hundred
thousand embeddings of 384 floats, on four threads. A `WHERE` on other columns, such as a
language or a date, makes it faster.

## An HNSW index

DuckDB's `vss` extension adds HNSW indexes, which find the nearest rows without reading them all,
at the price of memory and an approximate answer. In DuckDB 2.0 an HNSW index is safe only in a
database in memory:

- In a file, DuckDB creates one only after `SET hnsw_enable_experimental_persistence = true`,
  which it calls experimental and advises against in production. Its write-ahead log doesn't
  recover the index: after a crash, queries that use the index fail with internal errors and
  the process aborts at the next checkpoint. Here SQL can't set it while the configuration is
  locked, the default, and `CREATE INDEX .. USING HNSW` on a file fails.
- In memory, the index lives as long as the process, and it's built again on each start.

So the index goes into a connection of its own, in memory, that loads `vss`, filled from the
file as the application needs it:

```rust
pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .duckdb(|duck| {
            duck.migrations(duck_migrations());
        })
        .with_config(|config, _| {
            config
                .section_mut::<DuckDbConfig>()
                .add_connection("vectors", ConnectionConfig::memory().extension(Extension::Vss));
        })
}
```

```rust
pub async fn load_vector_index() -> duck::Result<()> {
    let rows = duck::query!("SELECT document_id, embedding FROM document_embeddings")
        .heavy()
        .select_as::<DocumentEmbedding>()
        .await?;
    let vectors = duck::connection("vectors")?;
    duck::query!(
        vectors.clone(),
        "CREATE OR REPLACE TABLE document_embeddings (document_id BIGINT NOT NULL, embedding FLOAT[384] NOT NULL)"
    )
    .statement()
    .await?;
    vectors.append("document_embeddings", rows).await?;
    vectors.flush().await?;
    duck::query!(
        vectors,
        "CREATE INDEX document_embeddings_hnsw ON document_embeddings USING HNSW (embedding) WITH (metric = 'cosine')"
    )
    .statement()
    .await?;

    Ok(())
}
```

The same `ORDER BY .. LIMIT` query, on that connection, uses the index:

```rust
pub async fn similar_with_index(embedding: Vec<f32>) -> duck::Result<Vec<Similar>> {
    duck::query!(
        duck::connection("vectors")?,
        "SELECT document_id, array_cosine_distance(embedding, {embedding}) AS distance
         FROM document_embeddings
         ORDER BY distance
         LIMIT 10"
    )
    .select_as::<Similar>()
    .await
}
```

`metric` is `'cosine'`, `'l2sq'` (euclidean, the default) or `'ip'` (inner product), and the
query's function matches it. `vss` installs with `duckdb:extensions:install` and
`DUCKDB_EXTENSIONS` doesn't need it, as only the `vectors` connection loads it.

Reach for it when exact search is too slow, from about a million embeddings. Weigh the memory
first: the index isn't counted in `DUCKDB_MEMORY_LIMIT`, and a hundred thousand embeddings of 384
floats take about 290 MB for the index alone and half a minute to build. Rows deleted from the
in-memory table stay in the index, marked, until `PRAGMA hnsw_compact_index('document_embeddings_hnsw')`.

## Errors you may meet

- `duck::Error::Query` with ``array_cosine_distance: Array arguments must be of the same size``,
  or ``Cannot cast array of size 2 to array of size 384`` from an insert: the embedding isn't the
  column's length, such as from another model.
- `duck::Error::Query` with ``an empty vector can't bind``.
- `duck::Error::Decode` with ``the array has 384 elements, not 512``: a `[f32; N]` of another
  length.
- `duck::Error::Query` with ``HNSW indexes can only be created in in-memory databases``: the
  index is on a file; put it in a connection in memory, as above.
- `duck::Error::Query` with ``Cannot change configuration option`` from `SET hnsw_ef_search`:
  the configuration is locked, the default.
- `duck::Error::ExtensionNotInstalled(Extension::Vss)`: run `duckdb:extensions:install`.
