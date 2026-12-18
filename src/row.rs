//! Rows a query returns, and [`FromRow`] to map them into structs.

use std::borrow::Cow;
use std::sync::Arc;

use duckdb::types::Value;

use crate::{Decode, Error, Result};

/// A row a query returned. Read its columns with [`try_get`](Self::try_get).
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    columns: Arc<[String]>,
    values: Vec<Value>,
}

/// A column's zero-based position or name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnIndex<'a> {
    /// A zero-based position.
    Position(usize),
    /// A column name.
    Name(Cow<'a, str>),
}

impl From<usize> for ColumnIndex<'_> {
    fn from(position: usize) -> Self {
        Self::Position(position)
    }
}

impl<'a> From<&'a str> for ColumnIndex<'a> {
    fn from(name: &'a str) -> Self {
        Self::Name(name.into())
    }
}

impl From<String> for ColumnIndex<'_> {
    fn from(name: String) -> Self {
        Self::Name(name.into())
    }
}

impl Row {
    pub(crate) const fn new(columns: Arc<[String]>, values: Vec<Value>) -> Self {
        Self { columns, values }
    }

    /// Reads a column by name or zero-based position as `T`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] when the column is missing, it's NULL and `T` isn't an `Option`,
    /// or its value doesn't read as `T`. The error names the column as you passed it.
    pub fn try_get<'a, T: Decode>(&self, index: impl Into<ColumnIndex<'a>>) -> Result<T> {
        let index = index.into();
        let label = match &index {
            ColumnIndex::Position(position) => position.to_string(),
            ColumnIndex::Name(name) => name.to_string(),
        };
        let position = match index {
            ColumnIndex::Position(position) if position < self.len() => position,
            ColumnIndex::Name(name) => self
                .columns
                .iter()
                .position(|column| *column == name)
                .ok_or_else(|| Error::decode(&*label, "the query returned no such column"))?,
            ColumnIndex::Position(_) => {
                return Err(Error::decode(
                    label,
                    format!("the query returned {} columns", self.len()),
                ));
            }
        };

        self.decode_at(position, label)
    }

    fn decode_at<T: Decode>(&self, position: usize, label: String) -> Result<T> {
        if !T::NULLABLE && matches!(self.values[position], Value::Null) {
            return Err(Error::decode(label, "unexpected NULL; read it as an `Option`"));
        }

        T::decode(self, position).map_err(|error| match error {
            Error::Decode { message, .. } => Error::Decode { column: label, message },
            other => other,
        })
    }

    /// The number of columns.
    #[must_use]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether the row has no columns.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The column names, in the order the query returned them.
    #[must_use]
    pub fn column_names(&self) -> Vec<&str> {
        self.columns.iter().map(String::as_str).collect()
    }

    /// The value at `position`, for [`Decode`] implementations.
    /// The column named `column` as text for a person, such as a table cell; empty for NULL or
    /// a missing column.
    pub(crate) fn text(&self, column: &str) -> String {
        self.columns
            .iter()
            .position(|name| name == column)
            .map_or_else(String::new, |position| cell(&self.values[position]))
    }

    pub(crate) fn raw(&self, position: usize) -> Result<&Value> {
        self.values.get(position).ok_or_else(|| {
            Error::decode(
                position.to_string(),
                format!("the query returned {} columns", self.len()),
            )
        })
    }
}

/// A type a row maps into, for [`select_as`](crate::Query::select_as) and
/// [`select_one_as`](crate::Query::select_one_as).
///
/// Deriving it reads each named field from the column with the same name;
/// `#[db(rename = "column")]` reads a field from a column with another name, and `#[db(json)]`
/// reads a JSON column into any `serde::de::DeserializeOwned` type. An `Option` field reads NULL
/// as `None`; a missing column fails, even for an `Option` field. Extra columns are ignored.
///
/// ```no_run
/// use laravel_duckdb as duck;
///
/// #[derive(duck::FromRow)]
/// struct Hits {
///     path: String,
///     #[db(rename = "count")]
///     hits: i64,
///     last_status: Option<i32>,
///     #[db(json)]
///     tags: Vec<String>,
/// }
///
/// # async fn report() -> duck::Result<Vec<Hits>> {
/// duck::query!("SELECT path, count(*) AS count, max(status) AS last_status, '[]' AS tags FROM events GROUP BY path")
///     .select_as::<Hits>()
///     .await
/// # }
/// ```
///
/// A type that [`Decode`]s maps from a row with exactly one column, and a tuple of them from a
/// row with one column per element.
pub trait FromRow: Sized {
    /// Builds the value from `row`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] when a column is missing or its value can't be read.
    fn from_row(row: &Row) -> Result<Self>;
}

impl<T: Decode> FromRow for T {
    fn from_row(row: &Row) -> Result<Self> {
        if row.len() != 1 {
            return Err(Error::decode(
                "0",
                format!(
                    "a single value needs a query with one column, and it returned {}",
                    row.len()
                ),
            ));
        }

        row.try_get(0)
    }
}

macro_rules! tuple_from_row {
    ($(($($item:ident $index:literal),+)),+) => { $(
        impl<$($item: Decode),+> FromRow for ($($item,)+) {
            fn from_row(row: &Row) -> Result<Self> {
                let expected = [$($index),+].len();
                if row.len() != expected {
                    return Err(Error::decode(
                        "0",
                        format!("a tuple of {expected} needs a query with {expected} columns, and it returned {}", row.len()),
                    ));
                }

                Ok(($(row.try_get::<$item>($index)?,)+))
            }
        }
    )+ };
}

tuple_from_row!(
    (A 0),
    (A 0, B 1),
    (A 0, B 1, C 2),
    (A 0, B 1, C 2, D 3),
    (A 0, B 1, C 2, D 3, E 4),
    (A 0, B 1, C 2, D 3, E 4, F 5),
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6),
    (A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7)
);

/// `value` as a table cell.
fn cell(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Boolean(value) => value.to_string(),
        Value::TinyInt(value) => value.to_string(),
        Value::SmallInt(value) => value.to_string(),
        Value::Int(value) => value.to_string(),
        Value::BigInt(value) => value.to_string(),
        Value::HugeInt(value) => value.to_string(),
        Value::UTinyInt(value) => value.to_string(),
        Value::USmallInt(value) => value.to_string(),
        Value::UInt(value) => value.to_string(),
        Value::UBigInt(value) => value.to_string(),
        Value::Float(value) => value.to_string(),
        Value::Double(value) => value.to_string(),
        Value::Decimal(value) => value.to_string(),
        Value::Text(value) => value.clone(),
        other => format!("{other:?}"),
    }
}
