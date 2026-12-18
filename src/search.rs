//! Full-text search: a [`SearchIndex`] is DuckDB's `fts` index on a table of the default
//! connection, built as the database opens, and [`search`] ranks the table's rows by BM25.
//!
//! DuckDB keeps an index current by itself, with triggers, on inserts, appends and deletes, but
//! not on updates; a rebuild reads the whole table again. The index records its own definition
//! as a comment on its `docs` table, so an open rebuilds it only when it's missing, its
//! definition changed, or its triggers are gone, as after a compaction, which doesn't copy them.

use std::time::Duration;

use jiff::ZonedDateTimeArithmetic;

use crate::maintenance::exact;
use crate::manager::manager;
use crate::query::Query;
use crate::sql::{identifier, is_table_name, literal, table};
use crate::{Encode, Error, FromRow, Result, Row};

/// The language whose word forms a [`SearchIndex`] folds together, so `running` finds `run`, as
/// DuckDB's `stem` function does it. The default is [`Porter`](Self::Porter), DuckDB's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum Stemmer {
    /// Arabic.
    Arabic,
    /// Armenian.
    Armenian,
    /// Basque.
    Basque,
    /// Catalan.
    Catalan,
    /// Czech.
    Czech,
    /// Danish.
    Danish,
    /// Dutch.
    Dutch,
    /// Dutch, with the Porter algorithm instead of Snowball's.
    DutchPorter,
    /// English, with Snowball's algorithm (Porter2).
    English,
    /// Esperanto.
    Esperanto,
    /// Estonian.
    Estonian,
    /// Finnish.
    Finnish,
    /// French.
    French,
    /// German.
    German,
    /// Greek.
    Greek,
    /// Hindi.
    Hindi,
    /// Hungarian.
    Hungarian,
    /// Indonesian.
    Indonesian,
    /// Irish.
    Irish,
    /// Italian.
    Italian,
    /// Lithuanian.
    Lithuanian,
    /// Nepali.
    Nepali,
    /// Norwegian.
    Norwegian,
    /// Persian.
    Persian,
    /// Polish.
    Polish,
    /// English with the original Porter algorithm: DuckDB's default.
    #[default]
    Porter,
    /// Portuguese.
    Portuguese,
    /// Romanian.
    Romanian,
    /// Serbian.
    Serbian,
    /// Sesotho.
    Sesotho,
    /// Spanish.
    Spanish,
    /// Swedish.
    Swedish,
    /// Tamil.
    Tamil,
    /// Turkish.
    Turkish,
    /// Yiddish.
    Yiddish,
    /// No stemming: words match only as they're written.
    None,
}

impl Stemmer {
    /// The name `create_fts_index` takes.
    const fn duckdb_name(self) -> &'static str {
        match self {
            Self::Arabic => "arabic",
            Self::Armenian => "armenian",
            Self::Basque => "basque",
            Self::Catalan => "catalan",
            Self::Czech => "czech",
            Self::Danish => "danish",
            Self::Dutch => "dutch",
            Self::DutchPorter => "dutch_porter",
            Self::English => "english",
            Self::Esperanto => "esperanto",
            Self::Estonian => "estonian",
            Self::Finnish => "finnish",
            Self::French => "french",
            Self::German => "german",
            Self::Greek => "greek",
            Self::Hindi => "hindi",
            Self::Hungarian => "hungarian",
            Self::Indonesian => "indonesian",
            Self::Irish => "irish",
            Self::Italian => "italian",
            Self::Lithuanian => "lithuanian",
            Self::Nepali => "nepali",
            Self::Norwegian => "norwegian",
            Self::Persian => "persian",
            Self::Polish => "polish",
            Self::Porter => "porter",
            Self::Portuguese => "portuguese",
            Self::Romanian => "romanian",
            Self::Serbian => "serbian",
            Self::Sesotho => "sesotho",
            Self::Spanish => "spanish",
            Self::Swedish => "swedish",
            Self::Tamil => "tamil",
            Self::Turkish => "turkish",
            Self::Yiddish => "yiddish",
            Self::None => "none",
        }
    }
}

