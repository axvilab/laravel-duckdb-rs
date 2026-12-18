//! [`export`]: a query's rows written into a Parquet, CSV or JSON file, inside the directories
//! the config allows.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::manager::manager;
use crate::sql::literal;
use crate::{Error, Query, Result};

/// The format of a file [`export`] writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Format {
    /// Parquet, compressed with zstd.
    Parquet,
    /// CSV with a header row.
    Csv,
    /// JSON, one object per line.
    Json,
}

impl Format {
    /// The options of DuckDB's `COPY ... TO`.
    const fn copy_options(self) -> &'static str {
        match self {
            Self::Parquet => "FORMAT parquet, COMPRESSION zstd",
            Self::Csv => "FORMAT csv, HEADER true",
            Self::Json => "FORMAT json",
        }
    }
}

/// Writes the rows of `query` into the file at `path`, replacing it, and returns how many it
/// wrote:
///
/// ```no_run
/// use laravel_duckdb::{self as duck, Format};
///
/// # async fn example(since: jiff::Timestamp) -> duck::Result<()> {
/// let rows = duck::export(
///     duck::query!("SELECT * FROM events WHERE created_at > {since}"),
///     "storage/app/exports/events.parquet",
///     Format::Parquet,
/// )
/// .await?;
/// # Ok(())
/// # }
/// ```
///
/// A relative path starts at the application's root. The file must be inside one of the
/// directories [`DuckDbConfig::allow_directory`](crate::DuckDbConfig::allow_directory) allows,
/// `storage/app/exports` by default, after symbolic links are followed; the directories below it
/// are made as needed. The query runs on the heavy readers, or in its transaction.
///
/// # Errors
///
/// Returns [`Error::PathNotAllowed`] for a path outside the allowed directories or with `..` in
/// it, and the query's error.
pub async fn export(query: Query<'_>, path: impl AsRef<Path>, format: Format) -> Result<u64> {
    let manager = manager().await?;
    let path = allowed(
        path.as_ref(),
        manager.base_path(),
        &manager.config().allowed_directories,
    )?;

    query
        .copy_to(format!(
            "{} ({})",
            literal(&path.to_string_lossy()),
            format.copy_options()
        ))
        .await
}

/// `path`, from `base`, when it's inside one of the `directories`, with its directory made.
fn allowed(path: &Path, base: &Path, directories: &[PathBuf]) -> Result<PathBuf> {
    let refused = || Error::PathNotAllowed(path.to_owned());
    if path.components().any(|component| component == Component::ParentDir) {
        return Err(refused());
    }
    let absolute = |path: &Path| std::path::absolute(base.join(path)).map_err(|_| refused());
    let file = absolute(path)?;
    let (Some(parent), Some(name)) = (file.parent(), file.file_name()) else {
        return Err(refused());
    };
    let directory = directories
        .iter()
        .map(|directory| absolute(directory))
        .filter_map(Result::ok)
        .find(|directory| parent.starts_with(directory))
        .ok_or_else(refused)?;

    fs::create_dir_all(parent).map_err(|error| Error::Query(format!("{} can't be made: {error}", parent.display())))?;
    // A symbolic link on the way may lead out of the directory.
    let real_parent = parent.canonicalize().map_err(|_| refused())?;
    let real_directory = directory.canonicalize().map_err(|_| refused())?;
    let real_file = real_parent.join(name);
    let is_link = fs::symlink_metadata(&real_file).is_ok_and(|metadata| metadata.file_type().is_symlink());
    if !real_parent.starts_with(&real_directory) || is_link {
        return Err(refused());
    }

    Ok(real_file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_inside_an_allowed_directory_are_allowed() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let base = root.path();
        let allowed_directories = [PathBuf::from("storage/exports")];
        let check = |path: &str| allowed(Path::new(path), base, &allowed_directories);

        let inside = check("storage/exports/2026/events.parquet").expect("inside");
        assert!(inside.ends_with("storage/exports/2026/events.parquet"));
        assert!(base.join("storage/exports/2026").is_dir(), "the directory was made");
        for outside in [
            "storage/exports/../app/database.duckdb",
            "storage/app/database.duckdb",
            "/etc/passwd",
            "storage/exports",
        ] {
            assert_eq!(
                check(outside),
                Err(Error::PathNotAllowed(PathBuf::from(outside))),
                "{outside}"
            );
        }

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base, base.join("storage/exports/out")).expect("a link");
            assert!(
                check("storage/exports/out/x.csv").is_err(),
                "a link out of the directory"
            );
        }
    }
}
