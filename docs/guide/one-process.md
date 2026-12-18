---
title: One process owns the file
summary: Only one process can write a DuckDB file; here it's the server, and this page shows where the rest of the work goes.
order: 5
---

# One process owns the file

DuckDB lets one process at a time open a database file for writing. In a Laravel Rust application
that process is the server: it opens the file as it starts, runs every query on threads of its
own, and writes everything and closes the file as it stops. This page says what that means for
queue workers, scheduled commands and console commands.

## Another process gets `Locked`

A queue worker, a scheduled task or a command that opens the file while the server runs gets
`duck::Error::Locked`, with the file and the server's PID, in a few milliseconds:

```text
the DuckDB file /srv/app/storage/app/analytics.duckdb is open in another process (PID 4211); run this in that process
```

It never waits for the lock and never corrupts the file. A server that starts while another process
holds the file logs it once, tries again every minute, and logs again once an hour while the file
stays held.

A file in memory (`DUCKDB_PATH=:memory:`) belongs to its process: a worker gets a database of its
own, empty.

## Work in the server

Work that writes DuckDB on a schedule runs in the server, as a tick that runs only there:

```rust
pub struct StatsServiceProvider;

impl ServiceProvider for StatsServiceProvider {
    fn register(&self, app: &mut Registrar) {
        app.ticks()
            .every(Duration::from_mins(10), async || Ok(rebuild_daily_views().await?))
            .name("stats:rebuild")
            .when(Host::is_server);
    }
}
```

with `rebuild_daily_views` an ordinary function that queries DuckDB:

```rust
pub async fn rebuild_daily_views() -> duck::Result<()> {
    duck::query!(
        "INSERT OR REPLACE INTO daily_views
         SELECT CAST(viewed_at AS DATE), count(*) FROM page_views GROUP BY ALL"
    )
    .execute()
    .await?;

    Ok(())
}
```

Work that starts from a request, such as recording a page view or building a report, already runs
in the server. A queue worker is a process of its own, so a job can't write DuckDB: do that part
in the handler that queues the job, or in a tick.

## A command that works on the file

A command can work on the file when no server holds it, such as during a deploy. `duck::is_owner()`
tells it which case it's in, opening the file if it can; `duck::close()` writes everything and
closes the file when it's done, so the next process doesn't replay the write-ahead log:

```rust
/// Rebuild the daily views from the page views.
#[derive(clap::Parser)]
#[command(name = "stats:rebuild")]
pub struct RebuildStats;

#[laravel::console::command]
impl RebuildStats {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if !duck::is_owner().await? {
            console.error("The server holds the DuckDB file; it rebuilds the daily views itself.");
            return Ok(1);
        }
        rebuild_daily_views().await?;
        duck::close().await?;

        Ok(0)
    }
}
```

The package's own commands work this way: `duckdb:migrate`, `duckdb:status`, `duckdb:summarize`
and `duckdb:compact` open the file when they can and print the error with the server's PID when
they can't. `duckdb:extensions:install` and `duckdb:archive` don't open it, so they run any time.

## Reading from another process

`ConnectionConfig::access_mode(AccessMode::ReadOnly)` opens a file for reading only. Several
processes can read a file this way, but only while none writes it, so not while the server holds
it. It suits a copy of the file, such as last night's backup that a reporting process reads.

## Errors you may meet

- `duck::Error::Locked { pid, path }`: another process holds the file. `pid` is `None` when DuckDB
  doesn't name it.
- `duck::Error::Closed`: the server is stopping, or `duck::close()` ran; later queries fail.
- `duck::Error::Timeout` from `duck::close()`: writing everything took longer than
  `SERVER_SHUTDOWN_TIMEOUT`; what was still queued was dropped and logged, and the next open
  replays the write-ahead log.