/// The words a [`SearchIndex`] leaves out, such as `the` and `of`: neither indexed nor searched.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum Stopwords {
    /// DuckDB's list of 571 English words, the default.
    #[default]
    English,
    /// None: every word counts.
    None,
    /// The words in a table of the application, with one `VARCHAR` column named `sw`; make it
    /// with [`Stopwords::table`].
    Table(String),
}

impl Stopwords {
    /// The words in the table `table`, such as `search_stopwords`, which has one `VARCHAR`
    /// column named `sw`. The index reads them as it's built.
    pub fn table(table: impl Into<String>) -> Self {
        Self::Table(table.into())
    }

    /// The value `create_fts_index` takes.
    fn duckdb_value(&self) -> &str {
        match self {
            Self::English => "english",
            Self::None => "none",
            Self::Table(table) => table,
        }
    }
}

/// The table a [`SearchIndex`] searches, until [`columns`](Self::columns) says which of its
/// columns. Start it with [`SearchIndex::table`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a search index needs `columns(..)`"]
pub struct SearchIndexTable {
    table: String,
    id: String,
}

impl SearchIndexTable {
    /// Names each row by `column`, instead of `id`. Its values are unique and never NULL, and
    /// [`search`] returns them with each row.
    pub fn id(mut self, column: impl Into<String>) -> Self {
        self.id = column.into();

        self
    }

    /// Indexes the text of `columns`, such as `["title", "body"]`, each a `VARCHAR`.
    pub fn columns<I, S>(self, columns: I) -> SearchIndex
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        SearchIndex {
            table: self.table,
            id: self.id,
            columns: columns.into_iter().map(Into::into).collect(),
            stemmer: Stemmer::default(),
            stopwords: Stopwords::default(),
            ignore: None,
            strip_accents: true,
            lowercase: true,
            incremental: true,
            rebuild_every: None,
        }
    }
}

/// DuckDB's full-text index on a table of the default connection, which [`search`] ranks the
/// rows of. Register it on the DuckDB builder, with the `fts` [`Extension`](crate::Extension)
/// enabled:
///
/// ```no_run
/// use laravel::Application;
/// use laravel_duckdb::{RegistersDuckDb, SearchIndex, Stemmer};
///
/// # let _ =
/// Application::configure().duckdb(|duck| {
///     duck.search_index(SearchIndex::table("posts").columns(["title", "body"]).stemmer(Stemmer::English));
/// })
/// # ;
/// ```
///
/// The index is built as the database opens, after the migrations, when it's missing, when its
/// definition changed since it was built, or when its triggers are gone, as after a
/// compaction. Then DuckDB keeps it current on every insert, append and delete. An `UPDATE`
/// isn't seen: an updated row is found by its old words until the index is rebuilt, with
/// [`rebuild_search_index`], `duckdb:search:rebuild` or [`rebuild_every`](Self::rebuild_every).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchIndex {
    table: String,
    id: String,
    columns: Vec<String>,
    stemmer: Stemmer,
    stopwords: Stopwords,
    ignore: Option<String>,
    strip_accents: bool,
    lowercase: bool,
    incremental: bool,
    rebuild_every: Option<Duration>,
}

impl SearchIndex {
    /// The table, such as `posts` or `blog.posts`, whose rows the index searches. Its rows are
    /// named by their `id` column, unless [`SearchIndexTable::id`] says otherwise.
    pub fn table(table: impl Into<String>) -> SearchIndexTable {
        SearchIndexTable {
            table: table.into(),
            id: "id".to_owned(),
        }
    }

    /// Folds the word forms of `stemmer`'s language together, instead of English with the
    /// Porter algorithm.
    #[must_use]
    pub fn stemmer(mut self, stemmer: Stemmer) -> Self {
        self.stemmer = stemmer;

        self
    }

