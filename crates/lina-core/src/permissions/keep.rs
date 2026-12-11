//! Copies the core keeps before a command deletes or writes over files, so the act can be undone (lina#609).
//!
//! A kept copy lives in `LINA_HOME/kept/<handle>/<n>`. What a delete removes is hard-linked there when it is on the
//! same file system, which takes no room and leaves the command's own work as it was, and copied otherwise; a file
//! written over is always copied, since a write in place would change a link too. Uncommitted changes that a `git
//! reset --hard` or `git checkout` drops are kept as a stash commit under a ref of the core. A command whose targets
//! no word names keeps a copy-on-write clone of the folder it runs in where the file system makes one.
//!
//! The handle also holds what each kept path looked like right after the command ran (its `after` prints): an undo
//! puts the copy back only while every path still looks that way, so it never lands on a newer change.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::permissions::policy::command::reach::{Reach, reach};

/// The folder under the LINA home that holds the kept copies.
pub const FOLDER: &str = "kept";
/// The most files and folders one keep holds, and the most bytes it copies (links take none).
const MOST_ENTRIES: usize = 100_000;
const MOST_COPIED: u64 = 1 << 30;
/// Kept copies older than this are removed, and the oldest go first while all of them take more than [`MOST_ROOM`].
pub const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 3600);
pub const MOST_ROOM: u64 = 20 << 30;

/// Where a command runs, for resolving the words of its [`Reach`].
pub struct Place<'a> {
    pub workdir: &'a Path,
    /// The home folder `~` and `$HOME` name, when there is one.
    pub home: Option<&'a Path>,
    /// The conversation's scratch folder: disposable, so nothing in it is kept.
    pub scratch: Option<&'a Path>,
    /// The folder that holds the kept copies ([`FOLDER`] under the LINA home).
    pub kept: &'a Path,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Entry {
    /// A file or folder, kept as `<n>` in the handle's folder.
    Path {
        path: PathBuf,
        stored: String,
        how: How,
    },
    /// A repository's uncommitted changes as the stash commit `stash`, held by `reference`, with where HEAD was.
    Git {
        repo: PathBuf,
        stash: String,
        head: String,
        branch: Option<String>,
        reference: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum How {
    Linked,
    Copied,
    Cloned,
}

/// The undo handle of a decision row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handle {
    pub id: Uuid,
    pub entries: Vec<Entry>,
    /// One print per entry of how it looked once the command ended; `None` inside when it could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<Option<String>>>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unkept {
    /// The command reaches what no word names, and the folder it runs in cannot be cloned here.
    Unnamed,
    TooLarge,
    /// The command reaches the home folder, the root, or the kept copies themselves.
    Inside(PathBuf),
    Failed(String),
}

