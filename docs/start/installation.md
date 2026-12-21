---
title: Installation
summary: Add laravel-duckdb to a Laravel Rust application, register it, and point it at a file.
order: 1
---

# Installation

This page adds DuckDB to a Laravel Rust 0.4 application. At the end, the server opens a DuckDB file
as it starts and runs your DuckDB migrations.

## Add the crate

In `Cargo.toml`:

```toml
[dependencies]
laravel-duckdb = "0.4"
```

DuckDB is C++, compiled from source into your binary. The first build takes several minutes, and
later builds reuse it. A debug build of DuckDB is slow to compile and slow to run, so build it with
optimisations even in development:

```toml
[profile.dev.package.libduckdb-sys]
opt-level = 3
debug = false
```

## Register it

In `src/app.rs`, add `.duckdb(..)` to the application's builder, with the migrations in
`database/duckdb`:

```rust
use laravel::Application;
use laravel::foundation::ApplicationBuilder;
use laravel_duckdb::RegistersDuckDb;

laravel_duckdb::migrations!(fn duck_migrations = "database/duckdb");

pub fn configure() -> ApplicationBuilder {
    Application::configure().duckdb(|duck| {
        duck.migrations(duck_migrations());
    })
}
```

The migrations are compiled into the binary, so tell Cargo to rebuild when one is added, in
`build.rs`:

```rust
fn main() {
    println!("cargo::rerun-if-changed=database/duckdb");
}
```

The directory must exist: create `database/duckdb`, empty for now. Without migrations, register
DuckDB with `.duckdb(|_| {})`.

## Point it at a file

In `.env`:

```ini
DUCKDB_PATH=storage/app/analytics.duckdb
```

The path starts at the application's root, and its directory must exist; DuckDB makes the file.
`:memory:` keeps the database in memory, gone when the process ends. The default is
`storage/app/database.duckdb`. [Settings](../reference/settings.md) lists every other variable.

## What happens now

The server opens the file as it starts, runs the pending migrations, and holds the file until it
stops; then it writes everything and closes it cleanly. Only one process can write a DuckDB file,
so a queue worker or a command that opens it while the server runs gets an error:
[One process owns the file](../guide/one-process.md) explains what to do instead.

Next: [your first query](first-query.md).

## Errors you may meet

- `the DuckDB file storage/app/analytics.duckdb is open in another process (PID 1234)`: another
  process holds the file, usually the server. Run the work in the server, or stop it first.
- `IO Error: Cannot open file ...`: the file's directory doesn't exist.
- A build that runs out of memory while compiling `libduckdb-sys`: build with fewer jobs, such as
  `CARGO_BUILD_JOBS=4`.
