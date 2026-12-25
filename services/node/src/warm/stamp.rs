//! File times that let Cargo reuse a generation from another checkout of the same files.
//!
//! Cargo takes a source for fresh when it is older than the build output, whatever the source holds. So only a path
//! that holds what the generation was built from may have the fixed past time. Every other path must be newer than the
//! generation, because a task can be at another commit, or its folder can be older than the generation.
//!
//! A folder that an earlier run used also holds output that tools compare with their sources by time, so there the
//! order of the times must survive.
use super::*;
use crate::{
    folder::{Checkout, Dir, Folder, note},
    owner::Owner,
    seal,
};
use rustix::fs::{FileType, Stat};
use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    io::Read as _,
    os::unix::ffi::OsStrExt as _,
    time::SystemTime,
};

const SOURCES: &str = "sources.json";
/// Times are nanoseconds after the epoch.
const PAST: i64 = 1_000_000_000_000_000_000;
/// Apart enough for tools that read a time as a floating-point number of milliseconds.
const STEP: i64 = 1_000;
const PACKED_REFS_LIMIT: u64 = 16 << 20;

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

#[cfg_attr(
    target_os = "macos",
    allow(
        clippy::unnecessary_cast,
        reason = "the type of the field differs by system"
    )
)]
fn modified(stat: &Stat) -> i64 {
    stat.st_mtime
        .saturating_mul(1_000_000_000)
        .saturating_add(stat.st_mtime_nsec as i64)
}

fn nanos(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
}