impl Unkept {
    pub fn why(&self) -> String {
        match self {
            Self::Unnamed => "no copy could be kept: the command does not name what it changes, and its folder cannot be cloned here".into(),
            Self::TooLarge => format!("no copy could be kept: it would hold more than {MOST_ENTRIES} files or copy more than 1 GiB"),
            Self::Inside(p) => format!("no copy could be kept of {}", p.display()),
            Self::Failed(e) => format!("no copy could be kept: {e}"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Unrestored {
    /// The command's end has not been seen yet, so there is nothing to compare with.
    Unsettled,
    /// These paths changed after the command, and an undo would land on the newer change.
    Changed(Vec<PathBuf>),
    Failed(String),
}

/// What the command does to a target, and so how it is kept; a later one wins when two meet on one path.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Act {
    Remove,
    Replace,
    Clone,
}

/// Keeps what `command` deletes or writes over, as [`keep`] does.
pub fn command(command: &str, place: &Place, strict: bool) -> Result<Option<Handle>, Unkept> {
    keep(&reach(command), place, strict)
}

/// Keeps what `reach` deletes or writes over. `strict` is for a command that asked before #609: what no word names
/// is kept by a clone of its folder or not at all. Otherwise what no word names is left as it was, as it always was.
fn keep(reach: &Reach, place: &Place, strict: bool) -> Result<Option<Handle>, Unkept> {
    if reach.is_empty() {
        return Ok(None);
    }
    let bases = bases(reach, place);
    let mut targets: Vec<(PathBuf, Act)> = Vec::new();
    let mut add = |path: PathBuf, act| {
        if place.scratch.is_some_and(|s| path.starts_with(s)) {
            return;
        }
        match targets.iter_mut().find(|(p, _)| *p == path) {
            Some((_, a)) => *a = (*a).max(act),
            None => targets.push((path, act)),
        }
    };
    for word in &reach.removes {
        for p in resolve(word, &bases, place) {
            add(p, Act::Remove);
        }
    }
    for word in &reach.lists {
        for p in resolve(word, &bases, place) {
            let Ok(entries) = fs::read_dir(&p) else {
                add(p, Act::Remove);
                continue;
            };
            for name in entries.flatten().map(|e| e.file_name()) {
                for base in &bases {
                    add(base.join(&name), Act::Remove);
                }
            }
        }
    }
    for word in &reach.replaces {
        for p in resolve(word, &bases, place)
            .into_iter()
            .filter(|p| p.is_file())
        {
            for w in written(p) {
                add(w, Act::Replace);
            }
        }
    }
    for (sources, dest) in &reach.copies {
        for d in resolve(dest, &bases, place) {
            let names: Vec<PathBuf> = if d.is_dir() && !sources.is_empty() {
                sources
                    .iter()
                    .flat_map(|s| resolve(s, &bases, place))
                    .filter_map(|s| s.file_name().map(|n| d.join(n)))
                    .collect()
            } else {
                vec![d]
            };
            for w in names.into_iter().flat_map(written) {
                add(w, Act::Replace);
            }
        }
    }
    for (dir, args) in &reach.cleans {
        for d in folders(dir.as_deref(), &bases, place) {
            for p in clean_dry_run(&d, args) {
                add(p, Act::Remove);
            }
        }
    }
    let resets = repositories(reach, &bases, place);
    for (repo, args) in &resets {
        for p in written_untracked(repo, args) {
            add(p, Act::Replace);
        }
    }
    targets.retain(|(p, _)| p.symlink_metadata().is_ok());
    if reach.unnamed && strict {
        targets.push((place.workdir.to_owned(), Act::Clone));
    }
    // A target inside another is kept with it; the outer one is kept the way the most careful of them needs.
    targets.sort();
    let mut kept: Vec<(PathBuf, Act)> = Vec::new();
    for (path, act) in targets {
        match kept.last_mut() {
            Some((outer, a)) if path.starts_with(&*outer) => *a = (*a).max(act.min(Act::Replace)),
            _ => kept.push((path, act)),
        }
    }
    let home = place
        .home
        .map(|h| fs::canonicalize(h).unwrap_or_else(|_| h.to_owned()));
    for (path, _) in &kept {
        if path.parent().is_none()
            || Some(path) == home.as_ref()
            || path.starts_with(place.kept)
            || place.kept.starts_with(path)
        {
            return Err(Unkept::Inside(path.clone()));
        }
    }
    let mut repos: Vec<PathBuf> = Vec::new();
    for (repo, _) in resets {
        if !repos.contains(&repo) {
            repos.push(repo);
        }
    }
    if kept.is_empty() && repos.is_empty() {
        return Ok(None);
    }
    let id = Uuid::new_v4();
    let folder = place.kept.join(id.to_string());
    let made = store(id, &folder, &kept, &repos);
    match made {
        Ok(entries) if entries.is_empty() => {
            let _ = fs::remove_dir_all(&folder);
            Ok(None)
        }
        Ok(entries) => Ok(Some(Handle {
            id,
            entries,
            after: None,
        })),
        Err(e) => {
            let _ = fs::remove_dir_all(&folder);
            Err(e)
        }
    }
}

fn drop_refs(entries: &[Entry]) {
    for e in entries {
        if let Entry::Git {
            repo, reference, ..
        } = e
        {
            let _ = git(repo, &["update-ref", "-d", reference]);
        }
    }
}

fn store(
    id: Uuid,
    folder: &Path,
    kept: &[(PathBuf, Act)],
    repos: &[PathBuf],
) -> Result<Vec<Entry>, Unkept> {
    fs::create_dir_all(folder).map_err(|e| Unkept::Failed(e.to_string()))?;
    let device = folder
        .metadata()
        .map_err(|e| Unkept::Failed(e.to_string()))?
        .dev();
    let mut budget = Budget::default();
    let mut entries = Vec::new();
    for (n, (path, act)) in kept.iter().enumerate() {
        let stored = n.to_string();
        let to = folder.join(&stored);
        let how = if *act == Act::Clone {
            logged(&format!("clone {}", path.display()), || {
                count(path, &mut budget)?;
                clone(path, &to)
            })?;
            How::Cloned
        } else {
            let link =
                *act == Act::Remove && path.symlink_metadata().is_ok_and(|m| m.dev() == device);
            let verb = if link { "link" } else { "copy" };
            if logged(&format!("{verb} {}", path.display()), || {
                put(path, &to, link, &mut budget)
            })? {
                How::Copied
            } else {
                How::Linked
            }
        };
        entries.push(Entry::Path {
            path: path.clone(),
            stored,
            how,
        });
    }
    for (n, repo) in repos.iter().enumerate() {
        // A failed stash (a conflicted index) is not a clean repository: nothing is kept, so the command asks.
        let Some(stash) = git(repo, &["stash", "create"]) else {
            drop_refs(&entries);
            return Err(Unkept::Failed(format!(
                "could not stash the changes of {}",
                repo.display()
            )));
        };
        if stash.is_empty() {
            continue;
        }
        let head = git(repo, &["rev-parse", "HEAD"])
            .ok_or_else(|| Unkept::Failed(format!("no HEAD in {}", repo.display())))?;
        let branch = git(repo, &["symbolic-ref", "-q", "--short", "HEAD"]);
        let reference = format!("refs/lina/kept/{id}-{n}");
        if git(repo, &["update-ref", &reference, &stash]).is_none() {
            drop_refs(&entries);
            return Err(Unkept::Failed(format!(
                "could not keep the changes of {}",
                repo.display()
            )));
        }
        entries.push(Entry::Git {
            repo: repo.clone(),
            stash,
            head,
            branch,
            reference,
        });
    }
    Ok(entries)
}

/// What a write over `path` may change: the path itself, and, for a symlink, the file it points to, which a redirect
/// or `cp` writes through while `sed -i` or `mv` replaces the link.
fn written(path: PathBuf) -> Vec<PathBuf> {
    let through = path
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
        .then(|| fs::canonicalize(&path).ok())
        .flatten();
    std::iter::once(path).chain(through).collect()
}

/// The folder the command runs in and each folder `cd` names, for relative words.
fn bases(reach: &Reach, place: &Place) -> Vec<PathBuf> {
    let mut bases = vec![place.workdir.to_owned()];
    for d in &reach.dirs {
        if let Some(p) = absolute(d, place.workdir, place)
            && !bases.contains(&p)
        {
            bases.push(p);
        }
    }
    bases
}

fn absolute(word: &str, base: &Path, place: &Place) -> Option<PathBuf> {
    let (root, rest) = if word == "~" || word.starts_with("~/") {
        (place.home?, &word[1..])
    } else if let Some(rest) = ["$HOME", "${HOME}"]
        .iter()
        .find_map(|k| word.strip_prefix(k))
    {
        (place.home?, rest)
    } else if let Some(rest) = ["$TMPDIR", "${TMPDIR}"]
        .iter()
        .find_map(|k| word.strip_prefix(k))
    {
        (place.scratch?, rest)
    } else if word.starts_with('/') {
        (Path::new("/"), word)
    } else {
        (base, word)
    };
    Some(lexical(&root.join(rest.trim_start_matches('/'))))
}

/// A path with `.` and `..` folded away; a `..` after a symlink leaves the folder the link points to.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                // `link/..` is the parent of where the link points, so a symlink is resolved before it is left.
                if let Ok(real) = fs::canonicalize(&out) {
                    out = real;
                }
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn resolve(word: &str, bases: &[PathBuf], place: &Place) -> Vec<PathBuf> {
    let relative = !(word.starts_with(['/', '~', '$']));
    let bases = if relative { bases } else { &bases[..1] };
    let mut found = Vec::new();
    for base in bases {
        let Some(path) = absolute(word, base, place) else {
            continue;
        };
        for p in expand(&path) {
            if !found.contains(&p) {
                found.push(p);
            }
        }
    }
    found
}

fn folders(dir: Option<&str>, bases: &[PathBuf], place: &Place) -> Vec<PathBuf> {
    match dir {
        Some(d) => resolve(d, bases, place),
        None => bases.to_vec(),
    }
}

/// Each repository a reset or checkout runs in, with the arguments after its subcommand.
fn repositories<'a>(
    reach: &'a Reach,
    bases: &[PathBuf],
    place: &Place,
) -> Vec<(PathBuf, &'a [String])> {
    let mut repos = Vec::new();
    for (dir, args) in &reach.resets {
        for d in folders(dir.as_deref(), bases, place) {
            if let Some(top) = git(&d, &["rev-parse", "--show-toplevel"]).map(PathBuf::from)
                && !repos
                    .iter()
                    .any(|(r, a)| *r == top && *a == args.as_slice())
            {
                repos.push((top, args.as_slice()));
            }
        }
    }
    repos
}

/// Files the index does not track that a reset or checkout writes over: the paths of the commit it writes out (its
/// first operand when that is a commit, else HEAD) that are on disk but not in the index. A stash does not hold them.
fn written_untracked(repo: &Path, args: &[String]) -> Vec<PathBuf> {
    let commit = args
        .iter()
        .take_while(|a| *a != "--")
        .find(|a| !a.starts_with('-'))
        .filter(|a| {
            git(
                repo,
                &[
                    "rev-parse",
                    "--verify",
                    "-q",
                    "--end-of-options",
                    &format!("{a}^{{commit}}"),
                ],
            )
            .is_some()
        })
        .map_or("HEAD", String::as_str);
    let names = |args: &[&str]| -> Vec<String> {
        git(repo, args)
            .map(|out| {
                out.split('\0')
                    .filter(|n| !n.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let tracked: HashSet<String> = names(&["ls-files", "-z"]).into_iter().collect();
    names(&[
        "ls-tree",
        "-r",
        "-z",
        "--name-only",
        "--end-of-options",
        commit,
    ])
    .into_iter()
    .filter(|n| !tracked.contains(n))
    .map(|n| repo.join(n))
    .filter(|p| p.symlink_metadata().is_ok())
    .collect()
}

/// A path with glob words expanded against the file system, each component in turn; the path itself when it has none.
fn expand(path: &Path) -> Vec<PathBuf> {
    let mut found = vec![PathBuf::new()];
    for c in path.components() {
        let part = c.as_os_str().to_string_lossy();
        if !part.contains(['*', '?', '[']) {
            found.iter_mut().for_each(|p| p.push(c));
            continue;
        }
        let Some(pattern) = glob(&part) else {
            return Vec::new();
        };
        found = found
            .into_iter()
            .flat_map(|dir| {
                let mut names: Vec<PathBuf> = fs::read_dir(&dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        (part.starts_with('.') || !name.starts_with('.')) && pattern.is_match(&name)
                    })
                    .map(|e| dir.join(e.file_name()))
                    .collect();
                names.sort();
                names
            })
            .collect();
    }
    found
}

fn glob(part: &str) -> Option<Regex> {
    let mut re = String::from("^");
    let mut chars = part.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            '[' => {
                re.push('[');
                if chars.next_if(|&c| c == '!' || c == '^').is_some() {
                    re.push('^');
                }
                for c in chars.by_ref() {
                    if c == ']' {
                        break;
                    }
                    if c == '\\' || c == '[' {
                        re.push('\\');
                    }
                    re.push(c);
                }
                re.push(']');
            }
            c => re.push_str(&regex::escape(&c.to_string())),
        }
    }
    re.push('$');
    Regex::new(&re).ok()
}

/// What `git clean` with these arguments deletes, by its own dry run.
fn clean_dry_run(dir: &Path, args: &[String]) -> Vec<PathBuf> {
    let mut dry = vec![
        "-c".to_owned(),
        "core.quotePath=false".to_owned(),
        "clean".to_owned(),
        "-n".to_owned(),
    ];
    for a in args {
        if ["-i", "--interactive", "-q", "--quiet", "-n", "--dry-run"].contains(&a.as_str()) {
            continue;
        }
        let letters = a.strip_prefix('-').filter(|l| {
            !l.starts_with('-') && !l.is_empty() && l.chars().all(|c| "dfinqxX".contains(c))
        });
        match letters {
            Some(l) => {
                // The force count stays: `-ff` also removes nested repositories, and the dry run must see that.
                let kept: String = l.chars().filter(|c| !"inq".contains(*c)).collect();
                if !kept.is_empty() {
                    dry.push(format!("-{kept}"));
                }
            }
            None => dry.push(a.clone()),
        }
    }
    let args: Vec<&str> = dry.iter().map(String::as_str).collect();
    git(dir, &args)
        .map(|out| {
            out.lines()
                .filter_map(|l| l.strip_prefix("Would remove "))
                .map(|p| lexical(&dir.join(unquoted(p))))
                .collect()
        })
        .unwrap_or_default()
}

/// A path as git prints it: as it is, or in double quotes with C escapes when it holds a quote, a backslash or a
/// control character, which `core.quotePath=false` still quotes.
fn unquoted(text: &str) -> PathBuf {
    let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else {
        return PathBuf::from(text);
    };
    let (mut out, mut bytes) = (Vec::new(), inner.bytes());
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            out.push(b);
            continue;
        }
        let escaped = match bytes.next() {
            Some(d @ b'0'..=b'7') => bytes.by_ref().take(2).fold(d - b'0', |v, n| {
                v.wrapping_mul(8).wrapping_add(n.wrapping_sub(b'0'))
            }),
            Some(b'a') => 0x07,
            Some(b'b') => 0x08,
            Some(b't') => b'\t',
            Some(b'n') => b'\n',
            Some(b'v') => 0x0b,
            Some(b'f') => 0x0c,
            Some(b'r') => b'\r',
            Some(c) => c,
            None => break,
        };
        out.push(escaped);
    }
    PathBuf::from(OsString::from_vec(out))
}

/// Runs git in `dir` and gives its trimmed output when it succeeds, in the C locale whose words a dry run is read in.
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

/// Runs git in a repository the agent may have configured, so with none of the core's keys in its environment, and
/// with no fsmonitor or hook, the config that runs a program on every call.
fn git_run(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .env_clear()
        .envs(
            GIT_ENV
                .iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k, v))),
        )
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-C",
        ])
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

