//! The folder of one task on this machine, which a later run of the same task continues in: brief.md, log.txt and
//! work/, where the tool starts. For a task with a repository, work/ is a clone on the task's branch lina/<task id>.

use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use lina_core::artifacts;
use lina_core::run_after::{self, AfterFile};
use rustix::process::{self, Pid, Signal};
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use uuid::Uuid;

use crate::beneath::{self, Dir};
use crate::disk;
use crate::fetch;
use crate::protocol::{Given, Handed, Leak};
use crate::seal::{self, Seal};
use crate::secrets;
use crate::skills;
use lina_core::runner_tools::Tool;

pub const LOG: &str = "log.txt";

/// The folder of a run's secret files, beside work/.
pub const SECRETS: &str = "secrets";

/// What `git cat-file` prints before each object: its id, type and size, and the path `git rev-list` gave it.
const OBJECT: &str = "--batch=%(objectname) %(objecttype) %(objectsize) %(rest)";

#[derive(Debug, thiserror::Error)]
pub enum SetUp {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("git {0} failed")]
    Git(String),
    #[error("the tool {0:?} is not on this machine")]
    Missing(String),
}

pub struct Folder {
    root: PathBuf,
    pub work: PathBuf,
    /// log.txt, opened for appending: what the tool, git and the runner wrote during the task's runs.
    pub log: File,
    /// The exclusive lock on log.txt, which marks the task as running to the disk limit.
    _lock: File,
}

/// The clone in work/ of a task with a repository, and its branch.
pub struct Checkout {
    work: PathBuf,
    branch: String,
    /// The task's repository URL, from the core. A URL in the checkout's config is the tool's to rewrite.
    repo: String,
}

pub struct Prepared {
    /// An earlier run of the task left work/, and this run continues there as it is.
    pub continued: bool,
    pub checkout: Option<Checkout>,
    /// The brief as brief.md holds it: the core's, and the runner's notes on the run's skills, its secrets and large
    /// files.
    pub brief: String,
}

/// Appends one line of the runner's own to log.txt.
pub fn note(mut log: &File, line: impl Display) {
    let _ = writeln!(log, "lina-runner: {line}");
}

/// The process group of a git command that runs. Dropped before the command ended, which is what a stop or the wall
/// time does to the future that waits for it, it kills the group, so a hook or a transport that git started ends with
/// git. The command is not reaped yet then, so the group's id is still its own.
struct Group(Option<Pid>);

impl Group {
    fn of(child: &Child) -> Self {
        Self(
            child
                .id()
                .and_then(|id| i32::try_from(id).ok())
                .and_then(Pid::from_raw),
        )
    }

    /// The command ended by itself.
    fn ended(&mut self) {
        self.0 = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = process::kill_process_group(group, Signal::KILL);
        }
    }
}

/// git in `dir`, in a process group of its own. It never asks on the terminal: a credential it lacks fails the
/// command at once, where a prompt nobody answers would hold the run until its wall time. Hooks are off, which
/// covers a hook Git adds later, and replacement objects are not applied. After the tool has had the checkout,
/// `dir` is a [`Seal`], so the checkout's config is not the config these commands read. Every object is read as it is
/// stored and every commit with its own parents: a push sends the stored objects whatever a replace ref or a grafts
/// file says, and the search for a run's secrets and the push must walk the same history. The empty grafts file
/// would have git print a hint into the run's log at a clone, a checkout, a fetch and a push, so that hint is off.
fn command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .args([
            "--no-replace-objects",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "advice.graftFileDeprecated=false",
            // A fetch or a merge would start git's upkeep in the background, in a seal the runner removes when the
            // command is done (lina#449).
            "-c",
            "maintenance.auto=false",
            "-c",
            "gc.auto=0",
        ])
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", "/dev/null")
        .process_group(0)
        .stdin(Stdio::null());
    command
}

async fn git(dir: &Path, log: &File, name: &str, args: &[&str]) -> Result<(), SetUp> {
    let mut child = command(dir)
        .arg(name)
        .args(args)
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn()?;
    let mut group = Group::of(&child);
    let status = child.wait().await?;
    group.ended();
    if status.success() {
        Ok(())
    } else {
        Err(SetUp::Git(name.to_owned()))
    }
}

