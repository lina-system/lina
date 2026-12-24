//! Isolated git directory for commands on a tool-writable checkout so checkout config, hooks,
//! grafts, and replace refs are never read or run.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use uuid::Uuid;

use crate::disk::present;
use crate::folder::{Dir, FILE, FILE_MAX, whole};

pub struct Seal {
    dir: PathBuf,
}

impl Drop for Seal {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Seal {
    /// Creates an empty seal beside `work` on the same filesystem so objects can be hard-linked.
    pub fn create(work: &Path) -> io::Result<Self> {
        let err = || io::Error::other("the checkout has no parent to hold the runner's git");
        let dir = work
            .parent()
            .ok_or_else(err)?
            .join(format!("seal-{}", Uuid::new_v4()));
        Self::at(dir)
    }

    /// Creates an empty seal at `dir` in the place of what an earlier start left there.
    pub fn at(dir: PathBuf) -> io::Result<Self> {
        let _ = present(fs::remove_dir_all(&dir))?;
        fs::create_dir(&dir)?;
        Ok(Self { dir })
    }

    /// A seal with the git state of the checkout `work`.
    pub fn of(work: &Path) -> io::Result<Self> {
        Self::of_git(work, checkout_git(work)?.as_ref())
    }

    /// A seal beside `work` with the state of the git folder `from`.
    pub fn of_git(work: &Path, from: Option<&Dir>) -> io::Result<Self> {
        let seal = Self::init(work, from)?;
        if let Some(from) = from {
            seal.take(from)?;
        }
        Ok(seal)
    }

    fn init(work: &Path, from: Option<&Dir>) -> io::Result<Self> {
        let seal = Self::create(work)?;
        let format = from.map_or("sha1", object_format);
        let out = seal
            .git()
            .args(["init", "-q", &format!("--object-format={format}")])
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other("git init failed"));
        }
        Ok(seal)
    }

    /// Makes the folder a worker's at `to`. Git cannot be started in it from here on.
    pub fn hand_over(self, to: &Path) -> io::Result<()> {
        fs::rename(&self.dir, to)
    }

    /// The one place that starts git: isolated from prompts, hooks, replace objects, grafts and background gc, and from
    /// a repository in a folder above, which a worker may have made.
    pub fn git(&self) -> Command {
        let mut cmd = Command::new("git");
        cmd.args([
            "--no-replace-objects",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "advice.graftFileDeprecated=false",
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
            "-c",
            "submodule.recurse=false",
        ])
        .current_dir(&self.dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", "/dev/null")
        .process_group(0)
        .stdin(Stdio::null());
        if let Some(above) = self.dir.parent().and_then(|p| fs::canonicalize(p).ok()) {
            cmd.env("GIT_CEILING_DIRECTORIES", above);
        }
        cmd
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
    pub fn git_dir(&self) -> PathBuf {
        self.dir.join(".git")
    }

    /// Copies objects, refs (excluding `refs/replace`), HEAD, and index; omits config/hooks/info.
    pub fn take(&self, from: &Dir) -> io::Result<()> {
        let to = Dir::open(&self.dir, ".git")?;
        link_objects(from, &to)?;
        copy_refs(from, &to)
    }

    pub fn land_fetch(&self, work: &Path) -> io::Result<()> {
        let (from, to) = (Dir::open(&self.dir, ".git")?, Dir::open(work, ".git")?);
        link_objects(&from, &to)?;
        replace(&from.sub("refs")?, &to.sub("refs")?, "remotes")
    }

    pub fn land_ref(&self, work: &Path, name: &str) -> io::Result<()> {
        let Some(sha) = sha(&self.git_dir(), name) else {
            return Ok(());
        };
        let dest = Path::new(".git").join(name);
        let (Some(folder), Some(file)) = (dest.parent(), dest.file_name()) else {
            return Err(io::Error::other(format!("{name} is no ref name")));
        };
        Dir::open(work, folder)?.write(file, format!("{sha}\n").as_bytes())
    }

    pub fn land_branch(&self, work: &Path) -> io::Result<()> {
        let (from, to) = (Dir::open(&self.dir, ".git")?, Dir::open(work, ".git")?);
        replace(&from.sub("refs")?, &to.sub("refs")?, "heads")?;
        copy_worktree_state(&from, &to)
    }
}

/// Most bytes read of a file that holds one ref.
pub const REF_MAX: u64 = 4096;

/// How many refs in a row git reads when one names the next.
const REF_DEPTH: usize = 5;

/// The git folder of the checkout `work`, or `None` when anything else, such as a link, is there.
fn checkout_git(work: &Path) -> io::Result<Option<Dir>> {
    Dir::open(work, "")?.folder(".git")
}

fn object_format(git: &Dir) -> &'static str {
    if resolve(git, "HEAD").is_some_and(|h| h.len() == 64) {
        "sha256"
    } else {
        "sha1"
    }
}

