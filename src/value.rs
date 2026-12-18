//! Rust values in and out of DuckDB: [`Encode`] for bindings, [`Decode`] for columns.

use std::fmt;

use duckdb::types::{TimeUnit, Value};
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::Offset;
use jiff::{SignedDuration, Span, Timestamp};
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
/// `jiff::Span`, `jiff::SignedDuration` and `std::time::Duration` (as an `INTERVAL`),
/// `uuid::Uuid`, `serde_json::Value`, [`Json`], `Vec<f32>`, `[f32]` and `[f32; N]` (as a
/// `FLOAT[n]` array), and `Option` of each implement it. A type of your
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

/// A vector of floats binds as a DuckDB `FLOAT[n]` array of its length, such as an embedding for
/// a `FLOAT[384]` column or for `array_cosine_distance`. An empty one is an error: a DuckDB array
/// has at least one element.
impl Encode for [f32] {
    fn encode(&self) -> Param {
        if self.is_empty() {
            return Param(Encoded::Invalid(
                "an empty vector can't bind: a DuckDB FLOAT array has at least one element".to_owned(),
            ));
        }

        Param::value(Value::Array(self.iter().copied().map(Value::Float).collect()))
    }
}

/// Binds as a `FLOAT[n]` array, as `[f32]` does.
impl Encode for Vec<f32> {
    fn encode(&self) -> Param {
        self.as_slice().encode()
    }
}

