//! A git directory the runner creates for one command on a checkout the tool has had. It holds that checkout's
//! objects and refs, and not its config, hooks, grafts or replacement refs. Git reads a program a setting names
//! from the repository's config, so a setting Git adds later is never run here either: this directory's config is
//! the one `git init` wrote, plus the task's repository URL.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use uuid::Uuid;

use crate::beneath::Dir;

/// Removed when dropped, including when the push it served is dropped by a stop or the wall time.
pub struct Seal {
    dir: PathBuf,
}

impl Drop for Seal {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Seal {
    /// An empty directory beside `work`, on the same filesystem so object files can be hard linked.
    pub fn create(work: &Path) -> io::Result<Self> {
        let parent = work.parent().ok_or_else(|| {
            io::Error::other("the checkout has no parent to hold the runner's git")
        })?;
        let dir = parent.join(format!("seal-{}", Uuid::new_v4()));
        fs::create_dir(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn git_dir(&self) -> PathBuf {
        self.dir.join(".git")
    }

    /// Copies the checkout's objects, refs, HEAD and index into this directory's git. The checkout's config,
    /// hooks, `info/` (grafts, alternates, commit-graph) and `refs/replace` stay behind.
    pub fn take(&self, work: &Path) -> io::Result<()> {
        let from = work.join(".git");
        let to = Dir::open(&self.dir, ".git")?;
        link_objects(&from.join("objects"), &to)?;
        copy_refs(&from, &to)?;
        Ok(())
    }

    /// Writes the objects and remote-tracking refs a fetch brought back into the checkout, so the tool's git
    /// can see them. The branch and the index are left as the tool had them.
    pub fn land_fetch(&self, work: &Path) -> io::Result<()> {
        let from = self.git_dir();
        let to = Dir::open(work, ".git")?;
        link_objects(&from.join("objects"), &to)?;
        replace_dir(&from.join("refs/remotes"), &to.sub("refs")?, "remotes")?;
        Ok(())
    }

    /// Writes `name` back as a loose ref. A push updates it in the seal, and the checkout is where the next
    /// command, and the reported head, read it.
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

    /// Writes the branch, HEAD and index a fast-forward updated. The worktree files are already the merge's.
    pub fn land_branch(&self, work: &Path) -> io::Result<()> {
        let from = self.git_dir();
        let to = Dir::open(work, ".git")?;
        replace_dir(&from.join("refs/heads"), &to.sub("refs")?, "heads")?;
        copy_file(&from.join("HEAD"), &to, "HEAD")?;
        copy_file(&from.join("index"), &to, "index")?;
        copy_shared_indexes(&from, &to)?;
        Ok(())
    }
}

/// `sha1` or `sha256`, from the length of the commit HEAD names. The checkout's config is not read: it is the tool's.
pub fn object_format(git_dir: &Path) -> &'static str {
    match sha(git_dir, "HEAD") {
        Some(hash) if hash.len() == 64 => "sha256",
        _ => "sha1",
    }
}

/// The commit `name` points at, read from the ref files. Replacement refs are not applied: they are not what
/// the file says.
pub fn sha(git_dir: &Path, name: &str) -> Option<String> {
    let mut name = name.to_owned();
    for _ in 0..5 {
        let text = loose(git_dir, &name).or_else(|| packed(git_dir, &name))?;
        if let Some(next) = text.strip_prefix("ref: ") {
            name = next.trim().to_owned();
            continue;
        }
        return is_sha(&text).then_some(text);
    }
    None
}

/// Whether git tracks `path` under `work`. The index is read in a seal, so a `core.fsmonitor` the checkout
/// names is not run.
pub fn tracks(work: &Path, path: &Path) -> io::Result<bool> {
    let seal = Seal::create(work)?;
    let format = object_format(&work.join(".git"));
    git(&seal, &["init", "-q", &format!("--object-format={format}")])?;
    let git_dir = Dir::open(seal.dir(), ".git")?;
    copy_file(&work.join(".git/index"), &git_dir, "index")?;
    copy_shared_indexes(&work.join(".git"), &git_dir)?;
    let output = Command::new("git")
        .args([
            "--no-replace-objects",
            "-c",
            "core.hooksPath=/dev/null",
            "--work-tree",
        ])
        .arg(absolute(work))
        .args(["ls-files", "-z", "--"])
        .arg(path)
        .current_dir(seal.dir())
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(!output.stdout.is_empty())
}

fn git(seal: &Seal, args: &[&str]) -> io::Result<()> {
    let status = Command::new("git")
        .args(["--no-replace-objects", "-c", "core.hooksPath=/dev/null"])
        .args(args)
        .current_dir(seal.dir())
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "git {} failed",
            args.first().copied().unwrap_or("git")
        )))
    }
}