/// What a git query printed, or None when it failed.
async fn read(dir: &Path, args: &[&str]) -> Option<String> {
    let child = command(dir)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut group = Group::of(&child);
    let output = child.wait_with_output().await.ok()?;
    group.ended();
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The tips origin reports, as one `^<id>` line each for rev-list. Origin itself is asked: the seal's refs/remotes are
/// copies of the checkout's, which the tool can write.
async fn tips(dir: &Path, log: &File) -> io::Result<String> {
    let child = command(dir)
        .args(["ls-remote", "origin"])
        .stdout(Stdio::piped())
        .stderr(log.try_clone()?)
        .spawn()?;
    let mut group = Group::of(&child);
    let output = child.wait_with_output().await?;
    group.ended();
    if !output.status.success() {
        return Err(io::Error::other("git ls-remote failed"));
    }
    let mut lines = String::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let id = line
            .split_once('\t')
            .map(|(id, _)| id)
            .filter(|id| seal::is_sha(id))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "git ls-remote printed a line that does not parse",
                )
            })?;
        lines.push('^');
        lines.push_str(id);
        lines.push('\n');
    }
    Ok(lines)
}

/// The first value of `secrets` in an object `commit` has and origin does not: a commit, a tree or a blob. What is
/// left out is what origin's own tips, given as `tips`, hold, of those tips the local store holds: `--ignore-missing`
/// passes over a tip origin gained that this machine never fetched. rev-list names the objects into cat-file, which
/// prints each.
async fn scan(
    work: &Path,
    commit: &str,
    tips: &str,
    secrets: &[Handed],
) -> io::Result<Option<Leak>> {
    let mut list = command(work)
        .args([
            "rev-list",
            "--objects",
            "--ignore-missing",
            commit,
            "--stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut listing = Group::of(&list);
    // rev-list reads all of its input before it prints, so this write never waits on its output. The handle is
    // dropped here, which is the end of the input.
    let mut given = list.stdin.take().expect("rev-list's stdin is piped");
    given.write_all(tips.as_bytes()).await?;
    drop(given);
    let names: Stdio = list
        .stdout
        .take()
        .expect("rev-list's stdout is piped")
        .try_into()?;
    let mut batch = command(work)
        .args(["cat-file", OBJECT])
        .stdin(names)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut batching = Group::of(&batch);
    let objects = batch.stdout.take().expect("cat-file's stdout is piped");
    // The reader is dropped when it returns, so a value found early ends both commands with a closed pipe.
    let found = first(BufReader::new(objects), secrets).await;
    let batched = batch.wait().await?;
    batching.ended();
    let listed = list.wait().await?;
    listing.ended();
    match found? {
        Some(leak) => Ok(Some(leak)),
        None if batched.success() && listed.success() => Ok(None),
        None => Err(io::Error::other("git rev-list or git cat-file failed")),
    }
}

/// The first object of what cat-file prints, each a header line, the object's bytes and a newline, that holds a value
/// of `secrets`.
async fn first(
    mut objects: BufReader<ChildStdout>,
    secrets: &[Handed],
) -> io::Result<Option<Leak>> {
    let mut header = Vec::new();
    loop {
        header.clear();
        if objects.read_until(b'\n', &mut header).await? == 0 {
            return Ok(None);
        }
        let (size, file) = object(&header).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "git cat-file printed a header that does not parse",
            )
        })?;
        let mut content = (&mut objects).take(size);
        if let Some(handed) = secrets::search(&mut content, secrets).await? {
            return Ok(Some(Leak {
                item: handed.item.clone(),
                file,
            }));
        }
        if content.limit() > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        objects.read_exact(&mut [0]).await?;
    }
}

/// The size of the object a header of OBJECT starts, and what a leak in it names: the path of a blob, the message of a
/// commit, or a file name of a tree. A missing object's header has no size, so it does not parse.
fn object(header: &[u8]) -> Option<(u64, String)> {
    let mut parts = header.strip_suffix(b"\n")?.splitn(4, |&byte| byte == b' ');
    let (id, kind, size, path) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let size = str::from_utf8(size).ok()?.parse().ok()?;
    let path = String::from_utf8_lossy(path);
    let file = match kind {
        b"commit" => format!(
            "the message of commit {}",
            String::from_utf8_lossy(&id[..id.len().min(12)])
        ),
        b"tree" if path.is_empty() => "a file name".to_owned(),
        b"tree" => format!("a file name in {path}"),
        _ => path.into_owned(),
    };
    Some((size, file))
}