fn names(dir: &Dir) -> io::Result<Vec<OsString>> {
    let mut names = dir.names()?;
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
            let Some(mut file) = dir.regular(name)? else {
                return Ok(None);
            };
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
            let Some(target) = dir.target(name)? else {
                return Ok(None);
            };
            hash.update(b"link\0");
            hash.update(target.as_os_str().as_bytes());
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

/// Whether a build script that names its commit watches this path. A later commit, checkout or tag writes one of them.
fn names_commit(path: &Path) -> bool {
    [".git/HEAD", ".git/packed-refs"]
        .iter()
        .any(|p| path == Path::new(p))
        || [".git/refs/heads", ".git/refs/tags"]
            .iter()
            .any(|p| path.starts_with(p))
}

/// The worker can write this file, so a link, a pipe or an endless one is not read: `None`.
fn packed_refs(git: &Dir) -> io::Result<Option<String>> {
    let name = OsStr::new("packed-refs");
    let Some(stat) = disk::present(git.stat(name))? else {
        return Ok(Some(String::new()));
    };
    if kind(&stat) != FileType::RegularFile || size(&stat) > PACKED_REFS_LIMIT {
        return Ok(None);
    }
    let Some(file) = git.regular(name)? else {
        return Ok(None);
    };
    let mut text = Vec::new();
    file.take(PACKED_REFS_LIMIT).read_to_end(&mut text)?;
    Ok(Some(String::from_utf8_lossy(&text).into_owned()))
}

impl Refs {
    fn read(work: &Dir) -> io::Result<Option<Self>> {
        const TAGS: &str = "refs/tags/";
        let git = work.open_child(".git")?;
        let Some(packed) = packed_refs(&git)? else {
            return Ok(None);
        };
        let Some(head) = seal::resolve(&git, "HEAD") else {
            return Ok(None);
        };
        let mut tags: BTreeMap<_, _> = packed
            .lines()
            .filter_map(|line| line.split_once(' '))
            .filter(|(sha, name)| seal::is_sha(sha) && name.starts_with(TAGS))
            .map(|(sha, name)| (name.to_owned(), sha.to_owned()))
            .collect();
        if let Some(loose) = disk::present(git.open_child("refs")?.open_child("tags"))? {
            walk(&loose, Path::new(TAGS), None, &mut |_, _, path, _| {
                if let Some(name) = path.to_str()
                    && let Some(sha) = seal::resolve(&git, name)
                {
                    tags.insert(name.to_owned(), sha);
                }
                Ok(())
            })?;
        }
        Ok(Some(Self { head, tags }))
    }
}

/// A path of a task's checkout.
struct Found {
    path: PathBuf,
    time: i64,
    /// It holds what the generation was built from.
    same: bool,
}

/// New times for a folder that an earlier run used, newest first, so that a stop halfway keeps the order too.
///
/// A path that is not newer than the generation is moved just after it. The next newer path moves only if it is in the
/// way. Paths of one time stay at one time.
fn raised(found: &[Found], published: i64, now: i64) -> Vec<(&Path, i64)> {
    // A path from before the past time would overtake the paths that keep it.
    let keep = found.iter().all(|f| f.time >= PAST);
    let mut moving: Vec<_> = found
        .iter()
        .filter(|f| !(keep && f.same && f.time == PAST))
        .collect();
    moving.sort_by_key(|f| f.time);
    let count = i64::try_from(moving.len()).unwrap_or(i64::MAX);
    // A millisecond apart where that ends before now, for tools that read no finer.
    let step = (now.saturating_sub(published) / count.max(1)).clamp(STEP, 1000 * STEP);
    let (mut old, mut new) = (None, published);
    let mut times = Vec::new();
    for f in moving {
        if old != Some(f.time) {
            old = Some(f.time);
            new = if f.time > new {
                f.time
            } else {
                new.saturating_add(step)
            };
        }
        if new != f.time {
            times.push((f.path.as_path(), new));
        }
    }
    times.reverse();
    times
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
                dir.set_modified(name, PAST)
            },
        )?;
        let refs = Refs::read(&root)?;
        walk(
            &root.open_child(".git")?,
            Path::new(".git"),
            Some("objects"),
            &mut |dir, name, path, _| {
                if names_commit(path) {
                    dir.set_modified(name, PAST)?;
                }
                Ok(())
            },
        )?;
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
                if modified(stat) == PAST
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

    /// Compares a task's checkout with what the generation was built from.
    fn compare(&self, work: &Dir) -> io::Result<Vec<Found>> {
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        let mut added_links = Vec::new();
        let mut relinked = false;
        walk(
            work,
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
                if kind(stat) == FileType::Symlink && !same {
                    relinked |= known.is_some();
                    added_links.push(path.to_owned());
                }
                found.push(Found {
                    path: path.to_owned(),
                    time: modified(stat),
                    same,
                });
                Ok(())
            },
        )?;
        let refs = self.refs.is_some() && self.refs == Refs::read(work)?;
        walk(
            &work.open_child(".git")?,
            Path::new(".git"),
            Some("objects"),
            &mut |_, _, path, stat| {
                found.push(Found {
                    path: path.to_owned(),
                    time: modified(stat),
                    same: refs && names_commit(path),
                });
                Ok(())
            },
        )?;
        for path in ["", ".git"] {
            let name = if path.is_empty() { "." } else { path };
            found.push(Found {
                path: path.into(),
                time: modified(&work.stat(OsStr::new(name))?),
                same: false,
            });
        }
        // For a build script that names no inputs, Cargo compares only the newest file of the package, so a removed
        // file shows only through one that is left. Cargo reads a link's time from its target, so an added link needs
        // the same. No crate's own sources include its manifest.
        let paths: HashSet<_> = found.iter().map(|f| f.path.as_path()).collect();
        let manifests: HashSet<_> = self
            .entries
            .keys()
            .filter(|path| !seen.contains(path.as_str()))
            .map(Path::new)
            .chain(added_links.iter().map(PathBuf::as_path))
            .filter_map(|path| {
                path.ancestors()
                    .skip(1)
                    .map(|dir| dir.join("Cargo.toml"))
                    .find(|manifest| paths.contains(manifest.as_path()))
            })
            .collect();
        // For the same reason a recorded path that now links elsewhere can hide behind a target that did not change,
        // and so can everything below a linked folder.
        for f in &mut found {
            f.same &= !relinked && !manifests.contains(&f.path);
        }
        Ok(found)
    }

    /// Dates a task's checkout for the generation built from `self` and complete at `published`.
    fn apply(&self, work: &Dir, published: i64, continued: bool) -> io::Result<()> {
        // Nothing is dated before everything is read, so an unreadable folder leaves all times alone.
        let found = self.compare(work)?;
        let now = nanos(SystemTime::now());
        let times = if continued {
            raised(&found, published, now)
        } else {
            let current = now.max(published.saturating_add(STEP));
            found
                .iter()
                .map(|f| (f.path.as_path(), if f.same { PAST } else { current }))
                .collect()
        };
        for (path, time) in times {
            let mut dir = work.open_child(".")?;
            for part in path.parent().into_iter().flatten() {
                dir = dir.open_child(part)?;
            }
            dir.set_modified(path.file_name().unwrap_or(OsStr::new(".")), time)?;
        }
        Ok(())
    }
}

