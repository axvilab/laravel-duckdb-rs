//! Rust functions that SQL calls: [`DuckDb::function`](crate::DuckDb::function) registers them
//! on every database the application opens, through DuckDB's scalar function API.

use std::collections::BTreeSet;
use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use duckdb::arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, Float64Array, Int32Array, Int64Array, StringArray,
    TimestampMicrosecondArray,
};
use duckdb::arrow::datatypes::{Float64Type, Int32Type, Int64Type, TimestampMicrosecondType};
use duckdb::core::{DataChunkHandle, LogicalTypeHandle, LogicalTypeId};
use duckdb::vscalar::{ScalarFunctionSignature, VScalar};
use duckdb::vtab::arrow::{WritableVector, flat_vector_to_arrow_array, write_arrow_array_to_vector};
use jiff::Timestamp;

use crate::{Error, Result};

/// Registers a function under a name on a connection's database.
type Registration = Arc<dyn Fn(&duckdb::Connection, &str) -> duckdb::Result<()> + Send + Sync>;

/// A function registered for SQL: its name, and how it registers itself on a database.
#[derive(Clone)]
pub(crate) struct Function {
    name: String,
    register: Registration,
}

impl Function {
    /// A function SQL calls as `name`, which DuckDB may evaluate once for the same arguments,
    /// or for every row when `VOLATILE`.
    pub(crate) fn new<F, Args, const VOLATILE: bool>(name: &str, function: F) -> Self
    where
        F: ScalarFunction<Args>,
        Args: 'static,
    {
        let function = Arc::new(function);

        Self {
            name: name.to_owned(),
            register: Arc::new(move |connection, name| {
                connection.register_scalar_function_with_state::<Scalar<F, Args, VOLATILE>>(name, &function)
            }),
        }
    }
}

impl fmt::Debug for Function {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Function")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Registers `functions` on `connection`'s database, for every connection to it: DuckDB keeps
/// them in the database's system catalog.
pub(crate) fn register(connection: &duckdb::Connection, functions: &[Function]) -> Result<()> {
    let mut names = BTreeSet::new();
    for function in functions {
        let name = function.name.as_str();
        if !is_function_name(name) {
            return Err(Error::Query(format!(
                "`{name}` can't name a DuckDB function: use letters, digits and underscores, not starting with a digit"
            )));
        }
        if !names.insert(name) {
            return Err(Error::Query(format!(
                "the DuckDB function `{name}` is registered twice"
            )));
        }
        (function.register)(connection, name)
            .map_err(|error| Error::Query(format!("the DuckDB function `{name}` can't be registered: {error}")))?;
    }

    Ok(())
}

/// Whether `name` is a plain SQL identifier: ASCII letters, digits and underscores, not starting
/// with a digit.
fn is_function_name(name: &str) -> bool {
    let mut chars = name.chars();

    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The scalar function DuckDB calls: it turns each chunk of rows into Arrow arrays, calls the
/// Rust function on each row, and writes the results back.
struct Scalar<F, Args, const VOLATILE: bool>(PhantomData<fn() -> (F, Args)>);

impl<F, Args, const VOLATILE: bool> VScalar for Scalar<F, Args, VOLATILE>
where
    F: ScalarFunction<Args>,
    Args: 'static,
{
    type State = Arc<F>;

    fn invoke(
        function: &Self::State,
        input: &mut DataChunkHandle,
        output: &mut dyn WritableVector,
    ) -> std::result::Result<(), Box<dyn std::error::Error>> {
        let rows = input.len();
        let columns = (0..input.num_columns())
            .map(|column| flat_vector_to_arrow_array(&input.flat_vector(column), rows))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let results = function.call(&columns, rows)?;

        write_arrow_array_to_vector(&results, output)
    }

    fn signatures() -> Vec<ScalarFunctionSignature> {
        let arguments = F::arguments().into_iter().map(LogicalTypeHandle::from).collect();

        vec![ScalarFunctionSignature::exact(arguments, F::output().into())]
    }

    fn volatile() -> bool {
        VOLATILE
    }
}

mod sealed {
    pub trait Sealed {}
}

/// A Rust function, or closure, that SQL can call: one that takes up to four
/// [`FunctionArg`]s and returns a [`FunctionOutput`], and is `Send + Sync + 'static`.
///
/// `Args` only tells the shapes apart; register the function with
/// [`DuckDb::function`](crate::DuckDb::function).
pub trait ScalarFunction<Args>: Send + Sync + 'static {
    /// The SQL types of the arguments.
    #[doc(hidden)]
    fn arguments() -> Vec<LogicalTypeId>;

    /// The SQL type of the result.
    #[doc(hidden)]
    fn output() -> LogicalTypeId;

    /// Calls the function on each of `rows` rows of `columns`. A row with a NULL argument is NULL
    /// without a call.
    #[doc(hidden)]
    fn call(&self, columns: &[ArrayRef], rows: usize) -> std::result::Result<ArrayRef, String>;
}

/// A type a [`ScalarFunction`] takes: `bool` (`BOOLEAN`), `i32` (`INTEGER`), `i64` (`BIGINT`),
/// `f64` (`DOUBLE`), `&str` and `String` (`VARCHAR`), and `jiff::Timestamp` (`TIMESTAMP`).
///
/// DuckDB casts other types to these where it can, such as a `SMALLINT` to `BIGINT`. A row whose
/// argument is NULL returns NULL without calling the function.
pub trait FunctionArg: sealed::Sealed {
    /// What the function gets: the type itself, or `&str` borrowed from the row.
    type Value<'a>;

