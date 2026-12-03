//! The disk limit of the runner's folder, over tasks/ and files/ together (docs/design/storage-by-address.md, "A work
//! machine's local copy"). The run loop and `lina-runner fetch` measure and drop with the one [`sweep`], and may do so
//! at the same time, so what is already gone counts as dropped.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::folder::LOG;

/// A fetched file that no run linked for this long is dropped whatever the disk holds: the forgetting rule's time.
const UNUSED: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Debug, thiserror::Error)]
#[error("the disk limit of {0} GiB is reached, raise --disk")]
pub struct Full(pub u64);

/// Held by whoever measures and drops, and by a fetch from its check of files/ until its link is made: a sweep never
/// drops a file a fetch is linking, and downloads come one at a time, so each counts only its own incoming bytes.
/// It is the lock of tasks/ itself, so the folder gains no file.
pub fn gate(folder: &Path) -> io::Result<File> {
    let tasks = folder.join("tasks");
    fs::create_dir_all(&tasks)?;
    File::open(tasks)
}

/// Blocks until no one holds the [`gate`]. A run calls it after it locked its log.txt: a sweep that may have seen the
/// task idle, and so kept nothing it links, has ended by then, and every later sweep sees it running.
pub fn wait(folder: &Path) -> io::Result<()> {
    gate(folder)?.lock()
}

/// The bytes of a `--disk` of this many GiB.
pub fn bytes(gib: u64) -> u64 {
    gib.saturating_mul(1 << 30)
}

/// What was read, or None when it is not there.
fn present<T>(read: io::Result<T>) -> io::Result<Option<T>> {
    match read {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        read => read.map(Some),
    }
}

fn entries(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let Some(read) = present(fs::read_dir(folder))? else {
        return Ok(Vec::new());
    };
    read.map(|entry| entry.map(|entry| entry.path())).collect()
}

/// The bytes of every regular file at or under `path`, by apparent length, with no link followed.
fn size(path: &Path) -> io::Result<u64> {
    let Some(found) = present(fs::symlink_metadata(path))? else {
        return Ok(0);
    };
    if found.is_dir() {
        entries(path)?
            .iter()
            .try_fold(0, |sum, path| Ok(sum + size(path)?))
    } else if found.is_file() {
        Ok(found.len())
    } else {
        Ok(0)
    }
}

/// Whether a run is driven in this task folder: its process holds the lock on log.txt.
fn running(task: &Path) -> bool {
    File::open(task.join(LOG)).is_ok_and(|log| log.try_lock().is_err())
}

/// The names the links at or under `path` point to.
fn linked(path: &Path, names: &mut HashSet<OsString>) -> io::Result<()> {
    let Some(found) = present(fs::symlink_metadata(path))? else {
        return Ok(());
    };
    if found.is_symlink() {
        if let Some(target) = present(fs::read_link(path))? {
            names.extend(target.file_name().map(OsStr::to_owned));
        }
    } else if found.is_dir() {
        for path in entries(path)? {
            linked(&path, names)?;
        }
    }
    Ok(())
}

/// Under the [`gate`]. Drops, in the design's order, until the folder holds `limit` bytes or less with `extra` still to come. A running
/// task's folder and the files it linked are never dropped; false when no room is left beside them.
pub fn sweep(folder: &Path, limit: u64, extra: u64) -> io::Result<bool> {
    let (tasks, files) = (folder.join("tasks"), folder.join("files"));
    let mut idle = Vec::new();
    let mut kept = HashSet::new();
    for task in entries(&tasks)? {
        if running(&task) {
            linked(&task.join("work/large"), &mut kept)?;
        } else if fs::symlink_metadata(&task).is_ok_and(|found| found.is_dir()) {
            idle.push(task);
        }
    }
    let over = |used: u64| used.saturating_add(extra) > limit;
    let used = size(&tasks)? + size(&files)?;
    let used = drop_files(&files, &kept, used, over)?;
    let used = drop_tasks(idle, used, over)?;
    Ok(!over(used))
}

