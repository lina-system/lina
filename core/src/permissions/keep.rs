//! Snapshots the core keeps before a command runs, so the command can be undone (lina#609).
//!
//! What a shell command changes cannot be known before it runs: a variable, a script, a pipe, or a program that
//! deletes without `rm`. So the core keeps the scope a command may write, not its targets: the git work tree or the
//! folder it runs in, and each existing path its text names. A command that only reads keeps nothing
//! ([`scope::read_only`]); the text is never what makes a command safe.
//!
//! In a git work tree, the changes to tracked files are a stash commit held by a ref of the core, with where HEAD
//! was, and every other file, untracked or ignored, goes to the store. Folders a build makes again ([`REBUILT`]) are
//! left out there. Elsewhere every file of the scope goes to the store.
//!
//! The store is by content: a file is kept once whatever its name, and a file whose size, change time and mode match
//! the last manifest of its root is not read again. Nothing is linked or cloned: a link would change with a write in
//! place, and a clone needs a file system that makes one. A scope larger than [`Caps`] cannot be kept, and the
//! command then asks on the approval floor.
//!
//! Everything lives under `LINA_HOME/kept` ([`FOLDER`]), in one layout other keepers can write too:
//! - `objects/<first two hex digits>/<sha256>`: the contents of kept files.
//! - `snapshots/<handle>.json`: a [`Snapshot`], the manifest of each scope of one command.
//! - `latest/<sha256 of the root>.json`: the last manifest of a root, so unchanged files are not read again.
//!
//! An undo puts every scope back as its manifest says: deleted files return, changed files go back, and files the
//! command made go. It runs only while every scope still looks as the command left it (the handle's `after`
//! prints), so it never lands on a newer change.

pub mod archive;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::permissions::policy::command::{self, scope};
use crate::permissions::policy::{read::led, with_homes};

pub mod remote;

/// The folder under the LINA home that holds the store, the snapshots and the latest manifests.
pub const FOLDER: &str = "kept";
const OBJECTS: &str = "objects";
const SNAPSHOTS: &str = "snapshots";
const LATEST: &str = "latest";
/// The folder under the LINA home that holds each conversation's work folder, where its terminal starts when its agent
/// has none of its own (lina#692). It is the one part of the home a snapshot keeps.
pub const WORK: &str = "work";
pub const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 3600);
pub const MOST_ROOM: u64 = 20 << 30;

/// Folders a build or a package manager makes again, left out of a scope inside a git work tree.
pub const REBUILT: &[&str] = &[
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    "dist",
    "build",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".turbo",
    ".parcel-cache",
    ".gradle",
    ".dart_tool",
    "DerivedData",
];

/// The most one command's snapshot holds: files and folders, and bytes of the files the store keeps. Read from
/// `LINA_KEEP_MOST_FILES` and `LINA_KEEP_MOST_BYTES` when set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    pub files: usize,
    pub bytes: u64,
}

fn limit(name: &str) -> Option<u64> {
    std::env::var(name).ok()?.trim().parse().ok()
}

pub(super) fn retention() -> (Duration, u64) {
    let age = limit("LINA_KEEP_DAYS")
        .filter(|&days| days > 0)
        .and_then(|days| days.checked_mul(86_400))
        .map(Duration::from_secs)
        .unwrap_or(KEPT_FOR);
    let room = limit("LINA_KEEP_STORE_BYTES")
        .filter(|&bytes| bytes > 0)
        .unwrap_or(MOST_ROOM);
    (age, room)
}

impl Caps {
    pub const DEFAULT: Self = Self {
        files: 200_000,
        bytes: 2 << 30,
    };

    pub fn from_env() -> Self {
        Self {
            files: limit("LINA_KEEP_MOST_FILES")
                .and_then(|n| usize::try_from(n).ok())
                .unwrap_or(Self::DEFAULT.files),
            bytes: limit("LINA_KEEP_MOST_BYTES").unwrap_or(Self::DEFAULT.bytes),
        }
    }
}

/// Where a command runs.
pub struct Place<'a> {
    pub workdir: &'a Path,
    /// The home folder `~` and `$HOME` name, when there is one.
    pub home: Option<&'a Path>,
    /// The conversation's scratch folder: disposable, so nothing in it is kept.
    pub scratch: Option<&'a Path>,
    /// The folder that holds the store ([`FOLDER`] under the LINA home).
    pub kept: &'a Path,
}

/// The undo handle of a decision row: which snapshot, its roots, and how each looked once the command ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handle {
    pub id: Uuid,
    pub roots: Vec<Root>,
    /// One print per root of how it looked once the command ended; `None` inside when it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<Option<String>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Root {
    pub path: PathBuf,
    /// The top of a git work tree, whose tracked files git restores.
    pub git: bool,
    /// The folder the command runs in and the paths it names, under the root: never left out as build output.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asked: Vec<PathBuf>,
    /// A work tree with no commit yet: its `.git` is kept as files of the scope, since no stash can hold its index.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unborn: bool,
}

/// The manifests of one command's scopes, `snapshots/<id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: Uuid,
    pub scopes: Vec<Scope>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scope {
    pub root: PathBuf,
    /// The top of a git work tree: its tracked files are git's, and [`REBUILT`] folders are left out.
    #[serde(default)]
    pub git: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<Repo>,
    /// Every entry the store holds, by its path under the root (empty for the root itself).
    pub files: Vec<File>,
    /// A work tree's own `.git`, by its path under the root: the copy an undo rebuilds the repository from when the
    /// command removed it, since the ref that holds the changes lives there.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub git_dir: Vec<File>,
}

/// Where a work tree's HEAD was, and its uncommitted changes to tracked files as a stash commit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repo {
    pub head: String,
    pub branch: Option<String>,
    pub stash: Option<String>,
    /// The ref that keeps `stash`, or `head` when there is none, from git's cleanup.
    pub reference: String,
    /// A digest of the index, to tell whether the command changed it.
    #[serde(default)]
    pub index: String,
    /// Every path git tracked when the snapshot was made (see [`tracked_by`]), for an undo that cannot ask git.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracked: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub path: PathBuf,
    pub kind: Kind,
    pub mode: u32,
    pub size: u64,
    /// Change time (ctime) in nanoseconds since the epoch: any write moves it, also one that keeps the modification
    /// time.
    pub changed: i128,
    /// Modification time in nanoseconds since the epoch, which an undo puts back.
    #[serde(default)]
    pub modified: i128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<PathBuf>,
    /// The inode it was read from, to tell a file replaced with the same size and time.
    #[serde(default)]
    pub inode: u64,
    /// A file git tracks: git, not the store, holds its bytes.
    #[serde(default)]
    pub tracked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Dir,
    File,
    Link,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unkept {
    /// The scope holds more than [`Caps`].
    TooLarge,
    /// The scope would be the root, the home folder, or a folder that holds the store.
    Inside(PathBuf),
    Failed(String),
}

