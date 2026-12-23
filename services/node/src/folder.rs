//! Task folder layout (brief.md, log.txt, work/) and safe no-symlink writes inside
//! tool-writable directories.

use std::ffi::OsStr;
use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Output, Stdio};

use lina_core::artifacts;
use lina_core::goals::contract::node_tools::{SHELL, Tool};
use lina_core::goals::contract::run_after::{self, AfterFile};
use rustix::fs::{self as at, AtFlags, CWD, Mode, OFlags};
use rustix::io::Errno;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{ChildStdout, Command};
use uuid::Uuid;

use crate::answers::Answers;
use crate::disk;
use crate::drive::Group;
use crate::fetch;
use crate::protocol::{Given, Handed, Leak, ServedRepository};
use crate::seal::{self, Seal};
use crate::secrets;
use crate::skills;

pub const LOG: &str = "log.txt";
pub const SECRETS: &str = "secrets";
const OBJECT: &str = "--batch=%(objectname) %(objecttype) %(objectsize) %(rest)";

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub const FILE: Mode = Mode::from_raw_mode(0o666);
pub const READ_ONLY: Mode = Mode::from_raw_mode(0o444);
pub const EXECUTABLE: Mode = Mode::from_raw_mode(0o777);

/// Directory fd opened with `O_NOFOLLOW` at each step so symlinks cannot redirect writes.
pub struct Dir(OwnedFd);

impl Dir {
    pub fn open(root: &Path, relative: impl AsRef<Path>) -> io::Result<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        Self(at::openat(CWD, root, flags, Mode::empty())?).at(relative)
    }

    pub fn at(&self, relative: impl AsRef<Path>) -> io::Result<Self> {
        let relative = relative.as_ref();
        let mut dir = Self(self.0.try_clone()?);
        for part in relative.components() {
            let Component::Normal(name) = part else {
                return Err(io::Error::other(format!(
                    "{} is not a path down",
                    relative.display()
                )));
            };
            dir = dir.sub(name)?;
        }
        Ok(dir)
    }

    pub fn sub(&self, name: impl AsRef<OsStr>) -> io::Result<Self> {
        let name = name.as_ref();
        match at::mkdirat(&self.0, name, Mode::from_raw_mode(0o777)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(Self(at::openat(&self.0, name, DIR_FLAGS, Mode::empty())?))
    }

    pub fn entries(&self) -> io::Result<at::Dir> {
        Ok(at::Dir::read_from(&self.0)?)
    }

    pub fn open_child(&self, name: &str) -> io::Result<Self> {
        Ok(Self(at::openat(&self.0, name, DIR_FLAGS, Mode::empty())?))
    }

    pub fn open_file(&self, name: &str) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        Ok(File::from(at::openat(&self.0, name, flags, Mode::empty())?))
    }

    pub fn read(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Vec<u8>>> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match at::openat(&self.0, name.as_ref(), flags, Mode::empty()) {
            Ok(fd) => {
                let mut bytes = Vec::new();
                File::from(fd).read_to_end(&mut bytes)?;
                Ok(Some(bytes))
            }
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn write(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> io::Result<()> {
        self.write_with(name, bytes, FILE)
    }

    /// Writes via sibling temp file + `renameat` so symlinks/hardlinks are replaced.
    pub fn write_with(&self, name: impl AsRef<OsStr>, bytes: &[u8], mode: Mode) -> io::Result<()> {
        let tmp = format!(".lina-node-{}", Uuid::new_v4());
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = at::openat(&self.0, &tmp, flags, mode)?;
        if let Err(e) = File::from(fd).write_all(bytes) {
            let _ = at::unlinkat(&self.0, &tmp, AtFlags::empty());
            return Err(e);
        }
        at::renameat(&self.0, &tmp, &self.0, name.as_ref()).map_err(Into::into)
    }

    pub fn symlink(&self, from: &Path, name: &OsStr) -> io::Result<()> {
        Ok(at::symlinkat(from, &self.0, name)?)
    }

    pub fn link(&self, from: &Path, name: impl AsRef<OsStr>) -> io::Result<()> {
        match at::linkat(CWD, from, &self.0, name.as_ref(), AtFlags::empty()) {
            Ok(()) | Err(Errno::EXIST) => Ok(()),
            Err(Errno::XDEV) => self.write(name, &fs::read(from)?),
            Err(e) => Err(e.into()),
        }
    }

    pub fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        let stat = at::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if at::FileType::from_raw_mode(stat.st_mode) != at::FileType::RegularFile {
            return Err(io::Error::other("expected a regular workspace file"));
        }
        at::unlinkat(&self.0, name, AtFlags::empty()).map_err(Into::into)
    }

    pub fn remove_empty_dir(&self, name: &OsStr) -> io::Result<()> {
        at::unlinkat(&self.0, name, AtFlags::REMOVEDIR).map_err(Into::into)
    }

    pub fn remove(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        let name = name.as_ref();
        match at::unlinkat(&self.0, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => return Ok(()),
            Err(Errno::ISDIR | Errno::PERM) => {}
            Err(e) => return Err(e.into()),
        }
        let folder = Self(at::openat(&self.0, name, DIR_FLAGS, Mode::empty())?);
        let mut names = Vec::new();
        for entry in at::Dir::read_from(&folder.0)? {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if bytes != b"." && bytes != b".." {
                names.push(OsStr::from_bytes(bytes).to_owned());
            }
        }
        for entry in names {
            folder.remove(entry)?;
        }
        at::unlinkat(&self.0, name, AtFlags::REMOVEDIR).map_err(Into::into)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SetUp {
    #[error("worker restoration failed")]
    Restore(lina_core::goals::contract::resume::Failure),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("git {0} failed")]
    Git(String),
    #[error("the tool {0:?} is not on this machine")]
    Missing(String),
    #[error("the branch {0} is not on origin; the person pushes it before handing it back")]
    NotPushed(String),
    #[error(
        "the branch {branch} is not on origin at {at}, the commit the person handed it back at"
    )]
    NotHanded { branch: String, at: String },
    #[error("the core did not give the branch back: the run's claim answers nothing any more")]
    NotGiven,
}