/// Drops what files/ holds unused for UNUSED, and while over, fetched and partial files, least recently used first:
/// they cost only a fetch to get back. Returns the bytes still used.
fn drop_files(
    files: &Path,
    kept: &HashSet<OsString>,
    mut used: u64,
    over: impl Fn(u64) -> bool,
) -> io::Result<u64> {
    let mut held = Vec::new();
    for path in entries(files)? {
        if path.file_name().is_some_and(|name| kept.contains(name)) {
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
        let unused = now
            .duration_since(modified)
            .is_ok_and(|unused| unused > UNUSED);
        // A partial file goes too: under the gate no fetch is writing one, so it is left by a fetch that was cut off.
        if unused || over(used) {
            present(fs::remove_file(&path))?;
            used = used.saturating_sub(len);
        }
    }
    Ok(used)
}

/// While over, removes task folders that are not running, the one whose log.txt was written longest ago first, and one
/// with no log.txt before them all. Returns the bytes still used.
fn drop_tasks(tasks: Vec<PathBuf>, mut used: u64, over: impl Fn(u64) -> bool) -> io::Result<u64> {
    let mut held = Vec::new();
    for task in tasks {
        let log = present(fs::metadata(task.join(LOG)))?;
        held.push((log.map(|log| log.modified()).transpose()?, task));
    }
    held.sort();
    for (_, task) in held {
        if !over(used) {
            break;
        }
        // Locked while the folder goes: a run may have started in it since it was seen idle.
        let log = present(File::open(task.join(LOG)))?;
        if log.as_ref().is_some_and(|log| log.try_lock().is_err()) {
            continue;
        }
        let len = size(&task)?;
        match present(fs::remove_dir_all(&task)) {
            Ok(_) => used = used.saturating_sub(len),
            // One folder that cannot go keeps no other from going.
            Err(error) => eprintln!("lina-runner: could not remove {}: {error}", task.display()),
        }
    }
    Ok(used)
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::os::unix::fs::symlink;
    use std::process;
    use std::sync::mpsc::{self, RecvTimeoutError};
    use std::thread;

    use super::*;

    /// A runner's folder of the test's own, removed when dropped.
    struct Machine(PathBuf);

    impl Machine {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("lina-runner-disk-{name}-{}", process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(path.join("files")).unwrap();
            Self(path)
        }

        /// A file of `len` bytes, last modified `days` ago.
        fn file(&self, at: &str, len: usize, days: u64) -> PathBuf {
            let path = self.0.join(at);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, vec![0; len]).unwrap();
            let then = SystemTime::now() - Duration::from_secs(days * 24 * 60 * 60);
            File::open(&path).unwrap().set_modified(then).unwrap();
            path
        }

        /// A fetched file of 100 bytes, named by the sha256 of `digit`s.
        fn fetched(&self, digit: char, days: u64) -> PathBuf {
            let sha256 = digit.to_string().repeat(64);
            self.file(&format!("files/{sha256}"), 100, days)
        }

        /// A task folder of 100 bytes whose log.txt was written `days` ago.
        fn task(&self, name: &str, days: u64) -> PathBuf {
            self.file(&format!("tasks/{name}/log.txt"), 0, days);
            self.file(&format!("tasks/{name}/work/made"), 100, days);
            self.0.join("tasks").join(name)
        }
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_wait_returns_only_once_the_gate_is_released() {
        let machine = Machine::new("wait");
        let held = gate(&machine.0).unwrap();
        held.lock().unwrap();
        let (done, returned) = mpsc::channel();
        let folder = machine.0.clone();
        let waiter = thread::spawn(move || done.send(wait(&folder)).unwrap());

        let short = Duration::from_millis(100);
        let early = returned.recv_timeout(short);
        assert!(matches!(early, Err(RecvTimeoutError::Timeout)));
        // Not by a drop: a git that another test is starting may hold a copy of the handle for a moment.
        held.unlock().unwrap();
        let late = returned.recv_timeout(Duration::from_secs(10));
        late.unwrap().unwrap();
        waiter.join().unwrap();
    }

    #[test]
    fn files_go_before_task_folders_and_the_least_recently_used_first() {
        let machine = Machine::new("order");
        let (newer, older) = (machine.fetched('a', 1), machine.fetched('b', 2));
        let (recent, stale) = (machine.task("recent", 3), machine.task("stale", 9));
        let silent = machine.task("silent", 0);
        fs::remove_file(silent.join("log.txt")).unwrap();
        let left = || [&older, &newer, &silent, &stale, &recent].map(|path| path.exists());

        assert!(sweep(&machine.0, 500, 0).unwrap());
        assert_eq!(left(), [true; 5]);
        assert!(sweep(&machine.0, 500, 100).unwrap());
        assert_eq!(left(), [false, true, true, true, true]);
        assert!(sweep(&machine.0, 300, 0).unwrap());
        assert_eq!(left(), [false, false, true, true, true]);
        assert!(sweep(&machine.0, 200, 0).unwrap());
        assert_eq!(left(), [false, false, false, true, true]);
        assert!(sweep(&machine.0, 100, 0).unwrap());
        assert_eq!(left(), [false, false, false, false, true]);
    }

    #[test]
    fn a_running_task_and_the_files_it_linked_stay_even_when_they_leave_no_room() {
        let machine = Machine::new("running");
        let (linked, other) = (machine.fetched('a', 40), machine.fetched('b', 1));
        let task = machine.task("running", 9);
        fs::create_dir_all(task.join("work/large/sub")).unwrap();
        symlink(&linked, task.join("work/large/sub/clip.mp4")).unwrap();
        let lock = File::open(task.join(LOG)).unwrap();
        lock.lock().unwrap();

        assert!(!sweep(&machine.0, 150, 0).unwrap());
        assert!(task.join("work/made").exists());
        assert!(linked.exists());
        assert!(!other.exists());
        assert!(sweep(&machine.0, 200, 0).unwrap());

        // Not by a drop: a git that another test is starting may hold a copy of the handle for a moment.
        lock.unlock().unwrap();
        assert!(sweep(&machine.0, 200, 0).unwrap());
        assert!(!linked.exists());
        assert!(task.exists());
    }

    #[test]
    fn what_files_holds_unused_for_30_days_goes_under_the_limit_too() {
        let machine = Machine::new("unused");
        let (old, young) = (machine.fetched('a', 31), machine.fetched('b', 29));
        let abandoned = machine.file(&format!("files/.{}.7", "c".repeat(64)), 100, 31);
        let cut_off = machine.file(&format!("files/.{}.8", "d".repeat(64)), 100, 0);

        assert!(sweep(&machine.0, u64::MAX, 0).unwrap());
        assert!(!old.exists() && !abandoned.exists());
        assert!(young.exists() && cut_off.exists());
        // Over the limit, a partial file a cut-off fetch left goes, so a new fetch of it finds room.
        assert!(sweep(&machine.0, 50, 0).unwrap());
        assert!(!young.exists() && !cut_off.exists());
    }
}
