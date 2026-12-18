//! `reference/errors.md`.

use laravel_duckdb as duck;

pub async fn views() -> laravel::Result<i64> {
    match duck::query!("SELECT count(*) FROM page_views").scalar::<i64>().await {
        Ok(views) => Ok(views.unwrap_or(0)),
        Err(duck::Error::Locked { pid, .. }) => {
            Err(laravel::Error::msg(format!("the server ({pid:?}) holds the file")))
        }
        Err(error) => Err(error.into()),
    }
}