    /// The SQL type.
    #[doc(hidden)]
    fn logical_type() -> LogicalTypeId;

    /// The value in `row` of `column`, or `None` for NULL.
    #[doc(hidden)]
    fn read(column: &dyn Array, row: usize) -> std::result::Result<Option<Self::Value<'_>>, String>;
}

/// A type a [`ScalarFunction`] returns: the [`FunctionArg`] types but `&str`, `Option` of
/// them for NULL, and `Result` of them, whose error fails the query with its message.
pub trait FunctionOutput: sealed::Sealed + Sized {
    /// The SQL type.
    #[doc(hidden)]
    fn logical_type() -> LogicalTypeId;

    /// The column of `values`, `None` for NULL.
    #[doc(hidden)]
    fn column(values: Vec<Option<Self>>) -> std::result::Result<ArrayRef, String>;
}

/// The error of a column whose Arrow type isn't the one the function's signature names.
fn unexpected(column: &dyn Array, wanted: &str) -> String {
    format!("the DuckDB function got {} where it takes {wanted}", column.data_type())
}

macro_rules! primitive {
    ($type:ty, $arrow:ty, $array:ty, $sql:ident) => {
        impl sealed::Sealed for $type {}

        impl FunctionArg for $type {
            type Value<'a> = Self;

            fn logical_type() -> LogicalTypeId {
                LogicalTypeId::$sql
            }

            fn read(column: &dyn Array, row: usize) -> std::result::Result<Option<Self>, String> {
                let values = column
                    .as_primitive_opt::<$arrow>()
                    .ok_or_else(|| unexpected(column, stringify!($sql)))?;

                Ok(values.is_valid(row).then(|| values.value(row)))
            }
        }

        impl FunctionOutput for $type {
            fn logical_type() -> LogicalTypeId {
                LogicalTypeId::$sql
            }

            fn column(values: Vec<Option<Self>>) -> std::result::Result<ArrayRef, String> {
                Ok(Arc::new(<$array>::from(values)))
            }
        }
    };
}

primitive!(i32, Int32Type, Int32Array, Integer);
primitive!(i64, Int64Type, Int64Array, Bigint);
primitive!(f64, Float64Type, Float64Array, Double);

impl sealed::Sealed for bool {}

impl FunctionArg for bool {
    type Value<'a> = Self;

    fn logical_type() -> LogicalTypeId {
        LogicalTypeId::Boolean
    }

    fn read(column: &dyn Array, row: usize) -> std::result::Result<Option<Self>, String> {
        let values = column.as_boolean_opt().ok_or_else(|| unexpected(column, "BOOLEAN"))?;

        Ok(values.is_valid(row).then(|| values.value(row)))
    }
}

impl FunctionOutput for bool {
    fn logical_type() -> LogicalTypeId {
        LogicalTypeId::Boolean
    }

    fn column(values: Vec<Option<Self>>) -> std::result::Result<ArrayRef, String> {
        Ok(Arc::new(BooleanArray::from(values)))
    }
}

/// The text in `row` of `column`, or `None` for NULL.
fn text(column: &dyn Array, row: usize) -> std::result::Result<Option<&str>, String> {
    let values = column
        .as_string_opt::<i32>()
        .ok_or_else(|| unexpected(column, "VARCHAR"))?;

    Ok(values.is_valid(row).then(|| values.value(row)))
}

impl sealed::Sealed for &str {}

impl FunctionArg for &str {
    type Value<'a> = &'a str;

    fn logical_type() -> LogicalTypeId {
        LogicalTypeId::Varchar
    }

    fn read(column: &dyn Array, row: usize) -> std::result::Result<Option<&str>, String> {
        text(column, row)
    }
}

impl sealed::Sealed for String {}

impl FunctionArg for String {
    type Value<'a> = Self;

