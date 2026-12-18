//! A second process that holds a DuckDB file, for the tests of the lock.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};

use laravel_duckdb as duck;

const HOLD_PATH: &str = "LARAVEL_DUCKDB_TEST_HOLD";

/// Not a test of its own: the process that [`hold`] starts to hold a file. It holds it until
/// its stdin closes.
#[laravel::test]
#[ignore = "run by another test as a second process"]
async fn hold_the_file_for_another_process() {
    let Ok(path) = std::env::var(HOLD_PATH) else {
        return;
    };
    let app = crate::common::file(Path::new(&path));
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

/// Starts this test binary again, holding `path`, and waits until it does. The second process
/// lets go when its stdin closes.
pub fn hold(path: &Path) -> Child {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "hold::hold_the_file_for_another_process",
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