/// The commit a ref of the git folder is at, read without git.
pub fn sha(git_dir: &Path, name: &str) -> Option<String> {
    resolve(&open_git(git_dir)?, name)
}

/// Whether the git folder is on `branch`, read without git, or `None` when that cannot be told.
pub fn on_branch(git_dir: &Path, branch: &str) -> Option<bool> {
    let git = open_git(git_dir)?;
    let wanted = format!("refs/heads/{branch}");
    let mut name = "HEAD".to_owned();
    for _ in 0..REF_DEPTH {
        let Some(text) = loose(&git, &name).or_else(|| packed(&git, &name)) else {
            return (name == wanted).then_some(true);
        };
        match text.strip_prefix("ref: ") {
            Some(next) => name = next.trim().to_owned(),
            None => return is_sha(&text).then(|| name == wanted),
        }
    }
    None
}

fn open_git(git_dir: &Path) -> Option<Dir> {
    Dir::open(git_dir.parent()?, "")
        .ok()?
        .folder(git_dir.file_name()?)
        .ok()?
}

fn resolve(git: &Dir, name: &str) -> Option<String> {
    let mut name = name.to_owned();
    for _ in 0..REF_DEPTH {
        let text = loose(git, &name).or_else(|| packed(git, &name))?;
        if let Some(next) = text.strip_prefix("ref: ") {
            name = next.trim().to_owned();
            continue;
        }
        return is_sha(&text).then_some(text);
    }
    None
}

/// Checks `git ls-files` in a seal so `core.fsmonitor` in the checkout never runs.
pub fn tracks(work: &Path, path: &Path) -> io::Result<bool> {
    let from = checkout_git(work)?;
    let seal = Seal::init(work, from.as_ref())?;
    if let Some(from) = from {
        let to = Dir::open(seal.dir(), ".git")?;
        copy_index(&from, &to, "index")?;
        copy_shared_indexes(&from, &to)?;
    }
    let work_abs = fs::canonicalize(work).unwrap_or_else(|_| work.to_path_buf());
    let out = seal
        .git()
        .arg("--work-tree")
        .arg(work_abs)
        .args(["ls-files", "-z", "--"])
        .arg(path)
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(!out.stdout.is_empty())
}

/// `name` may come from the worker's HEAD and lead anywhere.
fn loose(git: &Dir, name: &str) -> Option<String> {
    let bytes = whole(git.written(name).ok()??, REF_MAX).ok()?;
    Some(String::from_utf8_lossy(&bytes).trim().to_owned())
}

fn packed(git: &Dir, name: &str) -> Option<String> {
    // A ref name can hold any bytes, so a line is compared as bytes.
    let refs = read(git, "packed-refs").ok()??;
    refs.split(|byte| *byte == b'\n').find_map(|line| {
        let sha = line.strip_suffix(name.as_bytes())?.strip_suffix(b" ")?;
        str::from_utf8(sha)
            .ok()
            .filter(|sha| is_sha(sha))
            .map(str::to_owned)
    })
}

pub fn is_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn link_objects(from: &Dir, to: &Dir) -> io::Result<()> {
    let Some(from) = from.folder("objects")? else {
        return Ok(());
    };
    let to = to.sub("objects")?;
    for name in from.names()? {
        if name != "info" {
            link_tree(&from, &to, &name)?;
        }
    }
    Ok(())
}

/// Leaves out what is gone meanwhile, as git's locks are (`lina#449`), and tags other errors with the name.
fn link_tree(from: &Dir, to: &Dir, name: &OsStr) -> io::Result<()> {
    if let Some(from) = from.folder(name)? {
        let to = to.sub(name)?;
        for name in present(from.names())?.into_iter().flatten() {
            link_tree(&from, &to, &name)?;
        }
        return Ok(());
    }
    to.link(from, name)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", Path::new(name).display())))
}

fn copy_refs(from: &Dir, to: &Dir) -> io::Result<()> {
    if let Some(from) = from.folder("refs")? {
        let refs = to.sub("refs")?;
        for name in from.names()? {
            if name != "replace" {
                replace(&from, &refs, &name)?;
            }
        }
    }
    if let Some(packed) = read(from, "packed-refs")? {
        to.write("packed-refs", &without_replace(&packed))?;
    }
    copy_worktree_state(from, to)
}

fn copy_worktree_state(from: &Dir, to: &Dir) -> io::Result<()> {
    copy_file(from, to, "HEAD")?;
    copy_index(from, to, "index")?;
    copy_shared_indexes(from, to)
}

