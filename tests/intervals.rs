mod common;

use std::time::Duration;

use jiff::{SignedDuration, Span, Timestamp, ToSpan};
use laravel_duckdb::{self as duck, Error};

/// `interval` as DuckDB prints it.
async fn printed(interval: impl duck::Encode) -> duck::Result<Option<String>> {
    duck::query!("SELECT CAST({interval} AS VARCHAR)")
        .scalar::<String>()
        .await
}

#[laravel::test(app = common::memory)]
async fn spans_and_durations_bind_as_intervals() {
    let five_minutes = 5.minutes();
    let calendar = 1.year().months(2).weeks(1).days(3);
    let clock = 2.hours().minutes(3).seconds(4).milliseconds(5).microseconds(6);

    assert_eq!(printed(five_minutes).await, Ok(Some("00:05:00".to_owned())));
    assert_eq!(printed(calendar).await, Ok(Some("1 year 2 months 10 days".to_owned())));
    assert_eq!(printed(clock).await, Ok(Some("02:03:04.005006".to_owned())));
    assert_eq!(printed(-3.days()).await, Ok(Some("-3 days".to_owned())));
    assert_eq!(
        printed(SignedDuration::from_secs(-90)).await,
        Ok(Some("-00:01:30".to_owned()))
    );
    assert_eq!(
        printed(Duration::from_millis(1500)).await,
        Ok(Some("00:00:01.5".to_owned()))
    );
}

#[laravel::test(app = common::memory)]
async fn a_bound_interval_does_arithmetic_on_timestamps() {
    let at: Timestamp = "2026-12-18T10:00:00Z".parse().unwrap();
    let span = 1.month().hours(2);

    let later = duck::query!("SELECT {at} + {span}").scalar::<Timestamp>().await;

    assert_eq!(later, Ok(Some("2027-01-18T12:00:00Z".parse().unwrap())));
}

#[laravel::test(app = common::memory)]
async fn intervals_read_as_spans_and_durations() {
    let span = duck::query!("SELECT INTERVAL '1 year 2 months 3 days 04:05:06.000007'")
        .scalar::<Span>()
        .await
        .unwrap()
        .unwrap();
    let negative = duck::query!("SELECT -INTERVAL 90 MINUTE")
        .scalar::<Span>()
        .await
        .unwrap()
        .unwrap();
    let duration = duck::query!("SELECT INTERVAL '2 days 00:00:01'")
        .scalar::<SignedDuration>()
        .await;
    let elapsed = duck::query!("SELECT TIMESTAMP '2026-12-18 10:30:00' - TIMESTAMP '2026-12-18 10:00:00'")
        .scalar::<SignedDuration>()
        .await;

    assert_eq!(
        span.fieldwise(),
        14.months().days(3).hours(4).minutes(5).seconds(6).microseconds(7)
    );
    assert_eq!(negative.fieldwise(), -1.hour().minutes(30));
    assert_eq!(duration, Ok(Some(SignedDuration::from_secs(2 * 86_400 + 1))));
    assert_eq!(elapsed, Ok(Some(SignedDuration::from_mins(30))));
}

#[laravel::test(app = common::memory)]
async fn intervals_that_do_not_fit_are_errors() {
    let mixed = duck::query!("SELECT INTERVAL '1 month' - INTERVAL '2 days'")
        .scalar::<Span>()
        .await;
    let months = duck::query!("SELECT INTERVAL 1 MONTH").scalar::<SignedDuration>().await;
    let huge = SignedDuration::MAX;
    let too_long = duck::query!("SELECT {huge}").scalar::<Span>().await;

    assert!(
        matches!(mixed, Err(Error::Decode { ref message, .. }) if message.contains("both signs")),
        "{mixed:?}"
    );
    assert!(
        matches!(months, Err(Error::Decode { ref message, .. }) if message.contains("read it as jiff::Span")),
        "{months:?}"
    );
    assert!(
        matches!(too_long, Err(Error::Query(ref message)) if message.contains("longer than a DuckDB INTERVAL holds")),
        "{too_long:?}"
    );
}
