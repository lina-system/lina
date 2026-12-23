//! Disk limit over tasks/ and files/ (docs/core/nodes.md). Run loop and
//! `lina-node fetch` share `sweep`, which may run concurrently so missing entries count as gone.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, SystemTime};

use lina_core::large_files::Sha256;

use crate::folder::LOG;

mod reservation;
pub(super) use reservation::{Budget, Lease, Workspace};

pub const FETCH_PINS_DIR: &str = "fetch-pins";
pub const FETCH_PIN_LOCK: &str = "lock";

const UNUSED: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Debug, thiserror::Error)]
#[error("disk space unavailable: check the work volume and the {0} GiB disk limit")]
pub struct Full(pub u64);

// A concurrent fork can keep a duplicate descriptor alive past the end of a sweep.
#[derive(Debug)]
pub(super) struct UnlockOnDrop(pub(super) File);

impl Drop for UnlockOnDrop {
    fn drop(&mut self) {
        if let Err(error) = self.0.unlock() {
            eprintln!("lina-node: could not release disk lock: {error}");
        }
    }
}

/// Lock order: downloads, gate, log.txt. Never hold gate across a download.
pub fn gate(folder: &Path) -> io::Result<File> {
    let tasks = folder.join("tasks");
    fs::create_dir_all(&tasks)?;
    File::open(tasks)
}

pub fn downloads(folder: &Path) -> io::Result<File> {
    File::open(folder)
}

#[derive(Clone, Copy)]
pub(super) enum Lock {
    Gate,
    Downloads,
}

/// Fields drop in order: the record stops naming this holder before the lock is free.
#[derive(Debug)]
pub(super) struct Held {
    pub(super) _record: Option<UnlockOnDrop>,
    pub(super) _lock: UnlockOnDrop,
}

#[derive(Debug, thiserror::Error)]
#[error("lock contention: the {lock} is held by {holder}")]
pub(super) struct Busy {
    lock: &'static str,
    holder: String,
}

impl From<Busy> for io::Error {
    fn from(busy: Busy) -> Self {
        Self::new(io::ErrorKind::WouldBlock, busy)
    }
}

impl Lock {
    fn open(self, folder: &Path) -> io::Result<File> {
        match self {
            Self::Gate => gate(folder),
            Self::Downloads => downloads(folder),
        }
    }

    fn record(self, folder: &Path) -> PathBuf {
        folder.join(match self {
            Self::Gate => "gate.holder",
            Self::Downloads => "downloads.holder",
        })
    }

    pub fn hold(self, folder: &Path, by: &str) -> io::Result<Held> {
        let file = self.open(folder)?;
        file.lock()?;
        Ok(self.held(folder, file, by))
    }

    pub fn try_hold(self, folder: &Path, by: &str) -> io::Result<Result<Held, Busy>> {
        let file = self.open(folder)?;
        if crate::try_lock(&file)? {
            return Ok(Ok(self.held(folder, file, by)));
        }
        Ok(Err(Busy {
            lock: match self {
                Self::Gate => "disk gate",
                Self::Downloads => "downloads lock",
            },
            holder: match self.holder(folder) {
                Ok(Some(by)) => by,
                Ok(None) => "an unrecorded holder".into(),
                Err(e) => format!("a holder whose record cannot be read ({e})"),
            },
        }))
    }

    fn held(self, folder: &Path, file: File, by: &str) -> Held {
        let lock = UnlockOnDrop(file);
        // The record is a diagnostic. A full disk must not stop the sweep that would free it.
        let record = self
            .publish(folder, by)
            .inspect_err(|e| eprintln!("lina-node: could not record the lock holder: {e}"))
            .ok();
        Held {
            _record: record,
            _lock: lock,
        }
    }

    /// Each holder locks a new file before renaming it into place, so a locked record always
    /// names a live holder. Release and a crash both leave it unlocked, which `holder` ignores.
    fn publish(self, folder: &Path, by: &str) -> io::Result<UnlockOnDrop> {
        let path = self.record(folder);
        let next = path.with_extension("next");
        present(fs::remove_file(&next))?;
        let file = File::create_new(&next)?;
        file.lock()?;
        let mut record = UnlockOnDrop(file);
        write!(record.0, "{by} (pid {})", process::id())?;
        fs::rename(next, path)?;
        Ok(record)
    }