pub struct Folder {
    pub root: PathBuf,
    pub work: PathBuf,
    pub log: File,
    _lock: File,
}

pub struct Checkout {
    work: PathBuf,
    branch: String,
    /// Core-supplied; work/.git/config is tool-writable and untrusted.
    origin: Origin,
    excludes: Vec<u8>,
}

/// Where git reaches the task's repository: at an address the node's own git signs in to, or on the core.
enum Origin {
    Outside(String),
    Core(ServedRepository),
}

impl Origin {
    fn url(&self) -> &str {
        match self {
            Self::Outside(url) => url,
            Self::Core(served) => &served.url,
        }
    }

    /// [`command`] for the git commands that talk to the origin. The core's headers go to git in its environment, so
    /// that they are in no argument list, file or log. They are bound to the repository's address: git sends them to no
    /// other, wherever its configuration or an answer would lead it.
    fn command(&self, dir: &Path) -> Command {
        const HEADERS: [&str; 2] = ["LINA_GIT_HEADER_NODE", "LINA_GIT_HEADER_CLAIM"];
        let mut cmd = command(dir);
        if let Self::Core(served) = self {
            let http = format!("http.{}", served.url);
            cmd.args(["-c", &format!("{http}.followRedirects=false")])
                .args(["-c", "credential.helper="])
                .env_remove("GIT_CURL_VERBOSE")
                .env_remove("GIT_TRACE_CURL");
            for (name, header) in HEADERS.iter().zip(&served.headers) {
                cmd.arg(format!("--config-env={http}.extraHeader={name}"))
                    .env(name, header);
            }
        }
        cmd
    }

    async fn git(&self, dir: &Path, log: &File, name: &str, args: &[&str]) -> Result<(), SetUp> {
        logged(self.command(dir), log, name, args).await
    }
}

pub struct Prepared {
    pub continued: bool,
    pub checkout: Option<Checkout>,
    pub brief: String,
    pub answers_path: PathBuf,
}

