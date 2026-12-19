//! The node retains its own manifest. A later request can name only its snapshot id, never replacement paths.
use super::{
    Caps, Handle, Place, Target, Unrestored, discard, hold, prints, resolve, restore_files,
    within_locked, write_json,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Operation {
    Take {
        user: Option<String>,
        paths: Vec<String>,
        files: usize,
        bytes: u64,
    },
    Finish {
        id: Uuid,
    },
    ReadFinish {
        id: Uuid,
    },
    Undo {
        id: Uuid,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Outcome {
    Kept { id: Uuid, paths: Vec<PathBuf> },
    Finished { after: Vec<Option<String>> },
    Restored,
    Changed { paths: Vec<PathBuf> },
    Unavailable,
}

fn record(kept: &Path, id: Uuid) -> PathBuf {
    kept.join("remote").join(format!("{id}.json"))
}

fn receipt(kept: &Path, id: Uuid) -> PathBuf {
    record(kept, id).with_extension("restored")
}

fn load(kept: &Path, id: Uuid) -> Option<Handle> {
    let bytes = fs::read(record(kept, id)).ok()?;
    let handle: Handle = serde_json::from_slice(&bytes).ok()?;
    (handle.id == id).then_some(handle)
}

#[derive(Serialize, Deserialize)]
pub struct Inventory {
    pub snapshots: Vec<Uuid>,
    #[serde(default)]
    pub restored: Vec<Uuid>,
    #[serde(default)]
    pub rechecked: Vec<Uuid>,
    pub expired: Vec<Uuid>,
    #[serde(default)]
    pub age_seconds: HashMap<Uuid, u64>,
    pub bytes: u64,
    pub limit: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retention {
    Remove(Uuid),
    Recheck(Vec<Uuid>),
    Fit,
    Retry,
}

fn age(kept: &Path, id: Uuid) -> Option<Duration> {
    let created = super::stored(kept, id).metadata().ok()?.modified().ok()?;
    Some(created.elapsed().unwrap_or_default())
}

fn ids(dir: PathBuf) -> impl Iterator<Item = Uuid> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension()? != "json" {
                return None;
            }
            Uuid::parse_str(path.file_stem()?.to_str()?).ok()
        })
}

impl Inventory {
    pub fn read(folder: &Path) -> Self {
        let kept = folder.join(super::FOLDER);
        let mut found = HashSet::new();
        let mut restored = Vec::new();
        for entry in fs::read_dir(kept.join("remote"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let path = entry.path();
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| Uuid::parse_str(s).ok())
            else {
                continue;
            };
            match path.extension().and_then(|s| s.to_str()) {
                Some("json") => {
                    found.insert(id);
                }
                Some("restored") => restored.push(id),
                _ => {}
            }
        }
        // A stopped Take can leave just the manifest. Wait for live writers to publish their handles.
        let manifests = kept.join(super::SNAPSHOTS);
        if manifests.is_dir()
            && let Ok(_held) = hold(&kept, true)
        {
            found.extend(ids(manifests));
        }
        // An undo can publish its receipt before discarding the manifest.
        for id in &restored {
            found.remove(id);
        }
        let snapshots: Vec<_> = found.into_iter().collect();
        let (period, limit) = super::retention();
        let mut expired = Vec::new();
        let age_seconds = snapshots
            .iter()
            .filter_map(|&id| {
                let elapsed = age(&kept, id)?;
                if elapsed > period {
                    expired.push(id);
                }
                Some((id, elapsed.as_secs()))
            })
            .collect();
        Self {
            snapshots,
            restored,
            rechecked: Vec::new(),
            expired,
            age_seconds,
            bytes: super::store_size(&kept),
            limit,
        }
    }

    pub fn acknowledge(&self, folder: &Path) -> std::io::Result<()> {
        let kept = folder.join(super::FOLDER);
        for id in &self.restored {
            let path = receipt(&kept, *id);
            if super::stored(&kept, *id).try_exists()? {
                let handle: Handle = serde_json::from_slice(&fs::read(&path)?)?;
                discard(&kept, &handle);
            }
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

/// A previous discard may have removed the last record before all its objects could be unlinked.
pub fn collect_unused(folder: &Path) {
    let kept = folder.join(super::FOLDER);
    if kept.join(super::OBJECTS).is_dir() {
        super::collect(&kept);
    }
}

pub fn remove(folder: &Path, id: Uuid) -> bool {
    let kept = folder.join(super::FOLDER);
    let manifest = super::stored(&kept, id);
    let record = record(&kept, id);
    let has_record = match record.try_exists() {
        Ok(true) if load(&kept, id).is_some() => true,
        Ok(false) if manifest.is_file() => false,
        _ => return false,
    };
    super::discard_id(&kept, id);
    matches!(manifest.try_exists(), Ok(false)) && (!has_record || fs::remove_file(record).is_ok())
}

pub(crate) fn caps() -> Caps {
    let mut caps = Caps::from_env();
    // A single copy that cannot fit must not evict the entire history first.
    caps.bytes = caps.bytes.min(super::retention().1);
    caps
}

impl Operation {
    pub fn run(self, folder: &Path) -> Outcome {
        self.apply(&folder.join(super::FOLDER))
            .unwrap_or(Outcome::Unavailable)
    }
    fn apply(self, kept: &Path) -> Option<Outcome> {
        match self {
            Self::Take {
                user,
                paths,
                files,
                bytes,
            } => {
                if let Some(user) = user
                    && std::env::var("USER").ok().as_ref() != Some(&user)
                {
                    return None;
                }
                let home = std::env::home_dir()?;
                let place = Place {
                    workdir: &home,
                    home: Some(&home),
                    scratch: None,
                    kept,
                };
                let paths: Vec<_> = paths
                    .iter()
                    .map(|p| resolve(p, &home, &place))
                    .collect::<Option<_>>()?;
                let local = caps();
                let caps = Caps {
                    files: files.min(local.files),
                    bytes: bytes.min(local.bytes),
                };
                let held = hold(kept, false).ok()?;
                let handle = within_locked(Target::Files(&paths), &place, caps).ok()??;
                if write_json(&record(kept, handle.id), &handle).is_err() {
                    drop(held);
                    discard(kept, &handle);
                    return None;
                }
                Some(Outcome::Kept {
                    id: handle.id,
                    paths: handle.roots.into_iter().map(|r| r.path).collect(),
                })
            }
            Self::Finish { id } => {
                let _lock = hold(kept, true).ok()?;
                let mut handle = load(kept, id)?;
                if handle.after.is_none() {
                    handle.after = Some(prints(kept, &handle));
                    write_json(&record(kept, id), &handle).ok()?;
                }
                Some(Outcome::Finished {
                    after: handle.after?,
                })
            }
            // Replaying Finish here could capture a later edit as the command's result.
            Self::ReadFinish { id } => Some(Outcome::Finished {
                after: load(kept, id)?.after?,
            }),
            Self::Undo { id } => {
                let lock = hold(kept, true).ok()?;
                if receipt(kept, id).is_file() {
                    return Some(Outcome::Restored);
                }
                if age(kept, id)? > super::retention().0 {
                    return None;
                }
                let handle = load(kept, id)?;
                match restore_files(kept, &handle) {
                    Ok(()) => {
                        // Publish the outcome before dropping the only copy. A retry reads it
                        // without inspecting or writing the person's files.
                        fs::rename(record(kept, id), receipt(kept, id)).ok()?;
                        drop(lock);
                        discard(kept, &handle);
                        Some(Outcome::Restored)
                    }
                    Err(Unrestored::Changed(paths)) => Some(Outcome::Changed { paths }),
                    Err(_) => None,
                }
            }
        }
    }
}