/// Binds as a `FLOAT[N]` array, as `[f32]` does.
impl<const N: usize> Encode for [f32; N] {
    fn encode(&self) -> Param {
        self.as_slice().encode()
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

/// A span binds as an `INTERVAL` of months, days and microseconds: years count as 12 months,
/// weeks as 7 days, and the units below a day as microseconds, so `5.minutes()` is `INTERVAL 5
/// MINUTE` and `1.month()` stays a calendar month. Nanoseconds below a microsecond are dropped,
/// as DuckDB keeps none.
impl Encode for Span {
    fn encode(&self) -> Param {
        let months = i128::from(self.get_years()) * 12 + i128::from(self.get_months());
        let days = i128::from(self.get_weeks()) * 7 + i128::from(self.get_days());
        let micros = i128::from(self.get_hours()) * i128::from(MICROS_PER_HOUR)
            + i128::from(self.get_minutes()) * i128::from(MICROS_PER_MINUTE)
            + i128::from(self.get_seconds()) * i128::from(MICROS_PER_SECOND)
            + i128::from(self.get_milliseconds()) * 1_000
            + i128::from(self.get_microseconds())
            + i128::from(self.get_nanoseconds()) / 1_000;

        interval(months, days, micros, self)
    }
}

/// A duration binds as an `INTERVAL` of microseconds, such as `INTERVAL 90 SECOND`.
impl Encode for SignedDuration {
    fn encode(&self) -> Param {
        interval(0, 0, self.as_micros(), self)
    }
}

/// A duration binds as an `INTERVAL` of microseconds, such as `INTERVAL 90 SECOND`.
impl Encode for std::time::Duration {
    fn encode(&self) -> Param {
        let micros = i128::try_from(self.as_micros()).unwrap_or(i128::MAX);

        interval(0, 0, micros, &format_args!("{self:?}"))
    }
}

/// An `INTERVAL` of `months`, `days` and `micros`, or the error of a `value` too long for one.
fn interval(months: i128, days: i128, micros: i128, value: &dyn fmt::Display) -> Param {
    let nanos = micros.checked_mul(1_000).and_then(|nanos| i64::try_from(nanos).ok());
    let (Ok(months), Ok(days), Some(nanos)) = (i32::try_from(months), i32::try_from(days), nanos) else {
        return Param(Encoded::Invalid(format!(
            "{value} is longer than a DuckDB INTERVAL holds"
        )));
    };

    Param::value(Value::Interval { months, days, nanos })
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
/// date-times, `jiff::Span` and `jiff::SignedDuration` (from an `INTERVAL`), `uuid::Uuid`,
/// `serde_json::Value`, [`Json`], `Vec<f32>` and `[f32; N]` (from a `FLOAT[N]` array), and
/// `Option` of each implement it. Integers convert between
/// widths only when the value fits. A type of your own reads as one of those:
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

/// A `FLOAT[N]` array or a `FLOAT[]` list reads as its floats, such as an embedding; a `DOUBLE`
/// one rounds each to the nearest `f32`. A NULL element is an error.
impl Decode for Vec<f32> {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let value = row.raw(index)?;
        let (Value::Array(items) | Value::List(items)) = value else {
            return Err(mismatch(value, "Vec<f32>"));
        };

        items.iter().map(float).collect()
    }
}

/// A `FLOAT[N]` array of exactly `N` elements reads as an array, as `Vec<f32>` does.
impl<const N: usize> Decode for [f32; N] {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let floats = Vec::<f32>::decode(row, index)?;
        let length = floats.len();

        floats
            .try_into()
            .map_err(|_| Error::decode("", format!("the array has {length} elements, not {N}")))
    }
}

/// One element of a float array.
#[allow(
    clippy::cast_possible_truncation,
    reason = "a DOUBLE element read as f32 rounds to the nearest f32"
)]
fn float(item: &Value) -> Result<f32> {
    match item {
        Value::Float(number) => Ok(*number),
        Value::Double(number) => Ok(*number as f32),
        Value::Null => Err(Error::decode("", "the array has a NULL element")),
        other => Err(mismatch(other, "f32")),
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

/// An `INTERVAL` reads as a span of months, days, hours, minutes, seconds and microseconds,
/// such as `INTERVAL 90 MINUTE` as 1 hour and 30 minutes. An interval whose parts have
/// different signs, such as `INTERVAL '1 month -2 days'`, is an error: a span has one sign.
impl Decode for Span {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let (months, days, micros) = interval_parts(row, index, "jiff::Span")?;
        let negative = months < 0 || days < 0 || micros < 0;
        if negative && (months > 0 || days > 0 || micros > 0) {
            return Err(Error::decode(
                "",
                "the INTERVAL has parts of both signs, which a jiff::Span can't hold",
            ));
        }
        let micros = micros.saturating_abs();
        let span = Span::new()
            .try_months(months.saturating_abs())
            .and_then(|span| span.try_days(days.saturating_abs()))
            .and_then(|span| span.try_hours(micros / MICROS_PER_HOUR))
            .and_then(|span| span.try_minutes(micros % MICROS_PER_HOUR / MICROS_PER_MINUTE))
            .and_then(|span| span.try_seconds(micros % MICROS_PER_MINUTE / MICROS_PER_SECOND))
            .and_then(|span| span.try_microseconds(micros % MICROS_PER_SECOND))
            .map_err(|error| Error::decode("", error.to_string()))?;

        Ok(if negative { span.negate() } else { span })
    }
}

/// An `INTERVAL` without months reads as a duration, a day counting as 24 hours. One with months
/// is an error, as a month has no fixed length: read it as `jiff::Span`.
impl Decode for SignedDuration {
    fn decode(row: &Row, index: usize) -> Result<Self> {
        let (months, days, micros) = interval_parts(row, index, "jiff::SignedDuration")?;
        if months != 0 {
            return Err(Error::decode(
                "",
                "an INTERVAL with months has no fixed length; read it as jiff::Span",
            ));
        }

        SignedDuration::from_secs(i64::from(days) * SECONDS_PER_DAY)
            .checked_add(SignedDuration::from_micros(micros))
            .ok_or_else(|| Error::decode("", "the INTERVAL is longer than a jiff::SignedDuration holds"))
    }
}

/// The months, days and microseconds of the `INTERVAL` column at `index`.
fn interval_parts(row: &Row, index: usize, wanted: &str) -> Result<(i32, i32, i64)> {
    match row.raw(index)? {
        Value::Interval { months, days, nanos } => Ok((*months, *days, nanos / 1_000)),
        other => Err(mismatch(other, wanted)),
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
const MICROS_PER_SECOND: i64 = 1_000_000;
const MICROS_PER_MINUTE: i64 = 60 * MICROS_PER_SECOND;
const MICROS_PER_HOUR: i64 = 60 * MICROS_PER_MINUTE;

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
            Value::List(_) => "a LIST",
            Value::Array(_) => "an ARRAY",
            Value::Struct(_) => "a STRUCT",
            Value::Map(_) => "a MAP",
            value if integer(value).is_some() => "an integer",
            _ => "a value of another type",
        };

        f.write_str(name)
    }
}
