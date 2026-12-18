//! Rust values in and out of DuckDB: [`Encode`] for bindings, [`Decode`] for columns.

use std::fmt;

use duckdb::types::{TimeUnit, Value};
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use crate::{Error, Result, Row};

/// A value bound to a query, made by [`Encode::encode`].
#[derive(Debug, Clone, PartialEq)]
pub struct Param(pub(crate) Encoded);

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Encoded {
    Value(Value),
    /// The value couldn't be encoded, such as JSON that didn't serialize; the query fails with
    /// this message.
    Invalid(String),
}

impl Param {
    fn value(value: impl Into<Value>) -> Self {
        Self(Encoded::Value(value.into()))
    }

    /// The value to bind, or the error of a value that couldn't be encoded.
    pub(crate) fn into_value(self) -> Result<Value> {
        match self.0 {
            Encoded::Value(value) => Ok(value),
            Encoded::Invalid(message) => Err(Error::Query(message)),
        }
    }
}

/// A type that binds to a `{value}` in [`query!`](crate::query!).
///
/// Integers, floats, `bool`, strings, bytes, `jiff` timestamps, dates, times and date-times,
/// `uuid::Uuid`, `serde_json::Value`, [`Json`], and `Option` of each implement it. A type of your
/// own encodes as one of those:
///
/// ```
/// use laravel_duckdb::{Encode, Param};
///
/// struct OrderId(i64);
///
/// impl Encode for OrderId {
///     fn encode(&self) -> Param {
///         self.0.encode()
///     }
/// }
/// ```
pub trait Encode {
    /// The value to bind.
    fn encode(&self) -> Param;
}

impl<T: Encode + ?Sized> Encode for &T {
    fn encode(&self) -> Param {
        (**self).encode()
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self) -> Param {
        self.as_ref().map_or_else(|| Param::value(Value::Null), Encode::encode)
    }
}

macro_rules! encode_into {
    ($($type:ty),+ $(,)?) => { $(
        impl Encode for $type {
            fn encode(&self) -> Param {
                Param::value(self.clone())
            }
        }
    )+ };
}

encode_into!(
    bool,
    i8,
    i16,
    i32,
    i64,
    i128,
    u8,
    u16,
    u32,
    u64,
    f32,
    f64,
    String,
    Vec<u8>
);

impl Encode for str {
    fn encode(&self) -> Param {
        Param::value(self.to_owned())
    }
}

impl Encode for [u8] {
    fn encode(&self) -> Param {
        Param::value(self.to_vec())
    }
}

impl Encode for Timestamp {
    fn encode(&self) -> Param {
        Param::value(Value::Timestamp(TimeUnit::Microsecond, self.as_microsecond()))
    }
}

/// A date-time without a zone binds as a `TIMESTAMP`, the same wall clock read as UTC.
impl Encode for DateTime {
    fn encode(&self) -> Param {
        match Offset::UTC.to_timestamp(*self) {
            Ok(timestamp) => timestamp.encode(),
            Err(error) => Param(Encoded::Invalid(error.to_string())),
        }
    }
}

impl Encode for Date {
    fn encode(&self) -> Param {
        let days = EPOCH.duration_until(*self).as_secs() / SECONDS_PER_DAY;
        match i32::try_from(days) {
            Ok(days) => Param::value(Value::Date32(days)),
            Err(_) => Param(Encoded::Invalid(format!("the date {self} is out of DuckDB's range"))),
        }
    }
}

impl Encode for Time {
    fn encode(&self) -> Param {
        let micros = Time::midnight().duration_until(*self).as_micros();
        Param::value(Value::Time64(
            TimeUnit::Microsecond,
            i64::try_from(micros).unwrap_or(i64::MAX),
        ))
    }
}

impl Encode for Uuid {
    fn encode(&self) -> Param {
        Param::value(self.to_string())
    }
}

impl Encode for serde_json::Value {
    fn encode(&self) -> Param {
        Param::value(self.to_string())
    }
}

impl<T: Serialize> Encode for Json<T> {
    fn encode(&self) -> Param {
        match serde_json::to_string(&self.0) {
            Ok(json) => Param::value(json),
            Err(error) => Param(Encoded::Invalid(format!(
                "the value doesn't serialize as JSON: {error}"
            ))),
        }
    }
}

