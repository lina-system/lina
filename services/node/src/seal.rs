//! Isolated git directory for commands on a tool-writable checkout so checkout config, hooks,
//! grafts, and replace refs are never read or run.

use std::cell::OnceCell;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File};
use std::io::{self, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::DirBuilderExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use uuid::Uuid;

use crate::disk::{UnlockOnDrop, present};
use crate::folder::{Dir, FILE, FILE_MAX, whole};

/// The folder of the seals in the node's own folder. It lies beside `tasks`, `files` and `runs`: no run gets it, and
/// only the node's user can open it.
pub const SEALS: &str = "seals";

/// Every event that git 2.56 can start a hook for. From 2.54 on git also takes hooks from the settings of the node's user,
/// which `core.hooksPath` does not switch off. Git has a switch for one hook and for one event, and none for all. [`Seal::git`]
/// uses both: git ignores the one for an event that is also the name of a hook, and settings that count only for some
/// repositories or branches can name a hook that was not there when the node asked for the names.
const HOOKS: [&str; 28] = [
    "applypatch-msg",
    "commit-msg",
    "fsmonitor-watchman",
    "p4-changelist",
    "p4-post-changelist",
    "p4-pre-submit",
    "p4-prepare-changelist",
    "post-applypatch",
    "post-checkout",
    "post-commit",
    "post-index-change",
    "post-merge",
    "post-receive",
    "post-rewrite",
    "post-update",
    "pre-applypatch",
    "pre-auto-gc",
    "pre-commit",
    "pre-merge-commit",
    "pre-push",
    "pre-rebase",
    "pre-receive",
    "prepare-commit-msg",
    "proc-receive",
    "push-to-checkout",
    "reference-transaction",
    "sendemail-validate",
    "update",
];

/// How the key of a hook's setting begins.
const HOOK: &str = "hook.";
/// The variable that holds the value of a hook's own switch.
const OFF: &str = "LINA_GIT_HOOK_ENABLED";

pub struct Seal {
    dir: PathBuf,
    /// Locked as long as the seal is in use, so that [`sweep`] leaves it alone. A crash gives the lock back.
    _in_use: File,
}

impl Drop for Seal {
    fn drop(&mut self) {
        // A git that was killed just now can still finish a write, and a folder that is not empty stays.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.dir).is_ok() || !self.dir.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Seal {
    /// Creates an empty seal in the folder `node` of the node.
    pub fn create(node: &Path) -> io::Result<Self> {
        Self::named(node, Uuid::new_v4().to_string())
    }

    /// An empty seal to clone `task` in. Its name lets the disk checks count it for the task ([`crate::disk::clones`]).
    pub fn for_clone(node: &Path, task: Uuid) -> io::Result<Self> {
        Self::named(node, format!("{task}.{}", Uuid::new_v4()))
    }

    fn named(node: &Path, name: String) -> io::Result<Self> {
        let (seals, _gate) = open_seals(node)?;
        Self::at(seals.join(name))
    }

    /// Creates an empty seal at `dir` in the place of what an earlier start left there. No run may be able to write
    /// `dir` or a folder above it.
    pub fn at(dir: PathBuf) -> io::Result<Self> {
        let _ = present(fs::remove_dir_all(&dir))?;
        fs::create_dir(&dir)?;
        let in_use = File::open(&dir)?;
        in_use.lock()?;
        Ok(Self {
            dir,
            _in_use: in_use,
        })
    }

    /// A seal with the git state of the checkout `work`.
    pub fn of(node: &Path, work: &Path) -> io::Result<Self> {
        Self::of_git(node, checkout_git(work)?.as_ref())
    }

    /// As [`of`](Self::of), with no settings but the node's own: git copies those of a template folder of its user into
    /// each repository it makes.
    pub fn without_template(node: &Path, work: &Path) -> io::Result<Self> {
        Self::made(node, checkout_git(work)?.as_ref(), &["--template="])
    }

    /// A seal with the state of the git folder `from`.
    pub fn of_git(node: &Path, from: Option<&Dir>) -> io::Result<Self> {
        Self::made(node, from, &[])
    }

    fn made(node: &Path, from: Option<&Dir>, init: &[&str]) -> io::Result<Self> {
        let seal = Self::init(node, from, init)?;
        if let Some(from) = from {
            seal.take(from)?;
        }
        Ok(seal)
    }

    fn init(node: &Path, from: Option<&Dir>, more: &[&str]) -> io::Result<Self> {
        let seal = Self::create(node)?;
        let format = from.map_or("sha1", object_format);
        let out = seal
            .git()
            .args(["init", "-q", &format!("--object-format={format}")])
            .args(more)
            .output()?;
        if !out.status.success() {
            return Err(io::Error::other("git init failed"));
        }
        Ok(seal)
    }

    /// Makes the folder a worker's at `to`. Git cannot be started in it from here on.
    pub fn hand_over(self, to: &Path) -> io::Result<()> {
        match fs::rename(&self.dir, to) {
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => self.copy_out(to),
            done => done,
        }
    }

    /// Copies the folder to another file system. `to` appears only once it is whole, and a copy that fails leaves nothing.
    fn copy_out(&self, to: &Path) -> io::Result<()> {
        let (Some(parent), Some(name)) = (to.parent(), to.file_name()) else {
            return Err(io::Error::other(format!("{} is no folder", to.display())));
        };
        let parent = Dir::open(parent, "")?;
        let mut partial = name.to_owned();
        partial.push(".partial");
        parent.remove(&partial)?;
        let copied = parent
            .sub(&partial)
            .and_then(|to| Dir::open(&self.dir, "")?.copy_into(&to))
            .and_then(|()| parent.rename(&partial, name));
        // The disk may be full, and other runs need the room.
        if copied.is_err()
            && let Err(error) = parent.remove(&partial)
        {
            eprintln!(
                "lina-node: could not remove the part of a copy beside {}: {error}",
                to.display()
            );
        }
        copied
    }

    /// The one place that starts git: isolated from prompts, hooks, replace objects, grafts and background gc, and from
    /// a repository in a folder above, which a worker may have made.
    pub fn git(&self) -> Command {
        let mut cmd = self.git_with_hooks_by_name();
        let names = self
            .git_with_hooks_by_name()
            .args(["config", "-z", "--name-only", "--get-regexp", r"^hook\."])
            .stderr(Stdio::null())
            .output();
        // No answer means no such setting, or settings that git cannot read, and then `cmd` fails by itself.
        for key in names.iter().flat_map(|out| out.stdout.split(|&b| b == 0)) {
            let Some(end) = key
                .iter()
                .rposition(|&b| b == b'.')
                .filter(|&end| end >= HOOK.len())
            else {
                continue;
            };
            // Not `-c`: it would end the name at a `=`.
            let switch = [b"--config-env=", &key[..end], b".enabled=", OFF.as_bytes()].concat();
            cmd.arg(OsStr::from_bytes(&switch)).env(OFF, "false");
        }
        cmd
    }

    /// [`Self::git`], but with the hooks that the settings name.
    fn git_with_hooks_by_name(&self) -> Command {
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
        .args(
            HOOKS
                .iter()
                .flat_map(|event| ["-c".to_owned(), format!("hook.{event}.enabled=false")]),
        )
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

    pub fn land_fetch(&self, work: &Dir) -> io::Result<()> {
        let (from, to) = (Dir::open(&self.dir, ".git")?, work.at(".git")?);
        link_objects(&from, &to)?;
        replace(&from.sub("refs")?, &to.sub("refs")?, "remotes")
    }

    pub fn land_ref(&self, work: &Dir, name: &str) -> io::Result<()> {
        let Some(sha) = sha(&self.git_dir(), name) else {
            return Ok(());
        };
        let dest = Path::new(".git").join(name);
        let (Some(folder), Some(file)) = (dest.parent(), dest.file_name()) else {
            return Err(io::Error::other(format!("{name} is no ref name")));
        };
        work.at(folder)?.write(file, format!("{sha}\n").as_bytes())
    }

    pub fn land_branch(&self, work: &Dir) -> io::Result<()> {
        let (from, to) = (Dir::open(&self.dir, ".git")?, work.at(".git")?);
        replace(&from.sub("refs")?, &to.sub("refs")?, "heads")?;
        copy_worktree_state(&from, &to)
    }
}

/// The folder of the seals, and the lock that keeps a sweep from a seal that is not locked yet.
fn open_seals(node: &Path) -> io::Result<(PathBuf, UnlockOnDrop)> {
    let seals = node.join(SEALS);
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&seals)?;
    let gate = File::open(&seals)?;
    gate.lock()?;
    Ok((seals, UnlockOnDrop(gate)))
}

/// Removes the seals a crash left in the folder `node` of the node. One that a live process uses stays. A node that never
/// made a seal has no folder of them, and gets none here.
pub fn sweep(node: &Path) -> io::Result<()> {
    if !node.join(SEALS).try_exists()? {
        return Ok(());
    }
    let remove = |dir: &Path| -> io::Result<()> {
        // A live seal can go at any time.
        if let Some(in_use) = present(File::open(dir))?
            && crate::try_lock(&in_use)?
        {
            present(fs::remove_dir_all(dir))?;
        }
        Ok(())
    };
    let (seals, _gate) = open_seals(node)?;
    for seal in fs::read_dir(&seals)? {
        let dir = seal?.path();
        if let Err(error) = remove(&dir) {
            eprintln!("lina-node: could not remove {}: {error}", dir.display());
        }
    }
    Ok(())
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

/// The branch HEAD names, read without git, or `None` when it names none, as during a rebase.
pub fn head_branch(git_dir: &Path) -> Option<String> {
    let head = loose(&open_git(git_dir)?, "HEAD")?;
    Some(head.strip_prefix("ref: refs/heads/")?.trim().to_owned())
}

fn open_git(git_dir: &Path) -> Option<Dir> {
    Dir::open(git_dir.parent()?, "")
        .ok()?
        .folder(git_dir.file_name()?)
        .ok()?
}

/// As [`sha`], from an opened git folder.
pub fn resolve(git: &Dir, name: &str) -> Option<String> {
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

/// Answers which paths a checkout's commit or its index holds. All questions share one seal, made at the first.
pub struct Held<'a> {
    node: &'a Path,
    work: &'a Dir,
    seal: OnceCell<Option<Seal>>,
}

impl<'a> Held<'a> {
    pub fn new(node: &'a Path, work: &'a Dir) -> Self {
        Self {
            node,
            work,
            seal: OnceCell::new(),
        }
    }

    /// Whether the commit or the index holds `path`. A worker can take any path off its index, so the index alone cannot
    /// say that a folder is not the repository's. What cannot be read counts as held, so no caller removes the folder or
    /// writes in its place. Git runs in a seal, so nothing the checkout's config names is started.
    pub fn holds(&self, path: &Path) -> io::Result<bool> {
        let seal = match self.seal.get() {
            Some(seal) => seal,
            None => {
                let seal = self.take()?;
                self.seal.get_or_init(|| seal)
            }
        };
        let Some(seal) = seal else {
            return Ok(true);
        };
        for list in [
            &["ls-tree", "-z", "--full-tree", "HEAD"][..],
            &["ls-files", "-z", "--"],
        ] {
            let out = seal.git().args(list).arg(path).output()?;
            if !out.status.success() || !out.stdout.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn take(&self) -> io::Result<Option<Seal>> {
        let Some(from) = self.work.folder(".git")? else {
            return Ok(None);
        };
        if from.regular("index")?.is_none() {
            return Ok(None);
        }
        Seal::of_git(self.node, Some(&from)).map(Some)
    }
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
/// which git recorded the file is missed by a command that compares files through the copy, such as a merge.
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
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::test_support::{TempDir, git, git_init, hooks_in_settings, write};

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
    fn a_hook_of_any_name_in_any_settings_starts_for_no_event() {
        let test = "seal::tests::a_hook_of_any_name_in_any_settings_starts_for_no_event";
        let Some(dir) = std::env::var_os("LINA_TEST_HOOKS").map(PathBuf::from) else {
            // Again in a child, whose git has these settings and none of the person's.
            let temp = TempDir::new("seal-hooks");
            let ran = Command::new(std::env::current_exe().unwrap()).args(["--exact", test])
                .env("LINA_TEST_HOOKS", temp.path()).env_remove("GIT_CONFIG_NOSYSTEM")
                .env("GIT_CONFIG_GLOBAL", temp.path().join("user")).env("GIT_CONFIG_SYSTEM", temp.path().join("system"))
                .output().unwrap();
            let said = String::from_utf8_lossy(&ran.stdout);
            assert!(ran.status.success() && said.contains("1 passed"), "{said}");
            return;
        };
        let ran = dir.join("ran");
        let seal = Seal::create(&dir.join("node")).unwrap();
        assert!(seal.git().args(["init", "-q"]).status().unwrap().success());
        let hooks = |whose: &str| -> String {
            let hook = |event: &&str| {
                format!("[hook \"{whose}=a.b {event}\"]\n\tcommand = \"echo '{whose} {event}' >> '{}'; :\"\n\tevent = {event}\n", ran.display())
            };
            HOOKS.iter().map(hook).collect()
        };
        // An event can be the name of a hook too.
        let names: String = HOOKS.iter().map(|event| format!("[hook \"{event}\"]\n\tparallel = true\n")).collect();
        write(&dir.join("user"), hooks("user") + &names);
        write(&dir.join("system"), hooks("system"));
        let own = seal.git_dir().join("config");
        let set = fs::read_to_string(&own).unwrap();
        write(&own, set + &hooks("repository"));
        let started = |make: &dyn Fn() -> Command| -> usize {
            for event in HOOKS {
                let mut git = make();
                git.args(["hook", "run", "--ignore-missing", event]).current_dir(seal.dir()).stdin(Stdio::null());
                assert!(git.status().unwrap().success(), "{event}");
            }
            let all = fs::read_to_string(&ran).unwrap_or_default().lines().count();
            let _ = fs::remove_file(&ran);
            all
        };
        let every = if hooks_in_settings() { 3 * HOOKS.len() } else { 0 };
        assert_eq!(started(&|| Command::new("git")), every, "set-up: the hooks git starts by itself");
        assert_eq!(started(&|| seal.git()), 0, "the node's git started a hook");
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
            let seal = Seal::create(temp.path()).unwrap();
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
        let take = || Seal::create(temp.path()).unwrap().take(&checkout_git(&work).unwrap().unwrap());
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
        let seal = Seal::create(temp.path()).unwrap();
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
        let seal = Seal::create(temp.path()).unwrap();
        seal.take(&checkout_git(&work).unwrap().unwrap()).unwrap();
        for name in names {
            let copied = fs::metadata(seal.git_dir().join(name)).unwrap().modified().unwrap();
            assert_eq!(copied, then, "{name} has a new time");
        }
    }

    #[test]
    fn a_seal_a_crash_left_goes_at_the_next_sweep_and_one_in_use_stays() {
        const CHILD: &str = "LINA_TEST_SEAL_CRASH";
        if let Some(node) = std::env::var_os(CHILD) {
            let _seal = Seal::create(Path::new(&node)).unwrap();
            std::process::abort();
        }
        let temp = TempDir::new("seal-crash");
        let live = Seal::create(temp.path()).unwrap();
        let crashed = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "seal::tests::a_seal_a_crash_left_goes_at_the_next_sweep_and_one_in_use_stays"])
            .env(CHILD, temp.path())
            .output()
            .unwrap();
        assert!(!crashed.status.success());
        let seals = temp.path().join(SEALS);
        let held = || fs::read_dir(&seals).unwrap().map(|seal| seal.unwrap().path()).collect::<Vec<_>>();
        assert_eq!(held().len(), 2, "set-up: the crash left no seal");
        sweep(temp.path()).unwrap();
        assert_eq!(held(), [live.dir().to_owned()]);
        assert_eq!(fs::metadata(&seals).unwrap().permissions().mode() & 0o777, 0o700);
        drop(live);
        assert!(held().is_empty());
    }

    #[test]
    fn a_sweep_goes_on_past_what_it_cannot_remove() {
        let temp = TempDir::new("seal-odd");
        let seals = temp.path().join(SEALS);
        sweep(temp.path()).unwrap();
        assert!(!seals.exists(), "a sweep with nothing to remove made the folder");
        for left in 0..20 { fs::create_dir_all(seals.join(left.to_string())).unwrap(); }
        write(&seals.join("file"), "no seal");
        sweep(temp.path()).unwrap();
        let left: Vec<_> = fs::read_dir(&seals).unwrap().map(|seal| seal.unwrap().file_name()).collect();
        assert_eq!(left, ["file"]);
    }

    #[test]
    fn a_checkout_copied_to_another_file_system_is_the_same() {
        let temp = TempDir::new("seal-copy");
        let seal = Seal::create(temp.path()).unwrap();
        git_init(seal.dir());
        write(&seal.dir().join("folder/program"), "#!/bin/sh\n");
        fs::set_permissions(seal.dir().join("folder/program"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("folder/program", seal.dir().join("link")).unwrap();
        symlink("nowhere", seal.dir().join("dangling")).unwrap();
        git(seal.dir(), &["add", "."]);
        git(seal.dir(), &["commit", "-qm", "one"]);
        let work = temp.path().join("task/work");
        write(&temp.path().join("task/work.partial/left"), "by an earlier copy");
        let then = std::time::SystemTime::now() - Duration::from_secs(3600);
        File::options().write(true).open(seal.git_dir().join("index")).unwrap().set_modified(then).unwrap();
        seal.copy_out(&work).unwrap();
        let copied = fs::metadata(work.join(".git/index")).unwrap().modified().unwrap();
        assert_eq!(copied, then, "the index has a new time");
        assert_eq!(git(&work, &["status", "--porcelain"]), "");
        assert_eq!(git(&work, &["rev-parse", "HEAD"]), git(seal.dir(), &["rev-parse", "HEAD"]));
        assert_eq!(fs::read_link(work.join("dangling")).unwrap(), Path::new("nowhere"));
        assert!(!temp.path().join("task/work.partial").exists());
    }

    #[test]
    fn a_copy_to_another_file_system_that_fails_leaves_nothing_there() {
        let temp = TempDir::new("seal-copy-fails");
        let seal = Seal::create(temp.path()).unwrap();
        write(&seal.dir().join("folder/file"), "whole");
        // Stands for any failure on the way, such as a full disk: no copy can be made of a named pipe.
        assert!(Command::new("mkfifo").arg(seal.dir().join("pipe")).status().unwrap().success());
        let task = temp.path().join("task");
        fs::create_dir(&task).unwrap();
        assert!(seal.copy_out(&task.join("work")).is_err(), "set-up: the copy did not fail");
        let left: Vec<_> = fs::read_dir(&task).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert!(left.is_empty(), "a failed copy left its half: {left:?}");
    }

    #[test]
    fn an_index_that_lands_in_the_checkout_keeps_its_time() {
        let temp = TempDir::new("seal-land-time");
        let (seal, work) = (Seal::create(temp.path()).unwrap(), temp.path().join("work"));
        fs::create_dir_all(work.join(".git")).unwrap();
        let then = std::time::SystemTime::now() - Duration::from_secs(3600);
        write(&seal.git_dir().join("index"), "entries");
        File::options().write(true).open(seal.git_dir().join("index")).unwrap().set_modified(then).unwrap();
        seal.land_branch(&Dir::open(&work, "").unwrap()).unwrap();
        assert_eq!(fs::metadata(work.join(".git/index")).unwrap().modified().unwrap(), then, "the landed index has a new time");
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
        let sealed = || {
            let seal = Seal::create(temp.path()).unwrap();
            for n in ["refs/remotes/origin/b", "refs/heads/b"] { write(&seal.git_dir().join(n), format!("{sha}\n")); }
            write(&seal.git_dir().join("HEAD"), "ref: refs/heads/b\n");
            seal
        };
        let w1 = temp.path().join("refs-linked/work");
        fs::create_dir_all(w1.join(".git")).unwrap();
        symlink(&outside, w1.join(".git/refs")).unwrap();
        let s1 = sealed();
        let open = |work: &Path| Dir::open(work, "").unwrap();
        assert!(s1.land_ref(&open(&w1), "refs/remotes/origin/b").is_err());
        assert!(s1.land_fetch(&open(&w1)).is_err() && s1.land_branch(&open(&w1)).is_err());

        let w2 = temp.path().join("head-linked/work");
        fs::create_dir_all(w2.join(".git/refs")).unwrap();
        symlink(outside.join("HEAD"), w2.join(".git/HEAD")).unwrap();
        sealed().land_branch(&open(&w2)).unwrap();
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
