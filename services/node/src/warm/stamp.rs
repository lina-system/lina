//! File times that let Cargo reuse a generation from another checkout of the same files.
//!
//! Cargo takes a source for fresh when it is older than the build output, whatever the source holds. So only a path
//! that holds what the generation was built from gets the fixed past time. Every other path gets the current time,
//! because a task can be at another commit, or its folder can be older than the generation.
use super::*;
use crate::{
    folder::{Checkout, Dir, note},
    owner::Owner,
    seal,
};
use rustix::fs::{FileType, Stat};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    io::Read as _,
    os::unix::ffi::OsStrExt as _,
};

const SOURCES: &str = "sources.json";
const PAST: i64 = 1_000_000_000;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Sources {
    entries: BTreeMap<String, Entry>,
    refs: Option<Refs>,
}

#[derive(PartialEq, Deserialize, Serialize)]
struct Entry {
    /// Compared before a file is read, so a worker's huge file is not hashed.
    size: u64,
    hash: String,
}

/// What a build script that names its commit reads. The branch name is the task's own and does not count.
#[derive(PartialEq, Deserialize, Serialize)]
struct Refs {
    head: String,
    tags: BTreeMap<String, String>,
}

fn kind(stat: &Stat) -> FileType {
    FileType::from_raw_mode(stat.st_mode)
}

fn size(stat: &Stat) -> u64 {
    if kind(stat) == FileType::RegularFile {
        stat.st_size.cast_unsigned()
    } else {
        0
    }
}