/// A value stored as JSON text, such as in a `JSON` column. It binds as its JSON, and a column
/// decodes into it with `serde`. A [`FromRow`](crate::FromRow) field marked `#[db(json)]` reads
/// this way too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Json<T>(pub T);

/// A type that [`Row::try_get`] reads a column as.
///
/// Integers, floats, `bool`, `String`, `Vec<u8>`, `jiff` timestamps, dates, times and
/// date-times, `uuid::Uuid`, `serde_json::Value`, [`Json`], and `Option` of each implement it.
/// Integers convert between widths only when the value fits. A type of your own reads as one of
/// those:
///
/// ```
/// use laravel_duckdb::{Decode, Row};
///
/// struct OrderId(i64);
///
/// impl Decode for OrderId {
///     fn decode(row: &Row, index: usize) -> laravel_duckdb::Result<Self> {
///         i64::decode(row, index).map(OrderId)
///     }
/// }
/// ```
pub trait Decode: Sized {
    /// Whether SQL NULL reads as this type, as it does as `Option<T>`. When `false`,
    /// [`Row::try_get`] fails on NULL without calling [`Decode::decode`].
    const NULLABLE: bool = false;

    /// Reads the column at the zero-based position `index`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] when the value doesn't convert into this type.
    fn decode(row: &Row, index: usize) -> Result<Self>;
}

impl<T: Decode> Decode for Option<T> {
    const NULLABLE: bool = true;

    fn decode(row: &Row, index: usize) -> Result<Self> {
        if matches!(row.raw(index)?, Value::Null) {
            return Ok(None);
        }

        T::decode(row, index).map(Some)
    }
}

impl Decode for bool {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        match row.raw(index)? {
            Value::Boolean(value) => Ok(*value),
            other => Err(mismatch(other, "bool")),
        }
    }
}

macro_rules! decode_integer {
    ($($type:ty),+ $(,)?) => { $(
        impl Decode for $type {
            fn decode(row: &Row, index: usize) -> Result<Self> {
                let value = row.raw(index)?;
                let Some(number) = integer(value) else {
                    return Err(mismatch(value, stringify!($type)));
                };

                <$type>::try_from(number).map_err(|_| {
                    Error::decode("", format!("{number} doesn't fit in {}", stringify!($type)))
                })
            }
        }
    )+ };
}

decode_integer!(i8, i16, i32, i64, i128, u8, u16, u32, u64);

/// An integer column's value, widened.
fn integer(value: &Value) -> Option<i128> {
    Some(match value {
        Value::TinyInt(number) => (*number).into(),
        Value::SmallInt(number) => (*number).into(),
        Value::Int(number) => (*number).into(),
        Value::BigInt(number) => (*number).into(),
        Value::HugeInt(number) => *number,
        Value::UTinyInt(number) => (*number).into(),
        Value::USmallInt(number) => (*number).into(),
        Value::UInt(number) => (*number).into(),
        Value::UBigInt(number) => (*number).into(),
        Value::UHugeInt(number) => i128::try_from(*number).ok()?,
        _ => return None,
    })
}

impl Decode for f64 {
    #[allow(
        clippy::cast_precision_loss,
        reason = "a float column of integers reads as the nearest float"
    )]
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let value = row.raw(index)?;
        match value {
            Value::Float(number) => Ok((*number).into()),
            Value::Double(number) => Ok(*number),
            Value::Decimal(decimal) => Ok(decimal.value() as f64 / 10_f64.powi(decimal.scale().into())),
            other => integer(other)
                .map(|number| number as f64)
                .ok_or_else(|| mismatch(value, "f64")),
        }
    }
}

impl Decode for f32 {
    #[allow(
        clippy::cast_possible_truncation,
        reason = "a DOUBLE read as f32 rounds to the nearest f32"
    )]
    fn decode(row: &Row, index: usize) -> Result<Self> {
        f64::decode(row, index).map(|number| number as f32)
    }
}

impl Decode for String {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        match row.raw(index)? {
            Value::Text(text) | Value::Enum(text) => Ok(text.clone()),
            other => Err(mismatch(other, "String")),
        }
    }
}