    /// Leaves out `stopwords`, instead of DuckDB's English list.
    #[must_use]
    pub fn stopwords(mut self, stopwords: Stopwords) -> Self {
        self.stopwords = stopwords;

        self
    }

    /// Splits the text into words at every match of the regular expression `pattern`, instead
    /// of DuckDB's `(\\.|[^a-z])+`: everything but the letters `a` to `z`, after lowercasing.
    /// A language with other letters, such as `é` kept by [`keep_accents`](Self::keep_accents),
    /// needs a pattern that keeps them, such as `(\\.|[^a-zà-ÿ])+`.
    #[must_use]
    pub fn ignore(mut self, pattern: impl Into<String>) -> Self {
        self.ignore = Some(pattern.into());

        self
    }

    /// Keeps accents, so `café` doesn't find `cafe`. Without it they're removed before
    /// indexing and searching.
    #[must_use]
    pub const fn keep_accents(mut self) -> Self {
        self.strip_accents = false;

        self
    }

    /// Keeps letter case, so `Rust` doesn't find `rust`. Without it the text is lowercased.
    /// DuckDB's default [`ignore`](Self::ignore) pattern drops capital letters, so a pattern
    /// that keeps them goes with it.
    #[must_use]
    pub const fn keep_case(mut self) -> Self {
        self.lowercase = false;

        self
    }

    /// Leaves the index as it was built until it's rebuilt, instead of DuckDB updating it on
    /// every insert, append and delete. Writes to the table are as fast as without an index,
    /// and the id column may hold NULLs; new rows aren't found until a rebuild.
    #[must_use]
    pub const fn manual_refresh(mut self) -> Self {
        self.incremental = false;

        self
    }

    /// Rebuilds the index in the server every `interval`, such as `1.hour()` with
    /// `laravel::time::ToSpan`, or a `Duration`, so updated rows are found by their new words.
    /// The server looks every minute, and counts from when it started.
    #[must_use]
    pub fn rebuild_every(mut self, interval: impl Into<ZonedDateTimeArithmetic>) -> Self {
        self.rebuild_every = Some(exact(interval));

        self
    }

    /// The table the index searches, as it was registered.
    pub(crate) fn table_name(&self) -> &str {
        &self.table
    }

    /// How often the server rebuilds the index, if it does.
    pub(crate) const fn rebuild_interval(&self) -> Option<Duration> {
        self.rebuild_every
    }

    /// The schema DuckDB keeps the index in: `fts_main_posts` for `posts`, `fts_blog_posts`
    /// for `blog.posts`.
    fn schema(&self) -> String {
        match self.table.split_once('.') {
            Some((schema, name)) => format!("fts_{schema}_{name}"),
            None => format!("fts_main_{}", self.table),
        }
    }

    /// The arguments of `create_fts_index`, without `overwrite`: also the index's definition,
    /// recorded with it.
    fn arguments(&self) -> String {
        let mut arguments = vec![literal(&self.table), literal(&self.id)];
        arguments.extend(self.columns.iter().map(|column| literal(column)));
        arguments.push(format!("stemmer = {}", literal(self.stemmer.duckdb_name())));
        arguments.push(format!("stopwords = {}", literal(self.stopwords.duckdb_value())));
        if let Some(pattern) = &self.ignore {
            arguments.push(format!("ignore = {}", literal(pattern)));
        }
        arguments.push(format!("strip_accents = {}", u8::from(self.strip_accents)));
        arguments.push(format!("lower = {}", u8::from(self.lowercase)));
        arguments.push(format!("incremental = {}", u8::from(self.incremental)));

        arguments.join(", ")
    }

    /// The error of this index, with `message`.
    fn error(&self, message: impl Into<String>) -> Error {
        Error::SearchIndex {
            table: self.table.clone(),
            message: message.into(),
        }
    }

    /// Builds the index unless it's there, with this definition and, when DuckDB keeps it
    /// current, its triggers; `true` when it built it.
    pub(crate) fn ensure(&self, connection: &duckdb::Connection) -> Result<bool> {
        if self.is_current(connection)? {
            return Ok(false);
        }
        self.build(connection)?;

        Ok(true)
    }