#[derive(Default)]
struct Budget {
    entries: usize,
    copied: u64,
}

impl Budget {
    fn entry(&mut self) -> Result<(), Unkept> {
        self.entries += 1;
        if self.entries > MOST_ENTRIES {
            Err(Unkept::TooLarge)
        } else {
            Ok(())
        }
    }

    fn copy(&mut self, bytes: u64) -> Result<(), Unkept> {
        self.copied += bytes;
        if self.copied > MOST_COPIED {
            Err(Unkept::TooLarge)
        } else {
            Ok(())
        }
    }
}

fn failed(path: &Path) -> impl Fn(io::Error) -> Unkept + '_ {
    move |e| Unkept::Failed(format!("{}: {e}", path.display()))
}

/// Puts `from` at `to`, linking files when `link` and copying them otherwise; true when anything was copied.
fn put(from: &Path, to: &Path, link: bool, budget: &mut Budget) -> Result<bool, Unkept> {
    budget.entry()?;
    let meta = from.symlink_metadata().map_err(failed(from))?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        symlink(fs::read_link(from).map_err(failed(from))?, to).map_err(failed(to))?;
        return Ok(false);
    }
    if kind.is_dir() {
        fs::create_dir(to).map_err(failed(to))?;
        let mut copied = false;
        let mut names: Vec<_> = fs::read_dir(from)
            .map_err(failed(from))?
            .flatten()
            .map(|e| e.file_name())
            .collect();
        names.sort();
        for name in names {
            copied |= put(&from.join(&name), &to.join(&name), link, budget)?;
        }
        fs::set_permissions(to, meta.permissions()).map_err(failed(to))?;
        return Ok(copied);
    }
    if !kind.is_file() {
        return Ok(false);
    }
    // A file with another name already shares its bytes with it: an edit there would change a linked copy too.
    if link && meta.nlink() == 1 && fs::hard_link(from, to).is_ok() {
        return Ok(false);
    }
    budget.copy(meta.len())?;
    fs::copy(from, to).map_err(failed(from))?;
    Ok(true)
}