pub fn note(mut log: &File, line: impl Display) {
    let _ = writeln!(log, "lina-node: {line}");
}

/// Git command isolated from prompts, hooks, replace objects, grafts, and background gc.
pub(crate) fn command(dir: &Path) -> Command {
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
    ])
    .current_dir(dir)
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("GIT_NO_REPLACE_OBJECTS", "1")
    .env("GIT_GRAFT_FILE", "/dev/null")
    .process_group(0)
    .stdin(Stdio::null());
    cmd
}

async fn wait_git_logged(
    child: io::Result<tokio::process::Child>,
    name: &str,
) -> Result<(), SetUp> {
    let mut child = child?;
    let mut group = Group::of(&child);
    let status = child.wait().await?;
    group.ended();
    status
        .success()
        .then_some(())
        .ok_or_else(|| SetUp::Git(name.to_owned()))
}

async fn git(dir: &Path, log: &File, name: &str, args: &[&str]) -> Result<(), SetUp> {
    logged(command(dir), log, name, args).await
}

async fn logged(mut cmd: Command, log: &File, name: &str, args: &[&str]) -> Result<(), SetUp> {
    let spawned = cmd
        .arg(name)
        .args(args)
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn();
    wait_git_logged(spawned, name).await
}

async fn wait_git_output(child: io::Result<tokio::process::Child>) -> io::Result<Output> {
    let child = child?;
    let mut group = Group::of(&child);
    let out = child.wait_with_output().await?;
    group.ended();
    Ok(out)
}

async fn read_git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = wait_git_output(
        command(dir)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn(),
    )
    .await
    .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

async fn ahead_of_origin(dir: &Path, rev: &str) -> Option<bool> {
    read_git(
        dir,
        &["rev-list", "--count", rev, "--not", "--remotes=origin"],
    )
    .await
    .map(|count| count != "0")
}

async fn origin_tips(dir: &Path, origin: &Origin, log: &File) -> io::Result<String> {
    let spawned = origin
        .command(dir)
        .args(["ls-remote", "origin"])
        .stdout(Stdio::piped())
        .stderr(log.try_clone()?)
        .spawn();
    let out = wait_git_output(spawned).await?;
    if !out.status.success() {
        return Err(io::Error::other("git ls-remote failed"));
    }
    let mut lines = String::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let id = line
            .split_once('\t')
            .map(|(id, _)| id)
            .filter(|id| seal::is_sha(id))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "git ls-remote line does not parse",
                )
            })?;
        lines.extend(["^", id, "\n"]);
    }
    Ok(lines)
}

async fn scan_secrets(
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
    let found = first_secret(
        BufReader::new(batch.stdout.take().expect("cat-file's stdout is piped")),
        secrets,
    )
    .await;
    let (batched, listed) = (batch.wait().await?, list.wait().await?);
    batching.ended();
    listing.ended();
    match found? {
        Some(leak) => Ok(Some(leak)),
        None if batched.success() && listed.success() => Ok(None),
        None => Err(io::Error::other("git rev-list or git cat-file failed")),
    }
}