    /// Whether the index is there, with this definition and the triggers it needs.
    fn is_current(&self, connection: &duckdb::Connection) -> Result<bool> {
        let recorded: Option<String> = connection.query_row(
            "SELECT (SELECT comment FROM duckdb_tables() \
             WHERE database_name = current_database() AND schema_name = ? AND table_name = 'docs')",
            [self.schema()],
            |row| row.get(0),
        )?;
        if recorded.as_deref() != Some(self.arguments().as_str()) {
            return Ok(false);
        }
        if !self.incremental {
            return Ok(true);
        }
        let (schema, name) = self.table.split_once('.').unwrap_or(("main", &self.table));
        let triggers: i64 = connection.query_row(
            "SELECT count(*) FROM duckdb_triggers() WHERE database_name = current_database() \
             AND schema_name = ? AND table_name = ? AND starts_with(trigger_name, '__fts_')",
            [schema, name],
            |row| row.get(0),
        )?;

        Ok(triggers > 0)
    }

    /// Builds the index, or builds it again, in a transaction: when it fails, the index stays
    /// as it was. It records the definition as the comment of the index's `docs` table.
    pub(crate) fn build(&self, connection: &duckdb::Connection) -> Result<()> {
        if !is_table_name(&self.table) || self.table.split('.').count() > 2 {
            return Err(self.error("the table is a name such as `posts` or `blog.posts`"));
        }
        if self.columns.is_empty() {
            return Err(self.error("it names no columns to index"));
        }
        let arguments = self.arguments();
        let sql = format!(
            "PRAGMA create_fts_index({arguments}, overwrite = 1);
             COMMENT ON TABLE {}.docs IS {};",
            identifier(&self.schema()),
            literal(&arguments)
        );

        connection.execute_batch("BEGIN TRANSACTION")?;
        let built = connection
            .execute_batch(&sql)
            .and_then(|()| connection.execute_batch("COMMIT"));
        let Err(error) = built else {
            return Ok(());
        };
        let _ = connection.execute_batch("ROLLBACK");

        Err(self.error(error.to_string()))
    }
}

/// A full-text search of a table, which [`search`] starts. It runs when
/// [`select`](Self::select) or [`select_as`](Self::select_as) is awaited.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a search does nothing until `select` or `select_as` is awaited"]
pub struct Search {
    table: String,
    text: String,
    fields: Vec<String>,
    all_terms: bool,
    limit: Option<usize>,
    heavy: bool,
}

/// Searches the table `table` for `text`, through its [`SearchIndex`], and returns the rows that
/// match, best first:
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// #[derive(duck::FromRow)]
/// struct Hit {
///     id: i64,
///     title: String,
///     score: f64,
/// }
///
/// # async fn find(text: &str) -> duck::Result<Vec<Hit>> {
/// duck::search("posts", text).limit(20).select_as::<Hit>().await
/// # }
/// ```
///
/// Each row has the table's columns and `score`, its BM25 rank: higher matches better. A row
/// matches when it holds any of the words, after the stemmer and the stopwords, unless
/// [`all_terms`](Search::all_terms) says every one. The text is bound as a value, never as SQL.
/// A text of stopwords only, or of no words, matches nothing.
///
/// It reads on the quick lane, or on the heavy one after [`heavy`](Search::heavy), and joins a
/// transaction the task runs on the default connection.
pub fn search(table: &str, text: impl Into<String>) -> Search {
    Search {
        table: table.to_owned(),
        text: text.into(),
        fields: Vec::new(),
        all_terms: false,
        limit: None,
        heavy: false,
    }
}

impl Search {
    /// Searches only `fields`, some of the index's columns, such as `["title"]`.
    pub fn fields<I, S>(mut self, fields: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.fields = fields.into_iter().map(Into::into).collect();

        self
    }

