//! Fetch may run in a separate process. Publish under the disk gate, and keep
//! the file locked for the lifetime of the grant so a crash releases it too.
use super::{UnlockOnDrop, entries, present, size, sweep_usage};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, hash_map::Entry};
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const DIRECTORY: &str = "workspace-reservations";

#[derive(Serialize, Deserialize)]
pub(crate) struct Workspace {
    pub task: Uuid,
    pub baseline: u64,
    pub bytes: u64,
    pub floor: u64,
    pub limit: u64,
}

pub(crate) struct Lease {
    path: PathBuf,
    lock: UnlockOnDrop,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Err(error) = present(fs::remove_file(&self.path)) {
            eprintln!("lina-node: could not remove disk reservation: {error}");
        }
    }
}

impl Workspace {
    pub fn publish(&self, folder: &Path) -> io::Result<Lease> {
        let dir = folder.join(DIRECTORY);
        fs::create_dir_all(&dir)?;
        let path = dir.join(Uuid::new_v4().to_string());
        let file = File::create_new(&path)?;
        file.lock()?;
        let lease = Lease {
            path,
            lock: UnlockOnDrop(file),
        };
        serde_json::to_writer(&lease.lock.0, self)?;
        Ok(lease)
    }
}

pub(crate) struct Budget<'a> {
    folder: &'a Path,
    limit: u64,
    floor: u64,
    reserved: HashMap<PathBuf, Growth>,
}

struct Growth {
    current: u64,
    pending: u64,
}