fn names(dir: &Dir) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in dir.entries()? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if name != b"." && name != b".." {
            names.push(OsStr::from_bytes(name).to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// Visits everything below `dir`, a folder after what it holds, without following links. `skip` is a name in `dir`.
fn walk(
    dir: &Dir,
    path: &Path,
    skip: Option<&str>,
    each: &mut impl FnMut(&Dir, &OsStr, &Path, &Stat) -> io::Result<()>,
) -> io::Result<()> {
    for name in names(dir)? {
        if skip.is_some_and(|skip| name == skip) {
            continue;
        }
        let stat = dir.stat(&name)?;
        let path = path.join(&name);
        if kind(&stat) == FileType::Directory {
            walk(&dir.open_child(&name)?, &path, None, each)?;
        }
        each(dir, &name, &path, &stat)?;
    }
    Ok(())
}

/// A folder counts as its list of names: Cargo watches folders for added and removed files.
fn digest(dir: &Dir, name: &OsStr, stat: &Stat) -> io::Result<Option<String>> {
    let mut hash = Sha256::new();
    match kind(stat) {
        FileType::RegularFile => {
            hash.update(b"file\0");
            let mut file = dir.open_file(name)?;
            let mut part = vec![0; 1 << 16];
            loop {
                let read = file.read(&mut part)?;
                if read == 0 {
                    break;
                }
                hash.update(&part[..read]);
            }
        }
        FileType::Symlink => {
            hash.update(b"link\0");
            hash.update(dir.read_link(name)?);
        }
        FileType::Directory => {
            hash.update(b"folder\0");
            for name in names(&dir.open_child(name)?)? {
                hash.update(name.as_bytes());
                hash.update(b"\0");
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(base16ct::lower::encode_string(&hash.finalize())))
}

impl Refs {
    fn read(work: &Path) -> io::Result<Option<Self>> {
        const TAGS: &str = "refs/tags/";
        let git = work.join(".git");
        let Some(head) = seal::sha(&git, "HEAD") else {
            return Ok(None);
        };
        let packed = disk::present(fs::read_to_string(git.join("packed-refs")))?;
        let mut tags: BTreeMap<_, _> = packed
            .iter()
            .flat_map(|text| text.lines())
            .filter_map(|line| line.split_once(' '))
            .filter(|(sha, name)| seal::is_sha(sha) && name.starts_with(TAGS))
            .map(|(sha, name)| (name.to_owned(), sha.to_owned()))
            .collect();
        let refs = Dir::open(work, "")?
            .open_child(".git")?
            .open_child("refs")?;
        if let Some(loose) = disk::present(refs.open_child("tags"))? {
            walk(&loose, Path::new(TAGS), None, &mut |_, _, path, _| {
                if let Some(name) = path.to_str()
                    && let Some(sha) = seal::sha(&git, name)
                {
                    tags.insert(name.to_owned(), sha);
                }
                Ok(())
            })?;
        }
        Ok(Some(Self { head, tags }))
    }

    /// Dates the ref files a build script watches. A later commit, checkout or tag writes one of them again.
    fn date(git: &Dir) -> io::Result<()> {
        for name in ["HEAD", "packed-refs"] {
            disk::present(git.set_modified(name, Some(PAST)))?;
        }
        let refs = git.open_child("refs")?;
        for name in ["heads", "tags"] {
            if let Some(dir) = disk::present(refs.open_child(name))? {
                walk(&dir, Path::new(name), None, &mut |dir, name, _, _| {
                    dir.set_modified(name, Some(PAST))
                })?;
                refs.set_modified(name, Some(PAST))?;
            }
        }
        Ok(())
    }
}

impl Sources {
    /// Records and dates the checkout a generation is about to be built from.
    pub(super) fn record(work: &Path) -> io::Result<Self> {
        let root = Dir::open(work, "")?;
        let mut entries = BTreeMap::new();
        walk(
            &root,
            Path::new(""),
            Some(".git"),
            &mut |dir, name, path, stat| {
                if let Some(path) = path.to_str()
                    && let Some(hash) = digest(dir, name, stat)?
                {
                    let size = size(stat);
                    entries.insert(path.to_owned(), Entry { size, hash });
                }
                dir.set_modified(name, Some(PAST))
            },
        )?;
        let refs = Refs::read(work)?;
        Refs::date(&root.open_child(".git")?)?;
        Ok(Self { entries, refs })
    }

    /// Saves the paths the recipe left alone. The output may hold either state of a path that it wrote.
    pub(super) fn save(mut self, work: &Path, output: &Path) -> io::Result<()> {
        let mut kept = BTreeMap::new();
        walk(
            &Dir::open(work, "")?,
            Path::new(""),
            Some(".git"),
            &mut |_, _, path, stat| {
                if stat.st_mtime == PAST
                    && let Some((path, entry)) =
                        path.to_str().and_then(|p| self.entries.remove_entry(p))
                {
                    kept.insert(path, entry);
                }
                Ok(())
            },
        )?;
        self.entries = kept;
        owner::write_synced_atomic(&output.join(SOURCES), &serde_json::to_vec(&self)?)
    }

    /// Dates a task's checkout for the generation built from `self`.
    fn apply(&self, work: &Path) -> io::Result<()> {
        let root = Dir::open(work, "")?;
        let mut seen = HashSet::new();
        walk(
            &root,
            Path::new(""),
            Some(".git"),
            &mut |dir, name, path, stat| {
                let known = path.to_str().and_then(|p| self.entries.get_key_value(p));
                let mut same = false;
                if let Some((path, entry)) = known {
                    seen.insert(path.as_str());
                    same = entry.size == size(stat)
                        && digest(dir, name, stat)?.as_ref() == Some(&entry.hash);
                }
                dir.set_modified(name, same.then_some(PAST))?;
                // A cold run builds into the checkout. Its output must stay older than every source, or a source that
                // gets the past time passes for the one it was built from. Cargo marks its target folder with this file.
                if kind(stat) == FileType::Directory {
                    let built = dir.open_child(name)?;
                    if disk::present(built.stat(OsStr::new("CACHEDIR.TAG")))?.is_some() {
                        walk(&built, path, None, &mut |dir, name, _, _| {
                            dir.set_modified(name, Some(PAST - 1))
                        })?;
                    }
                }
                Ok(())
            },
        )?;
        root.set_modified(".", None)?;
        // For a build script that names no inputs, Cargo compares only the newest file of the package, so a removed
        // file shows only through one that is left. No crate's own sources include its manifest.
        let manifests: HashSet<_> = self
            .entries
            .keys()
            .filter(|path| !seen.contains(path.as_str()))
            .filter_map(|path| {
                Path::new(path).ancestors().skip(1).find(|dir| {
                    dir.join("Cargo.toml")
                        .to_str()
                        .is_some_and(|p| seen.contains(p))
                })
            })
            .collect();
        for path in manifests {
            let mut dir = root.open_child(".")?;
            for part in path {
                dir = dir.open_child(part)?;
            }
            dir.set_modified("Cargo.toml", None)?;
        }
        let git = root.open_child(".git")?;
        walk(
            &git,
            Path::new(".git"),
            Some("objects"),
            &mut |dir, name, _, _| dir.set_modified(name, None),
        )?;
        git.set_modified(".", None)?;
        if self.refs.is_some() && self.refs == Refs::read(work)? {
            Refs::date(&git)?;
        }
        Ok(())
    }
}

impl Store {
    /// Gives the run a private layer over the generation and dates its checkout to match. Without both it starts cold.
    pub async fn attach(
        &self,
        owner: &Owner,
        cfg: &slot::ContainerConfig,
        base: (&str, &str),
        checkout: &Checkout,
        log: &fs::File,
    ) -> Option<String> {
        let volume = self.layer(owner, cfg, base).await?;
        let (root, work) = (self.root.clone(), checkout.work.clone());
        let pin = root.join("runs").join(format!("warm-{}/pin", owner.run));
        let dated = tokio::task::spawn_blocking(move || {
            let sources = root
                .join("gen")
                .join(fs::read_to_string(pin)?)
                .join(SOURCES);
            // A generation from before this record existed matches nothing.
            let sources: Sources = match disk::present(fs::read(sources))? {
                Some(raw) => serde_json::from_slice(&raw)?,
                None => Sources::default(),
            };
            sources.apply(&work)
        })
        .await
        .map_err(io::Error::other)
        .and_then(|r| r);
        if let Err(err) = dated {
            eprintln!("lina-node: starting cold: cannot date the checkout: {err}");
            return None;
        }
        if let Err(err) = checkout.refresh_index(log).await {
            note(log, format_args!("the Git index was not refreshed: {err}"));
        }
        Some(volume)
    }
}