/// Adds `line` to the clone's own exclude file, once.
pub(crate) fn exclude(work: &Path, line: &str) -> io::Result<()> {
    let info = Dir::open(work, ".git/info")?;
    let mut text = info.read("exclude")?.unwrap_or_default();
    if text
        .split(|&byte| byte == b'\n')
        .any(|known| known == line.as_bytes())
    {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with(b"\n") {
        text.push(b'\n');
    }
    text.extend_from_slice(line.as_bytes());
    text.push(b'\n');
    info.write("exclude", &text)
}

/// Writes the files of the tasks this one comes after into work/after/, each read-only. The folder is the runner's when
/// it holds the marker and the checkout tracks nothing in it: only then is what an earlier run left there removed. Any
/// other after/ is left as it is, and a run that has files for it is refused.
fn write_after(work: &Path, files: &[AfterFile], checkout: bool, log: &File) -> io::Result<()> {
    let folder = work.join(run_after::FOLDER);
    let relative = Path::new(run_after::FOLDER);
    if skills::marked(&folder) && !(checkout && skills::tracked(work, relative)?) {
        fs::remove_dir_all(&folder)?;
    }
    if files.is_empty() {
        return Ok(());
    }
    if fs::symlink_metadata(&folder).is_ok() || checkout && skills::tracked(work, relative)? {
        return Err(skills::refused(format!(
            "the checkout already holds {}/",
            run_after::FOLDER
        )));
    }
    // The marker comes first, so a write cut off partway leaves a folder the next run removes. The folder ignores itself
    // in git, so a checkout's own after/, which is never the runner's, stays visible to git.
    fs::create_dir(&folder)?;
    let after = Dir::open(work, relative)?;
    after.write(skills::MARKER, b"")?;
    after.write(".gitignore", b"*\n")?;
    for file in files {
        if !artifacts::valid(&file.name) {
            note(
                log,
                format_args!(
                    "{:?} of task {} is no file name; not written",
                    file.name, file.task
                ),
            );
            continue;
        }
        let path = file.path();
        let path = Path::new(&path)
            .strip_prefix(relative)
            .map_err(io::Error::other)?;
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            continue;
        };
        after
            .at(parent)?
            .write_with(name, &file.content, beneath::READ_ONLY)?;
    }
    Ok(())
}

impl Folder {
    /// Blocks while a sweep is under way. One that saw the task idle has ended when this returns, with the folder
    /// made anew if it removed it, and every later one sees the task running.
    pub fn open(folder: &Path, task: Uuid) -> io::Result<Self> {
        let gate = disk::gate(folder)?;
        gate.lock()?;
        let root = folder.join("tasks").join(task.to_string());
        fs::create_dir_all(&root)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join(LOG))?;
        // A handle of its own: the tool and git get copies of `log`, and what they leave running must not hold the
        // lock.
        let lock = File::open(root.join(LOG))?;
        lock.lock()?;
        Ok(Self {
            work: root.join("work"),
            root,
            log,
            _lock: lock,
        })
    }

    pub fn brief(&self) -> PathBuf {
        self.root.join("brief.md")
    }

    /// What a held run changes besides work/: a fetch it runs keeps the large file in the runner's store and may sweep
    /// the task folders to make room (crate::fetch).
    pub fn shared(&self) -> [PathBuf; 2] {
        let tasks = self.root.parent().unwrap_or(&self.root);
        [
            tasks.to_path_buf(),
            tasks.parent().unwrap_or(tasks).join("files"),
        ]
    }

    pub fn secrets(&self) -> PathBuf {
        self.root.join(SECRETS)
    }

    /// Where a run with secrets copies each file before it sends it: beside work/, where no tool writes.
    pub fn upload(&self) -> PathBuf {
        self.root.join("upload")
    }

    /// The path of [`Folder::log`], to read what a run wrote there.
    pub fn log_path(&self) -> PathBuf {
        self.root.join(LOG)
    }

    /// Makes work/ ready for the run, writes the files of the tasks it comes after, renders its skills for the tool and
    /// writes its brief. A RESULT.md an earlier run left is removed, so a stale result is never reported.
    pub async fn prepare(&self, given: &Given, tool: &Tool, disk: u64) -> Result<Prepared, SetUp> {
        let mut continued = self.work.exists();
        let checkout = match &given.repo {
            None => {
                fs::create_dir_all(&self.work)?;
                None
            }
            Some(repo) => {
                let checkout = Checkout {
                    work: self.work.clone(),
                    branch: format!("lina/{}", given.task),
                    repo: repo.clone(),
                };
                if continued && !checkout.follows(&self.log).await? {
                    note(
                        &self.log,
                        "origin's branch of the task moved where this folder cannot follow; the run starts from a new clone",
                    );
                    fs::remove_dir_all(&self.work)?;
                    continued = false;
                }
                if !continued {
                    // Made beside work/ and renamed into place, so a clone that failed or was cut off is never the
                    // work/ a later run continues in.
                    let partial = self.root.join("work.partial");
                    match fs::remove_dir_all(&partial) {
                        Err(error) if error.kind() != io::ErrorKind::NotFound => {
                            return Err(error.into());
                        }
                        _ => {}
                    }
                    checkout
                        .make(&partial, given.base.as_deref(), &self.log)
                        .await?;
                    fs::rename(&partial, &self.work)?;
                }
                // Keeps work/large/, the links of fetched files, out of git, so a link to this machine's files/ is
                // never committed. Also for a clone an older runner made, whose exclude file lacks the line.
                exclude(&self.work, "/large/")?;
                Some(checkout)
            }
        };
        match fs::remove_file(self.work.join("RESULT.md")) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        write_after(&self.work, &given.after, checkout.is_some(), &self.log)?;
        let mut brief = given.brief.clone();
        if let Some(skills) = &given.skills {
            brief.push_str(&skills::render(
                &self.work,
                tool,
                skills,
                checkout.is_some(),
            )?);
        }
        brief.push_str(&secrets::brief_note(&given.secrets));
        brief.push_str(&fetch::brief_note(disk)?);
        fs::write(self.brief(), &brief)?;
        Ok(Prepared {
            continued,
            checkout,
            brief,
        })
    }
}

