//! Run file staging: `<home>/artifacts/<run>/<sha256>`, content-addressed so writes never overwrite committed bytes.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, PoisonError, Weak};

use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::forge::{self, Forge as _, Git};
use crate::goals::{self, Artifact, Claim, RunId};
use crate::large_files::Pointer;
use crate::store::{Store, StoreError};

/// Max total bytes under `<home>/artifacts` (docs/core/storage.md).
pub const STAGING_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum KeepError {
    #[error("the file could not be staged: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the file is a large-file pointer, which only the core writes")]
    Pointer,
    #[error("the staging is full")]
    StagingFull,
}

pub fn valid(name: &str) -> bool {
    name.split('/')
        .all(|p| !matches!(p, "" | "." | "..") && !p.contains('\0'))
}

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn blob(home: &Path, run: RunId, sha256: &[u8]) -> PathBuf {
    home.join("artifacts")
        .join(run.0.to_string())
        .join(base16ct::lower::encode_string(sha256))
}

fn staged(folder: &Path) -> io::Result<u64> {
    let gone = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    let entries = match fs::read_dir(folder) {
        Err(e) if gone(&e) => return Ok(0),
        res => res?,
    };
    let mut total = 0;
    for entry in entries {
        let entry = entry?;
        let meta = match entry.metadata() {
            Err(e) if gone(&e) => continue,
            res => res?,
        };
        total += if meta.is_dir() {
            staged(&entry.path())?
        } else {
            meta.len()
        };
    }
    Ok(total)
}

/// Writes `bytes` via a temp file synced before rename so crashes never leave a torn blob at its hash path.
async fn stage(path: PathBuf, bytes: Vec<u8>) -> io::Result<()> {
    tokio::task::spawn_blocking(move || {
        let folder = path.parent().expect("a blob is in its run's folder");
        fs::create_dir_all(folder)?;
        let tmp = folder.join(format!(".{}.tmp", Uuid::new_v4()));
        let mut file = fs::File::create(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&tmp, &path).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    })
    .await
    .map_err(io::Error::other)?
}

fn remove_staged(path: &Path) {
    let _ = fs::remove_file(path);
    if let Some(folder) = path.parent() {
        let _ = fs::remove_dir(folder);
    }
}

type BlobKey = (RunId, [u8; 32]);
type BlobLocks = HashMap<BlobKey, Weak<tokio::sync::Mutex<()>>>;
static BLOB_LOCKS: LazyLock<std::sync::Mutex<BlobLocks>> = LazyLock::new(std::sync::Mutex::default);

struct BlobSlot {
    key: BlobKey,
    mutex: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl Drop for BlobSlot {
    fn drop(&mut self) {
        drop(self.mutex.take());
        let mut locks = BLOB_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Entry::Occupied(e) = locks.entry(self.key)
            && e.get().strong_count() == 0
        {
            e.remove();
        }
    }
}

fn lock_blob(run: RunId, sha256: [u8; 32]) -> BlobSlot {
    let key = (run, sha256);
    let mut locks = BLOB_LOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    let mutex = locks.get(&key).and_then(Weak::upgrade).unwrap_or_else(|| {
        let fresh = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(key, Arc::downgrade(&fresh));
        fresh
    });
    BlobSlot {
        key,
        mutex: Some(mutex),
    }
}

/// Run after commit, sharing the upload lock in case the successor stages identical bytes.
pub(crate) async fn release_displaced(
    store: &Store,
    home: &Path,
    displaced: goals::requeue::Displaced,
) {
    let run = RunId(displaced.run);
    for hash in displaced.staged {
        let Ok(digest) = <[u8; 32]>::try_from(hash) else {
            continue;
        };
        let slot = lock_blob(run, digest);
        let Some(mutex) = &slot.mutex else { continue };
        let _guard = mutex.lock().await;
        match store
            .shared(async |tx| goals::artifact_blob_used(tx, run, &digest).await)
            .await
        {
            Ok(false) => remove_staged(&blob(home, run, &digest)),
            Ok(true) => (),
            Err(err) => eprintln!("lina-core: cannot check displaced output: {err:?}"),
        }
    }
}

/// Verifies `claim`, stages `bytes`, and records the artifact row under `claim`; unstages on lost claim if unreferenced.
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
    if !store
        .shared(async |tx| goals::artifact_claim_holds(tx, run, claim).await)
        .await?
    {
        return Ok(false);
    }
    let sha256 = sha256(&bytes);
    let size = i64::try_from(bytes.len()).expect("a file is smaller than i64");
    // Coordinate staging, DB commit, and cleanup for `(run, sha256)` across concurrent identical uploads.
    let slot = lock_blob(run, sha256);
    let _guard = slot
        .mutex
        .as_ref()
        .expect("blob slot holds mutex")
        .lock()
        .await;
    let (folder, path) = (home.join("artifacts"), blob(home, run, &sha256));
    let held = path.clone();
    // Already-staged bytes (e.g. retried upload) take no additional space.
    let (used_bytes, existed) =
        tokio::task::spawn_blocking(move || Ok::<_, io::Error>((staged(&folder)?, held.exists())))
            .await
            .map_err(io::Error::other)??;
    if used_bytes + if existed { 0 } else { size.unsigned_abs() } > STAGING_LIMIT {
        return Err(KeepError::StagingFull);
    }
    stage(path.clone(), bytes).await?;
    let result = store
        .shared(async |tx| {
            goals::artifact_add(tx, run, Some(claim), name, &sha256, size, false).await
        })
        .await;
    if !matches!(result, Ok(true)) && !existed {
        let used = store
            .shared(async |tx| goals::artifact_blob_used(tx, run, &sha256).await)
            .await;
        if matches!(used, Ok(false)) {
            let _ = tokio::task::spawn_blocking(move || remove_staged(&path)).await;
        }
    }
    Ok(result?)
}

