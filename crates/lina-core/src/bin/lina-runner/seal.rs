//! Isolated git directory for commands on a tool-writable checkout so checkout config, hooks,
//! grafts, and replace refs are never read or run.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use uuid::Uuid;

use crate::disk::present;
use crate::folder::Dir;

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
        fs::create_dir(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
    pub fn git_dir(&self) -> PathBuf {
        self.dir.join(".git")
    }

    /// Copies objects, refs (excluding `refs/replace`), HEAD, and index; omits config/hooks/info.
    pub fn take(&self, work: &Path) -> io::Result<()> {
        let (from, to) = (work.join(".git"), Dir::open(&self.dir, ".git")?);
        link_objects(&from.join("objects"), &to)?;
        copy_refs(&from, &to)
    }

    pub fn land_fetch(&self, work: &Path) -> io::Result<()> {
        let (from, to) = (self.git_dir(), Dir::open(work, ".git")?);
        link_objects(&from.join("objects"), &to)?;
        replace_dir(&from.join("refs/remotes"), &to.sub("refs")?, "remotes")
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
        let (from, to) = (self.git_dir(), Dir::open(work, ".git")?);
        replace_dir(&from.join("refs/heads"), &to.sub("refs")?, "heads")?;
        copy_file(&from.join("HEAD"), &to, "HEAD")?;
        copy_file(&from.join("index"), &to, "index")?;
        copy_shared_indexes(&from, &to)
    }
}

pub fn object_format(git_dir: &Path) -> &'static str {
    if sha(git_dir, "HEAD").is_some_and(|h| h.len() == 64) {
        "sha256"
    } else {
        "sha1"
    }
}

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

fn git_cmd(seal: &Seal) -> Command {
    let mut cmd = Command::new("git");
    cmd.args(["--no-replace-objects", "-c", "core.hooksPath=/dev/null"])
        .current_dir(seal.dir())
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    cmd
}

/// Checks `git ls-files` in a seal so `core.fsmonitor` in the checkout never runs.
pub fn tracks(work: &Path, path: &Path) -> io::Result<bool> {
    let seal = Seal::create(work)?;
    let fmt = object_format(&work.join(".git"));
    if !git_cmd(&seal)
        .args(["init", "-q", &format!("--object-format={fmt}")])
        .status()?
        .success()
    {
        return Err(io::Error::other("git init failed"));
    }
    let git_dir = Dir::open(seal.dir(), ".git")?;
    copy_file(&work.join(".git/index"), &git_dir, "index")?;
    copy_shared_indexes(&work.join(".git"), &git_dir)?;
    let work_abs = fs::canonicalize(work).unwrap_or_else(|_| work.to_path_buf());
    let out = git_cmd(&seal)
        .arg("--work-tree")
        .arg(work_abs)
        .args(["ls-files", "-z", "--"])
        .arg(path)
        .output()?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(io::Error::other(format!(
            "git ls-files failed: {}",
            err.trim()
        )));
    }
    Ok(!out.stdout.is_empty())
}

fn loose(git_dir: &Path, name: &str) -> Option<String> {
    let path = git_dir.join(name);
    if !fs::symlink_metadata(&path).ok()?.is_file() {
        return None;
    }
    let mut buf = [0u8; 128];
    let n = File::open(path).ok()?.read(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf[..n]).trim().to_owned())
}

fn packed(git_dir: &Path, name: &str) -> Option<String> {
    fs::read_to_string(git_dir.join("packed-refs"))
        .ok()?
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with(['#', '^']))
        .find_map(|l| {
            let (sha, f) = l.split_once(' ')?;
            (f == name && is_sha(sha)).then(|| sha.to_owned())
        })
}

pub fn is_sha(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn link_objects(from: &Path, to: &Dir) -> io::Result<()> {
    if !from.is_dir() {
        return Ok(());
    }
    let to = to.sub("objects")?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        if entry.file_name() != "info" {
            link_path(&entry.path(), &to, &entry.file_name())?;
        }
    }
    Ok(())
}

