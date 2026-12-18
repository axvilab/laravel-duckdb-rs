---
title: Time series
summary: Count events per minute, hour or day with a bound interval, fill the gaps, and join each event to what was true at its time.
order: 9
---

# Time series

Analytics is mostly counting by time. DuckDB has the SQL for it, and `duck::query!` binds the
interval as a value: a `laravel::time::Span` such as `5.minutes()` binds as a DuckDB `INTERVAL`,
so the bucket size is never SQL text. The examples use `use laravel::time::{Span, Timestamp};`
and the `page_views` table of [Your first query](../start/first-query.md).

## Intervals

| Rust | Binds as |
| --- | --- |
| `5.minutes()`, `1.hour()`, `1.day()`, with `laravel::time::ToSpan` | `INTERVAL 5 MINUTE`, `INTERVAL 1 HOUR`, `INTERVAL 1 DAY` |
| `1.month()`, `1.year()` | calendar months, as in `INTERVAL 1 MONTH` |
| `SignedDuration::from_secs(90)`, `Duration::from_secs(90)` | `INTERVAL 90 SECOND` |

A span keeps its calendar units: weeks bind as 7 days, years as 12 months, and the units below a
day as microseconds, the smallest DuckDB keeps. An `INTERVAL` column reads back as a `Span`, or as
a `SignedDuration` when it has no months, such as `max(viewed_at) - min(viewed_at)`.

## Views per bucket

`time_bucket` rounds each time down to the start of its bucket:

```rust
pub async fn views_per_bucket(every: Span, since: Timestamp) -> duck::Result<Vec<Bucket>> {
    duck::query!(
        "SELECT time_bucket({every}, viewed_at) AS bucket, count(*) AS views
         FROM page_views
         WHERE viewed_at >= {since}
         GROUP BY bucket
         ORDER BY bucket"
    )
    .select_as::<Bucket>()
    .await
}
```

with

```rust
#[derive(Debug, PartialEq, duck::FromRow)]
pub struct Bucket {
    pub bucket: Timestamp,
    pub views: i64,
}
```

`views_per_bucket(5.minutes(), since)` gives one row per five minutes that had views. Buckets
count from midnight of Monday, 3 January 2000, so buckets of minutes and hours start on the hour,
and weeks on Mondays.

## Fill the gaps

A chart wants every bucket, the empty ones too. `range` makes the buckets, and a `LEFT JOIN` puts
the counts on them:

```rust
pub async fn views_without_gaps(every: Span, from: Timestamp, to: Timestamp) -> duck::Result<Vec<Bucket>> {
    duck::query!(
        "WITH buckets AS (
             SELECT range AS bucket FROM range(time_bucket({every}, {from}), {to}, {every})
         ),
         counted AS (
             SELECT time_bucket({every}, viewed_at) AS bucket, count(*) AS views
             FROM page_views
             WHERE viewed_at >= {from} AND viewed_at < {to}
             GROUP BY bucket
         )
         SELECT bucket, coalesce(views, 0) AS views
         FROM buckets LEFT JOIN counted USING (bucket)
         ORDER BY bucket"
    )
    .select_as::<Bucket>()
    .await
}
```

The first bucket is `time_bucket({every}, {from})`, so the generated buckets line up with the
counted ones. `range` leaves `to` out; `generate_series` takes the same arguments and keeps it.

## What was true at the time: ASOF JOIN

An `ASOF JOIN` joins each row to the latest row of the other table at or before its time, such
as each failed view to the release that was live then:

```rust
pub async fn errors_per_release() -> duck::Result<Vec<ReleaseErrors>> {
    duck::query!(
        "SELECT deploys.version, count(*) AS errors
         FROM page_views
         ASOF JOIN deploys ON page_views.viewed_at >= deploys.deployed_at
         WHERE page_views.status >= 500
         GROUP BY deploys.version
         ORDER BY deploys.version"
    )
    .select_as::<ReleaseErrors>()
    .await
}
```

`deploys` holds a `version` and its `deployed_at`. A view before the first deploy has no match
and drops out; `ASOF LEFT JOIN` keeps it, with NULL.

## Columns from values: PIVOT

`PIVOT` turns the values of a column into columns, one count each. Name the values with `IN`, so
the columns are known and a struct reads them:

```rust
pub async fn statuses_per_path() -> duck::Result<Vec<Statuses>> {
    duck::query!(
        "PIVOT page_views ON status IN (200, 404, 500) USING count(*) GROUP BY path ORDER BY path"
    )
    .select_as::<Statuses>()
    .await
}
```

```rust
#[derive(Debug, PartialEq, duck::FromRow)]
pub struct Statuses {
    pub path: String,
    #[db(rename = "200")]
    pub ok: i64,
    #[db(rename = "404")]
    pub not_found: i64,
    #[db(rename = "500")]
    pub failed: i64,
}
```

## The latest row of each group: QUALIFY

`QUALIFY` filters on a window function, as `HAVING` does on an aggregate, so the last view of each
path takes no subquery:

```rust
pub async fn last_view_per_path() -> duck::Result<Vec<LastView>> {
    duck::query!(
        "SELECT path, status, viewed_at
         FROM page_views
         QUALIFY row_number() OVER (PARTITION BY path ORDER BY viewed_at DESC) = 1
         ORDER BY path"
    )
    .select_as::<LastView>()
    .await
}
```

DuckDB's `arg_max(status, viewed_at)` gives one column of that row, in a `GROUP BY`.

## Distinct values, fast

`approx_count_distinct` counts distinct values within a few percent, with little memory, which
suits visitors or paths over months of rows:

```rust
pub async fn distinct_paths(since: Timestamp) -> duck::Result<Option<i64>> {
    duck::query!("SELECT approx_count_distinct(path) FROM page_views WHERE viewed_at >= {since}")
        .heavy()
        .scalar::<i64>()
        .await
}
```

`count(DISTINCT path)` gives the exact number, at more cost.

## Errors you may meet

- `duck::Error::Query` with ``... is longer than a DuckDB INTERVAL holds``: the span has more
  than about 2 billion months or days, or more than 292 years below a day.
- `duck::Error::Decode` with ``the INTERVAL has parts of both signs``: such as `INTERVAL '1 month
  -2 days'`, which a `Span` can't hold.
- `duck::Error::Decode` with ``an INTERVAL with months has no fixed length``: read it as a `Span`
  instead of a `SignedDuration`.
