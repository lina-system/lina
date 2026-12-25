use super::*;
use crate::owner::{Ledger, ObjectKind, Owner, Runtime};
use disk::{Busy, Held, Lock};
use lina_core::goals::contract::repository;
use std::{collections::HashSet, thread, time::Instant};

// Each retry can take the gate for a moment, so keep them rare enough for the capacity check.
const RETRY: Duration = Duration::from_millis(50);

#[derive(Serialize, Deserialize)]
pub(super) struct Ready {
    pub base: Warm,
    pub image: String,
    pub size: u64,
}

fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    fs::read_dir(dir)?.map(|e| e.map(|e| e.path())).collect()
}

fn valid(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Also called by standalone fetch under the node's disk gate.
pub(crate) fn reclaim_volume(node: &Path, target: &Path, required: u64) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let Some(raw) = disk::present(fs::read(node.join("warm-root.json")))? else {
        return Ok(());
    };
    let root: PathBuf = serde_json::from_slice(&raw)?;
    if fs::metadata(target)?.dev() == fs::metadata(&root)?.dev()
        && fs::read_to_string(root.join("node"))? == owner::node_id_for_folder(node)
    {
        Store {
            node: node.into(),
            root,
            cap: u64::MAX,
            floor: 0,
            available: disk::free,
            wait: Duration::ZERO,
        }
        .reclaim(0, None, required)?;
    }
    Ok(())
}

impl Store {
    fn current(&self, id: &str) -> io::Result<Option<String>> {
        let key = disk::present(fs::read_to_string(self.root.join("current").join(id)))?;
        Ok(key.filter(|k| valid(k)))
    }

    fn ready(&self, key: &str) -> io::Result<Ready> {
        Ok(serde_json::from_slice(&fs::read(
            self.root.join("gen").join(key).join("ready.json"),
        )?)?)
    }

    pub(super) fn scan(&self, image: &str, idle: bool) -> io::Result<(Vec<Warm>, Option<Job>)> {
        let _gate = Lock::Gate.try_hold(&self.node, "warm catalog scan")??;
        self.reclaim(0, None, disk::bytes(20))?;
        let mut ready = Vec::new();
        for file in entries(&self.root.join("current"))? {
            if file
                .file_name()
                .and_then(|s| s.to_str())
                .is_none_or(|s| !valid(s))
            {
                continue;
            }
            let key = fs::read_to_string(file)?;
            if valid(&key)
                && let Ok(r) = self.ready(&key)
                && r.image == image
            {
                ready.push(r.base);
            }
        }
        if idle {
            for file in entries(&self.root.join("queue"))? {
                if file
                    .file_name()
                    .and_then(|s| s.to_str())
                    .is_none_or(|s| !valid(s))
                {
                    continue;
                }
                let job: Job = serde_json::from_slice(&fs::read(&file)?)?;
                let id = identity(&job.base.repo, &job.base.base);
                if ready.iter().any(|b| {
                    b.repo == job.base.repo
                        && b.base == job.base.base
                        && b.commit == job.base.commit
                }) || !job.source.is_dir()
                    || repository::carries_sign_in(&job.base.repo)
                {
                    fs::remove_file(file)?;
                } else if self.due(&id, slot::unix_now())? {
                    return Ok((ready, Some(job)));
                }
            }
        }
        Ok((ready, None))
    }

    pub(super) fn due(&self, id: &str, now: i64) -> io::Result<bool> {
        let retry = self.root.join("retry").join(id);
        Ok(match disk::present(fs::read_to_string(retry))? {
            None => true,
            Some(time) => time
                .parse::<i64>()
                .is_ok_and(|t| now >= t.saturating_add(3600)),
        })
    }

    pub(super) fn defer(&self, id: &str, now: i64) -> io::Result<()> {
        owner::write_synced_atomic(
            &self.root.join("retry").join(id),
            now.to_string().as_bytes(),
        )
    }