fn count(path: &Path, budget: &mut Budget) -> Result<(), Unkept> {
    budget.entry()?;
    if path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        for e in fs::read_dir(path).map_err(failed(path))?.flatten() {
            count(&e.path(), budget)?;
        }
    }
    Ok(())
}

/// A copy-on-write clone of `from`, or [`Unkept::Unnamed`] where the file system makes none.
fn clone(from: &Path, to: &Path) -> Result<(), Unkept> {
    let flags: &[&str] = if cfg!(target_os = "macos") {
        &["-c", "-R", "-P", "-p"]
    } else {
        &["-a", "--reflink=always"]
    };
    let ok = Command::new("cp")
        .args(flags)
        .arg(from)
        .arg(to)
        .output()
        .is_ok_and(|o| o.status.success());
    if ok {
        Ok(())
    } else {
        let _ = fs::remove_dir_all(to);
        Err(Unkept::Unnamed)
    }
}

/// How each entry looks now: for a path its tree of names, kinds, sizes, modes and change times; for a repository
/// [`repo_print`]. `None` when it cannot be read whole.
pub fn prints(entries: &[Entry]) -> Vec<Option<String>> {
    entries
        .iter()
        .map(|e| match e {
            Entry::Path { path, .. } => {
                let mut hash = Sha256::new();
                let mut seen = 0;
                tree_print(path, Path::new(""), &mut hash, &mut seen).then(|| hex(hash))
            }
            Entry::Git { repo, .. } => repo_print(repo),
        })
        .collect()
}