/// Ignores `NotFound` from concurrent git lock churn (`lina#449`), tagging other errors with path.
fn gone<T>(path: &Path, result: io::Result<T>) -> io::Result<Option<T>> {
    present(result).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

fn link_path(from: &Path, to: &Dir, name: &OsStr) -> io::Result<()> {
    let Some(meta) = gone(from, fs::symlink_metadata(from))? else {
        return Ok(());
    };
    if meta.is_dir() {
        let to = to.sub(name)?;
        for entry in gone(from, fs::read_dir(from))?.into_iter().flatten() {
            let entry = entry?;
            link_path(&entry.path(), &to, &entry.file_name())?;
        }
    } else if meta.is_file() {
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
            if entry.file_name() != "replace" {
                replace_dir(&entry.path(), &refs, entry.file_name())?;
            }
        }
    }
    if let Some(packed) = packed_without_replace(&from_git.join("packed-refs")) {
        to_git.write("packed-refs", packed.as_bytes())?;
    }
    copy_file(&from_git.join("HEAD"), to_git, "HEAD")?;
    copy_file(&from_git.join("index"), to_git, "index")?;
    copy_shared_indexes(from_git, to_git)
}

fn copy_shared_indexes(from_git: &Path, to_git: &Dir) -> io::Result<()> {
    let Ok(entries) = fs::read_dir(from_git) else {
        return Ok(());
    };
    for entry in entries {
        let entry = entry?;
        if entry
            .file_name()
            .into_string()
            .is_ok_and(|n| n.starts_with("sharedindex."))
        {
            copy_file(&entry.path(), to_git, entry.file_name())?;
        }
    }
    Ok(())
}

fn packed_without_replace(path: &Path) -> Option<String> {
    let (mut out, mut skip_peel) = (String::new(), false);
    for line in fs::read_to_string(path).ok()?.lines() {
        if line.starts_with('^') {
            if !skip_peel {
                out.extend([line, "\n"]);
            }
            continue;
        }
        skip_peel = !line.is_empty()
            && !line.starts_with('#')
            && line
                .split_once(' ')
                .is_some_and(|(_, n)| n.starts_with("refs/replace/"));
        if !skip_peel {
            out.extend([line, "\n"]);
        }
    }
    Some(out)
}

fn replace_dir(from: &Path, to: &Dir, name: impl AsRef<OsStr>) -> io::Result<()> {
    let name = name.as_ref();
    let Some(meta) = present(fs::symlink_metadata(from))? else {
        return Ok(());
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
    for entry in gone(from, fs::read_dir(from))?.into_iter().flatten() {
        let entry = entry?;
        let path = entry.path();
        let Some(meta) = gone(&path, fs::symlink_metadata(&path))? else {
            continue;
        };
        if meta.is_dir() {
            copy_dir(&path, &to.sub(entry.file_name())?)?;
        } else if meta.is_file()
            && let Some(bytes) = gone(&path, fs::read(&path))?
        {
            to.write(entry.file_name(), &bytes)?;
        }
    }
    Ok(())
}

fn copy_file(from: &Path, to: &Dir, name: impl AsRef<OsStr>) -> io::Result<()> {
    if fs::symlink_metadata(from).is_ok_and(|m| m.is_file()) {
        to.write(name, &fs::read(from)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
            if p.is_dir() {
                found.extend(files(&p));
            } else {
                found.push((p.clone(), fs::read(&p).unwrap()));
            }
        }
        found.sort();
        found
    }

    #[test]
    fn landing_and_object_linking_with_lock_churn() {
        let temp = TempDir::new("seal-link");
        let outside = temp.path().join("outside");
        for path in ["remotes/origin/keep", "heads/keep", "HEAD"] {
            write(&outside.join(path), "mine");
        }
        let before = files(&outside);
        let sha = "a".repeat(40);
        let sealed = |work: &Path| {
            let seal = Seal::create(work).unwrap();
            for n in ["refs/remotes/origin/b", "refs/heads/b"] {
                write(&seal.git_dir().join(n), format!("{sha}\n"));
            }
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
        assert_eq!(
            fs::read_to_string(w2.join(".git/HEAD")).unwrap(),
            "ref: refs/heads/b\n"
        );
        assert_eq!(files(&outside), before);

        let (root, from) = (temp.path(), temp.path().join("from"));
        write(&from.join("ab/cdef"), "object");
        let stop = Arc::new(AtomicBool::new(false));
        let (lock, stop_bg) = (from.join("maintenance.lock"), Arc::clone(&stop));
        let churn = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                let _ = File::create(&lock);
                let _ = fs::remove_file(&lock);
            }
        });
        let failed = (0..2000).find_map(|round| {
            let to = Dir::open(root, format!("to-{round}")).unwrap();
            link_objects(&from, &to)
                .err()
                .map(|e| format!("round {round}: {e}"))
        });
        stop.store(true, Ordering::Relaxed);
        churn.join().unwrap();
        assert_eq!(failed, None);
        assert_eq!(
            fs::read_to_string(root.join("to-0/objects/ab/cdef")).unwrap(),
            "object"
        );
    }
}