/// The copy keeps the time of the index file it was read from. Git reads a file again when its time is not before the
/// index's, and may compare whole seconds only. In a copy with a new time, a change of equal size within the second in
/// which git recorded the file is missed, and unsaved work counts as clean.
fn copy_index(from: &Dir, to: &Dir, name: impl AsRef<OsStr>) -> io::Result<()> {
    let name = name.as_ref();
    let Some(index) = from.regular(name)? else {
        return Ok(());
    };
    let modified = index.metadata()?.modified()?;
    let bytes = whole(index, FILE_MAX)?;
    to.put(name, FILE, |copy| {
        copy.write_all(&bytes)?;
        copy.set_modified(modified)
    })
}

fn copy_shared_indexes(from: &Dir, to: &Dir) -> io::Result<()> {
    for name in from.names()? {
        if name.to_str().is_some_and(|n| n.starts_with("sharedindex.")) {
            copy_index(from, to, &name)?;
        }
    }
    Ok(())
}

fn without_replace(packed: &[u8]) -> Vec<u8> {
    let (mut out, mut skip) = (Vec::new(), false);
    for line in packed.split_inclusive(|byte| *byte == b'\n') {
        // A line with `^` belongs to the ref above it.
        if !line.starts_with(b"^") {
            let name = line.iter().position(|byte| *byte == b' ');
            skip = name.is_some_and(|at| line[at + 1..].starts_with(b"refs/replace/"));
        }
        if !skip {
            out.extend_from_slice(line);
        }
    }
    out
}

/// Puts the folder or file `name` of `from` in the place of what `to` has there.
fn replace(from: &Dir, to: &Dir, name: impl AsRef<OsStr>) -> io::Result<()> {
    let name = name.as_ref();
    if let Some(from) = from.folder(name)? {
        to.remove(name)?;
        return copy_dir(&from, &to.sub(name)?);
    }
    if let Some(bytes) = read(from, name)? {
        to.remove(name)?;
        to.write(name, &bytes)?;
    }
    Ok(())
}

fn copy_dir(from: &Dir, to: &Dir) -> io::Result<()> {
    for name in present(from.names())?.into_iter().flatten() {
        if let Some(from) = from.folder(&name)? {
            copy_dir(&from, &to.sub(&name)?)?;
        } else {
            copy_file(from, to, &name)?;
        }
    }
    Ok(())
}

fn copy_file(from: &Dir, to: &Dir, name: impl AsRef<OsStr>) -> io::Result<()> {
    let name = name.as_ref();
    read(from, name)?.map_or(Ok(()), |bytes| to.write(name, &bytes))
}

