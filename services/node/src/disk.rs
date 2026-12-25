//! Disk limit over tasks/ and files/ (docs/core/nodes.md). Run loop and
//! `lina-node fetch` share `sweep`, which may run concurrently so missing entries count as gone.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{Duration, SystemTime};

use lina_core::large_files::Sha256;
use rustix::io::Errno;
use uuid::Uuid;

use crate::folder::{Dir, LOG};
use crate::journals::JOURNALS;
use crate::seal::SEALS;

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
        Ok(self.held(folder, file, by, |_| {}))
    }

    pub fn try_hold(self, folder: &Path, by: &str) -> io::Result<Result<Held, Busy>> {
        let file = self.open(folder)?;
        if crate::try_lock(&file)? {
            return Ok(Ok(self.held(folder, file, by, |_| {})));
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

    /// Calls `made` with the new name file before that is locked, so that a test can lock it first.
    fn held(self, folder: &Path, file: File, by: &str, made: impl FnOnce(&Path)) -> Held {
        let lock = UnlockOnDrop(file);
        // The record is a diagnostic. A full disk must not stop the sweep that would free it.
        let record = self
            .publish(folder, by, made)
            .inspect_err(|e| eprintln!("lina-node: could not record the lock holder: {e}"))
            .ok();
        Held {
            _record: record,
            _lock: lock,
        }
    }

    /// Each holder locks a new file before renaming it into place. Release and a crash both leave it
    /// unlocked, which `holder` ignores. Only if another process locks an old record can it name a past holder.
    fn publish(
        self,
        folder: &Path,
        by: &str,
        made: impl FnOnce(&Path),
    ) -> io::Result<UnlockOnDrop> {
        let path = self.record(folder);
        let next = path.with_extension("next");
        present(fs::remove_file(&next))?;
        let file = File::create_new(&next)?;
        made(&next);
        // Any process of this user can lock the new file first. The disk lock is held, so never wait here.
        file.try_lock()?;
        let mut record = UnlockOnDrop(file);
        write!(record.0, "{by} (pid {})", process::id())?;
        fs::rename(next, path)?;
        Ok(record)
    }

    fn holder(self, folder: &Path) -> io::Result<Option<String>> {
        // A run the node does not confine could put a link or a pipe here: neither may be followed or waited for.
        let name = self.record(Path::new(""));
        let Some(file) = Dir::open(folder, "")?.regular(name)? else {
            return Ok(None);
        };
        // Shared, so two contenders never mistake each other for the holder.
        match file.try_lock_shared() {
            Ok(()) => file.unlock().map(|()| None),
            Err(TryLockError::WouldBlock) => {
                io::read_to_string(io::Read::take(file, 256)).map(Some)
            }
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

/// Whether the node cannot look into a folder for a reason a run can make: it took the rights away, nested folders
/// deeper than a path can be long, or put a file or a link to itself in a folder's place. That must not stop the node.
/// Any other error is the machine's.
pub(super) fn shut(error: &io::Error) -> bool {
    matches!(
        Errno::from_io_error(error),
        Some(Errno::ACCESS | Errno::PERM | Errno::NAMETOOLONG | Errno::NOTDIR | Errno::LOOP)
    )
}

pub(super) fn size(path: &Path) -> io::Result<u64> {
    let Some(found) = present(fs::symlink_metadata(path))? else {
        return Ok(0);
    };
    if found.is_dir() {
        // What is in a shut folder counts only as space that is not free.
        let inside = match entries(path) {
            Err(e) if shut(&e) => return Ok(0),
            inside => inside?,
        };
        inside.iter().try_fold(0, |sum, p| match size(p) {
            Err(e) if shut(&e) => Ok(sum),
            size => Ok(sum + size?),
        })
    } else {
        Ok(if found.is_file() { found.len() } else { 0 })
    }
}

/// What the clones that git still makes in the node's folder take there, for one task or for all. A clone on another
/// file system than `tasks` takes nothing of what is counted here; the checkout watches that disk itself.
fn clones(folder: &Path, task: Option<&str>) -> io::Result<u64> {
    let seals = folder.join(SEALS);
    let Some(found) = present(fs::metadata(&seals))? else {
        return Ok(0);
    };
    if found.dev() != fs::metadata(folder.join("tasks"))?.dev() {
        return Ok(0);
    }
    entries(&seals)?
        .iter()
        .filter(|seal| {
            let name = seal.file_name().and_then(OsStr::to_str);
            name.and_then(|name| name.split_once('.'))
                .is_some_and(|(of, _)| task.is_none_or(|task| task == of))
        })
        .try_fold(0, |sum, seal| Ok(sum + size(seal)?))
}

/// The size of a task's folder with its journals and the clone that is still made for it.
pub(super) fn task_size(folder: &Path, task: Uuid) -> io::Result<u64> {
    let task = task.to_string();
    let own = size(&folder.join("tasks").join(&task))? + size(&folder.join(JOURNALS).join(&task))?;
    Ok(own + clones(folder, Some(&task))?)
}

/// Only allocated blocks can reduce a physical reservation. In particular
/// sparse output must not unlock space for another run.
pub(super) fn allocated(path: &Path) -> io::Result<u64> {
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

fn locked(file: &File) -> bool {
    // Unlock explicitly rather than on drop: a concurrent process spawn can inherit the fd across
    // fork and retain the flock, making a sweep mistake its probe for a running task (lina#2001).
    file.try_lock().map_or(true, |()| file.unlock().is_err())
}

/// The folder of a task, or `None` when a link or anything else is there.
fn opened(task: &Path) -> io::Result<Option<Dir>> {
    let (Some(tasks), Some(name)) = (task.parent(), task.file_name()) else {
        return Ok(None);
    };
    Dir::open(tasks, "")?.folder(name)
}

/// The log of a task. A run can put anything at its name: what is not a plain file of its own counts as no log.
pub(super) fn log(folder: &Dir) -> Option<File> {
    folder.own(LOG).ok().flatten()
}

/// Whether a run holds the task. The lock on the folder tells, whatever the run did to its log. The log is asked too,
/// because a node from before the lock on the folder locks only that. A folder that cannot be opened is kept.
fn running(task: &Path) -> bool {
    let held = || -> io::Result<bool> {
        let Some(folder) = opened(task)? else {
            return Ok(false);
        };
        Ok(locked(&folder.file()?) || log(&folder).is_some_and(|log| locked(&log)))
    };
    held().unwrap_or(true)
}

fn pinned(folder: &Path, names: &mut HashSet<OsString>) -> io::Result<()> {
    for pin_dir in entries(&folder.join(FETCH_PINS_DIR))? {
        if !present(fs::symlink_metadata(&pin_dir))?.is_some_and(|m| m.is_dir()) {
            continue;
        }
        if File::open(pin_dir.join(FETCH_PIN_LOCK)).is_ok_and(|lock| locked(&lock)) {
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
    let journals = Dir::open(folder, "")?.folder(JOURNALS)?;
    if let Some(journals) = &journals {
        drop_left(journals, &tasks)?;
    }
    let (mut idle, mut kept) = (Vec::new(), HashSet::new());
    for task in entries(&tasks)? {
        if reserved(&task) || running(&task) {
            match linked(&task.join("work/large"), &mut kept) {
                Err(e) if shut(&e) => {
                    eprintln!("lina-node: could not look into {}: {e}", task.display());
                }
                looked => looked?,
            }
        } else if fs::symlink_metadata(&task).is_ok_and(|m| m.is_dir()) {
            idle.push(task);
        }
    }
    pinned(folder, &mut kept)?;
    let used =
        size(&tasks)? + size(&folder.join(JOURNALS))? + size(&files)? + clones(folder, None)?;
    let limit = budget(used);
    let over = |used: u64| used > limit;
    let used = drop_files(&files, &kept, partials, used, over)?;
    drop_tasks(idle, journals.as_ref(), used, over)
}

/// A run can make a folder of any name in `tasks/`, also of one that stands for something else beside the journals.
fn is_task(name: &OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| Uuid::parse_str(name).is_ok())
}

/// Whether a run holds the journals of `task`. This tells also when a run moved the task's folder away. What cannot be
/// opened is kept.
fn journals_held(journals: &Dir, task: &OsStr) -> bool {
    let held = || -> io::Result<bool> {
        Ok(match journals.folder(task)? {
            Some(own) => locked(&own.file()?),
            None => false,
        })
    };
    held().unwrap_or(true)
}

/// Removes the journals of each task whose folder is gone, unless a run still holds them.
fn drop_left(journals: &Dir, tasks: &Path) -> io::Result<()> {
    let tasks = Dir::open(tasks, "")?;
    for task in journals.names()? {
        if is_task(&task)
            && tasks.folder(&task).is_ok_and(|task| task.is_none())
            && !journals_held(journals, &task)
            && let Err(e) = journals.remove(&task)
        {
            eprintln!("lina-node: could not remove the journals of task {task:?}: {e}");
        }
    }
    Ok(())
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

/// Removes idle tasks, each with its folder in `journals`, until the rest fits.
fn drop_tasks(
    tasks: Vec<PathBuf>,
    journals: Option<&Dir>,
    mut used: u64,
    over: impl Fn(u64) -> bool,
) -> io::Result<u64> {
    let mut held = Vec::new();
    for task in tasks {
        // A task without a log goes first. That is safe: a live run is told by its lock, not by its log.
        let log = opened(&task).ok().flatten().and_then(|f| log(&f));
        let ended = log.and_then(|log| log.metadata().ok()?.modified().ok());
        held.push((ended, task));
    }
    held.sort();
    for (_, task) in held {
        if !over(used) {
            break;
        }
        let own = journals.zip(task.file_name().filter(|name| is_task(name)));
        if running(&task) || own.is_some_and(|(journals, name)| journals_held(journals, name)) {
            continue;
        }
        let len = size(&task)?;
        if let Err(e) = present(fs::remove_dir_all(&task)) {
            eprintln!("lina-node: could not remove {}: {e}", task.display());
            continue;
        }
        used = used.saturating_sub(len);
        if let Some((journals, name)) = own {
            let len = size(&journals.path()?.join(name))?;
            match journals.remove(name) {
                Ok(()) => used = used.saturating_sub(len),
                Err(e) => {
                    eprintln!("lina-node: could not remove the journals of task {name:?}: {e}");
                }
            }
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

    use super::*;
    use crate::folder::Folder;
    use crate::test_support::{TempDir, freed, write};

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
            assert!(lock.hold(root, &"x".repeat(9000)).is_ok_and(|_held| busy().len() < 400), "a record is read without a limit");
            // Release and a crash both leave the last record behind, unlocked.
            assert!(lock.record(root).exists());
            let unrecorded = lock.open(root).unwrap();
            unrecorded.lock().unwrap();
            assert_eq!(busy(), format!("lock contention: the {name} is held by an unrecorded holder"));
        }
    }

    #[test]
    fn a_link_in_place_of_a_holders_record_is_not_followed() {
        let temp = TempDir::new("lock-holder-link");
        let (root, other) = (temp.path(), temp.path().join("other"));
        write(&other, "words of another file");
        let used = UnlockOnDrop(File::open(&other).unwrap());
        used.0.lock().unwrap();
        for (lock, name) in [(Lock::Gate, "disk gate"), (Lock::Downloads, "downloads lock")] {
            let busy = || lock.try_hold(root, "contender").unwrap().err().unwrap().to_string();
            let held = lock.hold(root, "first").unwrap();
            fs::remove_file(lock.record(root)).unwrap();
            symlink(&other, lock.record(root)).unwrap();
            assert_eq!(busy(), format!("lock contention: the {name} is held by an unrecorded holder"), "the link was followed");
            drop(held);
            let _held = lock.hold(root, "second").unwrap();
            assert_eq!(busy(), format!("lock contention: the {name} is held by second (pid {})", process::id()));
        }
        assert_eq!(fs::read_to_string(&other).unwrap(), "words of another file", "a record was written where the link leads");
    }

    #[test]
    fn a_name_file_locked_by_another_does_not_make_the_holder_wait() {
        let temp = TempDir::new("lock-holder-waits");
        let root = temp.path();
        for (lock, name) in [(Lock::Gate, "disk gate"), (Lock::Downloads, "downloads lock")] {
            let busy = || lock.try_hold(root, "contender").unwrap().err().unwrap().to_string();
            let folder = root.to_owned();
            let file = lock.open(root).unwrap();
            file.lock().unwrap();
            let (locked, other) = mpsc::channel();
            let (taken, held) = mpsc::channel();
            thread::spawn(move || {
                // Another open file locks the new name file before its maker can.
                let made = |next: &Path| {
                    let other = File::open(next).unwrap();
                    other.lock_shared().unwrap();
                    locked.send(other).unwrap();
                };
                let _ = taken.send(lock.held(&folder, file, "first", made));
            });
            let bound = Duration::from_secs(10);
            let _other = other.recv_timeout(bound).expect("set-up: no name file was made");
            let held = held.recv_timeout(bound).expect("the holder waited for the lock on its name file");
            assert_eq!(busy(), format!("lock contention: the {name} is held by an unrecorded holder"));
            drop(held);
            let _held = lock.hold(root, "second").unwrap();
            assert_eq!(busy(), format!("lock contention: the {name} is held by second (pid {})", process::id()));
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

    /// What a sweep gives, or `None` when it still waits at `pipe` after 10 seconds. It is let go then, so that it ends.
    fn swept(root: &Path, limit: u64, pipe: &Path) -> Option<io::Result<bool>> {
        let (done, ended) = mpsc::channel();
        let folder = root.to_path_buf();
        let sweeping = thread::spawn(move || done.send(sweep(&folder, limit, 0, true)).unwrap());
        let swept = ended.recv_timeout(Duration::from_secs(10)).ok();
        let _writer = swept.is_none().then(|| File::options().read(true).write(true).open(pipe).unwrap());
        sweeping.join().unwrap();
        swept
    }

    #[test]
    fn a_pipe_in_place_of_a_log_does_not_stop_the_sweep() {
        for linked in [false, true] {
            let temp = TempDir::new("log-pipe");
            let root = temp.path();
            let (bad, idle) = (task(root, "bad", 3), task(root, "idle", 9));
            let log = bad.join(LOG);
            fs::remove_file(&log).unwrap();
            let pipe = if linked { root.join("pipe") } else { log.clone() };
            assert!(process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
            if linked { symlink(&pipe, &log).unwrap(); }
            let swept = swept(root, 100, &pipe);
            assert!(swept.is_some(), "the sweep waits at a pipe without an end, linked: {linked}");
            assert!(swept.unwrap().unwrap() && !bad.exists() && idle.exists(), "linked: {linked}");
        }
    }

    #[test]
    fn a_log_that_links_to_itself_does_not_fail_the_sweep() {
        let temp = TempDir::new("log-loop");
        let root = temp.path();
        let (bad, idle) = (task(root, "bad", 3), task(root, "idle", 9));
        fs::remove_file(bad.join(LOG)).unwrap();
        symlink(LOG, bad.join(LOG)).unwrap();
        let swept = sweep(root, u64::MAX, 0, true);
        assert!(matches!(swept, Ok(true)), "one task's log fails the sweep: {swept:?}");
        assert!(sweep(root, 100, 0, true).unwrap() && !bad.exists() && idle.exists());
    }

    #[test]
    fn a_lock_on_a_file_outside_keeps_no_task_whose_log_links_there() {
        let temp = TempDir::new("log-outside");
        let root = temp.path();
        let (outside, bad) = (root.join("outside"), task(root, "bad", 3));
        fs::write(&outside, "keep").unwrap();
        fs::remove_file(bad.join(LOG)).unwrap();
        symlink(&outside, bad.join(LOG)).unwrap();
        let lock = File::open(&outside).unwrap();
        lock.lock().unwrap();
        assert!(sweep(root, 0, 0, true).unwrap() && !bad.exists(), "the sweep asks a file outside for the task's lock");
        assert_eq!(fs::read(&outside).unwrap(), b"keep");
    }

    #[test]
    fn a_live_run_keeps_its_folder_whatever_a_tool_does_to_its_log() {
        for left in ["nothing", "another file", "a link"] {
            let temp = TempDir::new("log-live");
            let root = temp.path();
            let live = Folder::open(root, Uuid::nil()).unwrap();
            let (made, log, held) = (live.work.join("made"), live.root.join(LOG), live.root.clone());
            write(&made, "made");
            fs::remove_file(&log).unwrap();
            match left {
                "another file" => fs::write(&log, "").unwrap(),
                "a link" => symlink("/dev/null", &log).unwrap(),
                _ => {}
            }
            sweep(root, 0, 0, true).unwrap();
            assert!(made.exists(), "the sweep removed the folder of a live run that left {left} at its log's name");
            drop(live);
            assert!(freed(&held), "the task stays locked after the run: {left}");
            assert!(sweep(root, 0, 0, true).unwrap() && !made.exists(), "the folder stays after the run: {left}");
        }
    }

    #[test]
    fn a_folder_without_rights_in_one_task_does_not_fail_the_sweep() {
        use std::os::unix::fs::PermissionsExt as _;
        for (shut, live) in [("work/shut", false), ("work/large", true)] {
            let temp = TempDir::new("shut");
            let root = temp.path();
            let (id, idle) = (Uuid::nil(), task(root, "idle", 9));
            let shut = task(root, &id.to_string(), 3).join(shut);
            fs::create_dir(&shut).unwrap();
            let run = live.then(|| Folder::open(root, id).unwrap());
            let rights = |mode| fs::set_permissions(&shut, fs::Permissions::from_mode(mode)).unwrap();
            rights(0o000);
            let swept = sweep(root, 150, 0, true);
            rights(0o700);
            assert!(matches!(swept, Ok(true)), "one folder fails the sweep, live: {live}: {swept:?}");
            assert!(shut.exists() && !idle.exists(), "live: {live}");
            drop(run);
        }
    }

    #[test]
    fn folders_nested_past_the_length_of_a_path_in_one_task_do_not_fail_the_sweep() {
        for (at, live) in [("work", false), ("work/large", true)] {
            let temp = TempDir::new("nested");
            let root = temp.path();
            let (id, idle) = (Uuid::nil(), task(root, "idle", 9));
            let nested = task(root, &id.to_string(), 3).join(at);
            fs::create_dir_all(&nested).unwrap();
            let mut dir = Dir::open(&nested, "").unwrap();
            for _ in 0..25 { dir = dir.sub("n".repeat(200)).unwrap(); }
            let run = live.then(|| Folder::open(root, id).unwrap());
            let swept = sweep(root, 150, 0, true);
            assert!(matches!(swept, Ok(true)), "one task fails the sweep, live: {live}: {swept:?}");
            assert!(nested.exists() && !idle.exists(), "live: {live}");
            drop(run);
        }
    }

    #[test]
    fn what_a_live_run_puts_in_place_of_its_work_folder_does_not_fail_the_sweep() {
        for left in ["a file", "a link to itself"] {
            let temp = TempDir::new("work-replaced");
            let (root, idle) = (temp.path(), task(temp.path(), "idle", 9));
            let live = Folder::open(root, Uuid::nil()).unwrap();
            if left == "a file" { write(&live.work, ""); } else { symlink("work", &live.work).unwrap(); }
            let swept = sweep(root, 50, 0, true);
            assert!(matches!(swept, Ok(true)), "one task fails the sweep with {left} at work: {swept:?}");
            assert!(live.root.exists() && !idle.exists(), "{left}");
        }
    }

    #[test]
    fn the_journals_of_a_task_count_toward_the_limit_and_go_with_its_folder() {
        let temp = TempDir::new("disk-journals");
        let root = temp.path();
        let [recent, stale] = [Uuid::new_v4(), Uuid::new_v4()];
        let journal = |task: Uuid| root.join(format!("journals/{task}/run.jsonl"));
        for (id, days) in [(recent, 3), (stale, 9)] {
            task(root, &id.to_string(), days);
            aged(root, &format!("journals/{id}/run.jsonl"), 100, days);
        }
        assert_eq!(task_size(root, recent).unwrap(), 200, "the journals do not count toward their task");
        assert!(sweep(root, 400, 0, true).unwrap());
        assert!(journal(stale).exists(), "a journal went while there was room");
        assert!(sweep(root, 200, 0, true).unwrap());
        let left = [recent, stale].map(|id| (root.join(format!("tasks/{id}")).exists(), journal(id).exists()));
        assert_eq!(left, [(true, true), (false, false)], "tasks with their journals: the recent and the stale one");
        assert!(!root.join(format!("journals/{stale}")).exists());
    }

    #[test]
    fn journals_go_at_the_next_sweep_when_the_folder_of_their_task_is_gone_and_no_run_holds_them() {
        let temp = TempDir::new("disk-journals-left");
        let (root, id) = (temp.path(), Uuid::new_v4());
        let live = Folder::open(root, id).unwrap();
        let journal = aged(root, &format!("journals/{id}/run.jsonl"), 100, 0);
        fs::rename(&live.root, root.join("tasks/elsewhere")).unwrap();
        assert!(sweep(root, u64::MAX, 0, true).unwrap());
        assert!(journal.exists(), "the sweep removed the journal of a live run");
        drop(live);
        assert!(freed(journal.parent().unwrap()));
        assert!(sweep(root, u64::MAX, 0, true).unwrap());
        assert!(!journal.exists(), "a journal stays without its task");
    }

    #[test]
    fn a_live_run_keeps_its_journal_when_another_folder_stands_in_place_of_its_task() {
        let temp = TempDir::new("disk-journals-swapped");
        let (root, id) = (temp.path(), Uuid::new_v4());
        let live = Folder::open(root, id).unwrap();
        let journal = aged(root, &format!("journals/{id}/run.jsonl"), 100, 0);
        fs::rename(&live.root, root.join("tasks/elsewhere")).unwrap();
        task(root, &id.to_string(), 9);
        sweep(root, 0, 0, true).unwrap();
        assert!(journal.exists(), "the sweep removed the journal of a live run");
        drop(live);
        assert!(freed(journal.parent().unwrap()));
        assert!(sweep(root, 0, 0, true).unwrap());
        assert!(!journal.exists() && !root.join(format!("tasks/{id}")).exists(), "the task stays after the run");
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
