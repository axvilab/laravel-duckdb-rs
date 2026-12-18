mod common;

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use laravel_duckdb::{self as duck, Error};

const HOLD_PATH: &str = "LARAVEL_DUCKDB_TEST_HOLD";

fn wal(path: &Path) -> PathBuf {
    let mut wal = path.as_os_str().to_owned();
    wal.push(".wal");
    wal.into()
}

fn wal_size(path: &Path) -> u64 {
    std::fs::metadata(wal(path)).map_or(0, |metadata| metadata.len())
}

/// Not a test of its own: the process that [`a_second_process_gets_the_lock_holders_pid`] starts
/// to hold the file. It holds it until its stdin closes.
#[laravel::test]
#[ignore = "run by another test as a second process"]
async fn hold_the_file_for_another_process() {
    let Ok(path) = std::env::var(HOLD_PATH) else {
        return;
    };
    let app = common::file(Path::new(&path));
    app.scope(async || {
        duck::query!("CREATE TABLE IF NOT EXISTS held (x INTEGER)")
            .statement()
            .await
            .unwrap();
        println!("holding");
        let _ = std::io::stdin().read_to_end(&mut Vec::new());
        duck::close().await.unwrap();
    })
    .await;
}

/// Starts this test binary again, holding `path`, and waits until it does.
fn hold(path: &Path) -> Child {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "hold_the_file_for_another_process",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env(HOLD_PATH, path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(
        lines.any(|line| line.is_ok_and(|line| line.contains("holding"))),
        "the second process ended before it held the file"
    );
    // Read the rest of its output, so it can still write its test summary.
    std::thread::spawn(move || lines.for_each(drop));

    child
}

#[laravel::test]
async fn a_second_process_gets_the_lock_holders_pid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("held.duckdb");
    let mut holder = hold(&path);
    let app = common::file(&path);

    let (locked, owner_while_held) = app
        .scope(async || (duck::query!("SELECT 1").select().await, duck::is_owner().await))
        .await;
    drop(holder.stdin.take());
    holder.wait().unwrap();
    let (owner_after, rows) = app
        .scope(async || {
            let owner = duck::is_owner().await;
            let rows = duck::query!("SELECT count(*) FROM held").scalar::<i64>().await;
            duck::close().await.unwrap();
            (owner, rows)
        })
        .await;

    assert_eq!(
        locked.unwrap_err(),
        Error::Locked {
            pid: Some(holder.id()),
            path: path.clone(),
        }
    );
    assert_eq!(owner_while_held, Ok(false));
    assert_eq!(owner_after, Ok(true));
    assert_eq!(rows, Ok(Some(0)));
}

#[laravel::test]
async fn a_second_application_in_the_same_process_gets_the_lock_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("shared.duckdb");
    let first = common::file(&path);
    let second = common::file(&path);

    first.scope(async || duck::is_owner().await).await.unwrap();
    let locked = second.scope(async || duck::query!("SELECT 1").select().await).await;
    first.scope(async || duck::close().await).await.unwrap();
    let after = second.scope(async || duck::is_owner().await).await;

    assert_eq!(
        locked.unwrap_err(),
        Error::Locked {
            pid: Some(std::process::id()),
            path,
        }
    );
    assert_eq!(after, Ok(true));
    second.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn the_shutdown_tick_checkpoints_and_closes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let app = common::file(&path);

    app.scope(async || {
        duck::query!("CREATE TABLE t AS SELECT range AS x FROM range(1000)")
            .statement()
            .await?;
        duck::query!("INSERT INTO t VALUES (1000)").execute().await
    })
    .await
    .unwrap();
    let wal_before = wal_size(&path);
    app.tick("duckdb-close").await.unwrap();
    let after_close = app.scope(async || duck::query!("SELECT 1").select().await).await;
    let reopened = common::file(&path);
    let rows = reopened
        .scope(async || duck::query!("SELECT count(*) FROM t").scalar::<i64>().await)
        .await;

    assert!(wal_before > 0, "the writes are in the write-ahead log");
    assert_eq!(wal_size(&path), 0, "the checkpoint emptied the write-ahead log");
    assert_eq!(after_close.unwrap_err(), Error::Closed);
    assert_eq!(rows, Ok(Some(1001)));
    reopened.scope(async || duck::close().await).await.unwrap();
}

#[laravel::test]
async fn the_open_tick_takes_every_file_at_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("early.duckdb");
    let app = common::file(&path);

    app.tick("duckdb-open").await.unwrap();

    assert!(path.exists(), "the server opened the file before any query");
    app.scope(async || duck::close().await).await.unwrap();
}