impl Unkept {
    pub fn why(&self) -> String {
        match self {
            Self::TooLarge => {
                "no copy could be kept: what it may change is too large to keep".into()
            }
            Self::Inside(p) => format!("no copy could be kept of {}", p.display()),
            Self::Failed(e) => format!("no copy could be kept: {e}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unrestored {
    /// The command's end has not been seen yet, so there is nothing to compare with.
    Unsettled,
    /// These roots changed after the command, and an undo would land on the newer change.
    Changed(Vec<PathBuf>),
    Failed(String),
}

/// Keeps the scope `command` may write, with the caps of the environment. `None` for a command that only reads.
pub fn command(command: &str, place: &Place) -> Result<Option<Handle>, Unkept> {
    command_within(command, place, Caps::from_env())
}

pub fn command_within(command: &str, place: &Place, caps: Caps) -> Result<Option<Handle>, Unkept> {
    if scope::read_only(command) {
        return Ok(None);
    }
    within(Target::Command(command), place, caps)
}

/// Keeps the files a file tool writes (lina#613), each as it is or, for one not there yet, the nearest folder above it
/// that is, so an undo removes what the write made.
pub fn files(paths: &[PathBuf], place: &Place) -> Result<Option<Handle>, Unkept> {
    within(Target::Files(paths), place, Caps::from_env())
}

/// What a snapshot is taken for: the scope a command may write, or the files a file tool writes.
#[derive(Clone, Copy)]
enum Target<'a> {
    Command(&'a str),
    Files(&'a [PathBuf]),
}

fn within(target: Target, place: &Place, caps: Caps) -> Result<Option<Handle>, Unkept> {
    // Until its manifest is written, nothing names the files a snapshot stores: collection waits for it.
    let _held = hold(place.kept, false).map_err(failed(place.kept))?;
    within_locked(target, place, caps)
}

fn within_locked(target: Target, place: &Place, caps: Caps) -> Result<Option<Handle>, Unkept> {
    let id = Uuid::new_v4();
    // A symlink in a scope that leads out of every scope lets a write through it change what lies there: what it
    // leads to is kept as a named path would be, until no link leads anywhere new.
    let mut also: Vec<PathBuf> = Vec::new();
    let (roots, scopes) = loop {
        let roots = roots(target, place, &also)?;
        if roots.is_empty() {
            return Ok(None);
        }
        let mut budget = Budget {
            caps,
            files: 0,
            bytes: 0,
        };
        let mut scopes = Vec::new();
        for (n, root) in roots.iter().enumerate() {
            let made = logged(&format!("snapshot {}", root.path.display()), || {
                snapshot(place.kept, id, n, root, &mut budget)
            });
            match made {
                Ok(scope) => scopes.push(scope),
                Err(e) => {
                    drop_refs(&scopes);
                    return Err(e);
                }
            }
        }
        let new: Vec<PathBuf> = outbound(&roots, &scopes)
            .into_iter()
            .filter(|t| !also.contains(t))
            .collect();
        if new.is_empty() {
            break (roots, scopes);
        }
        drop_refs(&scopes);
        also.extend(new);
        if also.len() > MOST_LINKED {
            return Err(Unkept::Failed(
                "its symlinks lead to too many places".into(),
            ));
        }
    };
    let snapshot = Snapshot { id, scopes };
    if let Err(e) = write_json(&stored(place.kept, id), &snapshot) {
        drop_refs(&snapshot.scopes);
        return Err(Unkept::Failed(e.to_string()));
    }
    for scope in &snapshot.scopes {
        let last: Vec<&File> = scope.files.iter().chain(&scope.git_dir).collect();
        let _ = write_json(&latest(place.kept, &scope.root), &last);
    }
    Ok(Some(Handle {
        id,
        roots,
        after: None,
    }))
}

/// The most places outside its scopes the symlinks in a command's scopes may lead to.
const MOST_LINKED: usize = 64;

/// Where the symlinks in `scopes` lead that lies in none of `roots`.
fn outbound(roots: &[Root], scopes: &[Scope]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = scopes
        .iter()
        .flat_map(|s| {
            s.files
                .iter()
                .filter(|f| f.kind == Kind::Link)
                .map(|f| at(&s.root, &f.path))
        })
        .filter_map(|link| fs::canonicalize(link).ok())
        .filter(|t| !roots.iter().any(|r| t.starts_with(&r.path)))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Where a handle's snapshot is written.
pub fn stored(kept: &Path, id: Uuid) -> PathBuf {
    kept.join(SNAPSHOTS).join(format!("{id}.json"))
}

fn latest(kept: &Path, root: &Path) -> PathBuf {
    kept.join(LATEST).join(format!(
        "{}.json",
        base16ct::lower::encode_string(&Sha256::digest(root.as_os_str().as_encoded_bytes()))
    ))
}

fn object(kept: &Path, hash: &str) -> PathBuf {
    kept.join(OBJECTS).join(&hash[..2]).join(hash)
}

/// For a command, the folder it runs in and each existing path its text names; for a file tool, each file or the
/// nearest folder above one not there yet. Then the paths in `also`, each widened to the top of its git work tree, with any root inside
/// another left out. Nothing in the scratch folder or the core's own folder (the one that holds the store) is kept,
/// except the work folders in it ([`WORK`]), so a command that names a file there cannot be undone.
fn roots(target: Target, place: &Place, also: &[PathBuf]) -> Result<Vec<Root>, Unkept> {
    let workdir = fs::canonicalize(place.workdir).unwrap_or_else(|_| place.workdir.to_owned());
    let scratch = place
        .scratch
        .map(|s| fs::canonicalize(s).unwrap_or_else(|_| s.to_owned()));
    let home = place
        .home
        .map(|h| fs::canonicalize(h).unwrap_or_else(|_| h.to_owned()));
    let kept = fs::canonicalize(place.kept).unwrap_or_else(|_| place.kept.to_owned());
    let own = kept.parent().map(Path::to_owned);
    let work = own.as_ref().map(|o| o.join(WORK));
    // The core's own folder but for what is kept or disposable in it.
    let inside = |p: &Path| {
        own.as_ref().is_some_and(|o| p.starts_with(o))
            && !work.as_ref().is_some_and(|w| p.starts_with(w))
            && !scratch.as_ref().is_some_and(|s| p.starts_with(s))
    };
    // A file there that a command names. Most words of a command are no paths, so where it runs in that folder, a word
    // that names nothing there does not count.
    let in_core = |path: &Path| {
        let no_path =
            path.symlink_metadata().is_err() && inside(&workdir) && path.starts_with(&workdir);
        !no_path && (inside(path) || inside(&led(path)))
    };
    let mut found: Vec<Root> = Vec::new();
    let (first, named): (Option<PathBuf>, Vec<PathBuf>) = match target {
        // Every path of one plain `ssh` call to one host lies on that host, which no copy here holds (lina#614).
        Target::Command(command) if command::ssh_host(command).is_some() => {
            (Some(workdir.clone()), Vec::new())
        }
        Target::Command(command) => {
            let command = own
                .as_ref()
                .map_or_else(|| command.to_owned(), |o| with_homes(command, o));
            // A skill's own script that the command runs is read, not written.
            let command = scope::without_programs(&command, |word| {
                resolve(word, &workdir, place)
                    .zip(own.as_deref())
                    .is_some_and(|(p, o)| in_skill(&p, o))
            });
            let named: Vec<PathBuf> = scope::named(&command)
                .into_iter()
                .chain(scope::relative(&command))
                .filter_map(|w| resolve(&w, &workdir, place))
                .collect();
            if let Some(path) = named.iter().find(|p| in_core(p)) {
                return Err(Unkept::Inside(path.clone()));
            }
            (Some(workdir.clone()), named)
        }
        Target::Files(paths) => (
            None,
            paths
                .iter()
                .filter_map(|p| p.ancestors().find(|a| a.symlink_metadata().is_ok()))
                .map(Path::to_owned)
                .collect(),
        ),
    };
    let named = named
        .into_iter()
        // A named symlink is kept as itself, which `rm` removes, and its target, which a write through it changes.
        .flat_map(|p| {
            let target = p.is_symlink().then(|| fs::canonicalize(&p).ok()).flatten();
            std::iter::once(p).chain(target)
        })
        .chain(also.iter().cloned())
        .filter(|p| p.symlink_metadata().is_ok());
    for (n, path) in first.iter().cloned().chain(named).enumerate() {
        // A file tool's write is let through only on a copy of every file it writes: one left out asks.
        let leave_out = |path: PathBuf| match target {
            Target::Command(_) => Ok(()),
            Target::Files(_) => Err(Unkept::Inside(path)),
        };
        if scratch.as_ref().is_some_and(|s| path.starts_with(s)) {
            leave_out(path)?;
            continue;
        }
        // A path the command names that holds the store, or lies in it, could delete the copy an undo needs. The
        // folder it runs in may hold the core's folder: a snapshot leaves that folder out.
        if path.starts_with(&kept) || ((first.is_none() || n > 0) && kept.starts_with(&path)) {
            return Err(Unkept::Inside(path));
        }
        // The core's own folder holds its state and the engine's, which a command's undo must never roll back.
        if own.as_ref().is_some_and(|o| path.starts_with(o))
            && !work.as_ref().is_some_and(|w| path.starts_with(w))
        {
            leave_out(path)?;
            continue;
        }
        let dir = if path.is_dir() && !path.is_symlink() {
            path.as_path()
        } else {
            path.parent().unwrap_or(&path)
        };
        let root = match git(dir, &["rev-parse", "--show-toplevel"]) {
            Some(top) if !top.is_empty() => {
                let top = PathBuf::from(top);
                let asked = path
                    .strip_prefix(&top)
                    .ok()
                    .filter(|a| !a.as_os_str().is_empty())
                    .map(Path::to_owned);
                let unborn = git(&top, &["rev-parse", "-q", "--verify", "HEAD"]).is_none();
                Root {
                    path: top,
                    git: true,
                    asked: asked.into_iter().collect(),
                    unborn,
                }
            }
            _ => Root {
                path,
                git: false,
                asked: Vec::new(),
                unborn: false,
            },
        };
        let p = &root.path;
        if p.parent().is_none() || Some(p) == home.as_ref() {
            return Err(Unkept::Inside(p.clone()));
        }
        match found.iter_mut().find(|r| r.path == root.path) {
            Some(r) => r.asked.extend(root.asked),
            None => found.push(root),
        }
    }
    // A file not there yet is kept by a folder above it, and the file itself is still a path the write names: else a
    // new `build/AGENTS.md` would be left out as build output and an undo would leave it.
    if let Target::Files(paths) = target {
        let real = |p: &Path| {
            let there = p.ancestors().find(|a| a.symlink_metadata().is_ok())?;
            Some(
                fs::canonicalize(there)
                    .ok()?
                    .join(p.strip_prefix(there).ok()?),
            )
        };
        for root in found.iter_mut().filter(|r| r.git) {
            root.asked.extend(
                paths
                    .iter()
                    .filter_map(|p| real(p))
                    .filter_map(|p| Some(p.strip_prefix(&root.path).ok()?.to_owned()))
                    .filter(|a| !a.as_os_str().is_empty()),
            );
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    let mut roots: Vec<Root> = Vec::new();
    for root in found {
        // A work tree's snapshot leaves its `.git` out, so a root inside it keeps a scope of its own.
        let holds = |r: &Root| {
            root.path.starts_with(&r.path) && !(r.git && root.path.starts_with(r.path.join(".git")))
        };
        match roots.iter_mut().find(|r| holds(r)) {
            Some(r) => {
                let under = root
                    .path
                    .strip_prefix(&r.path)
                    .unwrap_or(&root.path)
                    .to_owned();
                r.asked.extend(root.asked.iter().map(|a| under.join(a)));
                r.asked.push(under);
            }
            None => roots.push(root),
        }
    }
    for r in &mut roots {
        r.asked.sort();
        r.asked.dedup();
    }
    Ok(roots)
}

/// Whether `path` is a file that lies, with its links followed, in a skill folder of the core's folder `own`: `skills`,
/// or `agents/<name>/skills`.
fn in_skill(path: &Path, own: &Path) -> bool {
    let agent = path
        .strip_prefix(own.join("agents"))
        .ok()
        .and_then(|rest| rest.components().next())
        .map(|name| own.join("agents").join(name));
    let home = agent.as_deref().unwrap_or(own);
    let skills = home.join("skills");
    path.is_file()
        && path.starts_with(&skills)
        && fs::canonicalize(path)
            .ok()
            .zip(fs::canonicalize(&skills).ok())
            .is_some_and(|(real, skills)| real.starts_with(skills))
}

/// A word of the command as a path: `~` and `$HOME` under the home folder, `$TMPDIR` under the scratch folder, a
/// relative word under the folder it runs in. A `..` after a symlink leaves the folder the link points to.
fn resolve(word: &str, workdir: &Path, place: &Place) -> Option<PathBuf> {
    let (base, rest) = if word == "~" || word.starts_with("~/") {
        (place.home?.to_owned(), &word[1..])
    } else if let Some(rest) = ["$HOME", "${HOME}"]
        .iter()
        .find_map(|k| word.strip_prefix(k))
    {
        (place.home?.to_owned(), rest)
    } else if let Some(rest) = ["$TMPDIR", "${TMPDIR}"]
        .iter()
        .find_map(|k| word.strip_prefix(k))
    {
        (place.scratch?.to_owned(), rest)
    } else if word.starts_with('/') {
        (PathBuf::from("/"), word)
    } else {
        (workdir.to_owned(), word)
    };
    let mut out = base;
    for c in Path::new(rest.trim_start_matches('/')).components() {
        match c {
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                if let Ok(real) = fs::canonicalize(&out) {
                    out = real;
                }
                out.pop();
            }
            Component::Normal(n) => out.push(n),
        }
    }
    // The last name stays as written: a symlink there is what the command names.
    let led = match (out.parent(), out.file_name()) {
        (Some(parent), Some(name)) => fs::canonicalize(parent).map(|p| p.join(name)).ok(),
        _ => None,
    };
    Some(led.unwrap_or_else(|| fs::canonicalize(&out).unwrap_or(out)))
}

struct Budget {
    caps: Caps,
    files: usize,
    bytes: u64,
}

impl Budget {
    fn entry(&mut self) -> Result<(), Unkept> {
        self.files += 1;
        if self.files > self.caps.files {
            Err(Unkept::TooLarge)
        } else {
            Ok(())
        }
    }

    fn file(&mut self, bytes: u64) -> Result<(), Unkept> {
        self.bytes += bytes;
        if self.bytes > self.caps.bytes {
            Err(Unkept::TooLarge)
        } else {
            Ok(())
        }
    }
}

fn failed(path: &Path) -> impl Fn(io::Error) -> Unkept + '_ {
    move |e| Unkept::Failed(format!("{}: {e}", path.display()))
}

fn snapshot(
    kept: &Path,
    id: Uuid,
    n: usize,
    root: &Root,
    budget: &mut Budget,
) -> Result<Scope, Unkept> {
    let head = root
        .git
        .then(|| git(&root.path, &["rev-parse", "-q", "--verify", "HEAD"]))
        .flatten();
    let repo = match head {
        Some(head) => {
            // A failed stash (a merge in conflict) is not a clean tree: nothing is kept, so the command asks.
            let stash = git(&root.path, &["stash", "create"]).ok_or_else(|| {
                Unkept::Failed(format!(
                    "could not stash the changes of {}",
                    root.path.display()
                ))
            })?;
            let stash = (!stash.is_empty()).then_some(stash);
            let reference = format!("refs/lina/kept/{id}-{n}");
            let held = stash.as_deref().unwrap_or(&head);
            git(&root.path, &["update-ref", &reference, held]).ok_or_else(|| {
                Unkept::Failed(format!(
                    "could not hold the changes of {}",
                    root.path.display()
                ))
            })?;
            let branch = git(&root.path, &["symbolic-ref", "-q", "--short", "HEAD"]);
            let mut repo = Repo {
                head,
                branch,
                stash,
                reference,
                index: index_digest(&root.path),
                tracked: Vec::new(),
            };
            repo.tracked = tracked_by(&root.path, &repo);
            Some(repo)
        }
        None => None,
    };
    let last: HashMap<PathBuf, File> = fs::read(latest(kept, &root.path))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<File>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|f| (f.path.clone(), f))
        .collect();
    let mut files = Vec::new();
    let leave = Leave::of(
        &root.path,
        root.git,
        kept.parent(),
        &root.asked,
        root.unborn,
    );
    // Git holds the bytes of a tracked file only where there is a commit to put the tree back on.
    let none = HashSet::new();
    let tracked = if repo.is_some() {
        &leave.tracked
    } else {
        &none
    };
    let walked = walk(&root.path, &leave, &mut |rel, meta| {
        budget.entry()?;
        let mut file = describe(&root.path, rel, meta)?;
        file.tracked = file.kind == Kind::File && tracked.contains(rel);
        if file.kind == Kind::File && !file.tracked {
            budget.file(file.size)?;
        }
        files.push(file);
        Ok(())
    });
    // The ref holding the changes lives in `.git`, which the command may remove with the work tree: keep it too.
    let mut git_dir = Vec::new();
    let walked = walked.and_then(|()| {
        if repo.is_none() {
            return Ok(());
        }
        let dir = root.path.join(".git");
        walk(
            &dir,
            &Leave::of(&dir, false, None, &[], false),
            &mut |rel, meta| {
                budget.entry()?;
                let mut file = describe(&dir, rel, meta)?;
                file.path = at(Path::new(".git"), rel);
                if file.kind == Kind::File {
                    budget.file(file.size)?;
                }
                git_dir.push(file);
                Ok(())
            },
        )
    });
    // Nothing is stored before the whole root fits the limits, so a scope too large to keep asks once it is counted,
    // not after up to the limit's bytes were copied (lina#611).
    let walked = walked.and_then(|()| {
        files
            .iter_mut()
            .chain(git_dir.iter_mut())
            .filter(|f| f.kind == Kind::File && !f.tracked)
            .try_for_each(|file| {
                file.hash = Some(match last.get(&file.path) {
                    Some(l)
                        if same(l, file)
                            && l.hash.as_deref().is_some_and(|h| object(kept, h).exists()) =>
                    {
                        l.hash.clone().unwrap_or_default()
                    }
                    _ => put(kept, &at(&root.path, &file.path))?,
                });
                Ok(())
            })
    });
    if let Err(e) = walked {
        if let Some(r) = &repo {
            let _ = git(&root.path, &["update-ref", "-d", &r.reference]);
        }
        return Err(e);
    }
    Ok(Scope {
        root: root.path.clone(),
        git: root.git,
        repo,
        files,
        git_dir,
    })
}

/// The path of an entry: the root itself for the empty path, which `join` would end with a slash.
fn at(root: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() {
        root.to_owned()
    } else {
        root.join(rel)
    }
}

fn same(a: &File, b: &File) -> bool {
    a.kind == b.kind
        && a.size == b.size
        && a.changed == b.changed
        && a.mode == b.mode
        && a.inode == b.inode
}

/// What a walk leaves out besides the root's own `.git`: the core's own folder, and in a work tree what sits in a
/// [`REBUILT`] folder under the paths the command was asked about, unless git tracks it.
struct Leave {
    git: bool,
    /// Walk the root's own `.git` as files of the scope.
    with_git: bool,
    asked: Vec<PathBuf>,
    /// The core's own folder under the root, when the root holds it.
    own: Option<PathBuf>,
    /// The tracked files whose bytes git holds: not those it is told to leave alone.
    tracked: HashSet<PathBuf>,
    /// Every file git tracks, and the folders they are in, which a build folder keeps.
    every: HashSet<PathBuf>,
    tracked_dirs: HashSet<PathBuf>,
}

impl Leave {
    fn of(root: &Path, git: bool, own: Option<&Path>, asked: &[PathBuf], with_git: bool) -> Self {
        let listed: Vec<(String, PathBuf)> = if git {
            self::git(root, &["ls-files", "-v", "-z"])
                .unwrap_or_default()
                .split('\0')
                .filter_map(|n| n.split_once(' '))
                .map(|(tag, n)| (tag.to_owned(), PathBuf::from(n)))
                .collect()
        } else {
            Vec::new()
        };
        // A file marked assume-unchanged or skip-worktree keeps edits a stash leaves out, and git, running no filter,
        // would put back the bytes it holds of a filtered file, not the file's own: the store keeps the bytes of both.
        let filtered = if listed.is_empty() {
            HashSet::new()
        } else {
            filtered(root)
        };
        let tracked: HashSet<PathBuf> = listed
            .iter()
            .filter(|(tag, n)| {
                tag.chars().all(|c| c.is_ascii_uppercase() && c != 'S') && !filtered.contains(n)
            })
            .map(|(_, n)| n.clone())
            .collect();
        let every: HashSet<PathBuf> = listed.into_iter().map(|(_, n)| n).collect();
        let tracked_dirs = every
            .iter()
            .flat_map(|t| t.ancestors().skip(1).map(Path::to_owned))
            .filter(|d| !d.as_os_str().is_empty())
            .collect();
        let own = own
            .map(|o| fs::canonicalize(o).unwrap_or_else(|_| o.to_owned()))
            .and_then(|o| o.strip_prefix(root).ok().map(Path::to_owned))
            .filter(|o| !o.as_os_str().is_empty());
        Self {
            git,
            with_git,
            asked: asked.to_vec(),
            own,
            tracked,
            every,
            tracked_dirs,
        }
    }

    fn out(&self, rel: &Path, dir: bool) -> bool {
        if self.own.as_deref() == Some(rel) {
            return true;
        }
        // A folder on the way to a path the command was asked about is never build output to it, and only the
        // folders below that path are judged.
        if self.asked.iter().any(|a| a.starts_with(rel)) {
            return false;
        }
        let below = self
            .asked
            .iter()
            .filter_map(|a| rel.strip_prefix(a).ok())
            .min_by_key(|b| b.components().count())
            .unwrap_or(rel);
        self.git
            && below
                .components()
                .any(|c| REBUILT.iter().any(|r| c.as_os_str() == *r))
            && !if dir {
                self.tracked_dirs.contains(rel)
            } else {
                self.every.contains(rel)
            }
    }
}

/// Visits `root` and, for a folder, everything under it, parents first, by path under the root, leaving out what
/// `leave` says; a symlink is not followed.
fn walk(
    root: &Path,
    leave: &Leave,
    visit: &mut dyn FnMut(&Path, &fs::Metadata) -> Result<(), Unkept>,
) -> Result<(), Unkept> {
    let meta = match root.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(failed(root)(e)),
    };
    if !kept_kind(&meta) {
        return Ok(());
    }
    visit(Path::new(""), &meta)?;
    if !meta.is_dir() {
        return Ok(());
    }
    let mut pending = vec![PathBuf::new()];
    while let Some(rel) = pending.pop() {
        let dir = root.join(&rel);
        let mut names: Vec<OsString> = fs::read_dir(&dir)
            .map_err(failed(&dir))?
            .flatten()
            .map(|e| e.file_name())
            .collect();
        names.sort();
        for name in names {
            let child = rel.join(&name);
            if rel.as_os_str().is_empty() && name == ".git" && !leave.with_git {
                continue;
            }
            let path = root.join(&child);
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if !kept_kind(&meta) || leave.out(&child, meta.is_dir()) {
                continue;
            }
            visit(&child, &meta)?;
            if meta.is_dir() {
                pending.push(child);
            }
        }
    }
    Ok(())
}

/// Everything under `dir` as it is on disk, nothing left out, by path under the scope's root.
fn everything_under(root: &Path, dir: &Path) -> Vec<(PathBuf, fs::Metadata)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_owned()];
    while let Some(rel) = pending.pop() {
        for e in fs::read_dir(at(root, &rel)).into_iter().flatten().flatten() {
            let child = rel.join(e.file_name());
            let Ok(meta) = at(root, &child).symlink_metadata() else {
                continue;
            };
            if meta.is_dir() {
                pending.push(child.clone());
            }
            found.push((child, meta));
        }
    }
    found
}

/// A folder, a file or a symlink: a device, a pipe or a socket holds nothing to keep.
fn kept_kind(meta: &fs::Metadata) -> bool {
    let t = meta.file_type();
    t.is_dir() || t.is_file() || t.is_symlink()
}

fn describe(root: &Path, rel: &Path, meta: &fs::Metadata) -> Result<File, Unkept> {
    let t = meta.file_type();
    let kind = if t.is_dir() {
        Kind::Dir
    } else if t.is_symlink() {
        Kind::Link
    } else {
        Kind::File
    };
    let target = match kind {
        Kind::Link => Some(fs::read_link(at(root, rel)).map_err(failed(&at(root, rel)))?),
        _ => None,
    };
    Ok(File {
        path: rel.to_owned(),
        kind,
        mode: meta.permissions().mode() & 0o7777,
        size: if kind == Kind::File { meta.len() } else { 0 },
        changed: changed(meta),
        modified: modified(meta),
        hash: None,
        target,
        inode: meta.ino(),
        tracked: false,
    })
}

fn changed(meta: &fs::Metadata) -> i128 {
    i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec())
}

