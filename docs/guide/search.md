---
title: Full-text search
summary: Find the rows of a table by the words in its text, ranked by BM25, with DuckDB's fts index kept current as rows are written.
order: 11
---

# Full-text search

A search index finds the rows of a table by the words in their text, best match first. It's
DuckDB's `fts` extension: register the index on the DuckDB builder, and DuckDB builds it as the
database opens and keeps it current as rows are inserted, appended and deleted.

```rust
pub fn configure() -> ApplicationBuilder {
    Application::configure().duckdb(|duck| {
        duck.migrations(duck_migrations()).search_index(
            SearchIndex::table("posts")
                .columns(["title", "body"])
                .stemmer(Stemmer::English),
        );
    })
}
```

with `use laravel_duckdb::{RegistersDuckDb, SearchIndex, Stemmer};`, and the extension enabled
and installed, as at deploy:

```ini
DUCKDB_EXTENSIONS=fts
```

```shell
laravel duckdb:extensions:install
```

The table has an `id` column whose values are unique and never NULL, and the columns hold text.
A migration makes it, as any table:

```rust
pub async fn migrate(tx: &mut duck::Transaction) -> laravel::Result<()> {
    duck::query!(
        tx,
        "CREATE TABLE posts (
            id BIGINT NOT NULL,
            title VARCHAR NOT NULL,
            body VARCHAR NOT NULL
        )"
    )
    .statement()
    .await?;

    Ok(())
}
```

## Search

`duck::search` returns the rows that hold any of the words, best first. Each row has the table's
columns and `score`, the row's BM25 rank: the higher, the better it matches.

```rust
#[derive(Debug, PartialEq, duck::FromRow)]
pub struct PostHit {
    pub id: i64,
    pub title: String,
    pub score: f64,
}

pub async fn find_posts(text: &str) -> duck::Result<Vec<PostHit>> {
    duck::search("posts", text).limit(20).select_as::<PostHit>().await
}
```

The text is bound as a value, never as SQL, so it comes straight from the search box. It goes
through the same steps as the indexed text: lowercased, accents removed, split into words,
stopwords dropped, each word stemmed. A text of no words, or only stopwords, matches nothing.

| Method | |
| --- | --- |
| `.fields(["title"])` | searches only some of the index's columns |
| `.all_terms()` | returns only the rows that hold every word |
| `.limit(20)` | returns at most so many rows, the best ones |
| `.heavy()` | runs on the heavy readers, as a query's `.heavy()` does |
| `.select_as::<T>()`, `.select()` | runs the search |

```rust
pub async fn find_in_titles(text: &str) -> duck::Result<Vec<PostHit>> {
    duck::search("posts", text)
        .fields(["title"])
        .all_terms()
        .limit(20)
        .select_as::<PostHit>()
        .await
}
```

A column of the table named `score` gives way to the rank.

## Keeping the index current

The index is built as the database opens, after the migrations, when it isn't there yet, when
its settings changed since it was built, or when its triggers are gone, as after a
[compaction](retention.md), which doesn't copy them. Otherwise opening leaves it as it is.

Then DuckDB updates it with triggers on the table, as part of each write:

| Write | The index |
| --- | --- |
| `INSERT`, and rows of `duck::append` as they're written | finds the new rows |
| `DELETE`, and deletes of [retention](retention.md) | forgets the deleted rows |
| `UPDATE` | still finds an updated row by its old words, until it's rebuilt |

So after an update, rebuild the index:

```rust
pub async fn rename_post(id: i64, title: &str) -> duck::Result<()> {
    duck::query!("UPDATE posts SET title = {title} WHERE id = {id}")
        .execute()
        .await?;

    duck::rebuild_search_index("posts").await
}
```

or let the server rebuild it every so often with `.rebuild_every(1.hour())`, or run
`laravel duckdb:search:rebuild` (every index) or `laravel duckdb:search:rebuild posts` while the
server is stopped. A rebuild reads the whole table again on the writer, in a transaction: reads
go on meanwhile with the old index, and when it fails the old index stays. It takes about as
long as the first build: some seconds for a hundred thousand posts.

The triggers cost each write some time: DuckDB indexes the new rows as part of it. For a table
loaded in bulk, `.manual_refresh()` turns them off; the index then stays as it was built until
it's rebuilt.