fn read(from: &Dir, name: impl AsRef<OsStr>) -> io::Result<Option<Vec<u8>>> {
    from.regular(name)?
        .map(|file| whole(file, FILE_MAX))
        .transpose()
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::fs::File;
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use super::*;
    use crate::test_support::{TempDir, write};

    fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() { found.extend(files(&p)); } else { found.push((p.clone(), fs::read(&p).unwrap())); }
        }
        found.sort();
        found
    }

    #[test]
    fn a_seal_takes_nothing_through_a_link() {
        let temp = TempDir::new("seal-outside");
        let (sha, other) = ("a".repeat(40), temp.path().join("other/.git"));
        write(&other.join("objects/ab/cdef"), "private");
        write(&other.join("refs/heads/main"), format!("{sha}\n"));
        write(&other.join("packed-refs"), format!("{sha} refs/heads/packed\n"));
        write(&other.join("HEAD"), "ref: refs/heads/main\n");
        write(&other.join("index"), "private");
        for linked in [".git", ".git/objects", ".git/objects/ab", ".git/objects/ab/cdef", ".git/refs", ".git/refs/heads",
            ".git/packed-refs", ".git/HEAD", ".git/index"] {
            let work = temp.path().join(linked.replace('/', "-")).join("work");
            let at = work.join(linked);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            symlink(other.join(linked.strip_prefix(".git").unwrap().trim_start_matches('/')), &at).unwrap();
            let seal = Seal::create(&work).unwrap();
            if let Some(from) = checkout_git(&work).unwrap() { seal.take(&from).unwrap(); }
            // Nothing is taken when `.git` itself is the link, so the seal has no git folder then.
            let nothing = linked == ".git" && !seal.git_dir().exists() || files(&seal.git_dir()).is_empty();
            assert!(nothing, "the seal took what {linked} leads to");
            assert_eq!(sha_of(&work), None, "{linked}");
        }
    }

    #[test]
    fn packed_refs_over_the_size_limit_are_not_read() {
        let temp = TempDir::new("seal-packed");
        let (work, commit) = (temp.path().join("work"), "a".repeat(40));
        let packed = work.join(".git/packed-refs");
        write(&packed, format!("{commit} refs/heads/packed\n"));
        let take = || Seal::create(&work).unwrap().take(&checkout_git(&work).unwrap().unwrap());
        take().unwrap();
        assert_eq!(sha_of(&work), Some(commit));
        File::options().write(true).open(&packed).unwrap().set_len(FILE_MAX + 1).unwrap();
        assert_eq!(sha_of(&work), None, "an oversized packed-refs was read");
        assert!(take().is_err(), "a seal took an oversized packed-refs");
    }

    #[test]
    fn a_packed_ref_is_found_beside_a_name_that_is_no_text() {
        let temp = TempDir::new("seal-odd-name");
        let (work, commit) = (temp.path().join("work"), "a".repeat(40));
        let line = |name: &[u8]| [commit.as_bytes(), b" ", name, b"\n"].concat();
        let kept = [line(b"refs/heads/\xff"), line(b"refs/heads/packed"), format!("^{commit}\n").into()].concat();
        let replaced = [line(b"refs/replace/b"), format!("^{commit}\n").into()].concat();
        write(&work.join(".git/packed-refs"), [&kept[..], &replaced].concat());
        assert_eq!(sha_of(&work), Some(commit), "another ref hides the branch");
        let seal = Seal::create(&work).unwrap();
        seal.take(&checkout_git(&work).unwrap().unwrap()).unwrap();
        assert_eq!(fs::read(seal.git_dir().join("packed-refs")).unwrap(), kept);
    }

    #[test]
    fn a_copied_index_keeps_its_time() {
        let temp = TempDir::new("seal-index-time");
        let work = temp.path().join("work");
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let names = ["index", "sharedindex.a"];
        for name in names {
            write(&work.join(".git").join(name), "entries");
            File::options().write(true).open(work.join(".git").join(name)).unwrap().set_modified(then).unwrap();
        }
        let seal = Seal::create(&work).unwrap();
        seal.take(&checkout_git(&work).unwrap().unwrap()).unwrap();
        for name in names {
            let copied = fs::metadata(seal.git_dir().join(name)).unwrap().modified().unwrap();
            assert_eq!(copied, then, "{name} has a new time");
        }
    }

    fn sha_of(work: &Path) -> Option<String> {
        ["HEAD", "refs/heads/main", "refs/heads/packed"].iter().find_map(|name| sha(&work.join(".git"), name))
    }

    #[test]
    fn landing_and_object_linking_with_lock_churn() {
        let temp = TempDir::new("seal-link");
        let outside = temp.path().join("outside");
        for path in ["remotes/origin/keep", "heads/keep", "HEAD"] { write(&outside.join(path), "mine"); }
        let before = files(&outside);
        let sha = "a".repeat(40);
        let sealed = |work: &Path| {
            let seal = Seal::create(work).unwrap();
            for n in ["refs/remotes/origin/b", "refs/heads/b"] { write(&seal.git_dir().join(n), format!("{sha}\n")); }
            write(&seal.git_dir().join("HEAD"), "ref: refs/heads/b\n");
            seal
        };
        let w1 = temp.path().join("refs-linked/work");
        fs::create_dir_all(w1.join(".git")).unwrap();
        symlink(&outside, w1.join(".git/refs")).unwrap();
        let s1 = sealed(&w1);
        assert!(s1.land_ref(&w1, "refs/remotes/origin/b").is_err());
        assert!(s1.land_fetch(&w1).is_err() && s1.land_branch(&w1).is_err());

        let w2 = temp.path().join("head-linked/work");
        fs::create_dir_all(w2.join(".git/refs")).unwrap();
        symlink(outside.join("HEAD"), w2.join(".git/HEAD")).unwrap();
        sealed(&w2).land_branch(&w2).unwrap();
        assert_eq!(fs::read_to_string(w2.join(".git/HEAD")).unwrap(), "ref: refs/heads/b\n");
        assert_eq!(files(&outside), before);

        let (root, from) = (temp.path(), temp.path().join("from"));
        write(&from.join("objects/ab/cdef"), "object");
        let stop = Arc::new(AtomicBool::new(false));
        let (lock, stop_bg) = (from.join("objects/maintenance.lock"), Arc::clone(&stop));
        let churn = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) { let _ = File::create(&lock); let _ = fs::remove_file(&lock); }
        });
        let from = Dir::open(&from, "").unwrap();
        let failed = (0..2000).find_map(|round| {
            let to = Dir::open(root, format!("to-{round}")).unwrap();
            link_objects(&from, &to).err().map(|e| format!("round {round}: {e}"))
        });
        stop.store(true, Ordering::Relaxed);
        churn.join().unwrap();
        assert_eq!(failed, None);
        assert_eq!(fs::read_to_string(root.join("to-0/objects/ab/cdef")).unwrap(), "object");
    }
}