/// A repository's HEAD, branch, the trees of its uncommitted work and index, and the size and change time of each
/// untracked file: everything an undo's reset and stash apply would write over.
fn repo_print(repo: &Path) -> Option<String> {
    let head = git(repo, &["rev-parse", "HEAD"])?;
    let branch = git(repo, &["symbolic-ref", "-q", "HEAD"]).unwrap_or_default();
    let trees = match git(repo, &["stash", "create"]).filter(|s| !s.is_empty()) {
        Some(stash) => git(
            repo,
            &[
                "rev-parse",
                &format!("{stash}^{{tree}}"),
                &format!("{stash}^2^{{tree}}"),
            ],
        )?,
        None => "clean".to_owned(),
    };
    let untracked = git(repo, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    let mut hash = Sha256::new();
    for part in [&head, &branch, &trees] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    for name in untracked.split('\0').filter(|n| !n.is_empty()) {
        let meta = repo.join(name).symlink_metadata().ok()?;
        let changed = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        hash.update(format!("{name}\0{}\0{changed}\n", meta.len()).as_bytes());
    }
    Some(hex(hash))
}

fn tree_print(path: &Path, rel: &Path, hash: &mut Sha256, seen: &mut usize) -> bool {
    *seen += 1;
    if *seen > MOST_ENTRIES {
        return false;
    }
    let meta = match path.symlink_metadata() {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound && rel.as_os_str().is_empty() => {
            hash.update(b"absent");
            return true;
        }
        Err(_) => return false,
    };
    let changed = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let line = format!(
        "{}\0{}\0{}\0{:o}\0{changed}\n",
        rel.display(),
        kind_of(&meta),
        meta.len(),
        meta.permissions().mode()
    );
    hash.update(line.as_bytes());
    if meta.is_dir() {
        let Ok(read) = fs::read_dir(path) else {
            return false;
        };
        let mut names: Vec<_> = read.flatten().map(|e| e.file_name()).collect();
        names.sort();
        return names
            .iter()
            .all(|n| tree_print(&path.join(n), &rel.join(n), hash, seen));
    }
    true
}

fn kind_of(meta: &fs::Metadata) -> char {
    match meta.file_type() {
        t if t.is_dir() => 'd',
        t if t.is_symlink() => 'l',
        t if t.is_file() => 'f',
        _ => 'o',
    }
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Puts the kept copies back, once every path still looks as the command left it.
pub fn restore(kept: &Path, handle: &Handle) -> Result<(), Unrestored> {
    let after = handle.after.as_ref().ok_or(Unrestored::Unsettled)?;
    let now = prints(&handle.entries);
    let changed: Vec<PathBuf> = handle
        .entries
        .iter()
        .zip(after.iter().zip(&now))
        .filter(|(_, (a, n))| a.is_none() || a != n)
        .map(|(e, _)| match e {
            Entry::Path { path, .. } => path.clone(),
            Entry::Git { repo, .. } => repo.clone(),
        })
        .collect();
    if !changed.is_empty() {
        return Err(Unrestored::Changed(changed));
    }
    let folder = kept.join(handle.id.to_string());
    // Repositories first: their reset would write over a file put back before it.
    let (repos, paths): (Vec<&Entry>, Vec<&Entry>) = handle
        .entries
        .iter()
        .partition(|e| matches!(e, Entry::Git { .. }));
    for entry in repos.into_iter().chain(paths) {
        match entry {
            Entry::Path { path, stored, .. } => {
                logged(&format!("put back {}", path.display()), || {
                    put_back(&folder.join(stored), path)
                })?;
            }
            Entry::Git {
                repo,
                stash,
                head,
                branch,
                reference,
            } => {
                let switch = match branch {
                    Some(b) => vec!["checkout", "-f", b.as_str()],
                    None => vec!["checkout", "-f", "--detach", head.as_str()],
                };
                for args in [
                    switch,
                    vec!["reset", "-q", "--hard", head.as_str()],
                    vec!["stash", "apply", "-q", "--index", stash.as_str()],
                ] {
                    git(repo, &args).ok_or_else(|| {
                        Unrestored::Failed(format!("git {} in {}", args.join(" "), repo.display()))
                    })?;
                }
                let _ = git(repo, &["update-ref", "-d", reference]);
            }
        }
    }
    let _ = fs::remove_dir_all(&folder);
    Ok(())
}

/// Replaces what is at `path` with the kept copy `from`.
fn put_back(from: &Path, path: &Path) -> Result<(), Unrestored> {
    match path.symlink_metadata() {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path).map_err(unrestored(path))?,
        Ok(_) => fs::remove_file(path).map_err(unrestored(path))?,
        Err(_) => {}
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(unrestored(parent))?;
    }
    if fs::rename(from, path).is_err() {
        put(from, path, false, &mut Budget::default()).map_err(|e| Unrestored::Failed(e.why()))?;
    }
    Ok(())
}

fn unrestored(what: &Path) -> impl Fn(io::Error) -> Unrestored + '_ {
    move |e| Unrestored::Failed(format!("{}: {e}", what.display()))
}