    fn logical_type() -> LogicalTypeId {
        LogicalTypeId::Varchar
    }

    fn read(column: &dyn Array, row: usize) -> std::result::Result<Option<Self>, String> {
        text(column, row).map(|text| text.map(str::to_owned))
    }
}

impl FunctionOutput for String {
    fn logical_type() -> LogicalTypeId {
        LogicalTypeId::Varchar
    }

    fn column(values: Vec<Option<Self>>) -> std::result::Result<ArrayRef, String> {
        Ok(Arc::new(StringArray::from(values)))
    }
}

impl sealed::Sealed for Timestamp {}

impl FunctionArg for Timestamp {
    type Value<'a> = Self;

    fn logical_type() -> LogicalTypeId {
        LogicalTypeId::Timestamp
    }

    fn read(column: &dyn Array, row: usize) -> std::result::Result<Option<Self>, String> {
        let values = column
            .as_primitive_opt::<TimestampMicrosecondType>()
            .ok_or_else(|| unexpected(column, "TIMESTAMP"))?;
        if values.is_null(row) {
            return Ok(None);
        }

        Self::from_microsecond(values.value(row))
            .map(Some)
            .map_err(|error| error.to_string())
    }
}

impl FunctionOutput for Timestamp {
    fn logical_type() -> LogicalTypeId {
        LogicalTypeId::Timestamp
    }

    fn column(values: Vec<Option<Self>>) -> std::result::Result<ArrayRef, String> {
        let micros: Vec<_> = values
            .into_iter()
            .map(|value| value.map(Self::as_microsecond))
            .collect();

        Ok(Arc::new(TimestampMicrosecondArray::from(micros)))
    }
}

impl<T: FunctionOutput> sealed::Sealed for Option<T> {}

impl<T: FunctionOutput> FunctionOutput for Option<T> {
    fn logical_type() -> LogicalTypeId {
        T::logical_type()
    }

    fn column(values: Vec<Option<Self>>) -> std::result::Result<ArrayRef, String> {
        T::column(values.into_iter().map(Option::flatten).collect())
    }
}

impl<T: FunctionOutput, E: fmt::Display> sealed::Sealed for std::result::Result<T, E> {}

impl<T: FunctionOutput, E: fmt::Display> FunctionOutput for std::result::Result<T, E> {
    fn logical_type() -> LogicalTypeId {
        T::logical_type()
    }

    fn column(values: Vec<Option<Self>>) -> std::result::Result<ArrayRef, String> {
        let values = values
            .into_iter()
            .map(Option::transpose)
            .collect::<std::result::Result<_, _>>()
            .map_err(|error| error.to_string())?;

        T::column(values)
    }
}

macro_rules! scalar_function {
    ($($arg:ident $value:ident $index:tt),*) => {
        impl<F, R, $($arg),*> ScalarFunction<($($arg,)*)> for F
        where
            F: Fn($($arg),*) -> R + for<'a> Fn($($arg::Value<'a>),*) -> R + Send + Sync + 'static,
            R: FunctionOutput,
            $($arg: FunctionArg,)*
        {
            fn arguments() -> Vec<LogicalTypeId> {
                vec![$($arg::logical_type()),*]
            }

            fn output() -> LogicalTypeId {
                R::logical_type()
            }

            #[allow(unused_variables, reason = "a function without arguments reads no column")]
            fn call(&self, columns: &[ArrayRef], rows: usize) -> std::result::Result<ArrayRef, String> {
                // Of the two `Fn` bounds above, the types of the values pick the one to call.
                fn call<R, $($arg),*>(function: impl Fn($($arg),*) -> R, $($value: $arg),*) -> R {
                    function($($value),*)
                }

                let mut results = Vec::with_capacity(rows);
                for row in 0..rows {
                    $(
                        let column = columns.get($index).ok_or("DuckDB passed too few arguments")?;
                        let Some($value) = $arg::read(column.as_ref(), row)? else {
                            results.push(None);
                            continue;
                        };
                    )*
                    results.push(Some(call(self, $($value),*)));
                }

                R::column(results)
            }
        }
    };
}

scalar_function!();
scalar_function!(A a 0);
scalar_function!(A a 0, B b 1);
scalar_function!(A a 0, B b 1, C c 2);
scalar_function!(A a 0, B b 1, C c 2, D d 3);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_names_are_plain_identifiers() {
        assert!(is_function_name("slugify"));
        assert!(is_function_name("_private2"));
        assert!(!is_function_name(""));
        assert!(!is_function_name("2fast"));
        assert!(!is_function_name("drop table"));
        assert!(!is_function_name("a\0b"));
    }
}
