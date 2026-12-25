//! Fetch may run in a separate process. Publish under the disk gate, and keep
//! the file locked for the lifetime of the grant so a crash releases it too.
use super::{UnlockOnDrop, entries, present, sweep_usage, task_size};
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
    warm_pending: HashMap<u64, u64>,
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
            warm_pending: HashMap::new(),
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
        // The warm volume keeps its floor even between builds, including
        // when files/ shares the cache device but tasks/ does not.
        if let Some(raw) = present(fs::read(folder.join("warm-root.json")))? {
            let root: PathBuf = serde_json::from_slice(&raw)?;
            budget.warm_pending.insert(fs::metadata(root)?.dev(), 0);
        }
        for entry in crate::owner::Ledger::in_folder(folder).read_all()? {
            if entry.kind != crate::owner::ObjectKind::TempDir {
                continue;
            }
            let dir = Path::new(&entry.id);
            if !dir.ends_with(format!("warm-{}", entry.owner.run)) {
                continue;
            }
            let Some(meta) = present(fs::symlink_metadata(dir))? else {
                continue;
            };
            let used = super::layer_bytes(dir)?;
            let pending = budget.warm_pending.entry(meta.dev()).or_default();
            *pending = pending.saturating_add(super::bytes(16).saturating_sub(used));
        }
        Ok(budget)
    }

    fn warm_charge(&self, dev: u64, floor: u64) -> u64 {
        match self.warm_pending.get(&dev) {
            Some(pending) => floor.max(super::bytes(20)).saturating_add(*pending),
            None => floor,
        }
    }

    pub fn warm(&self, root: &Path, incoming: u64, available: u64) -> io::Result<bool> {
        let dev = fs::metadata(root)?.dev();
        let shared = fs::metadata(self.folder.join("tasks"))?.dev() == dev;
        let pending = if shared { self.pending() } else { 0 };
        let floor = if shared { self.floor } else { 0 };
        let protected = self
            .warm_charge(dev, floor.max(super::bytes(20)))
            .saturating_add(pending);
        Ok(available.saturating_sub(protected) >= incoming)
    }

    fn pending(&self) -> u64 {
        self.reserved
            .values()
            .fold(0u64, |sum, tree| sum.saturating_add(tree.pending))
    }

    pub fn reserve(&mut self, task: Uuid, baseline: u64, bytes: u64) -> io::Result<()> {
        let path = self.folder.join("tasks").join(task.to_string());
        // Drives for one task serialize on the same tree. A retry may already
        // have a newer baseline while the previous drive is finishing cleanup.
        let tree = match self.reserved.entry(path) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let current = task_size(self.folder, task)?;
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
        let dev = fs::metadata(target)?.dev();
        let protected = if dev == fs::metadata(self.folder.join("tasks"))?.dev() {
            0
        } else {
            self.warm_charge(dev, 0)
        };
        let required = protected.saturating_add(incoming);
        if dev != fs::metadata(self.folder.join("tasks"))?.dev() && super::free(target)? <= required
        {
            crate::warm::reclaim_volume(self.folder, target, required.saturating_add(1))?;
        }
        let physical = super::free(target)?;
        let left = physical.saturating_sub(protected);
        Ok((left > incoming && free >= incoming).then(|| free.min(left - 1)))
    }

    pub fn workspace_with(
        &self,
        bytes: u64,
        volume_free: impl Fn() -> io::Result<u64>,
    ) -> io::Result<u64> {
        Ok(self
            .available_with(bytes, false, true, volume_free)?
            .unwrap_or_default())
    }

    fn available(&self, incoming: u64, download: bool, partials: bool) -> io::Result<Option<u64>> {
        let tasks = self.folder.join("tasks");
        self.available_with(incoming, download, partials, || super::free(&tasks))
    }

    fn available_with(
        &self,
        incoming: u64,
        download: bool,
        partials: bool,
        volume_free: impl Fn() -> io::Result<u64>,
    ) -> io::Result<Option<u64>> {
        let tasks = self.folder.join("tasks");
        let files = self.folder.join("files");
        let shared = !download
            || fs::metadata(&tasks)?.dev()
                == present(fs::metadata(&files))?
                    .unwrap_or(fs::metadata(self.folder)?)
                    .dev();
        let pending = self.pending();
        let target = pending.saturating_add(incoming);
        let protected = self
            .warm_charge(fs::metadata(&tasks)?.dev(), self.floor)
            .saturating_add(pending);
        let required = protected.saturating_add(if shared { incoming } else { 0 });
        if required > volume_free()? {
            crate::warm::reclaim_volume(self.folder, &tasks, required)?;
        }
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
    fn a_clone_in_the_nodes_folder_counts_once_and_for_its_task() {
        let dir = TempDir::new("clone-budget");
        let root = dir.path();
        disk::gate(root).unwrap();
        let grant = Workspace {
            task: Uuid::new_v4(),
            baseline: 0,
            bytes: 200,
            floor: 0,
            limit: 400,
        };
        let idle = root.join("tasks").join(Uuid::new_v4().to_string());
        fs::create_dir(&idle).unwrap();
        fs::write(idle.join("output"), [0; 150]).unwrap();
        let _lease = grant.publish(root).unwrap();
        let clone = crate::seal::Seal::for_clone(root, grant.task).unwrap();
        let left = || {
            let budget = Budget::load(root, 500, 0).unwrap();
            budget.download(50, true).unwrap()
        };
        for size in [0, 100, 200] {
            fs::write(clone.dir().join("pack"), vec![0; size]).unwrap();
            assert_eq!(left(), Some(50), "a clone of {size} within its reservation");
            assert!(
                idle.exists(),
                "a clone of {size} cost another task its folder"
            );
        }
        fs::write(clone.dir().join("pack"), [0; 300]).unwrap();
        assert_eq!(left(), Some(100));
        assert!(
            !idle.exists(),
            "a clone past its reservation is not counted"
        );
        drop(clone);
        assert_eq!(left(), Some(200), "a clone that is gone still counts");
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