fn modified(meta: &fs::Metadata) -> i128 {
    i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec())
}

/// Copies `path` into the store under the hash of its bytes, once; gives the hash.
fn put(kept: &Path, path: &Path) -> Result<String, Unkept> {
    let tmp_dir = kept.join(OBJECTS).join("tmp");
    private_dir(kept).map_err(failed(kept))?;
    fs::create_dir_all(&tmp_dir).map_err(failed(&tmp_dir))?;
    let tmp = tmp_dir.join(Uuid::new_v4().simple().to_string());
    let copied = (|| -> io::Result<String> {
        let mut from = fs::File::open(path)?;
        let mut to = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = from.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hash.update(&buf[..n]);
            to.write_all(&buf[..n])?;
        }
        to.sync_all()?;
        Ok(base16ct::lower::encode_string(&hash.finalize()))
    })();
    let hash = match copied {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(failed(path)(e));
        }
    };
    let at = object(kept, &hash);
    if at.exists() {
        let _ = fs::remove_file(&tmp);
    } else {
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent).map_err(failed(parent))?;
        }
        fs::rename(&tmp, &at).map_err(failed(&at))?;
    }
    Ok(hash)
}

/// The store holds the person's files as they were, secrets too, so only its owner may read it.
pub(crate) fn private_dir(kept: &Path) -> io::Result<()> {
    fs::create_dir_all(kept)?;
    fs::set_permissions(kept, fs::Permissions::from_mode(0o700))
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(kept) = path.parent().and_then(Path::parent) {
        private_dir(kept)?;
    }
    let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
    fs::write(&tmp, serde_json::to_vec(value).map_err(io::Error::other)?)?;
    fs::rename(&tmp, path)
}