async fn first_secret(
    mut objects: BufReader<ChildStdout>,
    secrets: &[Handed],
) -> io::Result<Option<Leak>> {
    let mut header = Vec::new();
    loop {
        header.clear();
        if objects.read_until(b'\n', &mut header).await? == 0 {
            return Ok(None);
        }
        let (size, file) = parse_object_header(&header).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "git cat-file header does not parse",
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

fn parse_object_header(header: &[u8]) -> Option<(u64, String)> {
    let mut parts = header.strip_suffix(b"\n")?.splitn(4, |&b| b == b' ');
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

pub(crate) fn exclude(work: &Path, line: &str) -> io::Result<()> {
    let info = Dir::open(work, ".git/info")?;
    let mut text = info.read("exclude")?.unwrap_or_default();
    if text.split(|&b| b == b'\n').any(|k| k == line.as_bytes()) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with(b"\n") {
        text.push(b'\n');
    }
    text.extend_from_slice(line.as_bytes());
    text.push(b'\n');
    info.write("exclude", &text)
}

fn write_after(work: &Path, files: &[AfterFile], checkout: bool, log: &File) -> io::Result<()> {
    let (folder, relative) = (work.join(run_after::FOLDER), Path::new(run_after::FOLDER));
    if skills::marked(&folder) && !(checkout && seal::tracks(work, relative)?) {
        fs::remove_dir_all(&folder)?;
    }
    if files.is_empty() {
        return Ok(());
    }
    if fs::symlink_metadata(&folder).is_ok() || checkout && seal::tracks(work, relative)? {
        return Err(skills::refused(format!(
            "the checkout already holds {}/",
            run_after::FOLDER
        )));
    }
    fs::create_dir(&folder)?;
    let after = Dir::open(work, relative)?;
    // Marker first so an interrupted write is cleaned next run; ignore self so git ignores it.
    after.write(skills::MARKER, b"")?;
    after.write(".gitignore", b"*\n")?;
    for file in files {
        if !artifacts::valid(&file.name) {
            note(
                log,
                format_args!("{:?} of task {} is no file name", file.name, file.task),
            );
            continue;
        }
        let path = file.path();
        let rel = Path::new(&path)
            .strip_prefix(relative)
            .map_err(io::Error::other)?;
        let (Some(parent), Some(name)) = (rel.parent(), rel.file_name()) else {
            continue;
        };
        after
            .at(parent)?
            .write_with(name, &file.content, READ_ONLY)?;
    }
    Ok(())
}

pub enum Location {
    Host,
    Container,
    Warm,
}

impl Folder {
    /// Opens the task folder under the disk gate so any concurrent sweep sees it running.
    pub fn open(folder: &Path, task: Uuid) -> io::Result<Self> {
        loop {
            match Self::try_open(folder, task)? {
                Ok(open) => return Ok(open),
                Err(busy) => {
                    // Wait without the gate, then reopen in case a sweep removed the folder.
                    busy.lock()?;
                    busy.unlock()?;
                }
            }
        }
    }

    fn try_open(folder: &Path, task: Uuid) -> io::Result<Result<Self, File>> {
        let gate = disk::gate(folder)?;
        gate.lock()?;
        let _gate = disk::UnlockOnDrop(gate);
        let root = folder.join("tasks").join(task.to_string());
        fs::create_dir_all(&root)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join(LOG))?;
        // Separate fd for the lock so child copies of `log` never retain the lock across fork.
        let lock = File::open(root.join(LOG))?;
        // A prior drive may need the disk gate for fetch before releasing its log.
        if !crate::try_lock(&lock)? {
            return Ok(Err(lock));
        }
        Ok(Ok(Self {
            work: root.join("work"),
            root,
            log,
            _lock: lock,
        }))
    }

    pub fn shared(&self) -> [PathBuf; 2] {
        let tasks = self.root.parent().unwrap_or(&self.root);
        [
            tasks.to_path_buf(),
            tasks.parent().unwrap_or(tasks).join("files"),
        ]
    }

    /// `served` is the repository when the core serves it.
    pub async fn checkout(
        &self,
        given: &Given,
        served: Option<ServedRepository>,
    ) -> Result<(bool, Option<Checkout>), SetUp> {
        let mut continued = self.work.exists();
        let checkout = match &given.repo {
            None => {
                fs::create_dir_all(&self.work)?;
                None
            }
            Some(repo) => {
                let checkout = Checkout {
                    work: self.work.clone(),
                    excludes: Vec::new(),
                    branch: given
                        .branch
                        .clone()
                        .unwrap_or_else(|| format!("lina/{}", given.task)),
                    origin: served.map_or_else(|| Origin::Outside(repo.clone()), Origin::Core),
                };
                if continued && given.branch_at.is_some() {
                    note(
                        &self.log,
                        "the run of a hand-back starts from a new clone of the person's branch",
                    );
                    fs::remove_dir_all(&self.work)?;
                    continued = false;
                } else if continued && !checkout.on_branch().await {
                    note(
                        &self.log,
                        "the folder holds another branch of the task, the one before the person took it over; the run starts from a new clone",
                    );
                    fs::remove_dir_all(&self.work)?;
                    continued = false;
                } else if continued
                    && given.pinned.is_none()
                    && !checkout.follows(&self.log).await?
                {
                    note(
                        &self.log,
                        "origin's branch of the task moved where this folder cannot follow; the run starts from a new clone",
                    );
                    fs::remove_dir_all(&self.work)?;
                    continued = false;
                }
                if !continued {
                    let partial = self.root.join("work.partial");
                    let _ = disk::present(fs::remove_dir_all(&partial))?;
                    checkout.make(&partial, given, &self.log).await?;
                    fs::rename(&partial, &self.work)?;
                }
                if let Some(pin) = &given.pinned {
                    let base = pin
                        .checkout
                        .as_deref()
                        .ok_or_else(|| SetUp::Git("missing pinned checkout".into()))?;
                    let head = self.revision().await?;
                    if head != given.workspace_head.as_deref().unwrap_or(base) {
                        return Err(SetUp::Git("different checkout".into()));
                    }
                    if head != base {
                        git(
                            &self.work,
                            &self.log,
                            "merge-base",
                            &["--is-ancestor", base, &head],
                        )
                        .await?;
                    }
                }
                exclude(&self.work, "/large/")?;
                Some(checkout)
            }
        };
        Ok((continued, checkout))
    }
    pub async fn revision(&self) -> Result<String, SetUp> {
        read_git(&self.work, &["rev-parse", "--verify", "HEAD"])
            .await
            .ok_or_else(|| SetUp::Git("rev-parse HEAD".into()))
    }
    pub async fn prepare(
        &self,
        given: &Given,
        (continued, mut checkout): (bool, Option<Checkout>),
        tool: &Tool,
        disk: u64,
        location: Location,
        answers: &Answers,
    ) -> Result<Prepared, SetUp> {
        // A resumed engine session replays the receipt of the step that wrote RESULT.md and need not write it
        // again, so only a new run starts without one.
        let resumed = continued && given.engine.as_ref().is_some_and(|engine| engine.resume);
        if !resumed {
            let _ = disk::present(fs::remove_file(self.work.join("RESULT.md")))?;
        }
        write_after(&self.work, &given.after, checkout.is_some(), &self.log)?;
        let mut brief = given
            .worker
            .as_ref()
            .map_or(&given.brief, |worker| &worker.brief)
            .clone();
        if tool.name != SHELL {
            if given.worker.is_none()
                && let Some(skills) = &given.skills
            {
                brief.push_str(&skills::render(
                    &self.work,
                    tool,
                    skills,
                    checkout.is_some(),
                )?);
            }
            brief.push_str(&secrets::brief_note(&given.secrets));
            brief.push_str(&fetch::brief_note(
                disk,
                !matches!(location, Location::Host),
            )?);
            if matches!(location, Location::Warm) {
                brief.push_str("\nYour work folder is /lina-work.\n");
            }
            brief.push_str(&answers.brief_note());
        }
        if let Some(checkout) = &mut checkout {
            checkout.excludes = Dir::open(&self.work, ".git/info")?
                .read("exclude")?
                .unwrap_or_default();
        }
        fs::write(self.root.join("brief.md"), &brief)?;
        Ok(Prepared {
            continued,
            checkout,
            brief,
            answers_path: answers.path(),
        })
    }
}

impl Checkout {
    async fn on_branch(&self) -> bool {
        read_git(&self.work, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await
            .as_deref()
            == Some(self.branch.as_str())
    }

    async fn make(&self, into: &Path, given: &Given, log: &File) -> Result<(), SetUp> {
        fs::create_dir(into)?;
        let mut clone = vec!["--origin", "origin"];
        // The files come with the checkout below, whose git holds no credential a configured filter could read.
        if matches!(self.origin, Origin::Core(_)) {
            clone.push("--no-checkout");
        }
        clone.extend(["--", self.origin.url(), "."]);
        self.origin.git(into, log, "clone", &clone).await?;
        let pushed = format!("refs/remotes/origin/{}", self.branch);
        let has_pushed = read_git(into, &["rev-parse", "--verify", "--quiet", &pushed]).await;
        if let Some(at) = &given.branch_at
            && has_pushed.as_ref() != Some(at)
        {
            return Err(SetUp::NotHanded {
                branch: self.branch.clone(),
                at: at.clone(),
            });
        }
        let start = if let Some(commit) = given.pinned.as_ref().and_then(|p| p.checkout.as_ref()) {
            given.workspace_head.as_ref().unwrap_or(commit).clone()
        } else if has_pushed.is_some() {
            format!("origin/{}", self.branch)
        } else if given.branch_pushed {
            return Err(SetUp::NotPushed(self.branch.clone()));
        } else {
            given
                .base
                .as_deref()
                .map_or_else(|| "HEAD".to_owned(), |b| format!("origin/{b}"))
        };
        git(into, log, "checkout", &["-b", &self.branch, &start]).await?;
        let info = into.join(".git/info");
        fs::create_dir_all(&info)?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(info.join("exclude"))?
            .write_all(b"RESULT.md\nPROGRESS.md\nout/\n")?;
        Ok(())
    }

    async fn follows(&self, log: &File) -> Result<bool, SetUp> {
        let seal = sealed(&self.work, self.origin.url(), log).await?;
        self.origin
            .git(seal.dir(), log, "fetch", &["origin"])
            .await?;
        let remote = format!("refs/remotes/origin/{}", self.branch);
        seal.land_fetch(&self.work)
            .map_err(|e| step("landing the fetch", e))?;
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
            .map_err(|e| step("landing the merge", e))?;
        Ok(true)
    }

    /// Pushes the branch when it is ahead of origin, as the one commit `may` lets through (lina#600).
    pub async fn push(
        &self,
        log: &File,
        secrets: &[Handed],
        may: impl AsyncFnOnce(&str) -> bool,
    ) -> Option<Leak> {
        let seal = sealed(&self.work, self.origin.url(), log)
            .await
            .map_err(|e| note(log, e))
            .ok()?;
        let local = format!("refs/heads/{}", self.branch);
        if ahead_of_origin(seal.dir(), &local).await != Some(true) {
            return None;
        }
        let (commit, tags) = if secrets.is_empty() {
            let tip = format!("{local}^{{commit}}");
            let Some(commit) =
                read_git(seal.dir(), &["rev-parse", "--verify", "--quiet", &tip]).await
            else {
                note(log, "the push was not made: git rev-parse failed");
                return None;
            };
            (commit, None)
        } else {
            match check_secrets(seal.dir(), &self.origin, &local, secrets, log).await {
                Ok((_, Some(leak))) => return Some(leak),
                // Push only the scanned commit and skip tags, which are not scanned.
                Ok((commit, None)) => (commit, Some("--no-follow-tags")),
                Err(e) => {
                    note(
                        log,
                        format_args!("the push was not made: could not check secrets: {e}"),
                    );
                    return None;
                }
            }
        };
        if !may(commit.as_str()).await {
            return None;
        }
        let pushed = format!("{commit}:{local}");
        // The core takes the run's branch and nothing beside it.
        let tags = tags.or(matches!(self.origin, Origin::Core(_)).then_some("--no-follow-tags"));
        let args: Vec<&str> = tags.into_iter().chain(["origin", &pushed]).collect();
        if let Err(e) = self.origin.git(seal.dir(), log, "push", &args).await {
            note(log, e);
            return None;
        }
        if let Err(e) = seal.land_ref(&self.work, &format!("refs/remotes/origin/{}", self.branch)) {
            note(log, e);
        }
        None
    }

    pub async fn clean_at_push(&self, log: &File) -> Result<bool, SetUp> {
        let seal = sealed(&self.work, self.origin.url(), log).await?;
        let git_dir = seal.git_dir();
        let Some(head) = seal::sha(&git_dir, "HEAD") else {
            return Ok(false);
        };
        if seal::sha(&git_dir, &format!("refs/heads/{}", self.branch)).as_ref() != Some(&head) {
            return Ok(false);
        }
        let on_origin = match seal::sha(&git_dir, &format!("refs/remotes/origin/{}", self.branch)) {
            Some(pushed) => pushed == head,
            None => ahead_of_origin(seal.dir(), "HEAD").await == Some(false),
        };
        if !on_origin {
            return Ok(false);
        }
        fs::write(git_dir.join("info/exclude"), &self.excludes)?;
        let out = wait_git_output(
            command(seal.dir())
                .arg("--work-tree")
                .arg(fs::canonicalize(&self.work)?)
                .args([
                    "status",
                    "--porcelain",
                    "--untracked-files=normal",
                    "--ignore-submodules=none",
                ])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn(),
        )
        .await?;
        Ok(out.status.success() && out.stdout.is_empty())
    }

    pub fn pushed(&self) -> Option<String> {
        seal::sha(
            &self.work.join(".git"),
            &format!("refs/remotes/origin/{}", self.branch),
        )
    }
}

async fn check_secrets(
    dir: &Path,
    origin: &Origin,
    local: &str,
    secrets: &[Handed],
    log: &File,
) -> io::Result<(String, Option<Leak>)> {
    let ref_arg = format!("{local}^{{commit}}");
    let commit = read_git(dir, &["rev-parse", "--verify", "--quiet", &ref_arg])
        .await
        .ok_or_else(|| io::Error::other("git rev-parse failed"))?;
    let tips = origin_tips(dir, origin, log).await?;
    Ok((
        commit.clone(),
        scan_secrets(dir, &commit, &tips, secrets).await?,
    ))
}

fn step(name: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{name}: {error}"))
}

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
        .map_err(|e| step("copying the checkout's git", e))?;
    git(seal.dir(), log, "remote", &["add", "origin", repo]).await?;
    Ok(seal)
}

async fn merge_into(seal: &Path, work: &Path, log: &File, rev: &str) -> Result<(), SetUp> {
    let work = fs::canonicalize(work)?;
    let spawned = command(seal)
        .arg("--work-tree")
        .arg(work)
        .args(["merge", "--ff-only", rev])
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?)
        .spawn();
    wait_git_logged(spawned, "merge").await
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::test_support::{TempDir, git as git_at, git_init, write};

    fn after_file(task: i32, name: &str) -> AfterFile {
        AfterFile { task, name: name.to_owned(), content: b"notes\n".to_vec() }
    }

    #[test]
    fn exclude_adds_once_and_rejects_symlinks() {
        let (t1, t2) = (TempDir::new("ex1"), TempDir::new("ex2"));
        let w = t1.path();
        git_init(w);
        write(&w.join(".git/info/exclude"), "RESULT.md\nout/\n");
        fs::create_dir_all(w.join("large")).unwrap();
        symlink("/elsewhere/files/clip", w.join("large/clip.mp4")).unwrap();
        assert!(git_at(w, &["status", "--porcelain"]).contains("large/"));
        exclude(w, "/large/").unwrap();
        exclude(w, "/large/").unwrap();
        assert_eq!(git_at(w, &["status", "--porcelain"]), "");
        assert_eq!(fs::read_to_string(w.join(".git/info/exclude")).unwrap().matches("/large/").count(), 1);

        let outside = t2.path().join("outside");
        write(&outside.join("exclude"), "mine\n");
        let (one, two) = (t2.path().join("one"), t2.path().join("two"));
        fs::create_dir_all(one.join(".git")).unwrap();
        symlink(&outside, one.join(".git/info")).unwrap();
        fs::create_dir_all(two.join(".git/info")).unwrap();
        symlink(outside.join("exclude"), two.join(".git/info/exclude")).unwrap();
        assert!(exclude(&one, "/large/").is_err() && exclude(&two, "/large/").is_err());
        assert_eq!(fs::read_to_string(outside.join("exclude")).unwrap(), "mine\n");
    }

    #[test]
    fn after_folder_respects_tracked_files_git_ignore_and_runner_rewrites() {
        let (t1, t2, t3) = (TempDir::new("a1"), TempDir::new("a2"), TempDir::new("a3"));
        let (w1, w2, w3) = (t1.path(), t2.path(), t3.path());
        write(&w1.join("after/plan.md"), "the repository's own\n");
        write(&w1.join("after/.lina-node"), "");
        git_init(w1);
        git_at(w1, &["add", "after"]);
        let log1 = File::create(w1.join(".git/log.txt")).unwrap();
        write_after(w1, &[], true, &log1).unwrap();
        assert!(write_after(w1, &[after_file(1, "notes.md")], true, &log1).is_err());
        assert_eq!(fs::read_to_string(w1.join("after/plan.md")).unwrap(), "the repository's own\n");
        assert!(!w1.join("after/1").exists());
        write(&w1.join("after/new.md"), "new\n");
        assert!(git_at(w1, &["status", "--porcelain", "--", "after"]).contains("after/new.md"));

        git_init(w2);
        let log2 = File::create(w2.join(".git/log.txt")).unwrap();
        write_after(w2, &[after_file(1, "notes.md")], true, &log2).unwrap();
        assert_eq!(git_at(w2, &["status", "--porcelain", "--untracked-files=all"]), "");

        let log3 = File::create(w3.join("log.txt")).unwrap();
        write_after(w3, &[after_file(1, "old.md")], false, &log3).unwrap();
        let old = w3.join("after/1/old.md");
        assert_eq!(fs::metadata(&old).unwrap().permissions().mode() & 0o222, 0);
        write_after(w3, &[after_file(2, "new.md")], false, &log3).unwrap();
        assert!(!old.exists() && w3.join("after/2/new.md").is_file());
        write_after(w3, &[], false, &log3).unwrap();
        assert!(!w3.join("after").exists());
    }

    #[tokio::test]
    async fn relative_checkout_and_index_formats() {
        let temp = TempDir::new("rel");
        let abs = fs::canonicalize(temp.path()).unwrap();
        let cwd = fs::canonicalize(std::env::current_dir().unwrap()).unwrap();
        let (a, c): (Vec<_>, Vec<_>) = (abs.components().collect(), cwd.components().collect());
        let pfx = a.iter().zip(&c).take_while(|(x, y)| x == y).count();
        let mut rel = std::iter::repeat_n("..", c.len() - pfx).collect::<PathBuf>();
        rel.extend(&a[pfx..]);
        assert!(rel.is_relative());
        let (origin, work) = (rel.join("origin"), rel.join("work"));
        fs::create_dir_all(&origin).unwrap();
        git_at(&origin, &["init", "-q", "-b", "main"]);
        write(&origin.join("README.md"), "one\n");
        git_at(&origin, &["add", "README.md"]);
        git_at(&origin, &["commit", "-qm", "one"]);
        git_at(&cwd, &["clone", "-q", abs.join("origin").to_str().unwrap(), work.to_str().unwrap()]);
        write(&origin.join("README.md"), "two\n");
        git_at(&origin, &["commit", "-am", "two"]);
        git_at(&work, &["fetch", "-q", "origin"]);
        let log = File::create(rel.join("log.txt")).unwrap();
        let seal = sealed(&work, origin.to_str().unwrap(), &log).await.unwrap();
        merge_into(seal.dir(), &work, &log, "refs/remotes/origin/main").await.unwrap();
        assert_eq!(fs::read_to_string(work.join("README.md")).unwrap(), "two\n");

        for (tag, extra, split) in [("split", None, true), ("sha256", Some("--object-format=sha256"), false)] {
            let t = TempDir::new(tag);
            let mut init = vec!["init", "-q", "-b", "main"];
            init.extend(extra);
            git_at(t.path(), &init);
            write(&t.path().join("README.md"), "one\n");
            git_at(t.path(), &["add", "README.md"]);
            git_at(t.path(), &["commit", "-qm", "one"]);
            if split { git_at(t.path(), &["update-index", "--split-index"]); }
            assert!(seal::tracks(t.path(), Path::new("README.md")).unwrap());
        }
    }
}