    fn holder(self, folder: &Path) -> io::Result<Option<String>> {
        let Some(file) = present(File::open(self.record(folder)))? else {
            return Ok(None);
        };
        // Shared, so two contenders never mistake each other for the holder.
        match file.try_lock_shared() {
            Ok(()) => file.unlock().map(|()| None),
            Err(TryLockError::WouldBlock) => io::read_to_string(file).map(Some),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}

pub fn bytes(gib: u64) -> u64 {
    gib.saturating_mul(1 << 30)
}

pub(super) fn free(path: &Path) -> io::Result<u64> {
    let stat = rustix::fs::statvfs(path)?;
    Ok(stat.f_bavail.saturating_mul(stat.f_frsize))
}

pub(crate) fn present<T>(read: io::Result<T>) -> io::Result<Option<T>> {
    match read {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        r => r.map(Some),
    }
}

fn entries(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let Some(read) = present(fs::read_dir(folder))? else {
        return Ok(Vec::new());
    };
    read.map(|e| e.map(|e| e.path())).collect()
}

pub(super) fn size(path: &Path) -> io::Result<u64> {
    let Some(found) = present(fs::symlink_metadata(path))? else {
        return Ok(0);
    };
    if found.is_dir() {
        entries(path)?
            .iter()
            .try_fold(0, |sum, p| Ok(sum + size(p)?))
    } else {
        Ok(if found.is_file() { found.len() } else { 0 })
    }
}

/// Only allocated blocks can reduce a physical reservation. In particular
/// sparse output must not unlock space for another run.
pub(super) fn allocated(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    let mut links = HashSet::new();
    let mut stack = vec![path.to_owned()];
    let mut bytes = 0u64;
    while let Some(path) = stack.pop() {
        let Some(meta) = present(fs::symlink_metadata(&path))? else {
            continue;
        };
        if meta.nlink() > 1 && !links.insert((meta.dev(), meta.ino())) {
            continue;
        }
        bytes = bytes.saturating_add(meta.blocks().saturating_mul(512));
        if meta.is_dir() {
            for entry in present(fs::read_dir(path))?.into_iter().flatten() {
                stack.push(entry?.path());
            }
        }
    }
    Ok(bytes)
}

pub(super) fn layer_bytes(dir: &Path) -> io::Result<u64> {
    // Overlay's work/work is kernel-private. Charge only visible growth
    // against the remaining reservation. statvfs includes kernel blocks.
    Ok(allocated(&dir.join("upper"))?
        .saturating_add(allocated(&dir.join("output"))?)
        .saturating_add(allocated(&dir.join("source"))?))
}

fn locked(path: &Path) -> bool {
    // Unlock explicitly rather than on drop: a concurrent process spawn can inherit the fd across
    // fork and retain the flock, making a sweep mistake its probe for a running task (lina#2001).
    File::open(path).is_ok_and(|file| file.try_lock().map_or(true, |()| file.unlock().is_err()))
}

fn running(task: &Path) -> bool {
    locked(&task.join(LOG))
}

fn pinned(folder: &Path, names: &mut HashSet<OsString>) -> io::Result<()> {
    for pin_dir in entries(&folder.join(FETCH_PINS_DIR))? {
        if !present(fs::symlink_metadata(&pin_dir))?.is_some_and(|m| m.is_dir()) {
            continue;
        }
        if locked(&pin_dir.join(FETCH_PIN_LOCK)) {
            for entry in entries(&pin_dir)? {
                if let Some(name) = entry.file_name()
                    && name.to_str().is_some_and(|n| n.parse::<Sha256>().is_ok())
                {
                    names.insert(name.to_owned());
                }
            }
        } else {
            let _ = present(fs::remove_dir_all(&pin_dir));
        }
    }
    Ok(())
}

fn linked(path: &Path, names: &mut HashSet<OsString>) -> io::Result<()> {
    let Some(found) = present(fs::symlink_metadata(path))? else {
        return Ok(());
    };
    if found.is_symlink() {
        if let Some(target) = present(fs::read_link(path))? {
            names.extend(target.file_name().map(OsStr::to_owned));
        }
    } else if found.is_dir() {
        for p in entries(path)? {
            linked(&p, names)?;
        }
    }
    Ok(())
}

pub fn sweep(folder: &Path, limit: u64, extra: u64, partials: bool) -> io::Result<bool> {
    if !folder.try_exists()? {
        return Ok(false);
    }
    fs::create_dir_all(folder.join("tasks"))?;
    let budget = Budget::load(folder, limit, 0)?;
    Ok(budget.download(extra, partials)?.is_some())
}

pub(super) fn sweep_usage(
    folder: &Path,
    budget: impl FnOnce(u64) -> u64,
    partials: bool,
    reserved: impl Fn(&Path) -> bool,
) -> io::Result<u64> {
    let (tasks, files) = (folder.join("tasks"), folder.join("files"));
    let (mut idle, mut kept) = (Vec::new(), HashSet::new());
    for task in entries(&tasks)? {
        if reserved(&task) || running(&task) {
            linked(&task.join("work/large"), &mut kept)?;
        } else if fs::symlink_metadata(&task).is_ok_and(|m| m.is_dir()) {
            idle.push(task);
        }
    }
    pinned(folder, &mut kept)?;
    let used = size(&tasks)? + size(&files)?;
    let limit = budget(used);
    let over = |used: u64| used > limit;
    let used = drop_files(&files, &kept, partials, used, over)?;
    drop_tasks(idle, used, over)
}

fn drop_files(
    files: &Path,
    kept: &HashSet<OsString>,
    partials: bool,
    mut used: u64,
    over: impl Fn(u64) -> bool,
) -> io::Result<u64> {
    let mut held = Vec::new();
    for path in entries(files)? {
        let Some(name) = path.file_name() else {
            continue;
        };
        let fetched = name.to_str().is_some_and(|n| n.parse::<Sha256>().is_ok());
        if kept.contains(name) || !(fetched || partials) {
            continue;
        }
        if let Some(found) = present(fs::symlink_metadata(&path))?
            && found.is_file()
        {
            held.push((found.modified()?, found.len(), path));
        }
    }
    held.sort_by_key(|(modified, ..)| *modified);
    let now = SystemTime::now();
    for (modified, len, path) in held {
        if now.duration_since(modified).is_ok_and(|d| d > UNUSED) || over(used) {
            present(fs::remove_file(&path))?;
            used = used.saturating_sub(len);
        }
    }
    Ok(used)
}

fn drop_tasks(tasks: Vec<PathBuf>, mut used: u64, over: impl Fn(u64) -> bool) -> io::Result<u64> {
    let mut held = Vec::new();
    for task in tasks {
        let log = present(fs::metadata(task.join(LOG)))?;
        held.push((log.map(|l| l.modified()).transpose()?, task));
    }
    held.sort();
    for (_, task) in held {
        if !over(used) {
            break;
        }
        let log = present(File::open(task.join(LOG)))?;
        if log.as_ref().is_some_and(|l| l.try_lock().is_err()) {
            continue;
        }
        let len = size(&task)?;
        match present(fs::remove_dir_all(&task)) {
            Ok(_) => used = used.saturating_sub(len),
            Err(e) => eprintln!("lina-node: could not remove {}: {e}", task.display()),
        }
    }
    Ok(used)
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::thread;

    use uuid::Uuid;

    use super::*;
    use crate::folder::Folder;
    use crate::test_support::{TempDir, write};

    fn aged(root: &Path, at: &str, len: usize, days: u64) -> PathBuf {
        let p = root.join(at);
        write(&p, vec![0; len]);
        File::open(&p).unwrap().set_modified(SystemTime::now() - Duration::from_secs(days * 86400)).unwrap();
        p
    }
    fn fetched(root: &Path, d: char, days: u64) -> PathBuf { aged(root, &format!("files/{}", d.to_string().repeat(64)), 100, days) }
    fn task(root: &Path, name: &str, days: u64) -> PathBuf {
        aged(root, &format!("tasks/{name}/log.txt"), 0, days);
        aged(root, &format!("tasks/{name}/work/made"), 100, days);
        root.join("tasks").join(name)
    }

    #[test]
    fn contention_names_the_live_holder_and_never_a_past_one() {
        let temp = TempDir::new("lock-holder");
        let root = temp.path();
        for (lock, name) in [(Lock::Gate, "disk gate"), (Lock::Downloads, "downloads lock")] {
            let busy = || lock.try_hold(root, "contender").unwrap().err().unwrap().to_string();
            for by in ["first", "second"] {
                let _held = lock.hold(root, by).unwrap();
                let expected = format!("lock contention: the {name} is held by {by} (pid {})", process::id());
                assert_eq!([busy(), busy()], [expected.clone(), expected]);
            }
            // Release and a crash both leave the last record behind, unlocked.
            assert!(lock.record(root).exists());
            let unrecorded = lock.open(root).unwrap();
            unrecorded.lock().unwrap();
            assert_eq!(busy(), format!("lock contention: the {name} is held by an unrecorded holder"));
        }
    }

    #[test]
    fn managed_budget_cannot_grant_more_than_the_volume_has() {
        let temp = TempDir::new("volume");
        let root = temp.path();
        gate(root).unwrap();
        assert!(!sweep(root, u64::MAX, u64::MAX, true).unwrap());
        assert!(sweep(root, u64::MAX, 1, true).unwrap());
    }

    #[test]
    fn unavailable_work_volume_stops_admission_until_it_returns() {
        let temp = TempDir::new("missing-volume");
        let root = temp.path().join("node");
        assert!(!sweep(&root, u64::MAX, 0, false).unwrap());
        gate(&root).unwrap();
        assert!(sweep(&root, u64::MAX, 0, false).unwrap());
    }

    #[test]
    fn sweep_evicts_lru_files_then_tasks_and_respects_unused_and_running_locks() {
        let (t1, t2, t3) = (TempDir::new("d1"), TempDir::new("d2"), TempDir::new("d3"));
        let (r1, r2, r3) = (t1.path(), t2.path(), t3.path());
        let (newer, older) = (fetched(r1, 'a', 1), fetched(r1, 'b', 2));
        let (recent, stale) = (task(r1, "recent", 3), task(r1, "stale", 9));
        let silent = task(r1, "silent", 0);
        fs::remove_file(silent.join("log.txt")).unwrap();
        let p1 = [&older, &newer, &silent, &stale, &recent];
        for (lim, extra, exp) in [
            (500, 0, [true; 5]),
            (500, 100, [false, true, true, true, true]),
            (300, 0, [false, false, true, true, true]),
            (200, 0, [false, false, false, true, true]),
            (100, 0, [false, false, false, false, true]),
        ] {
            assert!(sweep(r1, lim, extra, true).unwrap() && p1.map(|p| p.exists()) == exp);
        }

        let (old, young) = (fetched(r2, 'a', 31), fetched(r2, 'b', 29));
        let aband = aged(r2, &format!("files/.{}.7", "c".repeat(64)), 100, 31);
        let cut = aged(r2, &format!("files/.{}.8", "d".repeat(64)), 100, 0);
        let p2 = [&old, &young, &aband, &cut];
        for (lim, partials, fits, exp) in [
            (u64::MAX, false, true, [false, true, true, true]),
            (u64::MAX, true, true, [false, true, false, true]),
            (50, false, false, [false, false, false, true]),
            (50, true, true, [false, false, false, false]),
        ] {
            assert!(sweep(r2, lim, 0, partials).unwrap() == fits && p2.map(|p| p.exists()) == exp);
        }

        let (linked, other) = (fetched(r3, 'a', 40), fetched(r3, 'b', 1));
        let running = task(r3, "running", 9);
        fs::create_dir_all(running.join("work/large/sub")).unwrap();
        symlink(&linked, running.join("work/large/sub/clip.mp4")).unwrap();
        let lock = File::open(running.join(LOG)).unwrap();
        lock.lock().unwrap();
        assert!(!sweep(r3, 150, 0, true).unwrap());
        assert!(running.join("work/made").exists() && linked.exists() && !other.exists());
        assert!(sweep(r3, 200, 0, true).unwrap());
        lock.unlock().unwrap();
        assert!(sweep(r3, 200, 0, true).unwrap() && !linked.exists() && running.exists());
    }

    #[test]
    fn concurrent_open_and_process_spawns_preserve_running_tasks() {
        let temp = TempDir::new("disk-start");
        let (root, id) = (temp.path(), Uuid::nil());
        let dir = task(root, &id.to_string(), 9);
        let (held, log) = (gate(root).unwrap(), File::open(dir.join(LOG)).unwrap());
        held.lock().unwrap();
        log.lock().unwrap();
        let (done, opened) = mpsc::channel();
        let folder = root.to_path_buf();
        let opener = thread::spawn(move || done.send(Folder::open(&folder, id)).unwrap());
        assert!(matches!(opened.recv_timeout(Duration::from_millis(100)), Err(RecvTimeoutError::Timeout)));
        fs::remove_dir_all(&dir).unwrap();
        log.unlock().unwrap();
        held.unlock().unwrap();
        let _open = opened.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        opener.join().unwrap();
        aged(root, &format!("tasks/{id}/work/made"), 100, 0);
        assert!(!sweep(root, 0, 0, true).unwrap() && dir.join("work/made").exists());

        let stop = Arc::new(AtomicBool::new(false));
        let starting: Vec<_> = (0..8).map(|_| {
            let s = Arc::clone(&stop);
            thread::spawn(move || while !s.load(Ordering::Relaxed) { process::Command::new("true").status().unwrap(); })
        }).collect();
        let wrong = (0..200).filter(|_| {
            let t = TempDir::new("disk-race");
            let (recent, stale) = (task(t.path(), "recent", 3), task(t.path(), "stale", 9));
            assert!(sweep(t.path(), 100, 0, true).unwrap());
            stale.exists() || !recent.exists()
        }).count();
        stop.store(true, Ordering::Relaxed);
        starting.into_iter().for_each(|t| t.join().unwrap());
        assert_eq!(wrong, 0, "the newer folder went in {wrong} of 200 sweeps");
    }
}