impl Checkout {
    /// Clones the repository into `into` and checks the branch out from origin's copy of it when origin has one,
    /// which is how a new attempt on another machine starts from what the last one pushed; else from origin's base
    /// branch, or from the clone's default head with no base.
    async fn make(&self, into: &Path, base: Option<&str>, log: &File) -> Result<(), SetUp> {
        fs::create_dir(into)?;
        git(
            into,
            log,
            "clone",
            &["--origin", "origin", "--", &self.repo, "."],
        )
        .await?;
        let pushed = format!("refs/remotes/origin/{}", self.branch);
        let start = if read(into, &["rev-parse", "--verify", "--quiet", &pushed])
            .await
            .is_some()
        {
            format!("origin/{}", self.branch)
        } else {
            base.map_or_else(|| "HEAD".to_owned(), |base| format!("origin/{base}"))
        };
        git(into, log, "checkout", &["-b", &self.branch, &start]).await?;
        let info = into.join(".git/info");
        fs::create_dir_all(&info)?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(info.join("exclude"))?
            .write_all(b"RESULT.md\nout/\n")?;
        Ok(())
    }

    /// Brings the clone an earlier run left up to origin's branch of the task, which a run on another machine may
    /// have pushed to since. False when the clone cannot be fast-forwarded there: it holds commits or changes that
    /// origin's line does not, and every push from it would be refused. Fetch and the merge run in a seal.
    async fn follows(&self, log: &File) -> Result<bool, SetUp> {
        let seal = sealed(&self.work, &self.repo, log).await?;
        git(seal.dir(), log, "fetch", &["origin"]).await?;
        let remote = format!("refs/remotes/origin/{}", self.branch);
        seal.land_fetch(&self.work)
            .map_err(|error| step("landing the fetch", error))?;
        if seal::sha(&seal.git_dir(), &remote).is_none() {
            return Ok(true);
        }
        if merge_into(seal.dir(), &self.work, log, &remote)
            .await
            .is_err()
        {
            return Ok(false);
        }
        seal.land_branch(&self.work)
            .map_err(|error| step("landing the merge", error))?;
        Ok(true)
    }