impl Store {
    /// Gives the run a private layer over the generation and dates its checkout to match. Without both it starts cold.
    /// `continued`: an earlier run of the task used the checkout.
    pub async fn attach(
        &self,
        owner: &Owner,
        cfg: &slot::ContainerConfig,
        base: (&str, &str),
        (continued, checkout): (bool, &Checkout),
        folder: &Folder,
    ) -> Option<String> {
        let volume = self.layer(owner, cfg, base).await?;
        // Opened once for all of this, so that one swapped meanwhile is neither dated nor given an index.
        let opened = folder
            .opened_work()
            .and_then(|work| Ok((work.at("")?, work)));
        let (dating, work) = match opened {
            Ok(opened) => opened,
            Err(err) => {
                eprintln!("lina-node: starting cold: cannot date the checkout: {err}");
                return None;
            }
        };
        let root = self.root.clone();
        let pin = root.join("runs").join(format!("warm-{}/pin", owner.run));
        let dated = tokio::task::spawn_blocking(move || {
            let generation = root.join("gen").join(fs::read_to_string(pin)?);
            let published = fs::metadata(generation.join("ready.json"))?.modified()?;
            let sources = generation.join(SOURCES);
            // A generation from before this record existed matches nothing.
            let sources: Sources = match disk::present(fs::read(sources))? {
                Some(raw) => serde_json::from_slice(&raw)?,
                None => Sources::default(),
            };
            sources.apply(&dating, nanos(published), continued)
        })
        .await
        .map_err(io::Error::other)
        .and_then(|r| r);
        if let Err(err) = dated {
            eprintln!("lina-node: starting cold: cannot date the checkout: {err}");
            return None;
        }
        if let Err(err) = checkout.refresh_index(&work, &folder.log).await {
            note(
                &folder.log,
                format_args!("the Git index was not refreshed: {err}"),
            );
        }
        Some(volume)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TempDir, git, git_init, write};
    use std::{sync::mpsc, time::Duration};

    #[test]
    fn a_path_the_recipe_wrote_never_counts_as_unchanged() {
        let temp = TempDir::new("recipe-wrote");
        let (work, output) = (temp.path().join("work"), temp.path().join("output"));
        git_init(&work);
        fs::create_dir(&output).unwrap();
        write(&work.join("kept"), "one");
        write(&work.join("made"), "one");
        let sources = Sources::record(&work).unwrap();
        write(&work.join("made"), "two");
        sources.save(&work, &output).unwrap();
        // As in a fresh checkout, both hold what was committed.
        write(&work.join("made"), "one");
        let saved: Sources =
            serde_json::from_slice(&fs::read(output.join(SOURCES)).unwrap()).unwrap();
        let found = saved.compare(&Dir::open(&work, "").unwrap()).unwrap();
        let same = |name: &str| {
            found
                .iter()
                .find(|f| f.path == Path::new(name))
                .unwrap()
                .same
        };
        assert!(same("kept"));
        assert!(!same("made"));
    }

    #[test]
    fn packed_refs_are_read_only_from_a_plain_file_of_limited_size() {
        let temp = TempDir::new("packed-refs");
        let work = temp.path().to_owned();
        git_init(&work);
        write(&work.join("file"), "");
        git(&work, &["add", "file"]);
        git(&work, &["commit", "-qm", "one"]);
        let packed = work.join(".git/packed-refs");
        let read = || {
            let (send, answer) = mpsc::channel();
            let work = Dir::open(&work, "").unwrap();
            std::thread::spawn(move || send.send(Refs::read(&work).unwrap().is_some()));
            answer.recv_timeout(Duration::from_secs(20)).unwrap()
        };
        assert!(read());
        write(&packed, "# pack-refs\n");
        assert!(read());
        fs::File::create(&packed)
            .unwrap()
            .set_len(PACKED_REFS_LIMIT + 1)
            .unwrap();
        assert!(!read());
        fs::remove_file(&packed).unwrap();
        write(&work.join("elsewhere"), "# pack-refs\n");
        std::os::unix::fs::symlink(work.join("elsewhere"), &packed).unwrap();
        assert!(!read());
        fs::remove_file(&packed).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&packed).status();
        assert!(made.unwrap().success());
        assert!(!read());
    }
}