/// `--work-tree` is relative to the seal's directory, so a relative checkout path would leave it.
fn absolute(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn loose(git_dir: &Path, name: &str) -> Option<String> {
    let path = git_dir.join(name);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let mut buf = [0u8; 128];
    let n = file.read(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf[..n]).trim().to_owned())
}

fn packed(git_dir: &Path, name: &str) -> Option<String> {
    let text = fs::read_to_string(git_dir.join("packed-refs")).ok()?;
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
            continue;
        }
        let (sha, found) = line.split_once(' ')?;
        if found == name && is_sha(sha) {
            return Some(sha.to_owned());
        }
    }
    None
}

pub fn is_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Links the objects at `from` into the `objects` folder of the git directory `to`.
fn link_objects(from: &Path, to: &Dir) -> io::Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    let to = to.sub("objects")?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_name() == "info" {
            continue;
        }
        link_path(&entry.path(), &to, &entry.file_name())?;
    }
    Ok(())
}

/// Git writes short-lived files among the objects while another git runs on the same folder, such as the
/// `maintenance.lock` of the upkeep a fetch or a commit starts in the background (lina#449). One listed and then gone
/// is no object, and is passed over. Any other failure names the path.
fn gone<T>(path: &Path, result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("{}: {error}", path.display()),
        )),
    }
}

fn link_path(from: &Path, to: &Dir, name: &OsStr) -> io::Result<()> {
    let Some(meta) = gone(from, fs::symlink_metadata(from))? else {
        return Ok(());
    };
    if meta.is_dir() {
        let to = to.sub(name)?;
        let Some(entries) = gone(from, fs::read_dir(from))? else {
            return Ok(());
        };
        for entry in entries {
            let entry = entry?;
            link_path(&entry.path(), &to, &entry.file_name())?;
        }
        return Ok(());
    }
    if meta.is_file() {
        gone(from, to.link(from, name))?;
    }
    Ok(())
}

fn copy_refs(from_git: &Path, to_git: &Dir) -> io::Result<()> {
    let from = from_git.join("refs");
    if from.is_dir() {
        let refs = to_git.sub("refs")?;
        for entry in fs::read_dir(&from)? {
            let entry = entry?;
            if entry.file_name() == "replace" {
                continue;
            }
            replace_dir(&entry.path(), &refs, entry.file_name())?;
        }
    }
    if let Some(packed) = packed_without_replace(&from_git.join("packed-refs")) {
        to_git.write("packed-refs", packed.as_bytes())?;
    }
    copy_file(&from_git.join("HEAD"), to_git, "HEAD")?;
    copy_file(&from_git.join("index"), to_git, "index")?;
    copy_shared_indexes(from_git, to_git)?;
    Ok(())
}

/// A split index names a `sharedindex.*` file beside it. The index alone does not open.
fn copy_shared_indexes(from_git: &Path, to_git: &Dir) -> io::Result<()> {
    let Ok(entries) = fs::read_dir(from_git) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        let Some(name) = entry.file_name().into_string().ok() else {
            continue;
        };
        if name.starts_with("sharedindex.") {
            copy_file(&entry.path(), to_git, name)?;
        }
    }
    Ok(())
}

/// Drops `refs/replace` lines, and a peeled line that belonged to one. A peel is the `^` line after its ref.
fn packed_without_replace(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let mut out = String::new();
    let mut skip_peel = false;
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            out.push_str(line);
            out.push('\n');
            skip_peel = false;
            continue;
        }
        if line.starts_with('^') {
            if !skip_peel {
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        let name = line.split_once(' ').map(|(_, name)| name).unwrap_or("");
        if name.starts_with("refs/replace/") {
            skip_peel = true;
            continue;
        }
        skip_peel = false;
        out.push_str(line);
        out.push('\n');
    }
    Some(out)
}

/// Makes `name` in `to` what `from` is, a folder or a file, with whatever was there removed first.
fn replace_dir(from: &Path, to: &Dir, name: impl AsRef<OsStr>) -> io::Result<()> {
    let name = name.as_ref();
    let meta = match fs::symlink_metadata(from) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    to.remove(name)?;
    if meta.is_dir() {
        copy_dir(from, &to.sub(name)?)
    } else if meta.is_file() {
        to.write(name, &fs::read(from)?)
    } else {
        Ok(())
    }
}