    // A layer directory is the pin. It survives a crash and disappears only
    // after the runtime has released its lower directory.
    fn reclaim(&self, extra: u64, keep: Option<&str>, required: u64) -> io::Result<bool> {
        let mut pins = HashSet::new();
        let mut total = extra;
        for dir in entries(&self.root.join("runs"))? {
            if let Some(key) = disk::present(fs::read_to_string(dir.join("pin")))? {
                pins.insert(key);
            }
            let used = disk::layer_bytes(&dir)?;
            total = total.saturating_add(used.max(disk::bytes(16)));
        }
        let mut unused = Vec::new();
        for dir in entries(&self.root.join("gen"))? {
            let Some(key) = dir
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| valid(s))
            else {
                continue;
            };
            let held = pins.contains(key) || Some(key) == keep;
            let Some(r) = disk::present(self.ready(key))? else {
                // `publish` writes the record before the rename, so this is what an interrupted delete left.
                if !held {
                    fs::remove_dir_all(dir)?;
                }
                continue;
            };
            total = total.saturating_add(r.size);
            if held {
                continue;
            }
            let id = identity(&r.base.repo, &r.base.base);
            let current = self.current(&id)?.as_deref() == Some(key);
            unused.push((current, dir.metadata()?.modified()?, dir, id, r.size));
        }
        unused.sort();
        for (current, _, dir, id, size) in unused {
            if current && total <= self.cap && (self.available)(&self.root)? >= required {
                break;
            }
            if current {
                fs::remove_file(self.root.join("current").join(id))?;
            }
            fs::remove_dir_all(dir)?;
            total = total.saturating_sub(size);
        }
        Ok(total <= self.cap)
    }

    fn matching(&self, image: &str, (repo, branch): (&str, &str)) -> io::Result<String> {
        if let Some(key) = self.current(&identity(repo, branch))?
            && let Some(ready) = disk::present(self.ready(&key))?
            && ready.image == image
            && ready.base.repo == repo
            && ready.base.base == branch
        {
            return Ok(key);
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no warm generation matches {repo} {branch} and the slot image"),
        ))
    }

    // Fetch takes the gate while it holds downloads, so never wait for one while holding the other.
    fn try_locks(&self) -> io::Result<Result<(Held, Held), Busy>> {
        const BY: &str = "warm layer reservation";
        let gate = match Lock::Gate.try_hold(&self.node, BY)? {
            Ok(gate) => gate,
            Err(busy) => return Ok(Err(busy)),
        };
        Ok(Lock::Downloads
            .try_hold(&self.node, BY)?
            .map(|downloads| (downloads, gate)))
    }

    pub(super) fn reserve(
        &self,
        owner: &Owner,
        rt: &Runtime,
        image: &str,
        base: Option<(&str, &str)>,
    ) -> io::Result<PathBuf> {
        self.reserve_noting(owner, rt, image, base, |busy| {
            eprintln!("lina-node: waiting for a warm layer: {busy}");
        })
    }

    /// Calls `waiting` once if a matching generation is worth waiting for.
    pub(super) fn reserve_noting(
        &self,
        owner: &Owner,
        rt: &Runtime,
        image: &str,
        base: Option<(&str, &str)>,
        waiting: impl FnOnce(&Busy),
    ) -> io::Result<PathBuf> {
        let _locks = match (self.try_locks()?, base) {
            (Ok(locks), _) => locks,
            (Err(busy), None) => return Err(busy.into()),
            (Err(busy), Some(base)) => {
                // Publication is atomic, so this read needs no lock. The pin below checks again.
                self.matching(image, base)?;
                waiting(&busy);
                let deadline = Instant::now() + self.wait;
                loop {
                    thread::sleep(RETRY);
                    match self.try_locks()? {
                        Ok(locks) => break locks,
                        Err(busy) if Instant::now() >= deadline => return Err(busy.into()),
                        Err(_) => {}
                    }
                }
            }
        };
        let pin = base.map(|base| self.matching(image, base)).transpose()?;
        let need = disk::bytes(16);
        if !self.reclaim(need, pin.as_deref(), 0)?
            || !disk::Budget::load(&self.node, u64::MAX, self.floor)?.warm(
                &self.root,
                need,
                (self.available)(&self.root)?,
            )?
        {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let dir = self.root.join("runs").join(format!("warm-{}", owner.run));
        Ledger::in_folder(&self.node)
            .record_in_runtime(
                ObjectKind::TempDir,
                dir.to_string_lossy(),
                owner,
                &rt.binary,
            )
            .map_err(io::Error::other)?;
        fs::create_dir(&dir)?;
        owner::write_synced_atomic(&dir.join(owner::OWNER_FILE), &serde_json::to_vec(owner)?)?;
        owner::write_synced_atomic(&dir.join("image"), image.as_bytes())?;
        if let Some(key) = pin {
            fs::write(dir.join("pin"), &key)?;
            fs::File::open(self.root.join("gen").join(key))?
                .set_modified(std::time::SystemTime::now())?;
        }
        Ok(dir)
    }

    pub(super) fn publish(
        &self,
        output: &Path,
        job: &Job,
        image: &str,
        key: &str,
    ) -> io::Result<()> {
        let _gate = Lock::Gate.hold(&self.node, "warm generation publish")?;
        let id = identity(&job.base.repo, &job.base.base);
        let dir = self.root.join("gen").join(key);
        if disk::present(self.ready(key))?.is_none() {
            let ready = Ready {
                base: job.base.clone(),
                image: image.into(),
                size: disk::allocated(output)?,
            };
            if ready.size > self.cap || !self.reclaim(0, None, 0)? {
                return Err(io::ErrorKind::StorageFull.into());
            }
            owner::write_synced_atomic(&output.join("ready.json"), &serde_json::to_vec(&ready)?)?;
            fs::rename(output, &dir)?;
        }
        owner::write_synced_atomic(&self.root.join("current").join(&id), key.as_bytes())?;
        disk::present(fs::remove_file(self.root.join("retry").join(id)))?;
        Ok(())
    }
}