/// Removes a handle's kept copies for good.
pub fn discard(kept: &Path, handle: &Handle) {
    let _ = fs::remove_dir_all(kept.join(handle.id.to_string()));
    for entry in &handle.entries {
        if let Entry::Git {
            repo, reference, ..
        } = entry
        {
            let _ = git(repo, &["update-ref", "-d", reference]);
        }
    }
}

/// The room a handle's kept copies take. A file still linked elsewhere takes none of its own.
pub fn room(kept: &Path, handle: &Handle) -> u64 {
    fn walk(path: &Path) -> u64 {
        let Ok(meta) = path.symlink_metadata() else {
            return 0;
        };
        if meta.is_dir() {
            return fs::read_dir(path)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| walk(&e.path()))
                .sum();
        }
        if meta.nlink() > 1 { 0 } else { meta.len() }
    }
    walk(&kept.join(handle.id.to_string()))
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    struct Room { root: PathBuf, work: PathBuf, home: PathBuf, scratch: PathBuf, kept: PathBuf }

    impl Room {
        fn new() -> Self {
            let root = fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("lina-keep-{}", Uuid::new_v4().simple()));
            let [work, home, scratch, kept] = ["work", "home", "scratch", "kept"].map(|n| root.join(n));
            for d in [&work, &home, &scratch, &kept] { fs::create_dir_all(d).unwrap(); }
            Self { root, work, home, scratch, kept }
        }
        fn place(&self) -> Place<'_> { Place { workdir: &self.work, home: Some(&self.home), scratch: Some(&self.scratch), kept: &self.kept } }
        fn put(&self, files: &[(&str, &str)]) {
            for (name, text) in files {
                let p = self.work.join(name);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                fs::write(p, text).unwrap();
            }
        }
        fn sh(&self, text: &str) {
            let out = Command::new("bash").args(["-c", text]).current_dir(&self.work).env("HOME", &self.home)
                .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap();
            assert!(out.status.success(), "{text}: {}", String::from_utf8_lossy(&out.stderr));
        }
        fn repo(&self) {
            self.sh("git init -q && git config user.name t && git config user.email t@example.com && git config gc.auto 0 \
                     && echo one > f && git add f && git commit -qm one && echo two > f && echo staged > g && git add g");
        }
        /// Every file under the work folder but `.git`, with its bytes.
        fn files(&self) -> BTreeMap<String, Vec<u8>> {
            fn walk(dir: &Path, base: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
                for e in fs::read_dir(dir).unwrap().flatten() {
                    let p = e.path();
                    if p.file_name() == Some(".git".as_ref()) { continue; }
                    let rel = p.strip_prefix(base).unwrap().display().to_string();
                    if p.is_dir() { out.insert(format!("{rel}/"), Vec::new()); walk(&p, base, out); } else { out.insert(rel, fs::read(&p).unwrap()); }
                }
            }
            let mut out = BTreeMap::new();
            walk(&self.work, &self.work, &mut out);
            out
        }
        fn kept(&self, text: &str) -> Handle {
            command(text, &self.place(), true).unwrap().unwrap_or_else(|| panic!("nothing kept for {text}"))
        }
        /// Runs `text` after keeping, then undoes it, and gives the files before, after the command, and after the undo.
        fn round(&self, text: &str) -> (Handle, [BTreeMap<String, Vec<u8>>; 3]) {
            let before = self.files();
            let mut handle = self.kept(text);
            self.sh(text);
            let ran = self.files();
            handle.after = Some(prints(&handle.entries));
            restore(&self.kept, &handle).unwrap_or_else(|e| panic!("{text}: {e:?}"));
            (handle, [before, ran, self.files()])
        }
    }

    impl Drop for Room { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }

    const TREE: &[(&str, &str)] = &[("data/a.txt", "alpha"), ("data/deep/b.txt", "beta"), ("data/keep.md", "kept"), ("notes.txt", "old notes")];

    #[test]
    fn each_delete_form_is_kept_by_a_link_and_undone_byte_for_byte() {
        for text in [
            "rm -r data", "rm -rf data notes.txt", "rm notes.txt", "find data -name '*.txt' -delete",
            "find data -name '*.txt' -exec rm {} +", "ls data/*.txt | xargs rm", "cd data && rm -r deep", "cd data && cd deep && rm b.txt",
            "echo 'data/a.txt notes.txt' | xargs rm", "printf '%s\\n' notes.txt data/keep.md | xargs rm", "cd data/deep && ls | xargs rm",
        ] {
            let room = Room::new();
            room.put(TREE);
            let (handle, [before, ran, undone]) = room.round(text);
            assert_ne!(before, ran, "{text} deleted nothing");
            assert_eq!(before, undone, "{text}");
            assert!(handle.entries.iter().all(|e| matches!(e, Entry::Path { how: How::Linked, .. })), "{text}: {handle:?}");
        }
        let room = Room::new();
        room.repo();
        room.put(&[("build/out.o", "object"), ("loose.txt", "untracked")]);
        let (handle, [before, ran, undone]) = room.round("git clean -f -d");
        assert!(!ran.contains_key("loose.txt") && before == undone, "{handle:?}");
        // A second -f also deletes a nested repository, so the dry run that names the targets must carry it too.
        let room = Room::new();
        room.repo();
        room.sh("mkdir nested && git -C nested init -q && echo inner > nested/x");
        let (handle, [before, ran, undone]) = room.round("git clean -ffd");
        assert!(!ran.contains_key("nested/x") && before == undone, "{handle:?}");
        // Git quotes a name that holds a quote, a backslash or a newline in its dry run, whatever core.quotePath says.
        let room = Room::new();
        room.repo();
        room.put(&[("a\"b", "quote"), ("back\\slash", "backslash"), ("new\nline", "newline"), ("caf\u{e9}", "accent")]);
        let (handle, [before, ran, undone]) = room.round("git clean -f");
        assert!(!ran.contains_key("a\"b") && before == undone, "{handle:?}");
    }

    #[test]
    fn each_overwrite_form_keeps_the_old_file() {
        for text in [
            "echo new > notes.txt", "echo more >> notes.txt", "printf x | tee notes.txt", "cp other.txt notes.txt",
            "mv other.txt notes.txt", "install -m 0644 other.txt notes.txt", "sed -i.bak 's/old/new/' notes.txt",
            "perl -pi -e 's/old/new/' notes.txt", "cp other.txt data/", "cp src/*.txt data/",
        ] {
            let room = Room::new();
            room.put(&[("notes.txt", "old notes"), ("other.txt", "other"), ("data/other.txt", "old other"), ("src/other.txt", "new other")]);
            let (handle, [before, ran, undone]) = room.round(text);
            let changed = if text.contains(" data") { "data/other.txt" } else { "notes.txt" };
            assert_ne!(before[changed], ran[changed], "{text}");
            assert_eq!(before[changed], undone[changed], "{text}");
            assert!(handle.entries.iter().all(|e| matches!(e, Entry::Path { how: How::Copied, .. })), "{text}: {handle:?}");
        }
    }

    #[test]
    fn a_copy_with_no_target_folder_keeps_the_folder_it_writes_over() {
        let files = [("data/other.txt", "old other"), ("src/other.txt", "new other")];
        let room = Room::new();
        room.put(&files);
        let handle = room.kept("cp -rT src data");
        assert!(matches!(&handle.entries[..], [Entry::Path { path, .. }] if *path == room.work.join("data")), "{handle:?}");
        // Only GNU cp has -T.
        if cfg!(target_os = "linux") {
            let room = Room::new();
            room.put(&files);
            let (_, [before, ran, undone]) = room.round("cp -rT src data");
            assert_ne!(before["data/other.txt"], ran["data/other.txt"]);
            assert_eq!(before, undone);
        }
    }

    #[test]
    fn a_deleted_file_with_another_name_is_copied_so_an_edit_there_cannot_change_the_copy() {
        let room = Room::new();
        room.put(&[("a.txt", "old")]);
        room.sh("ln a.txt b.txt");
        let mut handle = room.kept("rm a.txt");
        assert!(matches!(&handle.entries[..], [Entry::Path { how: How::Copied, .. }]), "{handle:?}");
        room.sh("rm a.txt");
        handle.after = Some(prints(&handle.entries));
        room.sh("echo newer > b.txt");
        restore(&room.kept, &handle).unwrap();
        assert_eq!(fs::read_to_string(room.work.join("a.txt")).unwrap(), "old");
    }

    #[test]
    fn a_parent_step_after_a_symlink_names_the_folder_the_link_points_into() {
        let room = Room::new();
        fs::create_dir_all(room.root.join("other/sub")).unwrap();
        fs::write(room.root.join("other/victim"), "far").unwrap();
        symlink(room.root.join("other/sub"), room.work.join("link")).unwrap();
        let handle = room.kept("rm link/../victim");
        assert!(matches!(&handle.entries[..], [Entry::Path { path, .. }] if *path == room.root.join("other/victim")), "{handle:?}");
    }

    #[test]
    fn a_write_through_a_symlink_keeps_the_file_it_points_to() {
        for text in ["printf new > link.txt", "mv other.txt link.txt", "cp other.txt link.txt"] {
            let room = Room::new();
            room.put(&[("real.txt", "old real"), ("other.txt", "other")]);
            symlink("real.txt", room.work.join("link.txt")).unwrap();
            let (_, [before, ran, undone]) = room.round(text);
            assert_ne!(before, ran, "{text}");
            assert_eq!((&before["link.txt"], &before["real.txt"]), (&undone["link.txt"], &undone["real.txt"]), "{text}");
            assert!(room.work.join("link.txt").symlink_metadata().unwrap().file_type().is_symlink(), "{text}");
        }
    }

    #[test]
    fn dropped_uncommitted_changes_are_kept_as_a_stash() {
        for text in ["git reset --hard", "git reset --hard HEAD~0", "git checkout -- f", "git checkout ."] {
            let room = Room::new();
            room.repo();
            let (handle, [before, ran, undone]) = room.round(text);
            assert_eq!((before["f"].as_slice(), ran["f"].as_slice()), (&b"two\n"[..], &b"one\n"[..]), "{text}");
            assert_eq!(before, undone, "{text}");
            assert!(matches!(&handle.entries[..], [Entry::Git { .. }]), "{text}: {handle:?}");
        }
        let room = Room::new();
        room.repo();
        room.sh("git stash -q && echo three > h && git add h && git commit -qm three && git stash pop -q");
        let (_, [before, ran, undone]) = room.round("git reset --hard HEAD~1");
        assert!(ran["f"] == b"one\n" && !ran.contains_key("h"));
        assert_eq!(before, undone);
        assert_eq!(fs::read_to_string(room.work.join("f")).unwrap(), "two\n");
        let clean = Room::new();
        clean.repo();
        clean.sh("git commit -qam all");
        assert_eq!(command("git reset --hard", &clean.place(), true), Ok(None));
        // A file the index does not track but the commit written out does: the reset writes over it, and no stash holds it.
        let room = Room::new();
        room.repo();
        room.sh("git commit -qam two && git rm -q f && git commit -qm gone && echo mine > f");
        let (_, [before, ran, undone]) = room.round("git reset --hard HEAD~1");
        assert_eq!((before["f"].as_slice(), ran["f"].as_slice()), (&b"mine\n"[..], &b"two\n"[..]));
        assert_eq!(before, undone);
    }

    #[test]
    fn a_repository_whose_changes_cannot_be_stashed_keeps_nothing_and_asks() {
        let room = Room::new();
        room.repo();
        room.sh("git commit -qam two && git switch -qc side && echo side > f && git commit -qam side && git switch -q - \
                 && echo main > f && git commit -qam main && (git merge -q side || true)");
        assert!(matches!(command("git reset --hard", &room.place(), true), Err(Unkept::Failed(_))));
    }

    #[test]
    fn git_probes_get_none_of_the_cores_environment_and_run_no_fsmonitor() {
        let room = Room::new();
        room.repo();
        let (seen, ran) = (room.root.join("env.txt"), room.root.join("fsmonitor.ran"));
        room.sh(&format!(
            "echo '* filter=spy' > .gitattributes && git config filter.spy.clean 'env >> {}; cat' && git config core.fsmonitor 'touch {}'",
            seen.display(), ran.display()
        ));
        room.kept("git reset --hard");
        let env = fs::read_to_string(&seen).expect("the clean filter ran, so the probe's environment is seen");
        assert!(env.contains("PATH=") && !env.contains("CARGO_"), "{env}");
        assert!(!ran.exists());
    }

    #[test]
    fn an_undo_never_lands_on_a_newer_change() {
        for (text, later) in [("rm -r data", "mkdir data && echo new > data/a.txt"), ("echo new > notes.txt", "echo newer > notes.txt")] {
            let room = Room::new();
            room.put(TREE);
            let mut handle = room.kept(text);
            assert_eq!(restore(&room.kept, &handle), Err(Unrestored::Unsettled));
            room.sh(text);
            handle.after = Some(prints(&handle.entries));
            room.sh(later);
            let newer = room.files();
            let Err(Unrestored::Changed(paths)) = restore(&room.kept, &handle) else { panic!("{text}: restored over {later}") };
            assert_eq!(paths.len(), 1, "{text}");
            assert_eq!(room.files(), newer, "{text}: changed by a refused undo");
        }
        let room = Room::new();
        room.repo();
        let mut handle = room.kept("git reset --hard");
        room.sh("git reset --hard");
        handle.after = Some(prints(&handle.entries));
        room.sh("echo later > f");
        assert!(matches!(restore(&room.kept, &handle), Err(Unrestored::Changed(_))));
        assert_eq!(fs::read_to_string(room.work.join("f")).unwrap(), "later\n");
        // A file left dirty by the command and edited again keeps its status, and still counts as changed.
        let room = Room::new();
        room.repo();
        room.sh("git commit -qm g && echo dirty > g");
        let mut handle = room.kept("git checkout -- f");
        room.sh("git checkout -- f");
        handle.after = Some(prints(&handle.entries));
        room.sh("echo newer > g");
        assert!(matches!(restore(&room.kept, &handle), Err(Unrestored::Changed(_))));
        assert_eq!(fs::read_to_string(room.work.join("g")).unwrap(), "newer\n");
    }

    #[test]
    fn what_no_word_names_is_cloned_or_still_asks() {
        let room = Room::new();
        room.put(TREE);
        let text = "rm -rf \"$TARGET\"";
        assert_eq!(command(text, &room.place(), false), Ok(None));
        let probe = room.root.join("probe");
        let clones = clone(&room.work, &probe).is_ok();
        match command(text, &room.place(), true) {
            Ok(Some(h)) => {
                assert!(clones);
                assert!(matches!(&h.entries[..], [Entry::Path { how: How::Cloned, path, .. }] if *path == room.work));
            }
            other => assert!(!clones && other == Err(Unkept::Unnamed), "{other:?}"),
        }
    }

    #[test]
    fn the_scratch_folder_the_home_and_the_kept_copies_are_not_kept() {
        let room = Room::new();
        fs::write(room.scratch.join("draft"), "x").unwrap();
        let scratch = format!("rm -rf {}/draft", room.scratch.display());
        assert_eq!(command(&scratch, &room.place(), true), Ok(None));
        assert_eq!(command("rm -rf ~/", &room.place(), true), Err(Unkept::Inside(room.home.clone())));
        let kept = format!("rm -rf {}", room.kept.display());
        assert!(matches!(command(&kept, &room.place(), true), Err(Unkept::Inside(_))));
        assert_eq!(command("ls -la", &room.place(), true), Ok(None));
    }
}
