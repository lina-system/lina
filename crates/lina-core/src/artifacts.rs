//! Where the files of a run are staged: `<home>/artifacts/<run>/<sha256>`, addressed by content. A file's bytes are
//! written before the row that names them, and the same bytes always have the same path, so a write never changes bytes
//! another row points at, and a rolled back or refused upload leaves only a file nothing names.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::forge::{self, Forge as _, Git};
use crate::large_files::Pointer;
use crate::store::{Store, StoreError};
use crate::work::{self, Artifact, Claim, RunId};

/// The most `<home>/artifacts` holds in all (docs/design/storage-by-address.md, The forge away).
pub const STAGING_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

/// Why a file was not kept.
#[derive(Debug, thiserror::Error)]
pub enum KeepError {
    #[error("the file could not be staged: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Only the core writes a pointer, for an object it checked the large-file store holds.
    #[error("the file is a large-file pointer, which only the core writes")]
    Pointer,
    /// The staged files and this one would pass [`STAGING_LIMIT`].
    #[error("the staging is full")]
    StagingFull,
}

/// Whether a run's own name for a file stays inside the run: not empty, not absolute, no `.` or `..` component, no NUL.
pub fn valid(name: &str) -> bool {
    name.split('/')
        .all(|part| !matches!(part, "" | "." | "..") && !part.contains('\0'))
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Where the bytes with this sha256 are staged for the run.
pub fn blob(home: &Path, run: RunId, sha256: &[u8]) -> PathBuf {
    let name: String = sha256.iter().map(|byte| format!("{byte:02x}")).collect();
    home.join("artifacts").join(run.0.to_string()).join(name)
}

/// The sizes of every file under `folder`, at any depth. What is not there counts nothing, as another upload renames its
/// temporary file while the walk runs.
fn staged(folder: &Path) -> io::Result<u64> {
    let gone = |error: &io::Error| error.kind() == io::ErrorKind::NotFound;
    let entries = match fs::read_dir(folder) {
        Err(error) if gone(&error) => return Ok(0),
        entries => entries?,
    };
    let mut total = 0;
    for entry in entries {
        let entry = entry?;
        let metadata = match entry.metadata() {
            Err(error) if gone(&error) => continue,
            metadata => metadata?,
        };
        total += if metadata.is_dir() {
            staged(&entry.path())?
        } else {
            metadata.len()
        };
    }
    Ok(total)
}

/// Writes the bytes to their [`blob`] through a temporary file of the same folder, synced before its rename, so neither
/// a crash nor a power loss leaves a torn file under the name of its hash once its row is committed.
async fn stage(path: PathBuf, bytes: Vec<u8>) -> io::Result<()> {
    // A file write may be slow, so it leaves the async threads alone.
    tokio::task::spawn_blocking(move || {
        let folder = path.parent().expect("a blob is in its run's folder");
        fs::create_dir_all(folder)?;
        let temporary = folder.join(format!(".{}.tmp", Uuid::new_v4()));
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, &path).inspect_err(|_| {
            let _ = fs::remove_file(&temporary);
        })
    })
    .await
    .map_err(io::Error::other)?
}

/// Keeps a file of a running run under `claim`: the bytes first, then its row under the claim. False when the claim does
/// not hold the run; the bytes are then staged but no row names them. A file of pointer shape is not kept, nor one that
/// would take the staging over [`STAGING_LIMIT`]; uploads at the same time may each pass that check. The name must be one
/// [`valid`] accepts.
pub async fn keep(
    store: &Store,
    home: &Path,
    run: RunId,
    claim: Claim,
    name: &str,
    bytes: Vec<u8>,
) -> Result<bool, KeepError> {
    if Pointer::parse(&bytes).is_some() {
        return Err(KeepError::Pointer);
    }
    let sha256 = sha256(&bytes);
    let size = i64::try_from(bytes.len()).expect("a file is smaller than i64");
    let folder = home.join("artifacts");
    let path = blob(home, run, &sha256);
    let held = path.clone();
    // Bytes already staged at their path, as on a retry whose answer was lost, take no more room.
    let (staged, added) = tokio::task::spawn_blocking(move || {
        let added = if held.exists() {
            0
        } else {
            size.unsigned_abs()
        };
        Ok::<_, io::Error>((staged(&folder)?, added))
    })
    .await
    .map_err(io::Error::other)??;
    if staged + added > STAGING_LIMIT {
        return Err(KeepError::StagingFull);
    }
    stage(path, bytes).await?;
    Ok(store
        .shared(async |transaction| {
            work::artifact_add(transaction, run, Some(claim), name, &sha256, size, false).await
        })
        .await?)
}

/// Why the bytes of a file that is not large were not read.
#[derive(Debug, thiserror::Error)]
pub enum Unread {
    #[error("its staged copy is gone")]
    Missing,
    #[error("the forge that holds it cannot be read: {0}")]
    Forge(String),
}

/// The bytes of the run's file `name`, which is not large: from the forge once its row names a commit, from the staging
/// folder before.
pub async fn read(
    home: &Path,
    forge: Option<&Git>,
    run: RunId,
    name: &str,
    artifact: &Artifact,
) -> Result<Vec<u8>, Unread> {
    match (&artifact.commit, forge) {
        (Some(commit), Some(forge)) => {
            let path = forge::path(artifact.goal, name);
            forge
                .read(&commit.repo, Some(&commit.id), &path)
                .await
                .map_err(|error| Unread::Forge(error.to_string()))
        }
        (Some(_), None) => Err(Unread::Forge("the core runs with no --forge".to_owned())),
        (None, _) => {
            let path = blob(home, run, &artifact.sha256);
            // A file read may be slow, so it leaves the async threads alone.
            tokio::task::spawn_blocking(move || std::fs::read(path))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or(Unread::Missing)
        }
    }
}

/// [`read`] of a row read earlier. The forge pass may commit the file and drop its staged copy after that row was read,
/// so a staged copy that is gone sends the read to the commit the row names now.
pub async fn read_settled(
    store: &Store,
    home: &Path,
    forge: Option<&Git>,
    run: RunId,
    name: &str,
    artifact: &Artifact,
) -> Result<Result<Vec<u8>, Unread>, StoreError> {
    let unread = match read(home, forge, run, name, artifact).await {
        Err(unread @ Unread::Missing) if artifact.commit.is_none() => unread,
        read => return Ok(read),
    };
    let now = store
        .shared(async |transaction| work::artifact(transaction, run, name).await)
        .await?;
    Ok(match now {
        Some(now) if now.commit.is_some() => read(home, forge, run, name, &now).await,
        _ => Err(unread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_stays_inside_its_runs_folder() {
        assert!(valid("a.md"));
        assert!(valid("dir/b.md"));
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
            assert!(!valid(name), "{name:?}");
        }
    }
}