    /// Pushes the branch when it has commits origin does not have. A refused push is logged, and the run goes on.
    /// The push runs in a seal, at the task's repository URL, so a hook or a program the checkout names does not.
    /// With secrets, the branch is first fixed to one commit, and only that commit is pushed, once no object it has
    /// and origin does not holds one of their values; a value found is the leak, and a check that cannot run pushes
    /// nothing. The check asks origin itself what it has, so a remote-tracking ref the tool wrote hides nothing from
    /// it. The check reads the seal the push is made from, so it reads the objects that are sent. No tag goes
    /// with that push: git may be set to push the tags of a commit along, and the check reads no tag.
    pub async fn push(&self, log: &File, secrets: &[Handed]) -> Option<Leak> {
        let seal = match sealed(&self.work, &self.repo, log).await {
            Ok(seal) => seal,
            Err(error) => {
                note(log, error);
                return None;
            }
        };
        let local = format!("refs/heads/{}", self.branch);
        let ahead = read(
            seal.dir(),
            &["rev-list", "--count", &local, "--not", "--remotes=origin"],
        )
        .await;
        if ahead.is_none_or(|count| count == "0") {
            return None;
        }
        let (pushed, tags) = if secrets.is_empty() {
            (self.branch.clone(), None)
        } else {
            match checked(seal.dir(), &local, secrets, log).await {
                Ok((_, Some(leak))) => return Some(leak),
                Ok((commit, None)) => (format!("{commit}:{local}"), Some("--no-follow-tags")),
                Err(error) => {
                    note(
                        log,
                        format_args!(
                            "the push was not made: it could not be checked for the run's secrets: {error}"
                        ),
                    );
                    return None;
                }
            }
        };
        let args: Vec<&str> = tags.into_iter().chain(["origin", &pushed]).collect();
        if let Err(error) = git(seal.dir(), log, "push", &args).await {
            note(log, error);
            return None;
        }
        let remote = format!("refs/remotes/origin/{}", self.branch);
        if let Err(error) = seal.land_ref(&self.work, &remote) {
            note(log, error);
        }
        None
    }

    /// The commit this clone last saw origin's branch of the task at, if origin has the branch. Read from the ref
    /// file, so a replacement ref the checkout carries is not what is reported.
    pub fn pushed(&self) -> Option<String> {
        seal::sha(
            &self.work.join(".git"),
            &format!("refs/remotes/origin/{}", self.branch),
        )
    }
}

/// The commit `local` is at in the git of `dir`, and the first value of `secrets` in an object of it that origin does
/// not have.
async fn checked(
    dir: &Path,
    local: &str,
    secrets: &[Handed],
    log: &File,
) -> io::Result<(String, Option<Leak>)> {
    let commit = read(
        dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{local}^{{commit}}"),
        ],
    )
    .await
    .ok_or_else(|| io::Error::other("git rev-parse failed"))?;
    let tips = tips(dir, log).await?;
    let leak = scan(dir, &commit, &tips, secrets).await?;
    Ok((commit, leak))
}

/// `error` with the set-up step it failed in, which log.txt shows (lina#449).
fn step(name: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{name}: {error}"))
}

/// A seal of `work` whose origin is the task's repository URL.
async fn sealed(work: &Path, repo: &str, log: &File) -> Result<Seal, SetUp> {
    let seal = Seal::create(work)?;
    let format = seal::object_format(&work.join(".git"));
    git(
        seal.dir(),
        log,
        "init",
        &["-q", &format!("--object-format={format}")],
    )
    .await?;
    seal.take(work)
        .map_err(|error| step("copying the checkout's git", error))?;
    git(seal.dir(), log, "remote", &["add", "origin", repo]).await?;
    Ok(seal)
}