fn copy_dir(from: &Path, to: &Dir) -> io::Result<()> {
    let Some(entries) = gone(from, fs::read_dir(from))? else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        // A ref's `.lock` while git rewrites it is listed and gone the same way.
        let Some(meta) = gone(&entry.path(), fs::symlink_metadata(entry.path()))? else {
            continue;
        };
        if meta.is_dir() {
            copy_dir(&entry.path(), &to.sub(entry.file_name())?)?;
        } else if meta.is_file()
            && let Some(bytes) = gone(&entry.path(), fs::read(entry.path()))?
        {
            to.write(entry.file_name(), &bytes)?;
        }
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Dir, name: impl AsRef<OsStr>) -> io::Result<()> {
    if fs::symlink_metadata(from).is_ok_and(|meta| meta.is_file()) {
        to.write(name, &fs::read(from)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use super::*;

    /// Every file under `dir`, with what it holds.
    fn files(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                found.extend(files(&path));
            } else {
                found.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
        found.sort();
        found
    }

    /// The tool writes work/ and may leave a link in its git to a folder or file outside it, or swap one in while a
    /// push runs. No landing writes, replaces or removes anything through it.
    #[test]
    fn every_landing_stays_in_the_work_folder() {
        let root = std::env::temp_dir().join(format!("seal-link-{}", Uuid::new_v4()));
        let outside = root.join("outside");
        for (path, text) in [
            ("remotes/origin/keep", "mine"),
            ("heads/keep", "mine"),
            ("HEAD", "mine"),
        ] {
            fs::create_dir_all(outside.join(path).parent().unwrap()).unwrap();
            fs::write(outside.join(path), text).unwrap();
        }
        let before = files(&outside);
        let sha = "a".repeat(40);
        let sealed = |work: &Path| {
            let seal = Seal::create(work).unwrap();
            for name in ["refs/remotes/origin/b", "refs/heads/b"] {
                fs::create_dir_all(seal.git_dir().join(name).parent().unwrap()).unwrap();
                fs::write(seal.git_dir().join(name), format!("{sha}\n")).unwrap();
            }
            fs::write(seal.git_dir().join("HEAD"), "ref: refs/heads/b\n").unwrap();
            seal
        };

        // refs/ is a link to a folder outside.
        let work = root.join("refs-linked/work");
        fs::create_dir_all(work.join(".git")).unwrap();
        std::os::unix::fs::symlink(&outside, work.join(".git/refs")).unwrap();
        let seal = sealed(&work);
        assert!(seal.land_ref(&work, "refs/remotes/origin/b").is_err());
        assert!(seal.land_fetch(&work).is_err());
        assert!(seal.land_branch(&work).is_err());

        // HEAD is a link to a file outside: it is replaced, not written through.
        let work = root.join("head-linked/work");
        fs::create_dir_all(work.join(".git/refs")).unwrap();
        std::os::unix::fs::symlink(outside.join("HEAD"), work.join(".git/HEAD")).unwrap();
        sealed(&work).land_branch(&work).unwrap();
        assert_eq!(
            fs::read_to_string(work.join(".git/HEAD")).unwrap(),
            "ref: refs/heads/b\n"
        );

        assert_eq!(files(&outside), before);
        let _ = fs::remove_dir_all(&root);
    }

    /// The objects of a checkout are linked while another git makes and removes a lock file among them, as the upkeep
    /// a fetch starts in the background does: every link goes through, and the objects arrive.
    #[test]
    fn objects_are_linked_while_git_makes_and_removes_a_lock_among_them() {
        let root = std::env::temp_dir().join(format!("seal-lock-{}", Uuid::new_v4()));
        let from = root.join("from");
        fs::create_dir_all(from.join("ab")).unwrap();
        fs::write(from.join("ab/cdef"), "object").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let churn = {
            let (lock, stop) = (from.join("maintenance.lock"), Arc::clone(&stop));
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let _ = File::create(&lock);
                    let _ = fs::remove_file(&lock);
                }
            })
        };
        let failed = (0..2000).find_map(|round| {
            let to = Dir::open(&root, format!("to-{round}")).unwrap();
            link_objects(&from, &to)
                .err()
                .map(|error| format!("round {round}: {error}"))
        });
        stop.store(true, Ordering::Relaxed);
        churn.join().unwrap();
        let linked = fs::read_to_string(root.join("to-0/objects/ab/cdef"));
        let _ = fs::remove_dir_all(&root);
        assert_eq!(failed, None);
        assert_eq!(linked.unwrap(), "object");
    }
}