fn read_snapshot(kept: &Path, id: Uuid) -> Option<Snapshot> {
    serde_json::from_slice(&fs::read(stored(kept, id)).ok()?).ok()
}

fn drop_refs(scopes: &[Scope]) {
    for scope in scopes {
        if let Some(repo) = &scope.repo {
            let _ = git(&scope.root, &["update-ref", "-d", &repo.reference]);
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    logged(
        &format!("git {} in {}", args.join(" "), dir.display()),
        || git_run(dir, args),
    )
}

/// Writes a line before and after each step that touches the file system, so a step that hangs is named in the log.
fn logged<R>(what: &str, step: impl FnOnce() -> R) -> R {
    eprintln!("lina-core: keep: {what}");
    let started = std::time::Instant::now();
    let out = step();
    eprintln!(
        "lina-core: keep: {what}: {} ms",
        started.elapsed().as_millis()
    );
    out
}

/// What a git probe keeps of the core's environment: what an agent's terminal gets, and none of the core's keys.
const GIT_ENV: [&str; 5] = ["PATH", "HOME", "USER", "LANG", "TMPDIR"];

/// The settings the keeper's git runs with whatever the repository's or the user's config says: no config of the user
/// or the system, and no hook, fsmonitor, external diff or submodule, each of which runs a program.
const GIT_SETTINGS: [&str; 8] = [
    "core.fsmonitor=false",
    "core.hooksPath=/dev/null",
    "diff.external=",
    "submodule.recurse=false",
    "core.sshCommand=",
    "core.askPass=",
    "credential.helper=",
    "gpg.program=",
];

/// The settings of any config the keeper's git takes on: each only shapes the bytes git writes for a tracked file, and
/// names no program, so an undo puts back the bytes the user's own git wrote.
const GIT_BYTES: [&str; 4] = [
    "core.autocrlf",
    "core.eol",
    "core.symlinks",
    "core.attributesfile",
];

/// Runs git in a repository the agent may have configured, so with none of the core's keys in its environment, with
/// no program the repository's, the user's or the system's config names (every filter runs nothing, and every merge
/// driver is git's own text merge), and of the user's and the system's config only [`GIT_BYTES`].
fn git_run(dir: &Path, args: &[&str]) -> Option<String> {
    let mut settings: Vec<String> = GIT_SETTINGS.iter().map(|s| (*s).to_owned()).collect();
    let pattern = format!(
        r"^(filter|merge)\.|^({})$",
        GIT_BYTES.join("|").replace('.', r"\.")
    );
    // Reading config runs nothing, so this one call may read the user's and the system's.
    let config = git_once(
        dir,
        &settings,
        &["config", "-z", "--get-regexp", &pattern],
        true,
    )
    .unwrap_or_default();
    // Each entry is `key NL value`, or the key alone for a boolean set with no value.
    let entries: Vec<(&str, Option<&str>)> = config
        .split('\0')
        .filter(|e| !e.is_empty())
        .map(|e| e.split_once('\n').map_or((e, None), |(k, v)| (k, Some(v))))
        .collect();
    let mut drivers: Vec<(&str, &str)> = entries
        .iter()
        .filter_map(|(key, _)| {
            let (section, rest) = key.split_once('.')?;
            Some((section, rest.rsplit_once('.')?.0))
        })
        .filter(|(section, _)| matches!(*section, "filter" | "merge"))
        .collect();
    drivers.sort_unstable();
    drivers.dedup();
    for (section, name) in drivers {
        settings.extend(match section {
            "filter" => ["clean=", "smudge=", "process=", "required=false"]
                .map(|s| format!("filter.{name}.{s}"))
                .to_vec(),
            _ => vec![format!("merge.{name}.driver=git merge-file -q %A %O %B")],
        });
    }
    // The last value read is the one git uses.
    for (key, value) in entries.iter().filter(|(k, _)| GIT_BYTES.contains(k)) {
        settings.push(value.map_or_else(|| (*key).to_owned(), |v| format!("{key}={v}")));
    }
    git_once(dir, &settings, args, false)
}

/// Runs git with `settings`, reading the user's and the system's config only when `user_config`.
fn git_once(dir: &Path, settings: &[String], args: &[&str], user_config: bool) -> Option<String> {
    let mut command = Command::new("git");
    command
        .env_clear()
        .envs(
            GIT_ENV
                .iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
        )
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0");
    if !user_config {
        command
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
    }
    let out = command
        .args(settings.iter().flat_map(|s| ["-c", s.as_str()]))
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

/// How a root looks at one moment, without reading any file's bytes: for a work tree its HEAD, branch and index,
/// and every entry's kind, mode, size, change time and inode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoState>,
    pub files: Vec<File>,
    /// The files of the work tree's own `.git` the snapshot holds that were missing once the command ended: an undo
    /// puts each back (lina#693).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<Gone>,
}

/// A file of `.git` missing once the command ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gone {
    pub path: PathBuf,
    /// For a loose ref, what the ref resolved to then, packed or loose: `git pack-refs` removes the file and keeps
    /// the ref, and an undo must not put an old value back over one packed later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<String>,
}

/// What the ref a file of `.git/refs` names resolves to now; `None` for a ref that is gone or any other file.
fn resolved(root: &Path, rel: &Path) -> Option<String> {
    let name = rel
        .strip_prefix(".git")
        .ok()
        .filter(|r| r.starts_with("refs"))?;
    git(
        root,
        &["rev-parse", "-q", "--verify", &name.to_string_lossy()],
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoState {
    pub head: Option<String>,
    pub branch: Option<String>,
    pub index: String,
    /// The commit each local branch points at, by name: an undo checks out the branch HEAD was on.
    #[serde(default)]
    pub tips: BTreeMap<String, String>,
}

fn index_digest(repo: &Path) -> String {
    base16ct::lower::encode_string(&Sha256::digest(
        git(repo, &["ls-files", "-s", "-z"])
            .unwrap_or_default()
            .as_bytes(),
    ))
}

fn state(root: &Root, own: Option<&Path>) -> Option<State> {
    let repo = root.git.then(|| RepoState {
        head: git(&root.path, &["rev-parse", "-q", "--verify", "HEAD"]),
        branch: git(&root.path, &["symbolic-ref", "-q", "--short", "HEAD"]),
        index: index_digest(&root.path),
        tips: git(
            &root.path,
            &[
                "for-each-ref",
                "--format=%(refname:short) %(objectname)",
                "refs/heads",
            ],
        )
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(' '))
        .map(|(b, c)| (b.to_owned(), c.to_owned()))
        .collect(),
    });
    let most = Caps::from_env().files.saturating_mul(2);
    let mut files = Vec::new();
    let leave = Leave::of(&root.path, root.git, own, &root.asked, root.unborn);
    walk(&root.path, &leave, &mut |rel, meta| {
        if files.len() >= most {
            return Err(Unkept::TooLarge);
        }
        let mut file = describe(&root.path, rel, meta)?;
        file.tracked = file.kind == Kind::File && leave.tracked.contains(rel);
        files.push(file);
        Ok(())
    })
    .ok()?;
    Some(State {
        repo,
        files,
        gone: Vec::new(),
    })
}

fn after_path(kept: &Path, id: Uuid) -> PathBuf {
    kept.join(SNAPSHOTS).join(format!("{id}.after.json"))
}

/// Records how each root looks once the command ended, which an undo compares with, and gives a digest per root
/// for the decision row; `None` for a root that could not be read whole.
pub fn prints(kept: &Path, handle: &Handle) -> Vec<Option<String>> {
    let snapshot = read_snapshot(kept, handle.id);
    let states: Vec<Option<State>> = handle
        .roots
        .iter()
        .enumerate()
        .map(|(n, r)| {
            let mut state = state(r, kept.parent())?;
            if let Some(scope) = snapshot.as_ref().and_then(|s| s.scopes.get(n)) {
                state.gone = scope
                    .git_dir
                    .iter()
                    .filter(|f| f.kind != Kind::Dir)
                    .filter(|f| at(&scope.root, &f.path).symlink_metadata().is_err())
                    .map(|f| Gone {
                        path: f.path.clone(),
                        resolved: resolved(&scope.root, &f.path),
                    })
                    .collect();
            }
            Some(state)
        })
        .collect();
    if let Err(e) = write_json(&after_path(kept, handle.id), &states) {
        eprintln!(
            "lina-core: keep: could not record how {} ended: {e}",
            handle.id
        );
        return vec![None; handle.roots.len()];
    }
    states
        .iter()
        .map(|s| {
            s.as_ref()
                .and_then(|s| serde_json::to_vec(s).ok())
                .map(|b| base16ct::lower::encode_string(&Sha256::digest(b)))
        })
        .collect()
}

/// Whether two looks at one entry are the same. A folder's time moves with anything written into it, so a folder is
/// the same while its kind and mode are.
fn alike(a: Option<&File>, b: Option<&File>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) if a.kind == Kind::Dir => b.kind == Kind::Dir && a.mode == b.mode,
        (Some(a), Some(b)) => {
            a.kind == b.kind
                && a.mode == b.mode
                && a.size == b.size
                && a.changed == b.changed
                && a.inode == b.inode
                && a.target == b.target
        }
        _ => false,
    }
}