#[derive(Debug, thiserror::Error)]
pub enum Unread {
    #[error("its staged copy is gone")]
    Missing,
    #[error("its staged copy is not the file the run uploaded")]
    Changed,
    #[error("the forge that holds it cannot be read: {0}")]
    Forge(String),
}

/// The staged bytes of a file, as `InvalidData` when they are not the ones its row records.
pub(crate) async fn read_staged(home: &Path, run: RunId, recorded: &[u8]) -> io::Result<Vec<u8>> {
    let bytes = tokio::fs::read(blob(home, run, recorded)).await?;
    if sha256(&bytes)[..] != *recorded {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the stored bytes do not match their hash",
        ));
    }
    Ok(bytes)
}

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
                .map_err(|e| Unread::Forge(e.to_string()))
        }
        (Some(_), None) => Err(Unread::Forge("the core runs with no --forge".to_owned())),
        (None, _) => read_staged(home, run, &artifact.sha256)
            .await
            .map_err(|e| match e.kind() {
                io::ErrorKind::InvalidData => Unread::Changed,
                _ => Unread::Missing,
            }),
    }
}

/// Like [`read`], re-checking `goals.artifacts` if a concurrent forge pass committed and unstaged the blob.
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
        res => return Ok(res),
    };
    let now = store
        .shared(async |tx| goals::artifact(tx, run, name).await)
        .await?;
    Ok(match now {
        Some(now) if now.commit.is_some() => read(home, forge, run, name, &now).await,
        _ => Err(unread),
    })
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    struct TempHome(PathBuf);
    impl TempHome {
        fn new(label: &str) -> Self {
            let p = std::env::temp_dir().join(format!("lina-artifacts-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempHome { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    #[test]
    fn a_name_stays_inside_its_runs_folder() {
        for name in ["a.md", "dir/b.md"] { assert!(valid(name), "{name}"); }
        for name in ["", "/etc/passwd", "../x", "a/../x", "a/./x", ".", "a//b", "a\0b"] {
            assert!(!valid(name), "{name:?}");
        }
    }

    #[test]
    fn a_staged_file_is_named_by_the_known_sha256_of_its_bytes() {
        let run = RunId(Uuid::nil());
        let known = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        assert_eq!(
            blob(Path::new("/home"), run, &sha256(b"test")),
            Path::new("/home/artifacts").join(run.0.to_string()).join(known)
        );
    }

    #[tokio::test]
    async fn keep_checks_claim_before_staging_bytes() {
        let home = TempHome::new("claim-before-stage");
        let (run, claim, bytes) = (RunId(Uuid::new_v4()), Claim(Uuid::new_v4()), b"unverified staging leak".to_vec());
        let path = blob(&home.0, run, &sha256(&bytes));
        let res = keep(&Store::unconnected(), &home.0, run, claim, "notes.md", bytes).await;
        assert!(matches!(res, Err(KeepError::Store(_))), "{res:?}");
        assert!(!path.exists(), "staged before claim check");
        assert!(!home.0.join("artifacts").exists());
    }

    #[tokio::test]
    async fn remove_staged_drops_empty_run_folder_and_keeps_siblings() {
        let home = TempHome::new("unstage");
        let run = RunId(Uuid::new_v4());
        let (first, second) = (blob(&home.0, run, &sha256(b"first")), blob(&home.0, run, &sha256(b"second")));
        stage(first.clone(), b"first".to_vec()).await.unwrap();
        stage(second.clone(), b"second".to_vec()).await.unwrap();
        remove_staged(&first);
        assert!(!first.exists() && second.exists() && second.parent().unwrap().exists());
        remove_staged(&second);
        assert!(!second.exists() && !second.parent().unwrap().exists());
    }

    #[tokio::test]
    async fn staged_bytes_are_read_only_while_they_match_their_hash() {
        let home = TempHome::new("changed");
        let run = RunId(Uuid::new_v4());
        let file = Artifact { sha256: sha256(b"notes").to_vec(), bytes: 5, commit: None, goal: Uuid::new_v4(), large: false };
        let path = blob(&home.0, run, &file.sha256);
        let read = async || read(&home.0, None, run, "notes.md", &file).await;
        assert!(matches!(read().await, Err(Unread::Missing)));
        stage(path.clone(), b"notes".to_vec()).await.unwrap();
        assert_eq!(read().await.unwrap(), b"notes");
        fs::write(&path, b"other").unwrap();
        assert!(matches!(read().await, Err(Unread::Changed)));
    }

    #[test]
    fn blob_lock_slot_reuses_live_entry_and_prunes_when_last_holder_drops() {
        let (run, hash) = (RunId(Uuid::new_v4()), sha256(b"lock-slot"));
        let (first, second) = (lock_blob(run, hash), lock_blob(run, hash));
        assert!(Arc::ptr_eq(first.mutex.as_ref().unwrap(), second.mutex.as_ref().unwrap()));
        let held = || BLOB_LOCKS.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&(run, hash));
        drop(first);
        assert!(held());
        drop(second);
        assert!(!held());
    }
}