## Every setting

```rust
pub fn every_setting() -> SearchIndex {
    SearchIndex::table("posts")
        .id("id")
        .columns(["title", "body"])
        .stemmer(Stemmer::French)
        .stopwords(Stopwords::table("french_stopwords"))
        .ignore("(\\.|[^a-zàâäçéèêëîïôöùûüÿœæ])+")
        .keep_accents()
        .rebuild_every(1.hour())
}
```

| Setting | Default | |
| --- | --- | --- |
| `SearchIndex::table("posts")` | | the table, or `schema.table` |
| `.id("post_id")` | `id` | the column that names each row: unique, never NULL |
| `.columns([..])` | | the text columns to index |
| `.stemmer(Stemmer::English)` | `Stemmer::Porter` | the language whose word forms are folded together, so `running` finds `runs`; `Stemmer::None` matches words only as written |
| `.stopwords(Stopwords::None)` | `Stopwords::English` | the words left out: DuckDB's list of 571 English words, none, or `Stopwords::table("name")`, a table with one `VARCHAR` column `sw` |
| `.ignore(pattern)` | `(\\.\|[^a-z])+` | the regular expression that splits the text into words |
| `.keep_accents()` | removed | keeps accents, so `café` doesn't find `cafe` |
| `.keep_case()` | lowercased | keeps letter case; goes with an `ignore` pattern that keeps capitals |
| `.manual_refresh()` | DuckDB's triggers | no triggers: new rows are found after a rebuild |
| `.rebuild_every(interval)` | never | the server rebuilds the index every `interval` |

`Stemmer` has a variant for each language DuckDB stems, from `Arabic` to `Yiddish`, `Porter` (the
original English stemmer) and `DutchPorter`. The English stopword list is long and includes
words such as `hello`; a site whose searches need such words takes `Stopwords::None` or its own
table.

A second `search_index` on the same table replaces the first. Indexes live on the default
connection.

## In SQL

The index is a schema of its own, `fts_main_posts` for `posts` (`fts_blog_posts` for
`blog.posts`), and its `match_bm25(id, text)` function ranks a row, or returns NULL when the row
doesn't match. SQL that joins other tables uses it directly:

```rust
pub async fn find_viewed_posts(text: &str) -> duck::Result<Vec<ViewedHit>> {
    duck::query!(
        "SELECT hits.id, hits.score, count(page_views.path) AS views
         FROM (
             SELECT id, fts_main_posts.match_bm25(id, {text}) AS score FROM posts
         ) hits
         LEFT JOIN page_views ON page_views.path = '/posts/' || hits.id
         WHERE hits.score IS NOT NULL
         GROUP BY hits.id, hits.score
         ORDER BY hits.score DESC
         LIMIT 20"
    )
    .select_as::<ViewedHit>()
    .await
}
```

`match_bm25` is ranked in a subquery and filtered outside it: DuckDB doesn't take it in the
`WHERE` of the same `SELECT`. It also takes `fields := 'title'` and `conjunctive := 1`.

## Limits

- An `UPDATE` isn't seen until a rebuild, as above.
- Once a table has an index with triggers, its writes need `fts`: with the extension removed
  from `DUCKDB_EXTENSIONS`, every insert into the table fails. Drop the index first, with
  `PRAGMA drop_fts_index('posts')` in a migration.
- The index lives in the same file as the table, in tables of its own schema, so it adds to the
  file's size, and `duckdb:compact` copies it with the rest.
- A rebuild needs memory for the whole table's words while it runs.

## Errors you may meet

- `duck::Error::ExtensionNotEnabled(Extension::Fts)`: an index is registered, but the default
  connection doesn't load `fts`. The database doesn't open.
- `duck::Error::ExtensionNotInstalled(Extension::Fts)`: run `duckdb:extensions:install`.
- `duck::Error::SearchIndex { table, message }` with DuckDB's message, such as ``Table with name
  posts does not exist`` or ``incremental FTS indexes require the document id column to be NOT
  NULL``: the index can't be built, so the database doesn't open; from a rebuild, the old index
  stays.
- `duck::Error::UnknownSearchIndex("pages")`: `duck::search` or a rebuild names a table without
  a registered index.
- `duck::Error::Query` with ``fields contains unknown field``: `.fields([..])` names a column the
  index doesn't have.