/// Fast-forwards `work` to `rev` using the seal's git. A failure, including a dirty tree the merge will not
/// take, leaves the worktree as it was. `--work-tree` is resolved from the seal's directory, so a relative
/// checkout path would leave it.
async fn merge_into(seal: &Path, work: &Path, log: &File, rev: &str) -> Result<(), SetUp> {
    let work = fs::canonicalize(work)?;
    let mut child = command(seal)
        .arg("--work-tree")
        .arg(work)
        .args(["merge", "--ff-only", rev])
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn()?;
    let mut group = Group::of(&child);
    let status = child.wait().await?;
    group.ended();
    if status.success() {
        Ok(())
    } else {
        Err(SetUp::Git("merge".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    use super::*;

    #[test]
    fn a_clone_an_older_runner_made_keeps_large_out_of_git() {
        let work = std::env::temp_dir().join(format!("lina-runner-exclude-{}", std::process::id()));
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(&work)
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        git(&["init", "-q"]);
        // What an older runner wrote, with no line for large/.
        fs::write(work.join(".git/info/exclude"), "RESULT.md\nout/\n").unwrap();
        fs::create_dir_all(work.join("large")).unwrap();
        symlink("/elsewhere/files/clip", work.join("large/clip.mp4")).unwrap();
        assert!(git(&["status", "--porcelain"]).contains("large/"));

        exclude(&work, "/large/").unwrap();
        exclude(&work, "/large/").unwrap();
        assert_eq!(git(&["status", "--porcelain"]), "");
        let exclude = fs::read_to_string(work.join(".git/info/exclude")).unwrap();
        assert_eq!(exclude.matches("/large/").count(), 1);
        fs::remove_dir_all(&work).unwrap();
    }

    /// The tool writes work/ and may leave a link in its git. The exclude line goes into work/ or nowhere.
    #[test]
    fn the_exclude_line_stays_in_the_work_folder() {
        let root =
            std::env::temp_dir().join(format!("lina-runner-exclude-link-{}", Uuid::new_v4()));
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("exclude"), "mine\n").unwrap();
        let linked_folder = root.join("one");
        fs::create_dir_all(linked_folder.join(".git")).unwrap();
        symlink(&outside, linked_folder.join(".git/info")).unwrap();
        let linked_file = root.join("two");
        fs::create_dir_all(linked_file.join(".git/info")).unwrap();
        symlink(
            outside.join("exclude"),
            linked_file.join(".git/info/exclude"),
        )
        .unwrap();

        assert!(exclude(&linked_folder, "/large/").is_err());
        assert!(exclude(&linked_file, "/large/").is_err());
        assert_eq!(
            fs::read_to_string(outside.join("exclude")).unwrap(),
            "mine\n"
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_tracked_after_folder_is_left_alone() {
        let work = std::env::temp_dir().join(format!("lina-runner-after-{}", std::process::id()));
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(work.join("after")).unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .current_dir(&work)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q"]);
        fs::write(work.join("after/plan.md"), "the repository's own\n").unwrap();
        // A marker in it, as a repository may hold one, does not make the folder the runner's.
        fs::write(work.join("after/.lina-runner"), "").unwrap();
        git(&["add", "after"]);
        let log = File::create(work.join("log.txt")).unwrap();
        let given = [AfterFile {
            task: 1,
            name: "notes.md".to_owned(),
            content: b"notes\n".to_vec(),
        }];

        write_after(&work, &[], true, &log).unwrap();
        assert!(write_after(&work, &given, true, &log).is_err());
        assert_eq!(
            fs::read_to_string(work.join("after/plan.md")).unwrap(),
            "the repository's own\n"
        );
        assert!(!work.join("after/1").exists());
        // A file the run adds there is the checkout's, and git sees it.
        fs::write(work.join("after/new.md"), "new\n").unwrap();
        let status = Command::new("git")
            .current_dir(&work)
            .args(["status", "--porcelain", "--", "after"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&status.stdout).contains("after/new.md"));
        fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn the_runners_after_folder_stays_out_of_git() {
        let work =
            std::env::temp_dir().join(format!("lina-runner-after-git-{}", std::process::id()));
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        let status = Command::new("git")
            .current_dir(&work)
            .args(["init", "-q"])
            .status()
            .unwrap();
        assert!(status.success());
        let log = File::create(work.join(".git/log.txt")).unwrap();
        let given = [AfterFile {
            task: 1,
            name: "notes.md".to_owned(),
            content: b"notes\n".to_vec(),
        }];

        write_after(&work, &given, true, &log).unwrap();
        let status = Command::new("git")
            .current_dir(&work)
            .args(["status", "--porcelain", "--untracked-files=all"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&status.stdout), "");
        fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn an_after_folder_the_runner_wrote_is_written_anew() {
        let work =
            std::env::temp_dir().join(format!("lina-runner-after-own-{}", std::process::id()));
        let _ = fs::remove_dir_all(&work);
        fs::create_dir_all(&work).unwrap();
        let log = File::create(work.join("log.txt")).unwrap();
        let file = |task, name: &str| AfterFile {
            task,
            name: name.to_owned(),
            content: b"notes\n".to_vec(),
        };

        write_after(&work, &[file(1, "old.md")], false, &log).unwrap();
        let written = work.join("after/1/old.md");
        assert_eq!(
            fs::metadata(&written).unwrap().permissions().mode() & 0o222,
            0
        );
        write_after(&work, &[file(2, "new.md")], false, &log).unwrap();
        assert!(!written.exists());
        assert!(work.join("after/2/new.md").is_file());
        write_after(&work, &[], false, &log).unwrap();
        assert!(!work.join("after").exists());
        fs::remove_dir_all(&work).unwrap();
    }

    fn git_at(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Stand-in")
            .env("GIT_AUTHOR_EMAIL", "stand-in@example.invalid")
            .env("GIT_COMMITTER_NAME", "Stand-in")
            .env("GIT_COMMITTER_EMAIL", "stand-in@example.invalid")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{args:?} {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// A path to `abs` from the process's current directory, which is not absolute.
    fn from_here(abs: &Path) -> PathBuf {
        let abs = fs::canonicalize(abs).unwrap();
        let cwd = fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let mut prefix = 0;
        let abs_parts: Vec<_> = abs.components().collect();
        let cwd_parts: Vec<_> = cwd.components().collect();
        while prefix < abs_parts.len()
            && prefix < cwd_parts.len()
            && abs_parts[prefix] == cwd_parts[prefix]
        {
            prefix += 1;
        }
        let mut rel = PathBuf::new();
        for _ in prefix..cwd_parts.len() {
            rel.push("..");
        }
        for part in &abs_parts[prefix..] {
            rel.push(part);
        }
        rel
    }

    /// `--work-tree` is resolved from the seal. A relative checkout path must still fast-forward that checkout.
    #[tokio::test]
    async fn a_relative_checkout_fast_forwards() {
        let abs = std::env::temp_dir().join(format!("lina-rel-{}", uuid::Uuid::new_v4()));
        let _ = fs::remove_dir_all(&abs);
        fs::create_dir_all(&abs).unwrap();
        let rel = from_here(&abs);
        assert!(rel.is_relative());
        let origin = rel.join("origin");
        let work = rel.join("work");
        fs::create_dir_all(&origin).unwrap();
        git_at(&origin, &["init", "-q", "-b", "main"]);
        fs::write(origin.join("README.md"), "one\n").unwrap();
        git_at(&origin, &["add", "README.md"]);
        git_at(&origin, &["commit", "-qm", "one"]);
        git_at(
            &std::env::current_dir().unwrap(),
            &[
                "clone",
                "-q",
                abs.join("origin").to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        fs::write(origin.join("README.md"), "two\n").unwrap();
        git_at(&origin, &["commit", "-am", "two"]);
        git_at(&work, &["fetch", "-q", "origin"]);
        let log = File::create(rel.join("log.txt")).unwrap();
        let seal = sealed(&work, origin.to_str().unwrap(), &log).await.unwrap();
        merge_into(seal.dir(), &work, &log, "refs/remotes/origin/main")
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(work.join("README.md")).unwrap(), "two\n");
        drop(seal);
        fs::remove_dir_all(&abs).unwrap();
    }

    fn committed(work: &std::path::Path, args: &[&str]) {
        fs::create_dir_all(work).unwrap();
        git_at(work, args);
        fs::write(work.join("README.md"), "one\n").unwrap();
        git_at(work, &["add", "README.md"]);
        git_at(work, &["commit", "-qm", "one"]);
    }

    #[test]
    fn a_split_index_is_still_tracked() {
        let work = std::env::temp_dir().join(format!("lina-split-{}", uuid::Uuid::new_v4()));
        let _ = fs::remove_dir_all(&work);
        committed(&work, &["init", "-q", "-b", "main"]);
        git_at(&work, &["update-index", "--split-index"]);
        assert!(crate::seal::tracks(&work, std::path::Path::new("README.md")).unwrap());
        fs::remove_dir_all(&work).unwrap();
    }

    #[test]
    fn a_sha256_checkout_is_still_tracked() {
        let work = std::env::temp_dir().join(format!("lina-sha256-{}", uuid::Uuid::new_v4()));
        let _ = fs::remove_dir_all(&work);
        committed(
            &work,
            &["init", "-q", "-b", "main", "--object-format=sha256"],
        );
        assert!(crate::seal::tracks(&work, std::path::Path::new("README.md")).unwrap());
        fs::remove_dir_all(&work).unwrap();
    }
}
