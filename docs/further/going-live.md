---
title: Going live
summary: Build, deploy and run an application with DuckDB: build time and size, extensions at deploy, workers and cron, stopping and backups.
order: 3
---

# Going live

DuckDB changes three things about a deploy: the build is longer, the binary bigger, and one process,
the server, owns the file. This page goes through them.

## Build time and size

DuckDB is C++ compiled into the binary. On 8 cores, a release build of DuckDB alone takes about six
minutes, and it adds about 60 MB to a stripped binary. Later builds reuse it while its version stays
the same, so cache Cargo's target directory between CI runs, such as with `Swatinem/rust-cache`.
Compiling it takes much memory; on a small build machine, lower the jobs with
`CARGO_BUILD_JOBS`.

## Extensions at deploy

A connection whose extension isn't installed doesn't open, and DuckDB never downloads one by
itself. Install them as a deploy step, before the new server starts, on the machine it runs on:

```shell
laravel duckdb:extensions:install
```

For a container image, install them into a directory of the application while the image is built,
and point `DUCKDB_EXTENSION_DIRECTORY` at it, so the running container needs no network. See
[Extensions](../reference/extensions.md).

## Migrations at deploy

There's no migration step: the new server runs the pending migrations as it opens the file. While
the old server still holds it, the new one waits for it, trying every minute, and its queries
return `duck::Error::Locked` until then. Stop the old server before the new one starts, as a
single-process deploy does.

## Workers and cron

A queue worker, a scheduled command and a one-off command are processes of their own, and the
server holds the file. They can't open it: DuckDB work goes into the server, as requests, or as
ticks for what runs on a schedule. [One process owns the file](../guide/one-process.md) shows both.

`duckdb:archive` and `duckdb:extensions:install` don't open the DuckDB file, so the scheduler may
run them while the server runs.

## Stopping

As the server stops, it writes the appended rows, checkpoints the file and closes it, within its
`SERVER_SHUTDOWN_TIMEOUT`. Give it enough time for the queue to drain: what's still queued after
that is dropped and logged. A crash loses the appended rows not written yet, at most those of the
last `DUCKDB_FLUSH_EVERY` and the queue; everything written before is in the file or its
write-ahead log, which the next open replays.

## Backups

The file is one file, plus its write-ahead log (`.wal`) while the server runs. Copy it while no
process holds it, such as during a deploy, or have the server export what matters with
`duck::export`. `duckdb:status` shows the size of both.

## Memory and disk

DuckDB takes up to 80% of the machine's memory by default, and spills what doesn't fit into a
directory next to the file, up to 90% of the free disk. On a machine shared with the application's
database, cap both:

```ini
DUCKDB_MEMORY_LIMIT=2GB
DUCKDB_MAX_TEMP_DIRECTORY_SIZE=20GB
DUCKDB_THREADS=2
```

## Checklist

- `laravel-duckdb` built with optimisations, and the target directory cached in CI.
- `duckdb:extensions:install` in the deploy, before the server starts.
- `DUCKDB_PATH` on a disk that survives deploys, with its directory made.
- The old server stopped before the new one starts.
- DuckDB work on a schedule as ticks, not as scheduled commands.
- `SERVER_SHUTDOWN_TIMEOUT` long enough to write the queue.
- `DUCKDB_MEMORY_LIMIT` and `DUCKDB_MAX_TEMP_DIRECTORY_SIZE` set on a shared machine.