    /// Returns only the rows that hold every word of the text.
    pub const fn all_terms(mut self) -> Self {
        self.all_terms = true;

        self
    }

    /// Returns at most `rows` rows, the best ones.
    pub const fn limit(mut self, rows: usize) -> Self {
        self.limit = Some(rows);

        self
    }

    /// Runs the search on the heavy readers, as [`Query::heavy`] does.
    pub const fn heavy(mut self) -> Self {
        self.heavy = true;

        self
    }

    /// Runs the search and returns the matching rows, best first, each with the table's
    /// columns and `score`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::UnknownSearchIndex`] when no index is registered for the table; DuckDB's
    /// error for a field the index doesn't have; an error when the connection can't be opened.
    pub async fn select(self) -> Result<Vec<Row>> {
        self.query().await?.select().await
    }

    /// Runs the search and maps every row into `T`, as [`Query::select_as`] does.
    ///
    /// # Errors
    ///
    /// As [`select`](Self::select), and the first row that doesn't map.
    pub async fn select_as<T: FromRow>(self) -> Result<Vec<T>> {
        self.query().await?.select_as().await
    }

    /// The query of the search, with the id column of the table's index.
    async fn query(self) -> Result<Query<'static>> {
        let index = manager().await?.search_index(&self.table)?;
        // The table's own `score` column, if it has one, gives way to the rank's.
        let mut sql = format!(
            "SELECT * FROM (SELECT COLUMNS(lambda c: c <> 'score'), {}.match_bm25({}, ?, fields := ?, conjunctive := ?) \
             AS score FROM {}) WHERE score IS NOT NULL ORDER BY score DESC",
            identifier(&index.schema()),
            identifier(&index.id),
            table(&index.table)
        );
        let fields = (!self.fields.is_empty()).then(|| self.fields.join(","));
        let mut params = vec![self.text.encode(), fields.encode(), self.all_terms.encode()];
        if let Some(limit) = self.limit {
            sql.push_str(" LIMIT ?");
            params.push(u64::try_from(limit).unwrap_or(u64::MAX).encode());
        }
        let query = Query::from_parts(sql, params);

        Ok(if self.heavy { query.heavy() } else { query })
    }
}

/// Builds the search index of the table `table` again from all its rows, on the default
/// connection, so updated rows are found by their new words. It runs on the writer, after the
/// rows appended before it are written, and takes about as long as building it did; reads go
/// on meanwhile, and see the new index once it's done.
///
/// # Errors
///
/// Returns [`Error::UnknownSearchIndex`] when no index is registered for the table;
/// [`Error::SearchIndex`] when DuckDB can't build it, and then the index stays as it was; an
/// error inside a [`transaction`](crate::transaction) on the default connection, which holds the
/// writer until it ends; or when the connection can't be opened.
pub async fn rebuild_search_index(table: &str) -> Result<()> {
    manager().await?.rebuild_search_index(table).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_definition_names_every_setting() {
        let index = SearchIndex::table("blog.posts")
            .id("post_id")
            .columns(["title", "body"])
            .stemmer(Stemmer::English)
            .stopwords(Stopwords::table("blog_stopwords"))
            .ignore("[^a-z']+")
            .keep_accents()
            .keep_case()
            .manual_refresh();

        assert_eq!(index.schema(), "fts_blog_posts");
        assert_eq!(
            index.arguments(),
            "'blog.posts', 'post_id', 'title', 'body', stemmer = 'english', stopwords = 'blog_stopwords', \
             ignore = '[^a-z'']+', strip_accents = 0, lower = 0, incremental = 0"
        );
    }

    #[test]
    fn an_index_starts_with_duckdbs_defaults_and_its_triggers() {
        let index = SearchIndex::table("posts").columns(["body"]);

        assert_eq!(index.schema(), "fts_main_posts");
        assert_eq!(
            index.arguments(),
            "'posts', 'id', 'body', stemmer = 'porter', stopwords = 'english', strip_accents = 1, lower = 1, \
             incremental = 1"
        );
    }
}
