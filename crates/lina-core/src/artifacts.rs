//! Where the files of a run are staged: `<home>/artifacts/<run>/<name>`. A run names its files itself, so
//! [`path`] is the one place that keeps a name inside its run's folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

use crate::store::{Store, StoreError};
use crate::work::{self, Claim, RunId};

/// The file's path, or None when the name could leave the run's folder: empty, absolute, a `.` or `..` component, or a
/// NUL.
pub fn path(home: &Path, run: RunId, name: &str) -> Option<PathBuf> {
    let safe = name
        .split('/')
        .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0'));
    safe.then(|| home.join("artifacts").join(run.0.to_string()).join(name))
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Writes the file under its run's folder. The name must be one [`path`] accepts.
async fn stage(home: &Path, run: RunId, name: &str, bytes: Vec<u8>) -> io::Result<()> {
    let path = path(home, run, name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the name leaves the folder"))?;
    // A file write may be slow, so it leaves the async threads alone.
    tokio::task::spawn_blocking(move || {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&path, &bytes)
    })
    .await
    .map_err(io::Error::other)?
}

/// Keeps a file of a running run under `claim`: its row, then the file in the same transaction. The events lock the row
/// write takes keeps the run from ending until the commit, so a claim that no longer holds the run never replaces a
/// file, and a write that fails leaves no row. False when the claim does not hold the run. The name must be one
/// [`path`] accepts.
pub async fn keep(
    store: &Store,
    home: &Path,
    run: RunId,
    claim: Claim,
    name: &str,
    bytes: Vec<u8>,
) -> Result<bool, StoreError> {
    let sha256 = sha256(&bytes);
    let size = i64::try_from(bytes.len()).expect("a file is smaller than i64");
    store
        .shared(async |transaction| {
            if !work::artifact_add(transaction, run, Some(claim), name, &sha256, size).await? {
                return Ok(false);
            }
            stage(home, run, name, bytes).await?;
            Ok(true)
        })
        .await
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[test]
    fn a_name_stays_inside_its_runs_folder() {
        let run = RunId(Uuid::nil());
        let home = Path::new("/home");
        let folder = home.join("artifacts").join(run.0.to_string());
        assert_eq!(path(home, run, "a.md"), Some(folder.join("a.md")));
        assert_eq!(path(home, run, "dir/b.md"), Some(folder.join("dir/b.md")));
        for name in [
            "",
            "/etc/passwd",
            "../x",
            "a/../x",
            "a/./x",
            ".",
            "a//b",
            "a\0b",
        ] {
            assert_eq!(path(home, run, name), None, "{name:?}");
        }
    }
}