impl<'a> Budget<'a> {
    pub fn load(folder: &'a Path, limit: u64, floor: u64) -> io::Result<Self> {
        let mut budget = Self {
            folder,
            limit,
            floor,
            reserved: HashMap::new(),
        };
        for path in entries(&folder.join(DIRECTORY))? {
            if !path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| Uuid::parse_str(s).is_ok())
            {
                continue;
            }
            let Some(file) = present(File::open(&path))? else {
                continue;
            };
            if crate::try_lock(&file)? {
                // The owner exited before removing its entry.
                let _lock = UnlockOnDrop(file);
                present(fs::remove_file(path))?;
                continue;
            }
            let grant: Workspace = serde_json::from_reader(file)?;
            budget.limit = budget.limit.min(grant.limit);
            budget.floor = budget.floor.max(grant.floor);
            budget.reserve(grant.task, grant.baseline, grant.bytes)?;
        }
        Ok(budget)
    }

    pub fn reserve(&mut self, task: Uuid, baseline: u64, bytes: u64) -> io::Result<()> {
        let path = self.folder.join("tasks").join(task.to_string());
        // Drives for one task serialize on the same tree. A retry may already
        // have a newer baseline while the previous drive is finishing cleanup.
        let tree = match self.reserved.entry(path) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let current = size(entry.key())?;
                entry.insert(Growth {
                    current,
                    pending: 0,
                })
            }
        };
        let growth = tree.current.saturating_sub(baseline);
        tree.pending = tree.pending.max(bytes.saturating_sub(growth));
        Ok(())
    }

    pub fn download(&self, incoming: u64, partials: bool) -> io::Result<Option<u64>> {
        let Some(free) = self.available(incoming, true, partials)? else {
            return Ok(None);
        };
        let files = self.folder.join("files");
        let target = if files.try_exists()? {
            &files
        } else {
            self.folder
        };
        let volume = rustix::fs::statvfs(target)?;
        let physical = volume.f_bavail.saturating_mul(volume.f_frsize);
        Ok((physical > incoming && free >= incoming).then(|| free.min(physical - 1)))
    }

    pub fn workspace(&self, bytes: u64) -> io::Result<u64> {
        Ok(self.available(bytes, false, true)?.unwrap_or_default())
    }

    fn available(&self, incoming: u64, download: bool, partials: bool) -> io::Result<Option<u64>> {
        let tasks = self.folder.join("tasks");
        let files = self.folder.join("files");
        let shared = !download
            || fs::metadata(&tasks)?.dev()
                == present(fs::metadata(&files))?
                    .unwrap_or(fs::metadata(self.folder)?)
                    .dev();
        let volume_free = || -> io::Result<u64> {
            let volume = rustix::fs::statvfs(&tasks)?;
            Ok(volume.f_bavail.saturating_mul(volume.f_frsize))
        };
        let pending = self
            .reserved
            .values()
            .fold(0u64, |sum, tree| sum.saturating_add(tree.pending));
        let target = pending.saturating_add(incoming);
        let protected = self.floor.saturating_add(pending);
        let required = protected.saturating_add(if shared { incoming } else { 0 });
        let shortfall = required.saturating_sub(volume_free()?);
        let used = sweep_usage(
            self.folder,
            |used| {
                if target > self.limit || shortfall > used {
                    return self.limit;
                }
                (self.limit - target).min(used - shortfall)
            },
            partials,
            |path| self.reserved.contains_key(path),
        )?;
        // Recheck blocks after eviction. Sparse files may free no physical space.
        let physical = volume_free()?;
        let managed = self.limit.saturating_sub(used).saturating_sub(pending);
        if physical == 0 || physical < protected || used.saturating_add(pending) > self.limit {
            return Ok(None);
        }
        Ok(Some(if shared {
            managed.min(physical - protected)
        } else {
            managed
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{disk, test_support::TempDir};

    #[test]
    fn warm_growth_is_counted_once_and_unlocked_entries_expire() {
        let dir = TempDir::new("warm-budget");
        let root = dir.path();
        let gate = disk::gate(root).unwrap();
        gate.lock().unwrap();
        let grant = Workspace {
            task: Uuid::new_v4(),
            baseline: 100,
            bytes: 200,
            floor: 0,
            limit: 400,
        };
        let path = root.join("tasks").join(grant.task.to_string());
        fs::create_dir_all(&path).unwrap();
        let output = path.join("output");
        fs::write(&output, [0; 100]).unwrap();
        let lease = grant.publish(root).unwrap();
        let left = || {
            Budget::load(root, 500, 0)
                .unwrap()
                .download(100, true)
                .unwrap()
        };
        assert_eq!(left(), Some(100));
        fs::write(&output, [0; 250]).unwrap();
        assert_eq!(left(), Some(100));
        // A retry can overlap cleanup of the previous drive for this same tree.
        let mut overlap = Budget::load(root, 500, 0).unwrap();
        overlap.reserve(grant.task, 250, 140).unwrap();
        assert_eq!(overlap.download(10, true).unwrap(), Some(10));
        assert!(!disk::sweep(root, 500, 101, true).unwrap());
        assert!(output.exists());
        lease.lock.0.unlock().unwrap();
        assert_eq!(left(), Some(250));
        assert!(!lease.path.exists());
    }

    #[test]
    fn download_cannot_spend_reserved_growth_or_the_volume_floor() {
        let dir = TempDir::new("download-budget");
        let root = dir.path();
        let gate = disk::gate(root).unwrap();
        gate.lock().unwrap();
        let workspace = || Workspace {
            task: Uuid::new_v4(),
            baseline: 0,
            bytes: disk::bytes(16),
            floor: 0,
            limit: disk::bytes(50),
        };
        let leases = [workspace(), workspace(), workspace()].map(|w| w.publish(root).unwrap());
        let download = || disk::sweep(root, disk::bytes(50), disk::bytes(5), true).unwrap();
        assert!(!download(), "download spent pending workspace growth");
        drop(leases);
        assert!(download());
        let guarded = Workspace {
            floor: u64::MAX,
            bytes: 0,
            ..workspace()
        };
        let _lease = guarded.publish(root).unwrap();
        assert!(!download(), "download spent the physical floor");
    }
}