impl Decode for Vec<u8> {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        match row.raw(index)? {
            Value::Blob(bytes) => Ok(bytes.clone()),
            other => Err(mismatch(other, "Vec<u8>")),
        }
    }
}

impl Decode for Timestamp {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let value = row.raw(index)?;
        let Value::Timestamp(unit, amount) = value else {
            return Err(mismatch(value, "jiff::Timestamp"));
        };
        let amount = i128::from(*amount);
        let nanoseconds = match unit {
            TimeUnit::Second => amount * 1_000_000_000,
            TimeUnit::Millisecond => amount * 1_000_000,
            TimeUnit::Microsecond => amount * 1_000,
            TimeUnit::Nanosecond => amount,
        };

        Timestamp::from_nanosecond(nanoseconds).map_err(|error| Error::decode("", error.to_string()))
    }
}

/// A `TIMESTAMP` reads as its wall clock in UTC.
impl Decode for DateTime {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        Timestamp::decode(row, index).map(|timestamp| Offset::UTC.to_datetime(timestamp))
    }
}

impl Decode for Date {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let value = row.raw(index)?;
        let Value::Date32(days) = value else {
            return Err(mismatch(value, "jiff::civil::Date"));
        };

        EPOCH
            .checked_add(SignedDuration::from_secs(i64::from(*days) * SECONDS_PER_DAY))
            .map_err(|error| Error::decode("", error.to_string()))
    }
}

impl Decode for Time {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let value = row.raw(index)?;
        let Value::Time64(unit, amount) = value else {
            return Err(mismatch(value, "jiff::civil::Time"));
        };
        let since_midnight = match unit {
            TimeUnit::Second => SignedDuration::from_secs(*amount),
            TimeUnit::Millisecond => SignedDuration::from_millis(*amount),
            TimeUnit::Microsecond => SignedDuration::from_micros(*amount),
            TimeUnit::Nanosecond => SignedDuration::from_nanos(*amount),
        };

        Time::midnight()
            .checked_add(since_midnight)
            .map_err(|error| Error::decode("", error.to_string()))
    }
}

impl Decode for Uuid {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        match row.raw(index)? {
            Value::Text(text) => Uuid::parse_str(text).map_err(|error| Error::decode("", error.to_string())),
            Value::Blob(bytes) => Uuid::from_slice(bytes).map_err(|error| Error::decode("", error.to_string())),
            other => Err(mismatch(other, "uuid::Uuid")),
        }
    }
}

impl Decode for serde_json::Value {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        Json::decode(row, index).map(|json| json.0)
    }
}

impl<T: DeserializeOwned> Decode for Json<T> {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let text = String::decode(row, index)?;

        serde_json::from_str(&text)
            .map(Json)
            .map_err(|error| Error::decode("", format!("the JSON doesn't read as the type: {error}")))
    }
}

const EPOCH: Date = jiff::civil::date(1970, 1, 1);
const SECONDS_PER_DAY: i64 = 86_400;

/// The error for a column whose value isn't of the type asked for.
fn mismatch(value: &Value, wanted: &str) -> Error {
    Error::decode("", format!("{} doesn't read as {wanted}", Kind(value)))
}

/// A value's DuckDB type, for error messages.
struct Kind<'a>(&'a Value);

impl fmt::Display for Kind<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self.0 {
            Value::Null => "NULL",
            Value::Boolean(_) => "a BOOLEAN",
            Value::Text(_) | Value::Enum(_) => "a VARCHAR",
            Value::Blob(_) => "a BLOB",
            Value::Float(_) | Value::Double(_) | Value::Decimal(_) => "a floating-point number",
            Value::Timestamp(..) => "a TIMESTAMP",
            Value::Date32(_) => "a DATE",
            Value::Time64(..) => "a TIME",
            Value::Interval { .. } => "an INTERVAL",
            Value::List(_) | Value::Array(_) => "a LIST",
            Value::Struct(_) => "a STRUCT",
            Value::Map(_) => "a MAP",
            value if integer(value).is_some() => "an integer",
            _ => "a value of another type",
        };

        f.write_str(name)
    }
}
