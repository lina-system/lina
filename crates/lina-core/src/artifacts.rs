//! Where the files of a run are staged: `<home>/artifacts/<run>/<sha256>`, addressed by content. A file's bytes are
//! written before the row that names them, and the same bytes always have the same path, so a write never changes bytes
//! another row points at, and a rolled back or refused upload leaves only a file nothing names.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, PoisonError, Weak};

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

/// Removes a newly staged blob and its run folder when empty.
fn remove_staged(path: &Path) {
    let _ = fs::remove_file(path);
    if let Some(folder) = path.parent() {
        let _ = fs::remove_dir(folder);
    }
}

async fn unstage(path: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || remove_staged(&path)).await;
}

type BlobKey = (RunId, [u8; 32]);
type BlobLocks = HashMap<BlobKey, Weak<tokio::sync::Mutex<()>>>;

static BLOB_LOCKS: LazyLock<std::sync::Mutex<BlobLocks>> = LazyLock::new(std::sync::Mutex::default);

/// Holds the per-blob async mutex alive for one `keep` call and prunes its dead `Weak` entry on drop.
struct BlobSlot {
    key: BlobKey,
    mutex: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl Drop for BlobSlot {
    fn drop(&mut self) {
        drop(self.mutex.take());
        let mut locks = BLOB_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Entry::Occupied(entry) = locks.entry(self.key)
            && entry.get().strong_count() == 0
        {
            entry.remove();
        }
    }
}

fn lock_blob(run: RunId, sha256: [u8; 32]) -> BlobSlot {
    let key = (run, sha256);
    let mut locks = BLOB_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    let mutex = match locks.entry(key) {
        Entry::Occupied(mut entry) => match entry.get().upgrade() {
            Some(existing) => existing,
            None => {
                let fresh = Arc::new(tokio::sync::Mutex::new(()));
                entry.insert(Arc::downgrade(&fresh));
                fresh
            }
        },
        Entry::Vacant(entry) => {
            let fresh = Arc::new(tokio::sync::Mutex::new(()));
            entry.insert(Arc::downgrade(&fresh));
            fresh
        }
    };
    BlobSlot {
        key,
        mutex: Some(mutex),
    }
}

/// Keeps a file of a running run under `claim`: verifies the claim first, stages the bytes, then writes its row under
/// the claim. False when the claim does not hold the run; if the claim is lost while staging, a newly staged blob is
/// removed only if no row in `work.artifacts` names it. A file of pointer shape is not kept, nor one that would take the
/// staging over [`STAGING_LIMIT`]; uploads at the same time may each pass that check. The name must be one [`valid`] accepts.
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
    let holds = store
        .shared(async |transaction| work::artifact_claim_holds(transaction, run, claim).await)
        .await?;
    if !holds {
        return Ok(false);
    }
    let sha256 = sha256(&bytes);
    let size = i64::try_from(bytes.len()).expect("a file is smaller than i64");
    // Coordinate staging, DB commit, and cleanup for the same `(run, sha256)` so concurrent identical uploads cannot
    // delete a blob that another upload committed.
    let slot = lock_blob(run, sha256);
    let _blob_guard = slot
        .mutex
        .as_ref()
        .expect("blob slot holds mutex until drop")
        .lock()
        .await;
    let folder = home.join("artifacts");
    let path = blob(home, run, &sha256);
    let held = path.clone();
    // Bytes already staged at their path, as on a retry whose answer was lost, take no more room.
    let (staged, existed) = tokio::task::spawn_blocking(move || {
        let existed = held.exists();
        Ok::<_, io::Error>((staged(&folder)?, existed))
    })
    .await
    .map_err(io::Error::other)??;
    let added = if existed { 0 } else { size.unsigned_abs() };
    if staged + added > STAGING_LIMIT {
        return Err(KeepError::StagingFull);
    }
    stage(path.clone(), bytes).await?;
    let result = store
        .shared(async |transaction| {
            work::artifact_add(transaction, run, Some(claim), name, &sha256, size, false).await
        })
        .await;
    if !matches!(result, Ok(true)) && !existed {
        let used = store
            .shared(async |transaction| work::artifact_blob_used(transaction, run, &sha256).await)
            .await;
        if matches!(used, Ok(false)) {
            unstage(path).await;
        }
    }
    Ok(result?)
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

    struct TempHome(PathBuf);

    impl TempHome {
        fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("lina-artifacts-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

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

    #[tokio::test]
    async fn keep_checks_claim_before_staging_bytes() {
        let home = TempHome::new("claim-before-stage");
        let run = RunId(Uuid::new_v4());
        let claim = Claim(Uuid::new_v4());
        let bytes = b"unverified staging leak".to_vec();
        let path = blob(&home.0, run, &sha256(&bytes));

        let result = keep(
            &Store::unconnected(),
            &home.0,
            run,
            claim,
            "notes.md",
            bytes,
        )
        .await;
        assert!(matches!(result, Err(KeepError::Store(_))), "{result:?}");
        assert!(
            !path.exists(),
            "bytes were staged before the claim was checked"
        );
        assert!(!home.0.join("artifacts").exists());
    }

    #[tokio::test]
    async fn remove_staged_drops_empty_run_folder_and_keeps_siblings() {
        let home = TempHome::new("unstage");
        let run = RunId(Uuid::new_v4());
        let first = blob(&home.0, run, &sha256(b"first"));
        let second = blob(&home.0, run, &sha256(b"second"));

        stage(first.clone(), b"first".to_vec()).await.unwrap();
        stage(second.clone(), b"second".to_vec()).await.unwrap();

        remove_staged(&first);
        assert!(!first.exists());
        assert!(second.exists());
        assert!(second.parent().unwrap().exists());

        remove_staged(&second);
        assert!(!second.exists());
        assert!(!second.parent().unwrap().exists());
    }

    #[test]
    fn blob_lock_slot_reuses_live_entry_and_prunes_when_last_holder_drops() {
        let run = RunId(Uuid::new_v4());
        let hash = sha256(b"lock-slot");
        let first = lock_blob(run, hash);
        let second = lock_blob(run, hash);
        assert!(Arc::ptr_eq(
            first.mutex.as_ref().unwrap(),
            second.mutex.as_ref().unwrap()
        ));

        drop(first);
        assert!(
            BLOB_LOCKS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&(run, hash))
        );

        drop(second);
        assert!(
            !BLOB_LOCKS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&(run, hash))
        );
    }
}