fn by_path(files: &[File]) -> HashMap<&Path, &File> {
    files.iter().map(|f| (f.path.as_path(), f)).collect()
}

/// Undoes what the command changed: each entry that differs between the snapshot and how the command left it goes
/// back as the snapshot holds it, or goes when the command made it; in a work tree whose HEAD, index or tracked files
/// the command changed, git puts the tree back first. It runs only while each of those still looks as the command
/// left it, so it never lands on a newer change; what changed elsewhere in the scope is left as it is.
pub fn restore(kept: &Path, handle: &Handle) -> Result<(), Unrestored> {
    restore_files(kept, handle)?;
    discard(kept, handle);
    Ok(())
}

fn restore_files(kept: &Path, handle: &Handle) -> Result<(), Unrestored> {
    handle.after.as_ref().ok_or(Unrestored::Unsettled)?;
    let after: Vec<Option<State>> = fs::read(after_path(kept, handle.id))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or(Unrestored::Unsettled)?;
    let snapshot = read_snapshot(kept, handle.id)
        .ok_or_else(|| Unrestored::Failed("the snapshot is gone".into()))?;
    let mut plans = Vec::new();
    let mut changed = Vec::new();
    for (i, (scope, root)) in snapshot.scopes.iter().zip(&handle.roots).enumerate() {
        let (Some(after), Some(now)) =
            (after.get(i).cloned().flatten(), state(root, kept.parent()))
        else {
            changed.push(scope.root.clone());
            continue;
        };
        let (was, left, is) = (
            by_path(&scope.files),
            by_path(&after.files),
            by_path(&now.files),
        );
        // A file of `.git` the command removed goes back, unless something stands there now or its ref moved since.
        let gone: Vec<&File> = scope
            .git_dir
            .iter()
            .filter(|f| after.gone.iter().any(|g| g.path == f.path))
            .collect();
        for g in &after.gone {
            let path = at(&scope.root, &g.path);
            if path.symlink_metadata().is_ok() || resolved(&scope.root, &g.path) != g.resolved {
                changed.push(path);
            }
        }
        let paths: HashSet<&Path> = was.keys().chain(left.keys()).copied().collect();
        // A file the command began or stopped tracking (`git add`, `git rm --cached`) is git's to rewrite, though its
        // bytes did not move.
        let moved = |p: &Path| {
            let (w, l) = (was.get(p), left.get(p));
            !alike(w.copied(), l.copied()) || w.map(|f| f.tracked) != l.map(|f| f.tracked)
        };
        let mut undone: Vec<PathBuf> = paths
            .into_iter()
            .filter(|p| moved(p))
            .map(Path::to_owned)
            .collect();
        undone.sort();
        let repo_moved = scope.repo.as_ref().is_some_and(|r| {
            after.repo.as_ref().is_none_or(|a| {
                a.head.as_deref() != Some(r.head.as_str())
                    || a.branch != r.branch
                    || a.index != r.index
            })
        });
        let is_tracked = |p: &Path| {
            was.get(p).is_some_and(|f| f.tracked) || left.get(p).is_some_and(|f| f.tracked)
        };
        let by_git = scope.repo.is_some() && (repo_moved || undone.iter().any(|p| is_tracked(p)));
        // Git writes every file it tracks, in HEAD, in the kept changes or now, also one missing on disk both before
        // and after the command, so all of them must still be as the command left them.
        // What git tracks as it can tell now, and as it could when the snapshot was made: a command that removed
        // `.git` leaves git telling nothing.
        let blobs: HashSet<PathBuf> = if by_git {
            scope
                .repo
                .iter()
                .flat_map(|r| {
                    tracked_by(&scope.root, r)
                        .into_iter()
                        .chain(r.tracked.iter().cloned())
                })
                .collect()
        } else {
            HashSet::new()
        };
        // A file made where git will make a folder stands in its way too.
        let written: HashSet<PathBuf> = blobs
            .iter()
            .flat_map(|p| p.ancestors().map(Path::to_owned).collect::<Vec<_>>())
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        // Git writes a tracked path whole: what stands at it or under it may be moved out of its way.
        let displaced = |p: &Path| p.ancestors().any(|a| written.contains(a));
        let watched: Vec<&Path> = if by_git {
            left.keys()
                .chain(is.keys())
                .copied()
                .filter(|p| is_tracked(p) || displaced(p) || undone.iter().any(|u| u == p))
                .collect()
        } else {
            undone.iter().map(PathBuf::as_path).collect()
        };
        for p in watched {
            if !alike(left.get(p).copied(), is.get(p).copied()) {
                changed.push(at(&scope.root, p));
            }
        }
        // A folder the undo removes or replaces goes with everything in it, so all of that must be the command's.
        for p in &undone {
            let replaces_dir = is.get(p.as_path()).is_some_and(|f| f.kind == Kind::Dir)
                && was.get(p.as_path()).is_none_or(|f| f.kind != Kind::Dir);
            if !replaces_dir {
                continue;
            }
            for (q, meta) in everything_under(&scope.root, p) {
                let ok = describe(&scope.root, &q, &meta)
                    .is_ok_and(|d| alike(left.get(q.as_path()).copied(), Some(&d)));
                if !ok {
                    changed.push(at(&scope.root, &q));
                }
            }
        }
        // Git checks out the branch HEAD was on, at the commit it points at now: that must be where the command left it.
        let (a, n) = (after.repo.as_ref(), now.repo.as_ref());
        let tip = |r: Option<&RepoState>| {
            scope
                .repo
                .as_ref()
                .and_then(|k| k.branch.as_ref())
                .and_then(|b| r?.tips.get(b).cloned())
        };
        let moved_since = a.map(|r| (&r.head, &r.branch, &r.index))
            != n.map(|r| (&r.head, &r.branch, &r.index))
            || tip(a) != tip(n);
        // A folder standing where git tracks a file or a link goes whole, build folders the walks leave out too.
        for p in &blobs {
            if is.get(p.as_path()).is_some_and(|f| f.kind == Kind::Dir) {
                for (q, meta) in everything_under(&scope.root, p) {
                    let ok = describe(&scope.root, &q, &meta)
                        .is_ok_and(|d| alike(left.get(q.as_path()).copied(), Some(&d)));
                    if !ok {
                        changed.push(at(&scope.root, &q));
                    }
                }
            }
        }
        if by_git && moved_since {
            changed.push(scope.root.clone());
        }
        // What the store holds at or under a path git writes, the command left as it was, but git may move it: it is
        // put back after git wherever git did.
        let rewritten: Vec<PathBuf> = if by_git {
            was.values()
                .filter(|f| !f.tracked && !f.path.as_os_str().is_empty() && displaced(&f.path))
                .filter(|f| !undone.contains(&f.path))
                .map(|f| f.path.clone())
                .collect()
        } else {
            Vec::new()
        };
        let mut files: Vec<(PathBuf, Option<File>)> = undone
            .into_iter()
            .chain(rewritten)
            // What git tracked before the command is git's to put back; anything else the store puts back or removes.
            .filter(|p| !(by_git && was.get(p.as_path()).is_some_and(|f| f.tracked)))
            .map(|p| {
                let was = was.get(p.as_path()).map(|f| (*f).clone());
                (p, was)
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        plans.push((scope, by_git, files, gone));
    }
    if !changed.is_empty() {
        changed.sort();
        changed.dedup();
        return Err(Unrestored::Changed(changed));
    }
    for (scope, by_git, files, gone) in plans {
        for file in gone {
            let path = at(&scope.root, &file.path);
            logged(&format!("put back {}", path.display()), || {
                put_back(kept, file, &path)
            })?;
        }
        if let (true, Some(repo)) = (by_git, &scope.repo) {
            regit(kept, scope, repo)?;
            let switch = match &repo.branch {
                Some(b) => vec!["checkout", "-q", "-f", b.as_str()],
                None => vec!["checkout", "-q", "-f", "--detach", repo.head.as_str()],
            };
            let run = |args: &[&str]| {
                git(&scope.root, args).map(drop).ok_or_else(|| {
                    Unrestored::Failed(format!(
                        "git {} in {}",
                        args.join(" "),
                        scope.root.display()
                    ))
                })
            };
            run(&switch)?;
            run(&["reset", "-q", "--hard", repo.head.as_str()])?;
            if let Some(stash) = &repo.stash {
                clear_for_stash(&scope.root, stash, &repo.head);
                run(&["stash", "apply", "-q", "--index", stash.as_str()])?;
            }
        }
        let mut gone: Vec<&Path> = Vec::new();
        for (rel, was) in &files {
            if gone.iter().any(|g| rel.starts_with(g)) {
                continue;
            }
            let path = at(&scope.root, rel);
            let there = path
                .symlink_metadata()
                .ok()
                .and_then(|m| describe(&scope.root, rel, &m).ok());
            match was {
                // Already as it was: git left it alone, or put it back itself.
                Some(file) if alike(Some(file), there.as_ref()) => {}
                Some(file) => logged(&format!("put back {}", path.display()), || {
                    put_back(kept, file, &path)
                })?,
                None => {
                    logged(&format!("remove {}", path.display()), || {
                        match path.symlink_metadata() {
                            Ok(m) if m.is_dir() => fs::remove_dir_all(&path),
                            Ok(_) => fs::remove_file(&path),
                            Err(_) => Ok(()),
                        }
                    })
                    .map_err(|e| Unrestored::Failed(format!("{}: {e}", path.display())))?;
                    gone.push(rel);
                }
            }
        }
        // Folders last, so writing into them does not move their modes again.
        for (rel, was) in &files {
            if let Some(file) = was.as_ref().filter(|f| f.kind == Kind::Dir) {
                let _ = fs::set_permissions(
                    at(&scope.root, rel),
                    fs::Permissions::from_mode(file.mode),
                );
            }
        }
    }
    Ok(())
}

/// Removes the untracked files where the kept changes add one (a file staged, then untracked by the command): the stash
/// holds their bytes, and `stash apply` writes over no untracked file. The undo checked they are as the command left
/// them.
fn clear_for_stash(root: &Path, stash: &str, head: &str) {
    let others: HashSet<String> = git(root, &["ls-files", "-z", "--others"])
        .unwrap_or_default()
        .split('\0')
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect();
    for tree in [stash.to_owned(), format!("{stash}^2")] {
        let added = git(
            root,
            &["diff", "--name-only", "-z", "--no-renames", head, &tree],
        )
        .unwrap_or_default();
        for name in added.split('\0').filter(|n| others.contains(*n)) {
            let _ = fs::remove_file(root.join(name));
        }
    }
}

/// The tracked files a filter applies to, whichever config sets it up. Git only reads the attributes.
fn filtered(root: &Path) -> HashSet<PathBuf> {
    let excluded = [":(exclude,attr:!filter)", ":(exclude,attr:-filter)"];
    git(
        root,
        &[&["ls-files", "-z", "--", "."], &excluded[..]].concat(),
    )
    .unwrap_or_default()
    .split('\0')
    .filter(|n| !n.is_empty())
    .map(PathBuf::from)
    .collect()
}

/// Every path git tracks in the commit HEAD was on, at the branch it was on as that branch is now, in the kept changes
/// (work tree and index), and in the index now.
fn tracked_by(root: &Path, repo: &Repo) -> Vec<PathBuf> {
    let mut trees = vec![repo.head.clone()];
    if let Some(branch) = &repo.branch {
        trees.push(format!("refs/heads/{branch}"));
    }
    if let Some(stash) = &repo.stash {
        trees.push(stash.clone());
        trees.push(format!("{stash}^2"));
    }
    let listed = trees
        .iter()
        .filter_map(|t| git(root, &["ls-tree", "-r", "-z", "--name-only", t]))
        .chain(git(root, &["ls-files", "-z"]));
    listed
        .flat_map(|l| {
            l.split('\0')
                .filter(|n| !n.is_empty())
                .map(PathBuf::from)
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Puts back from the store what an undo needs of a work tree's `.git` and the command removed: every missing file
/// when git cannot open the repository, else the objects the kept commit is made of when git no longer finds it.
/// Nothing there is written over.
fn regit(kept: &Path, scope: &Scope, repo: &Repo) -> Result<(), Unrestored> {
    let whole = scope.root.join(".git").symlink_metadata().is_err();
    let held = repo.stash.as_deref().unwrap_or(&repo.head);
    if !whole
        && git(
            &scope.root,
            &["cat-file", "-e", &format!("{held}^{{commit}}")],
        )
        .is_some()
    {
        return Ok(());
    }
    // Git that cannot open the repository (`HEAD` gone) needs what it misses, not only objects.
    let broken = whole || git(&scope.root, &["rev-parse", "--git-dir"]).is_none();
    for file in &scope.git_dir {
        let path = at(&scope.root, &file.path);
        if (broken || file.path.starts_with(".git/objects")) && path.symlink_metadata().is_err() {
            logged(&format!("put back {}", path.display()), || {
                put_back(kept, file, &path)
            })?;
        }
    }
    Ok(())
}

fn put_back(kept: &Path, file: &File, path: &Path) -> Result<(), Unrestored> {
    let fail = |e: io::Error| Unrestored::Failed(format!("{}: {e}", path.display()));
    match path.symlink_metadata() {
        Ok(m) if m.is_dir() && file.kind == Kind::Dir => return Ok(()),
        Ok(m) if m.is_dir() => fs::remove_dir_all(path).map_err(fail)?,
        Ok(_) => fs::remove_file(path).map_err(fail)?,
        Err(_) => {}
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(fail)?;
    }
    match file.kind {
        Kind::Dir => fs::create_dir_all(path).map_err(fail)?,
        Kind::Link => {
            symlink(file.target.as_deref().unwrap_or(Path::new("")), path).map_err(fail)?
        }
        Kind::File => {
            let from = object(kept, file.hash.as_deref().unwrap_or_default());
            let tmp = path.with_file_name(format!(".lina-undo-{}", Uuid::new_v4().simple()));
            fs::copy(&from, &tmp).map_err(fail)?;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(file.mode)).map_err(fail)?;
            let at =
                UNIX_EPOCH + Duration::from_nanos(u64::try_from(file.modified).unwrap_or_default());
            let _ = fs::File::options()
                .write(true)
                .open(&tmp)
                .and_then(|f| f.set_modified(at));
            fs::rename(&tmp, path).map_err(fail)?;
        }
    }
    Ok(())
}

/// Removes a snapshot for good: its manifest, the refs that held its git changes, and the stored files no other
/// snapshot needs.
pub fn discard(kept: &Path, handle: &Handle) {
    discard_id(kept, handle.id);
}

fn discard_id(kept: &Path, id: Uuid) {
    if let Some(snapshot) = read_snapshot(kept, id) {
        drop_refs(&snapshot.scopes);
    }
    let _ = fs::remove_file(stored(kept, id));
    let _ = fs::remove_file(after_path(kept, id));
    collect(kept);
}

/// Every snapshot in the store with its id, or `None` when one cannot be read.
fn snapshots(kept: &Path) -> Option<Vec<(Uuid, Snapshot)>> {
    let mut all = Vec::new();
    for entry in fs::read_dir(kept.join(SNAPSHOTS)).ok()? {
        let e = entry.ok()?;
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(id) = name
            .strip_suffix(".json")
            .and_then(|n| Uuid::parse_str(n).ok())
        else {
            continue;
        };
        let snapshot = serde_json::from_slice(&fs::read(e.path()).ok()?).ok()?;
        all.push((id, snapshot));
    }
    Some(all)
}

fn hashes(snapshot: &Snapshot) -> Vec<String> {
    snapshot
        .scopes
        .iter()
        .flat_map(|c| {
            c.files
                .iter()
                .chain(&c.git_dir)
                .filter_map(|f| f.hash.clone())
        })
        .collect()
}

/// A shared lock keeps collection from freeing bytes during a snapshot or a retention decision.
pub(super) fn hold(kept: &Path, whole: bool) -> io::Result<fs::File> {
    private_dir(kept)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(kept.join("lock"))?;
    if whole {
        lock.lock()?;
    } else {
        lock.lock_shared()?;
    }
    Ok(lock)
}

fn collect(kept: &Path) {
    let Ok(_held) = hold(kept, true) else {
        return;
    };
    // A snapshot this cannot read (one being written) might name any file: keep everything rather than guess.
    let Some(all) = snapshots(kept) else {
        return;
    };
    let named: HashSet<String> = all.iter().flat_map(|(_, s)| hashes(s)).collect();
    for dir in fs::read_dir(kept.join(OBJECTS))
        .into_iter()
        .flatten()
        .flatten()
    {
        if dir.file_name() == "tmp" {
            continue;
        }
        for e in fs::read_dir(dir.path()).into_iter().flatten().flatten() {
            if !named.contains(&e.file_name().to_string_lossy().into_owned()) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

/// The bytes of stored files only this snapshot names: what removing it frees.
pub fn room(kept: &Path, handle: &Handle) -> u64 {
    let Some(own) = read_snapshot(kept, handle.id) else {
        return 0;
    };
    let others: HashSet<String> = snapshots(kept)
        .unwrap_or_default()
        .into_iter()
        .filter(|(id, _)| *id != handle.id)
        .flat_map(|(_, s)| hashes(&s))
        .collect();
    let mut seen = HashSet::new();
    own.scopes
        .iter()
        .flat_map(|c| c.files.iter().chain(&c.git_dir))
        .filter_map(|f| f.hash.as_ref().map(|h| (h, f.size)))
        .filter(|(h, _)| !others.contains(*h) && seen.insert((*h).clone()))
        .map(|(_, size)| size)
        .sum()
}

/// The bytes all stored files take.
pub fn store_size(kept: &Path) -> u64 {
    fs::read_dir(kept.join(OBJECTS))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|d| d.file_name() != "tmp")
        .flat_map(|d| fs::read_dir(d.path()).into_iter().flatten().flatten())
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
}

#[cfg(test)]
#[path = "keep/tests.rs"]
mod tests;
