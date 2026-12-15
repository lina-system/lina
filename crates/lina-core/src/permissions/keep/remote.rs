//! The node retains its own manifest. A later request can name only its snapshot id, never replacement paths.
use super::{
    Caps, Handle, Place, Target, Unrestored, discard, hold, prints, resolve, restore, within,
    write_json,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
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

fn load(kept: &Path, id: Uuid) -> Option<Handle> {
    let bytes = fs::read(record(kept, id)).ok()?;
    let handle: Handle = serde_json::from_slice(&bytes).ok()?;
    (handle.id == id).then_some(handle)
}

fn prune(kept: &Path) {
    let (age, limit) = super::retention();
    let mut records: Vec<_> = fs::read_dir(kept.join("remote"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let id = Uuid::parse_str(path.file_stem()?.to_str()?).ok()?;
            let created = super::stored(kept, id).metadata().ok()?.modified().ok()?;
            Some((created, id))
        })
        .collect();
    records.sort_unstable();
    let mut size = super::store_size(kept);
    for (created, id) in records {
        let expired = created.elapsed().is_ok_and(|d| d > age);
        if !expired && size <= limit {
            break;
        }
        if let Some(handle) = load(kept, id)
            && (expired || handle.after.is_some())
        {
            discard(kept, &handle);
            let _ = fs::remove_file(record(kept, id));
            size = super::store_size(kept);
        }
    }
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
                let local = Caps::from_env();
                let caps = Caps {
                    files: files.min(local.files),
                    bytes: bytes.min(local.bytes),
                };
                let handle = within(Target::Files(&paths), &place, caps).ok()??;
                prune(kept);
                if super::store_size(kept) > super::retention().1
                    || write_json(&record(kept, handle.id), &handle).is_err()
                {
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
            Self::Undo { id } => {
                let handle = load(kept, id)?;
                match restore(kept, &handle) {
                    Ok(()) => {
                        let _ = fs::remove_file(record(kept, id));
                        Some(Outcome::Restored)
                    }
                    Err(Unrestored::Changed(paths)) => Some(Outcome::Changed { paths }),
                    Err(_) => None,
                }
            }
        }
    }
}
