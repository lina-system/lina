//! Task folder layout (brief.md, log.txt, work/) and safe no-symlink writes inside
//! tool-writable directories.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write};
use std::os::fd::{AsRawFd as _, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lina_core::artifacts;
use lina_core::goals::contract::node_tools::{ENGINE, SHELL, Tool};
use lina_core::goals::contract::repository;
use lina_core::goals::contract::run_after::{self, AfterFile};
use rustix::fs::{self as at, AtFlags, CWD, Mode, OFlags, Timespec, Timestamps};
use rustix::io::Errno;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, BufReader};
use tokio::process::{ChildStdout, Command};
use tokio::time;
use uuid::Uuid;

use crate::answers::Answers;
use crate::disk;
use crate::drive::{Group, PUSH_LIMIT};
use crate::fetch;
use crate::journals;
use crate::protocol::{Given, Handed, Leak, ServedRepository};
use crate::seal::{self, Seal};
use crate::secrets;
use crate::skills;

pub const LOG: &str = "log.txt";
pub const SECRETS: &str = "secrets";
/// The folder in a task's folder for its old work folders, each under a name of its own. It goes only with the task's
/// folder. The container of an external tool gets an empty folder in its place.
pub const KEPT: &str = "kept-work";
const OBJECT: &str = "--batch=%(objectname) %(objecttype) %(objectsize) %(rest)";

/// What a clone leaves free on the disk of the node's folder when `tasks` is on another file system. On every node, a
/// clone for a run that started before counts as one that found the disk full when it failed with no more than this left.
const CLONE_KEEPS_FREE: u64 = 1 << 30;

const DIR_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

pub const FILE: Mode = Mode::from_raw_mode(0o666);
pub const READ_ONLY: Mode = Mode::from_raw_mode(0o444);
pub const EXECUTABLE: Mode = Mode::from_raw_mode(0o777);

/// Most bytes the node takes into memory from one file a worker may have made. A longer one is an error.
pub const FILE_MAX: u64 = 256 << 20;

/// How many times a run's first clone is tried when it fails for a transient reason.
const FIRST_CLONE_TRIES: u32 = 3;
const CLONE_STDERR_CAP: usize = 16 * 1024;
/// How long to drain captured pipes after git exits when a grandchild keeps them open.
const POST_EXIT_DRAIN: Duration = Duration::from_millis(200);

/// Reads the whole of a file a worker may have made, or fails when it holds more than `most` bytes.
pub fn whole(file: File, most: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(most + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > most {
        return Err(io::Error::other(format!("a file is over {most} bytes")));
    }
    Ok(bytes)
}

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

    /// As [`sub`](Self::sub), for a folder that only the node's user may open.
    pub fn private(&self, name: impl AsRef<OsStr>) -> io::Result<Self> {
        let folder = self.sub(name)?;
        at::fchmod(&folder.0, Mode::from_raw_mode(0o700))?;
        Ok(folder)
    }

    /// The folder `name`, or `None` when anything else, such as a link, is there.
    pub fn folder(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Self>> {
        match at::openat(&self.0, name.as_ref(), DIR_FLAGS, Mode::empty()) {
            Ok(fd) => Ok(Some(Self(fd))),
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The folder at `path` down from here, or `None` when a part of the path is anything else, such as a link.
    pub fn below(&self, path: impl AsRef<Path>) -> io::Result<Option<Self>> {
        let mut dir = Self(self.0.try_clone()?);
        for part in path.as_ref().components() {
            let next = match part {
                Component::CurDir => continue,
                Component::Normal(name) => dir.folder(name)?,
                _ => None,
            };
            let Some(next) = next else {
                return Ok(None);
            };
            dir = next;
        }
        Ok(Some(dir))
    }

    /// Opens the regular file a worker left at `path` in this work folder, or gives `None` when anything else is there.
    /// No part of the path may be a link: the node may read what the worker may not. The caller reads the file it gets
    /// and never opens the path again, because the worker can change it at any time.
    pub fn written(&self, path: impl AsRef<Path>) -> io::Result<Option<File>> {
        let path = path.as_ref();
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(None);
        };
        self.below(folder)?
            .map_or(Ok(None), |folder| folder.regular(name))
    }

    /// Where the link at `path` leads, or `None` when no link is there. No part of the path before it may be a link.
    pub fn target(&self, path: impl AsRef<Path>) -> io::Result<Option<PathBuf>> {
        let path = path.as_ref();
        let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(None);
        };
        let Some(folder) = self.below(folder)? else {
            return Ok(None);
        };
        match at::readlinkat(&folder.0, name, Vec::new()) {
            Ok(target) => Ok(Some(OsStr::from_bytes(target.as_bytes()).into())),
            Err(Errno::INVAL | Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// The regular file `name`, or `None` when anything else, such as a link, is there. A FIFO does not block.
    pub fn regular(&self, name: impl AsRef<OsStr>) -> io::Result<Option<File>> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        match at::openat(&self.0, name.as_ref(), flags, Mode::empty()) {
            Ok(fd) => {
                let file = File::from(fd);
                Ok(file.metadata()?.is_file().then_some(file))
            }
            Err(Errno::NOENT | Errno::LOOP | Errno::NXIO) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn names(&self) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in self.entries()? {
            let entry = entry?;
            let bytes = entry.file_name().to_bytes();
            if bytes != b"." && bytes != b".." {
                names.push(OsStr::from_bytes(bytes).to_owned());
            }
        }
        Ok(names)
    }

    pub fn entries(&self) -> io::Result<at::Dir> {
        Ok(at::Dir::read_from(&self.0)?)
    }

    pub fn open_child(&self, name: impl AsRef<OsStr>) -> io::Result<Self> {
        let fd = at::openat(&self.0, name.as_ref(), DIR_FLAGS, Mode::empty())?;
        Ok(Self(fd))
    }

    pub fn open_file(&self, name: &str) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        Ok(File::from(at::openat(&self.0, name, flags, Mode::empty())?))
    }

    pub fn stat(&self, name: &OsStr) -> io::Result<at::Stat> {
        Ok(at::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?)
    }

    /// Sets the modification time to `nanos` after the epoch.
    pub fn set_modified(&self, name: impl AsRef<OsStr>, nanos: i64) -> io::Result<()> {
        const SECOND: i64 = 1_000_000_000;
        let time = |tv_sec, tv_nsec| Timespec { tv_sec, tv_nsec };
        let times = Timestamps {
            last_access: time(0, at::UTIME_OMIT),
            last_modification: time(nanos.div_euclid(SECOND), nanos.rem_euclid(SECOND)),
        };
        let flags = AtFlags::SYMLINK_NOFOLLOW;
        Ok(at::utimensat(&self.0, name.as_ref(), &times, flags)?)
    }

    /// The regular file `name` when that is its only name, so that what is written to it changes no other file.
    pub fn own(&self, name: impl AsRef<OsStr>) -> io::Result<Option<File>> {
        let Some(file) = self.regular(name)? else {
            return Ok(None);
        };
        Ok((file.metadata()?.nlink() == 1).then_some(file))
    }

    /// Opens the file `name` twice: to write at its end, and to read and lock. Anything that is not the node's
    /// [`own`](Self::own) file to read and write, such as a link, is removed and the file begun anew.
    pub fn log(&self, name: &str) -> io::Result<(File, File)> {
        let flags =
            OFlags::WRONLY | OFlags::APPEND | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let open = |more| at::openat(&self.0, name, flags | more, FILE).map(File::from);
        let kept = || -> io::Result<_> {
            let Some(read) = self.own(name)? else {
                return Ok(None);
            };
            Ok(Some((open(OFlags::empty())?, read)))
        };
        let (log, read) = match kept() {
            Ok(Some(kept)) => kept,
            Err(e) if e.kind() != io::ErrorKind::PermissionDenied => return Err(e),
            _ => {
                self.remove(name)?;
                (open(OFlags::CREATE | OFlags::EXCL)?, self.open_file(name)?)
            }
        };
        let (a, b) = (log.metadata()?, read.metadata()?);
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(io::Error::other("the log was replaced while it was opened"));
        }
        Ok((log, read))
    }

    /// A path to this folder wherever it was moved since, for code that takes a path. It holds as long as this is open.
    /// On macOS it is only the path of the moment, so ask for it right before its use, never before an await.
    #[cfg(target_os = "linux")]
    pub fn path(&self) -> io::Result<PathBuf> {
        Ok(format!("/proc/self/fd/{}", self.0.as_raw_fd()).into())
    }

    /// The path this folder has now. It misses a later move, so ask for it right before its use, never before an await.
    #[cfg(target_os = "macos")]
    pub fn path(&self) -> io::Result<PathBuf> {
        Ok(OsStr::from_bytes(at::getpath(&self.0)?.as_bytes()).into())
    }

    /// This folder as a file, to lock it. The lock is held until every copy of the descriptor is closed.
    pub fn file(&self) -> io::Result<File> {
        Ok(File::from(self.0.try_clone()?))
    }

    /// Makes a file, open to read and write, that goes when it is closed. It has the name `name` for a moment, so use it
    /// only in a folder no run is given to write.
    pub fn unnamed(&self, name: impl AsRef<OsStr>) -> io::Result<File> {
        let name = name.as_ref();
        self.remove(name)?;
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = at::openat(&self.0, name, flags, Mode::from_raw_mode(0o600))?;
        at::unlinkat(&self.0, name, AtFlags::empty())?;
        Ok(File::from(fd))
    }

    pub fn read(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Vec<u8>>> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        match at::openat(&self.0, name.as_ref(), flags, Mode::empty()) {
            Ok(fd) => {
                let file = File::from(fd);
                if !file.metadata()?.is_file() {
                    return Err(io::Error::other("expected a regular file"));
                }
                whole(file, FILE_MAX).map(Some)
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
        self.put(name, mode, |file| file.write_all(bytes))
    }

    pub fn put(
        &self,
        name: impl AsRef<OsStr>,
        mode: Mode,
        fill: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        let tmp = format!(".lina-node-{}", Uuid::new_v4());
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = at::openat(&self.0, &tmp, flags, mode)?;
        if let Err(e) = fill(&mut File::from(fd)) {
            let _ = at::unlinkat(&self.0, &tmp, AtFlags::empty());
            return Err(e);
        }
        at::renameat(&self.0, &tmp, &self.0, name.as_ref()).map_err(|e| {
            let _ = at::unlinkat(&self.0, &tmp, AtFlags::empty());
            e.into()
        })
    }

    pub fn symlink(&self, from: &Path, name: &OsStr) -> io::Result<()> {
        Ok(at::symlinkat(from, &self.0, name)?)
    }

    /// Gives the regular file `name` of `from` that name here too. Anything else is left out.
    pub fn link(&self, from: &Self, name: impl AsRef<OsStr>) -> io::Result<()> {
        let name = name.as_ref();
        match at::linkat(&from.0, name, &self.0, name, AtFlags::empty()) {
            Ok(()) => {
                // A hard link to a link is a link again.
                let other = at::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|s| {
                    at::FileType::from_raw_mode(s.st_mode) != at::FileType::RegularFile
                });
                if other {
                    at::unlinkat(&self.0, name, AtFlags::empty())?;
                }
                Ok(())
            }
            Err(Errno::EXIST | Errno::NOENT) => Ok(()),
            Err(Errno::XDEV) => {
                let Some(file) = from.regular(name)? else {
                    return Ok(());
                };
                // Up to its length now, so a file that still grows does not keep the node copying.
                let len = file.metadata()?.len();
                self.put(name, FILE, |to| io::copy(&mut file.take(len), to).map(drop))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// What is at `name` itself, or `None` when nothing is.
    pub fn kind(&self, name: impl AsRef<OsStr>) -> io::Result<Option<at::FileType>> {
        match at::statat(&self.0, name.as_ref(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(found) => Ok(Some(at::FileType::from_raw_mode(found.st_mode))),
            Err(Errno::NOENT) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether `name` is the folder `opened`, not another one or a link.
    fn holds(&self, name: &str, opened: &Self) -> io::Result<bool> {
        let (here, opened) = (
            at::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?,
            at::fstat(&opened.0)?,
        );
        Ok((here.st_dev, here.st_ino) == (opened.st_dev, opened.st_ino))
    }

    pub fn rename(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        Ok(at::renameat(&self.0, from, &self.0, to)?)
    }

    /// Copies all this folder holds into `to`: folders, regular files with their mode and time, and links as links. The
    /// index of a checkout must keep its time (see `seal::copy_index`), and a rename keeps the time of every file too.
    pub fn copy_into(&self, to: &Self) -> io::Result<()> {
        for name in self.names()? {
            if let Some(folder) = self.folder(&name)? {
                folder.copy_into(&to.sub(&name)?)?;
            } else if let Some(mut file) = self.regular(&name)? {
                let meta = file.metadata()?;
                // From fstat, because the type of a mode differs between Linux and macOS.
                let mode = Mode::from_raw_mode(at::fstat(&file)?.st_mode & 0o777);
                to.put(&name, mode, |to| {
                    io::copy(&mut file, to)?;
                    to.set_modified(meta.modified()?)
                })?;
            } else {
                let target = at::readlinkat(&self.0, &name, Vec::new())?;
                to.symlink(Path::new(OsStr::from_bytes(target.as_bytes())), &name)?;
            }
        }
        Ok(())
    }

    pub fn remove_file(&self, name: &OsStr) -> io::Result<()> {
        let stat = at::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW)?;
        if at::FileType::from_raw_mode(stat.st_mode) != at::FileType::RegularFile {
            return Err(io::Error::other("expected a regular workspace file"));
        }
        at::unlinkat(&self.0, name, AtFlags::empty()).map_err(Into::into)
    }

    /// Removes a file or a link, never what a link leads to, and no folder.
    pub fn unlink(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        Ok(at::unlinkat(&self.0, name.as_ref(), AtFlags::empty())?)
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
        for entry in folder.names()? {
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
    #[error("{}", repository::SIGN_IN_REFUSED)]
    SignIn,
}

pub struct Folder {
    /// The node's own folder, where its git runs.
    node: PathBuf,
    pub root: PathBuf,
    pub work: PathBuf,
    pub log: File,
    /// Reads what this run wrote to the log: a tool can put another file at its name. It is locked too, for a `fetch`
    /// of an older version, which asks only the log.
    pub lock: File,
    /// The task's folder, opened once and locked as long as a run holds the task.
    in_use: Dir,
    /// The task's folder under [`JOURNALS`](journals::JOURNALS), locked as long too, for when a run moves the task's away.
    journals: Dir,
    /// Pinned commit found absent from origin or the existing checkout on the last failed set-up.
    missing_commit: Mutex<Option<String>>,
}

pub struct Checkout {
    node: PathBuf,
    /// The task's folder, opened.
    task: Dir,
    work: PathBuf,
    branch: String,
    /// Core-supplied; work/.git/config is tool-writable and untrusted.
    remote: Remote,
    excludes: Vec<u8>,
    task_id: Uuid,
    seen: Mutex<Seen>,
}

/// Where git reaches the task's repository: at an address the node's own git signs in to, or on the core.
enum Remote {
    Outside(String),
    Core(ServedRepository),
}

impl Remote {
    fn url(&self) -> &str {
        match self {
            Self::Outside(url) => url,
            Self::Core(served) => &served.url,
        }
    }

    /// [`command`] for the git commands that talk to origin, and for no other. The core's headers go to git in its
    /// environment, so that they are in no argument list, file or log. They are bound to the repository's address: git
    /// sends them to no other, wherever an answer would lead it. What git starts inherits them, so it reads no settings of
    /// the node's user or the machine here, which can name programs, a proxy and a log. From its environment it takes no
    /// settings, program for a sign-in or log either, and always checks the core's certificate. A proxy named there counts,
    /// as it does for the node's own requests to the core. No such command may write files of the repository: that needs the user's settings, for filters.
    fn command(&self, seal: &Seal) -> Command {
        const HEADERS: [&str; 2] = ["LINA_GIT_HEADER_NODE", "LINA_GIT_HEADER_CLAIM"];
        let mut cmd = command(seal);
        if let Self::Core(served) = self {
            let http = format!("http.{}", served.url);
            cmd.args(["-c", &format!("{http}.followRedirects=false")])
                .args(["-c", "credential.helper=", "-c", "push.gpgSign=false"])
                .env("GIT_TEMPLATE_DIR", "")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env_remove("GIT_CONFIG_SYSTEM")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env("GIT_ASKPASS", "")
                .env("GIT_ALLOW_PROTOCOL", "http:https")
                .env_remove("GIT_SSL_NO_VERIFY")
                .env_remove("GIT_CURL_VERBOSE")
                .env_remove("GIT_TRACE_CURL")
                .envs(["GIT_TRACE2", "GIT_TRACE2_EVENT", "GIT_TRACE2_PERF"].map(|log| (log, "0")));
            for (name, header) in HEADERS.iter().zip(&served.headers) {
                cmd.arg(format!("--config-env={http}.extraHeader={name}"))
                    .env(name, header);
            }
        }
        cmd
    }

    async fn git(&self, seal: &Seal, log: &File, name: &str, args: &[&str]) -> Result<(), SetUp> {
        logged(self.command(seal), log, name, args).await
    }

    async fn git_captured(
        &self,
        seal: &Seal,
        log: &File,
        name: &str,
        args: &[&str],
    ) -> Result<(), (SetUp, String)> {
        logged_captured(self.command(seal), log, name, args).await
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

/// The work folder in the opened folder of a task. An error when anything else, such as a link, is there.
fn work_in(task: &Dir) -> io::Result<Dir> {
    task.folder("work")?
        .ok_or_else(|| io::Error::other("work/ is no folder of the task"))
}

/// The number of a branch of `task`: 0 for `lina/<task>`, and `n` for `lina/<task>-<n>`.
fn branch_number(task: Uuid, branch: &str) -> Option<u32> {
    match branch.strip_prefix(&format!("lina/{task}"))? {
        "" => Some(0),
        rest => rest.strip_prefix('-')?.parse().ok(),
    }
}

/// Git in a folder of the node's own. A worker's checkout is no [`Seal`], so git cannot be started in one.
pub(crate) fn command(seal: &Seal) -> Command {
    Command::from(seal.git())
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

async fn git(seal: &Seal, log: &File, name: &str, args: &[&str]) -> Result<(), SetUp> {
    logged(command(seal), log, name, args).await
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

/// Forces English messages on git commands whose stderr is classified,
/// preserving `LC_CTYPE` for path encoding and leaving the node's own
/// environment untouched for workers.
fn with_c_messages(cmd: &mut Command) {
    if std::env::var_os("LC_CTYPE").is_none()
        && let Some(all) = std::env::var_os("LC_ALL")
        && !all.is_empty()
    {
        cmd.env("LC_CTYPE", all);
    }
    cmd.env_remove("LC_ALL")
        .env_remove("LANGUAGE")
        .env("LC_MESSAGES", "C");
}

/// Runs `cmd` while forwarding all stderr bytes to `log` and keeping up to [`CLONE_STDERR_CAP`]
/// bytes for classification. Waits for the child itself first and bounds post-exit pipe draining
/// so a grandchild holding stderr or stdout open cannot hang the checkout.
async fn run_captured(
    mut cmd: Command,
    log: &File,
    capture_stdout: bool,
) -> io::Result<(std::process::ExitStatus, Vec<u8>, String)> {
    with_c_messages(&mut cmd);
    let stdout_cfg = if capture_stdout {
        Stdio::piped()
    } else {
        Stdio::from(log.try_clone()?)
    };
    let mut log_copy = log.try_clone()?;
    let mut child = cmd.stdout(stdout_cfg).stderr(Stdio::piped()).spawn()?;
    let mut group = Group::of(&child);
    let mut stdout = capture_stdout.then(|| child.stdout.take().expect("git's stdout is piped"));
    let mut stderr = Some(child.stderr.take().expect("git's stderr is piped"));
    let mut out_bytes = Vec::new();
    let mut kept = Vec::new();
    let mut out_buf = vec![0u8; 4096];
    let mut err_buf = vec![0u8; 4096];
    let status = {
        let mut wait = std::pin::pin!(child.wait());
        loop {
            tokio::select! {
                res = &mut wait => break res?,
                res = async { stdout.as_mut().unwrap().read(&mut out_buf).await }, if stdout.is_some() => {
                    match res {
                        Ok(0) | Err(_) => stdout = None,
                        Ok(n) => out_bytes.extend_from_slice(&out_buf[..n]),
                    }
                }
                res = async { stderr.as_mut().unwrap().read(&mut err_buf).await }, if stderr.is_some() => {
                    match res {
                        Ok(0) | Err(_) => stderr = None,
                        Ok(n) => {
                            let _ = log_copy.write_all(&err_buf[..n]);
                            let room = CLONE_STDERR_CAP.saturating_sub(kept.len());
                            kept.extend_from_slice(&err_buf[..n.min(room)]);
                        }
                    }
                }
            }
        }
    };
    let deadline = time::Instant::now() + POST_EXIT_DRAIN;
    while stdout.is_some() || stderr.is_some() {
        let left = deadline.saturating_duration_since(time::Instant::now());
        if left.is_zero() {
            break;
        }
        tokio::select! {
            biased;
            res = async { stderr.as_mut().unwrap().read(&mut err_buf).await }, if stderr.is_some() => {
                match res {
                    Ok(0) | Err(_) => stderr = None,
                    Ok(n) => {
                        let _ = log_copy.write_all(&err_buf[..n]);
                        let room = CLONE_STDERR_CAP.saturating_sub(kept.len());
                        kept.extend_from_slice(&err_buf[..n.min(room)]);
                    }
                }
            }
            res = async { stdout.as_mut().unwrap().read(&mut out_buf).await }, if stdout.is_some() => {
                match res {
                    Ok(0) | Err(_) => stdout = None,
                    Ok(n) => out_bytes.extend_from_slice(&out_buf[..n]),
                }
            }
            _ = time::sleep(left) => break,
        }
    }
    if stdout.is_none() && stderr.is_none() {
        group.ended();
    } else {
        // A grandchild kept a pipe open past git's exit; drop the group guard now to end it.
        drop(group);
    }
    Ok((
        status,
        out_bytes,
        String::from_utf8_lossy(&kept).into_owned(),
    ))
}

/// Runs `cmd` while forwarding all stderr bytes to `log` and retaining up to [`CLONE_STDERR_CAP`] bytes.
async fn logged_captured(
    mut cmd: Command,
    log: &File,
    name: &str,
    args: &[&str],
) -> Result<(), (SetUp, String)> {
    cmd.arg(name).args(args);
    let (status, _, stderr) = Box::pin(run_captured(cmd, log, false))
        .await
        .map_err(|e| (e.into(), String::new()))?;
    if status.success() {
        Ok(())
    } else {
        Err((SetUp::Git(name.to_owned()), stderr))
    }
}

/// Whether git's stderr points to a temporary failure worth trying again.
/// Lasting failures win if both appear.
fn is_transient_clone_error(stderr: &str) -> bool {
    const LASTING: &[&str] = &[
        "does not exist",
        "does not appear to be a git repository",
        "repository not found",
        "not found",
        "authentication failed",
        "could not read username",
        "terminal prompts disabled",
        "permission denied",
        "returned error: 401",
        "returned error: 403",
        "returned error: 404",
        "returned error: 409",
    ];
    const TRANSIENT: &[&str] = &[
        "returned error: 408",
        "returned error: 429",
        "returned error: 500",
        "returned error: 502",
        "returned error: 503",
        "returned error: 504",
        "could not resolve host",
        "temporary failure in name resolution",
        "failed to connect",
        "connection refused",
        "connection reset",
        "connection timed out",
        "operation timed out",
        "timed out",
        "empty reply from server",
        "recv failure",
        "send failure",
        "rpc failed",
        "early eof",
        "remote end hung up unexpectedly",
        "unexpected disconnect",
        "transfer closed",
        "broken pipe",
        "network is unreachable",
        "no route to host",
        "ssl_read",
        "gnutls recv error",
        "ssl connection timeout",
        "http2 framing layer",
        "stream was not closed cleanly",
    ];
    let lower = stderr.to_ascii_lowercase();
    !LASTING.iter().any(|p| lower.contains(p)) && TRANSIENT.iter().any(|p| lower.contains(p))
}

async fn wait_git_output(child: io::Result<tokio::process::Child>) -> io::Result<Output> {
    let child = child?;
    let mut group = Group::of(&child);
    let out = child.wait_with_output().await?;
    group.ended();
    Ok(out)
}

async fn read_git(seal: &Seal, args: &[&str]) -> Option<String> {
    git_bytes(command(seal).args(args))
        .await
        .map(|out| String::from_utf8_lossy(&out).trim().to_owned())
}

async fn git_bytes(git: &mut Command) -> Option<Vec<u8>> {
    let spawned = git.stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let out = wait_git_output(spawned).await.ok()?;
    out.status.success().then_some(out.stdout)
}

/// What git prints. More than `most` bytes are an error.
async fn limited(git: &mut Command, most: u64) -> io::Result<Vec<u8>> {
    let mut child = git.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let mut group = Group::of(&child);
    let mut out = Vec::new();
    let printed = child.stdout.take().expect("git's stdout is piped");
    printed.take(most + 1).read_to_end(&mut out).await?;
    if out.len() as u64 > most {
        return Err(io::Error::other(format!("git printed over {most} bytes")));
    }
    let status = child.wait().await?;
    group.ended();
    if !status.success() {
        return Err(io::Error::other("git failed"));
    }
    Ok(out)
}

/// What the node knows of origin in this run. The checkout keeps such a record too, and the commits behind it, but its
/// run can write both, so neither is asked.
#[derive(Default)]
struct Seen {
    /// Where the task's branch was at the start, or the last commit of this run seen or pushed there.
    branch: Option<String>,
    /// Commits origin has: its branches whenever it was asked, where the clone started, and what the node pushed.
    commits: BTreeSet<String>,
}

/// What origin itself says it has.
struct Origin {
    heads: Vec<String>,
    /// Where the task's branch is.
    branch: Option<String>,
}

async fn ask_origin(seal: &Seal, remote: &Remote, branch: &str, log: &File) -> io::Result<Origin> {
    ask_origin_captured(seal, remote, branch, log)
        .await
        .map_err(|(err, _)| err)
}

async fn ask_origin_captured(
    seal: &Seal,
    remote: &Remote,
    branch: &str,
    log: &File,
) -> Result<Origin, (io::Error, String)> {
    let mut cmd = remote.command(seal);
    cmd.args(["ls-remote", "origin"]);
    let (status, stdout, stderr) = Box::pin(run_captured(cmd, log, true))
        .await
        .map_err(|e| (e, String::new()))?;
    if !status.success() {
        return Err((io::Error::other("git ls-remote failed"), stderr));
    }
    let (mut heads, mut at) = (Vec::new(), None);
    for line in String::from_utf8_lossy(&stdout).lines() {
        let (id, name) = line
            .split_once('\t')
            .filter(|(id, _)| seal::is_sha(id))
            .ok_or_else(|| {
                (
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "git ls-remote line does not parse",
                    ),
                    String::new(),
                )
            })?;
        if let Some(head) = name.strip_prefix("refs/heads/") {
            heads.push(id.to_owned());
            if head == branch {
                at = Some(id.to_owned());
            }
        }
    }
    Ok(Origin { heads, branch: at })
}

/// Searches what `commit` adds to origin. `own` is the node's clone of origin.
async fn scan_secrets(own: &Seal, commit: &str, secrets: &[Handed]) -> io::Result<Option<Leak>> {
    let mut list = command(own)
        .args([
            "rev-list",
            "--objects",
            commit,
            "--not",
            "--remotes=origin",
            "--tags",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut listing = Group::of(&list);
    let names: Stdio = list
        .stdout
        .take()
        .expect("rev-list's stdout is piped")
        .try_into()?;
    let mut batch = command(own)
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

pub(crate) fn exclude(work: &Dir, line: &str) -> io::Result<()> {
    let info = work.at(".git/info")?;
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

/// `checkout` is the node's folder when `work` is a checkout.
fn write_after(
    work: &Dir,
    files: &[AfterFile],
    checkout: Option<&Path>,
    log: &File,
) -> io::Result<()> {
    let relative = Path::new(run_after::FOLDER);
    let held = checkout.map(|node| seal::Held::new(node, work));
    let tracked = || held.as_ref().map_or(Ok(false), |held| held.holds(relative));
    let marked = matches!(work.folder(relative), Ok(Some(folder)) if skills::marked(&folder));
    if marked && !tracked()? {
        work.remove(relative)?;
    }
    if files.is_empty() {
        return Ok(());
    }
    // Git is asked first, so that nothing put there meanwhile is written into.
    if tracked()? || work.kind(relative)?.is_some() {
        return Err(skills::refused(format!(
            "the checkout already holds {}/",
            run_after::FOLDER
        )));
    }
    let after = work.sub(relative)?;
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

/// The file in the task folder that names the claim which last made the work folder or opened the engine session there for
/// the run.
pub(crate) fn holder(run: Uuid) -> String {
    format!("{run}.generation")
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
        let _gate = disk::Lock::Gate.hold(folder, "task folder open")?;
        let root = folder.join("tasks").join(task.to_string());
        // A run on the host may write all of `tasks`, so a link can lie here. It goes, and what it leads to stays.
        let tasks = Dir::open(&folder.join("tasks"), "")?;
        let replaced = root.is_symlink();
        if replaced {
            tasks.unlink(task.to_string())?;
        }
        let journals = journals::of(folder, task)?;
        let busy = journals.file()?;
        if !crate::try_lock(&busy)? {
            return Ok(Err(busy));
        }
        if tasks.folder(task.to_string())?.is_none() {
            // They went with the task's folder, but the disk check did not come to them yet.
            for left in journals.names()? {
                journals.remove(left)?;
            }
        }
        let in_use = tasks.sub(task.to_string())?;
        // A prior drive may need the disk gate for fetch before releasing its folder. Its log is not touched.
        let busy = in_use.file()?;
        if !crate::try_lock(&busy)? {
            return Ok(Err(busy));
        }
        // Separate fd for the lock so child copies of `log` never retain the lock across fork.
        let (log, lock) = in_use.log(LOG)?;
        if !crate::try_lock(&lock)? {
            return Ok(Err(lock));
        }
        if replaced {
            note(
                &log,
                "the task folder was a link; the link is removed and the run starts in a new folder",
            );
        }
        Ok(Ok(Self {
            node: folder.to_owned(),
            work: root.join("work"),
            root,
            log,
            lock,
            in_use,
            journals,
            missing_commit: Mutex::new(None),
        }))
    }

    /// The pinned commit that the last failed checkout reported missing, if any.
    pub fn missing_commit(&self) -> Option<String> {
        self.missing_commit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The locks that keep the task from a later run and from the disk sweep, for work that can outlive this run.
    fn held(&self) -> io::Result<[File; 2]> {
        Ok([self.in_use.file()?, self.lock.try_clone()?])
    }

    pub fn shared(&self) -> [PathBuf; 2] {
        let tasks = self.root.parent().unwrap_or(&self.root);
        [
            tasks.to_path_buf(),
            tasks.parent().unwrap_or(tasks).join("files"),
        ]
    }

    /// The task's folder, as it was opened.
    pub fn task(&self) -> &Dir {
        &self.in_use
    }

    /// The folder for the journals of the task's runs, as it was opened. No run is given it.
    pub fn journals(&self) -> &Dir {
        &self.journals
    }

    /// See [`work_in`].
    pub fn opened_work(&self) -> io::Result<Dir> {
        work_in(&self.in_use)
    }

    /// The folder [`KEPT`], made when it is not there. A link in its place loses its name, as one at `work` does.
    pub fn kept(&self) -> io::Result<Dir> {
        if self.in_use.kind(KEPT)? == Some(at::FileType::Symlink) {
            self.in_use.unlink(KEPT)?;
        }
        self.in_use.private(KEPT).map_err(|e| {
            step(
                "opening kept-work, the folder for old files in the task's folder",
                e,
            )
        })
    }

    /// Moves the work folder `old`, which can hold unsaved work, out of the way of a new clone. When that fails it stays
    /// where it is. The log says `why`, and where the folder is now.
    pub(crate) fn set_aside(&self, old: &Dir, why: &str) -> io::Result<()> {
        let (kept, name) = (self.kept()?, Uuid::new_v4().to_string());
        at::renameat(&self.in_use.0, "work", &kept.0, &name)
            .map_err(|e| step("setting the old work folder aside", e.into()))?;
        let at = Path::new(KEPT).join(&name);
        let at = at.display();
        // A tool on the host can put something else at `work` at any time.
        if kept.holds(&name, old).unwrap_or(false) {
            note(
                &self.log,
                format_args!(
                    "{why}; the run starts from a new clone, and the old work folder is {at} in the task's folder"
                ),
            );
        } else {
            note(
                &self.log,
                format_args!(
                    "{why}; the run starts from a new clone. Something else stood at work/ and is now {at} in the task's folder. The old work folder, with any unsaved files, was moved by something else, and the node does not know where to"
                ),
            );
        }
        Ok(())
    }

    /// Whether an earlier claim of the run was here.
    fn opened(&self, run: Uuid) -> bool {
        self.in_use.kind(holder(run)).is_ok_and(|at| at.is_some())
    }

    /// Writes the marker [`holder`] for this claim. A node that was killed while it copied a clone here left a part of it,
    /// which can take the last room of the disk. The task is locked, so nothing writes that copy any more.
    pub(crate) fn hold(&self, given: &Given) -> io::Result<()> {
        self.in_use.remove("work.partial")?;
        let generation = given.claim_generation.to_string();
        self.in_use.write(holder(given.run), generation.as_bytes())
    }

    /// `served` is the repository when the core serves it.
    pub async fn checkout(
        &self,
        given: &Given,
        served: Option<ServedRepository>,
    ) -> Result<(bool, Option<Checkout>), SetUp> {
        self.checkout_with(given, served, disk::free).await
    }

    /// As [`checkout`](Self::checkout), where `free` tells how much room the disk of a folder has.
    async fn checkout_with(
        &self,
        given: &Given,
        served: Option<ServedRepository>,
        free: impl Fn(&Path) -> io::Result<u64>,
    ) -> Result<(bool, Option<Checkout>), SetUp> {
        self.checkout_with_wait(given, served, free, time::sleep)
            .await
    }

    /// As [`checkout_with`](Self::checkout_with), using `wait` between retries so tests can drive the clock.
    pub(crate) async fn checkout_with_wait<F, Fut>(
        &self,
        given: &Given,
        served: Option<ServedRepository>,
        free: impl Fn(&Path) -> io::Result<u64>,
        mut wait: F,
    ) -> Result<(bool, Option<Checkout>), SetUp>
    where
        F: FnMut(Duration) -> Fut,
        Fut: Future<Output = ()>,
    {
        *self
            .missing_commit
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        // The core refuses such an address in a new plan, but a task stored before may still have one. An address the
        // core serves does not take the place of the task's own here: both are looked at.
        if [
            given.repo.as_deref(),
            served.as_ref().map(|served| served.url.as_str()),
        ]
        .into_iter()
        .flatten()
        .any(repository::carries_sign_in)
        {
            return Err(SetUp::SignIn);
        }
        if self.in_use.kind("work")? == Some(at::FileType::Symlink) {
            note(
                &self.log,
                "the work folder was a link; the link is removed and the run starts in a new folder",
            );
            self.in_use.unlink("work")?;
        }
        // Opened once for the whole update, so that one swapped meanwhile is neither written nor removed.
        let old = self.in_use.folder("work")?;
        let mut continued = old.is_some();
        // Before the work folder is there, so the next claim knows it was made for this run and not yet restored.
        let hold = || match given.tool.as_deref() {
            Some(ENGINE) => self.hold(given),
            _ => Ok(()),
        };
        let checkout = match &given.repo {
            None => {
                if !continued {
                    hold()?;
                }
                self.in_use.sub("work")?;
                None
            }
            Some(repo) => {
                let checkout = Checkout {
                    node: self.node.clone(),
                    task: self.in_use.at("")?,
                    work: self.work.clone(),
                    excludes: Vec::new(),
                    branch: given
                        .branch
                        .clone()
                        .unwrap_or_else(|| format!("lina/{}", given.task)),
                    remote: served.map_or_else(|| Remote::Outside(repo.clone()), Remote::Core),
                    task_id: given.task,
                    seen: Mutex::new(Seen::default()),
                };
                if let Some(old) = &old
                    && given.branch_at.is_some()
                {
                    self.set_aside(old, "the person handed the branch back")?;
                    continued = false;
                } else if let Some(old) = &old
                    && !(checkout.on_branch()? && checkout.has_branch()?)
                {
                    let why = if checkout.on_earlier_branch(given.task)? {
                        "the folder holds another branch of the task, the one before the person took it over"
                    } else {
                        // A run was stopped during a rebase, its worker went to another branch, or the branch lost its
                        // ref. Git would then update the folder as if it were empty and write over ignored files.
                        "the folder is not on the task's branch"
                    };
                    self.set_aside(old, why)?;
                    continued = false;
                } else if let Some(old) = &old
                    && given.pinned.is_none()
                    && let Some(why) = checkout.left_behind(old, &self.log).await?
                {
                    self.set_aside(old, &why)?;
                    continued = false;
                }
                if !continued {
                    let started = given.pinned.is_some();
                    let tries = if started { 1 } else { FIRST_CLONE_TRIES };
                    let mut pause = crate::PAUSE;
                    let new = {
                        let mut attempt = 1;
                        loop {
                            let new = Seal::for_clone(&self.node, given.task)?;
                            let elsewhere = fs::metadata(new.dir())?.dev()
                                != self.in_use.file()?.metadata()?.dev();
                            let transient = std::sync::atomic::AtomicBool::new(false);
                            let missing = Mutex::new(None);
                            let made = async {
                                checkout
                                    .make_try(&new, given, &self.log)
                                    .await
                                    .map_err(|err| match err {
                                        MakeError::Transient(step) => {
                                            transient
                                                .store(true, std::sync::atomic::Ordering::Relaxed);
                                            SetUp::Git(step)
                                        }
                                        MakeError::MissingCommit(commit) => {
                                            *missing
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner) =
                                                Some(commit);
                                            SetUp::Git("checkout".into())
                                        }
                                        MakeError::Other(err) => err,
                                    })
                            };
                            match cloned(elsewhere, started, || free(new.dir()), made).await {
                                Ok(()) => break new,
                                Err(SetUp::Git(step))
                                    if !started
                                        && transient.load(std::sync::atomic::Ordering::Relaxed)
                                        && attempt < tries =>
                                {
                                    note(
                                        &self.log,
                                        format_args!(
                                            "the first clone failed ({step}); trying again ({attempt}/{tries})"
                                        ),
                                    );
                                    drop(new);
                                    wait(pause).await;
                                    pause *= 2;
                                    attempt += 1;
                                }
                                Err(err) => {
                                    if matches!(err, SetUp::Git(_)) {
                                        *self
                                            .missing_commit
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner) = missing
                                            .into_inner()
                                            .unwrap_or_else(PoisonError::into_inner);
                                    }
                                    return Err(err);
                                }
                            }
                        }
                    };
                    hold()?;
                    // Across file systems this copies the checkout. The copy keeps the task locked when the run is
                    // stopped meanwhile, so that no later run meets it.
                    let (task, held) = (self.in_use.at("")?, self.held()?);
                    tokio::task::spawn_blocking(move || {
                        let _held = held;
                        new.hand_over(&task.path()?.join("work"))
                    })
                    .await
                    .map_err(io::Error::other)??;
                }
                let work = self.opened_work()?;
                if continued {
                    // Nothing here is needed to start, so the run starts without an answer too.
                    let look = async {
                        if given.pinned.is_some() {
                            let remote = &checkout.remote;
                            let seal = sealed(&self.node, &work.path()?, remote, &self.log).await?;
                            checkout.ask_first(&seal, &self.log).await?;
                        }
                        checkout.look_up_start(&work, &self.log).await
                    };
                    match time::timeout(PUSH_LIMIT, look).await {
                        Ok(Ok(())) => {}
                        Ok(Err(_)) => note(&self.log, "origin did not say which commits it has"),
                        Err(_) => {
                            note(&self.log, "origin did not say in time which commits it has")
                        }
                    }
                }
                if let Some(pin) = &given.pinned {
                    let base = pin
                        .checkout
                        .as_deref()
                        .ok_or_else(|| SetUp::Git("missing pinned checkout".into()))?;
                    let head = self.revision()?;
                    // An earlier claim of this run was here, so it may have committed past the recorded revision
                    // (lina#2092). `resume` moves that work aside or compares it before the engine starts.
                    if !self.opened(given.run)
                        && head != given.workspace_head.as_deref().unwrap_or(base)
                    {
                        let target = given.workspace_head.as_deref().unwrap_or(base);
                        let seal = Seal::of(&self.node, &work.path()?)?;
                        let spec = format!("{target}^{{tree}}");
                        if git_bytes(command(&seal).args(["cat-file", "-e", &spec]))
                            .await
                            .is_none()
                        {
                            note(
                                &self.log,
                                format_args!("pinned commit {target} is not in the checkout"),
                            );
                            *self
                                .missing_commit
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner) = Some(target.to_owned());
                        }
                        return Err(SetUp::Git("different checkout".into()));
                    }
                    if head != base {
                        let seal = Seal::of(&self.node, &work.path()?)?;
                        git(
                            &seal,
                            &self.log,
                            "merge-base",
                            &["--is-ancestor", base, &head],
                        )
                        .await?;
                    }
                }
                exclude(&work, "/large/")?;
                Some(checkout)
            }
        };
        Ok((continued, checkout))
    }
    /// What `git ls-tree` says of every file of `revision` in the opened checkout `work`, ended by NUL each. A few small
    /// trees can name files without end, so more than `most` bytes are an error.
    pub async fn tracked(&self, work: &Dir, revision: &str, most: u64) -> io::Result<Vec<u8>> {
        let seal = Seal::of_git(&self.node, work.folder(".git")?.as_ref())?;
        limited(command(&seal).args(["ls-tree", "-r", "-z", revision]), most).await
    }
    pub fn revision(&self) -> Result<String, SetUp> {
        Self::revision_in(&self.opened_work()?)
    }
    /// The commit that the checkout in the opened folder `work` is at.
    pub fn revision_in(work: &Dir) -> Result<String, SetUp> {
        work.folder(".git")?
            .and_then(|git| seal::resolve(&git, "HEAD"))
            .ok_or_else(|| SetUp::Git("reading HEAD".into()))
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
        let work = self.opened_work()?;
        let resumed = continued && given.engine.as_ref().is_some_and(|engine| engine.resume);
        if !resumed {
            let _ = disk::present(work.unlink("RESULT.md"))?;
        }
        let node = checkout.is_some().then_some(self.node.as_path());
        write_after(&work, &given.after, node, &self.log)?;
        let mut brief = given
            .worker
            .as_ref()
            .map_or(&given.brief, |worker| &worker.brief)
            .clone();
        if tool.name != SHELL {
            if given.worker.is_none()
                && let Some(skills) = &given.skills
            {
                brief.push_str(&skills::render(&work, tool, skills, node)?);
            }
            brief.push_str(&secrets::brief_note(&given.secrets));
            brief.push_str(&fetch::brief_note(
                disk,
                !matches!(location, Location::Host),
            )?);
            if matches!(location, Location::Warm) {
                brief.push_str("\nYour work folder is /lina-work.\n");
            }
            // Asked of the folder itself, because the set-up that moved the old one there can have failed since.
            let kept = || self.in_use.folder(KEPT).ok()??.names().ok();
            if !continued && checkout.is_some() && kept().is_some_and(|kept| !kept.is_empty()) {
                brief.push_str("\nYour work folder is a new clone: work of an earlier run that was not committed and pushed is not in it. The person finds what the node kept of it in kept-work/ of the task's folder on the node.\n");
            }
            brief.push_str(&answers.brief_note());
        }
        if let Some(checkout) = &mut checkout {
            checkout.excludes = work.at(".git/info")?.read("exclude")?.unwrap_or_default();
        }
        if self.in_use.folder("brief.md")?.is_some() {
            self.in_use.remove("brief.md")?;
        }
        self.in_use.write("brief.md", brief.as_bytes())?;
        Ok(Prepared {
            continued,
            checkout,
            brief,
            answers_path: answers.path(),
        })
    }
}

/// Runs the clone `made`. When it lies `elsewhere` than the task, its disk is watched meanwhile, see [`while_room`].
/// Git tells only which step failed. For a run that has `started` before, whose start may be accepted already, a step that
/// failed is taken for a full disk when the disk has no room after it. A first set-up ends with the step that failed.
async fn cloned(
    elsewhere: bool,
    started: bool,
    free: impl Fn() -> io::Result<u64>,
    made: impl Future<Output = Result<(), SetUp>>,
) -> Result<(), SetUp> {
    let done = if elsewhere {
        while_room(&free, made).await
    } else {
        made.await
    };
    match done {
        Err(SetUp::Git(_)) if started && free().is_ok_and(|free| free <= CLONE_KEEPS_FREE) => {
            Err(no_room().into())
        }
        done => done,
    }
}

fn no_room() -> io::Error {
    let why = "the disk of the node's folder has no room for the clone";
    io::Error::new(io::ErrorKind::StorageFull, why)
}

/// Runs the clone `made` as long as its disk, which no other check looks at, has room as `free` tells.
async fn while_room(
    free: impl Fn() -> io::Result<u64>,
    made: impl Future<Output = Result<(), SetUp>>,
) -> Result<(), SetUp> {
    let full = async {
        loop {
            match free() {
                Ok(free) if free > CLONE_KEEPS_FREE => time::sleep(Duration::from_secs(1)).await,
                Ok(_) => return no_room(),
                Err(error) => return error,
            }
        }
    };
    tokio::select! {
        biased;
        error = full => Err(error.into()),
        done = made => done,
    }
}

enum MakeError {
    Transient(String),
    MissingCommit(String),
    Other(SetUp),
}

impl Checkout {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn ask(&self, seal: &Seal, log: &File) -> io::Result<Origin> {
        let origin = ask_origin(seal, &self.remote, &self.branch, log).await?;
        self.seen().commits.extend(origin.heads.iter().cloned());
        Ok(origin)
    }

    /// Asks where the branch is before the run starts, so that only what comes later counts as the run's.
    async fn ask_first(&self, seal: &Seal, log: &File) -> io::Result<Origin> {
        let origin = self.ask(seal, log).await?;
        self.seen().branch.clone_from(&origin.branch);
        Ok(origin)
    }

    /// Asks again during the run. A commit that someone else put on the branch is not taken for the run's.
    async fn ask_again(&self, seal: &Seal, log: &File) -> io::Result<Origin> {
        let origin = self.ask(seal, log).await?;
        if let Some(at) = &origin.branch {
            let local = format!("refs/heads/{}", self.branch);
            let mut held = command(seal);
            held.args(["merge-base", "--is-ancestor", at, &local]);
            if git_bytes(&mut held).await.is_some() {
                self.seen().branch = Some(at.clone());
            }
        }
        Ok(origin)
    }

    fn saw(&self, commit: &str) -> bool {
        self.seen().commits.contains(commit)
    }

    /// For a folder of an earlier run: whether origin's branches hold the commit it is at, by origin's own history.
    async fn look_up_start(&self, work: &Dir, log: &File) -> Result<(), SetUp> {
        let Some(at) = seal::sha(&work.path()?.join(".git"), "HEAD").filter(|at| !self.saw(at))
        else {
            return Ok(());
        };
        let own = Seal::for_clone(&self.node, self.task_id)?;
        let args = [
            "--no-checkout",
            "--no-tags",
            "--filter=tree:0",
            "--origin",
            "origin",
            "--",
            self.remote.url(),
            ".",
        ];
        self.remote.git(&own, log, "clone", &args).await?;
        let commits = read_git(&own, &["rev-list", "--remotes=origin"]).await;
        if commits.is_some_and(|commits| commits.lines().any(|commit| commit == at)) {
            self.seen().commits.insert(at);
        }
        Ok(())
    }

    /// An error when it cannot be told, so that no caller takes that for another branch and removes the folder.
    fn on_branch(&self) -> Result<bool, SetUp> {
        let work = work_in(&self.task)?;
        seal::on_branch(&work.path()?.join(".git"), &self.branch)
            .ok_or_else(|| SetUp::Git("reading the branch of the checkout".into()))
    }

    /// Whether the checkout has a commit on the task's present branch.
    fn has_branch(&self) -> io::Result<bool> {
        // Kept open, because its path leads nowhere once it is closed.
        let work = work_in(&self.task)?;
        let branch = format!("refs/heads/{}", self.branch);
        Ok(seal::sha(&work.path()?.join(".git"), &branch).is_some())
    }

    /// Whether this is the checkout from before a person took the task over: it stands on an earlier branch of the task,
    /// which the core counts up, and does not know the present one. A clone made after that knows it. Any other
    /// checkout can hold work that is nowhere else.
    fn on_earlier_branch(&self, task: Uuid) -> io::Result<bool> {
        if self.has_branch()? {
            return Ok(false);
        }
        let head = seal::head_branch(&work_in(&self.task)?.path()?.join(".git"));
        let earlier = head.and_then(|head| branch_number(task, &head));
        Ok(earlier.is_some_and(|earlier| {
            branch_number(task, &self.branch).is_some_and(|now| earlier < now)
        }))
    }

    async fn make_try(&self, into: &Seal, given: &Given, log: &File) -> Result<(), MakeError> {
        // The files come with the checkout below, whose git holds no header that a filter could read.
        let origin = self.remote.url();
        let clone = ["--no-checkout", "--origin", "origin", "--", origin, "."];
        self.remote
            .git_captured(into, log, "clone", &clone)
            .await
            .map_err(|(err, stderr)| match err {
                SetUp::Git(step) if is_transient_clone_error(&stderr) => MakeError::Transient(step),
                other => MakeError::Other(other),
            })?;
        let asked = ask_origin_captured(into, &self.remote, &self.branch, log)
            .await
            .map_err(|(err, stderr)| {
                if is_transient_clone_error(&stderr) {
                    MakeError::Transient(err.to_string())
                } else {
                    MakeError::Other(SetUp::Git(err.to_string()))
                }
            })?;
        {
            let mut seen = self.seen();
            seen.commits.extend(asked.heads);
            seen.branch = asked.branch;
        }
        let pushed = format!("refs/remotes/origin/{}", self.branch);
        let has_pushed = read_git(into, &["rev-parse", "--verify", "--quiet", &pushed]).await;
        if let Some(at) = &given.branch_at
            && has_pushed.as_ref() != Some(at)
        {
            return Err(MakeError::Other(SetUp::NotHanded {
                branch: self.branch.clone(),
                at: at.clone(),
            }));
        }
        let start = if let Some(commit) = given.pinned.as_ref().and_then(|p| p.checkout.as_ref()) {
            given.workspace_head.as_ref().unwrap_or(commit).clone()
        } else if has_pushed.is_some() {
            format!("origin/{}", self.branch)
        } else if given.branch_pushed {
            return Err(MakeError::Other(SetUp::NotPushed(self.branch.clone())));
        } else {
            given
                .base
                .as_deref()
                .map_or_else(|| "HEAD".to_owned(), |b| format!("origin/{b}"))
        };
        let heeded = heed_filters(into, log).await.map_err(MakeError::Other)?;
        // The clone already has the branch when origin itself stands on it.
        if let Err(err) = git(into, log, "checkout", &["-B", &self.branch, &start]).await {
            if let Some(commit) = given.pinned.as_ref().and_then(|p| p.checkout.as_deref()) {
                let target = given.workspace_head.as_deref().unwrap_or(commit);
                let spec = format!("{target}^{{tree}}");
                if git_bytes(command(into).args(["cat-file", "-e", &spec]))
                    .await
                    .is_none()
                {
                    note(log, format_args!("pinned commit {target} is not in origin"));
                    return Err(MakeError::MissingCommit(target.to_owned()));
                }
            }
            return Err(MakeError::Other(err));
        }
        // The clone becomes the worker's, with its settings as they were before this checkout.
        for (key, before) in heeded {
            match &before {
                Some(before) => git(into, log, "config", &[&key, before])
                    .await
                    .map_err(MakeError::Other)?,
                None => git(into, log, "config", &["--unset", &key])
                    .await
                    .map_err(MakeError::Other)?,
            }
        }
        self.seen()
            .commits
            .extend(seal::sha(&into.git_dir(), "HEAD"));
        let info = into.git_dir().join("info");
        fs::create_dir_all(&info).map_err(|e| MakeError::Other(e.into()))?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(info.join("exclude"))
            .map_err(|e| MakeError::Other(e.into()))?
            .write_all(b"RESULT.md\nPROGRESS.md\nout/\n")
            .map_err(|e| MakeError::Other(e.into()))?;
        Ok(())
    }

    /// Brings the checkout `work` to origin's branch, or says why it cannot follow: git refuses, or stopped halfway, or an
    /// uncommitted file could steer the person's filters. Such a folder is not touched, and one that is not behind goes on.
    async fn left_behind(&self, work: &Dir, log: &File) -> Result<Option<String>, SetUp> {
        let refused =
            || Some("origin's branch of the task moved where this folder cannot follow".to_owned());
        let seal = sealed(&self.node, &work.path()?, &self.remote, log).await?;
        let origin = self
            .ask_first(&seal, log)
            .await
            .map_err(|e| SetUp::Git(e.to_string()))?;
        self.remote.git(&seal, log, "fetch", &["origin"]).await?;
        let remote = format!("refs/remotes/origin/{}", self.branch);
        seal.land_fetch(work)
            .map_err(|e| step("landing the fetch", e))?;
        if origin.branch.is_none() {
            return Ok(None);
        }
        if let Some(why) = steered(&seal, work, Some(&remote)).await? {
            let mut held = command(&seal);
            held.args(["merge-base", "--is-ancestor", &remote, "HEAD"]);
            if git_bytes(&mut held).await.is_some() {
                return Ok(None);
            }
            return Ok(Some(format!(
                "origin's branch of the task moved, and the node runs no filter program of its user in this folder, because {why}"
            )));
        }
        heed_filters(&seal, log).await?;
        // Git opens the `.gitattributes` files of the work tree, and one that is a pipe holds it for good.
        match time::timeout(PUSH_LIMIT, merge_into(&seal, work, log, &remote)).await {
            Ok(Ok(())) => {}
            Ok(Err(SetUp::Git(_))) => return Ok(refused()),
            // Git did not start, for example because its write limit could not be set.
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                note(log, "git merge did not end; it is given up");
                return Ok(refused());
            }
        }
        seal.land_branch(work)
            .map_err(|e| step("landing the merge", e))?;
        Ok(None)
    }

    /// The branch in a new clone of origin that no run can write. A run can write any object of its checkout, so the
    /// checkout cannot say which part of the branch origin has. Git works out the id of each object it fetches from the
    /// content and refuses a history with gaps, so what is searched here is what a push from here sends.
    async fn beside_origin(&self, seal: &Seal, log: &File) -> Result<Seal, SetUp> {
        let from = fs::canonicalize(seal.dir())?;
        let from = from
            .to_str()
            .ok_or_else(|| io::Error::other("the path of the node's folder is not UTF-8"))?;
        let own = Seal::for_clone(&self.node, self.task_id)?;
        let made = async {
            let origin = self.remote.url();
            let clone = ["--no-checkout", "--origin", "origin", "--", origin, "."];
            self.remote.git(&own, log, "clone", &clone).await?;
            let branch = format!("+refs/heads/{}:refs/run/branch", self.branch);
            git(
                &own,
                log,
                "fetch",
                &["--no-tags", "--no-recurse-submodules", "--", from, &branch],
            )
            .await
        };
        while_room(|| disk::free(own.dir()), made).await?;
        Ok(own)
    }

    /// Records new file times in the index of the checkout `work`, so `git diff-index` and the like do not report
    /// unchanged files.
    pub async fn refresh_index(&self, work: &Dir, log: &File) -> Result<(), SetUp> {
        let seal = sealed(&self.node, &work.path()?, &self.remote, log).await?;
        if let Some(why) = steered(&seal, work, None).await? {
            return Err(io::Error::other(why).into());
        }
        let mut git = command(&seal);
        git.args(["-c", "core.splitIndex=false", "--work-tree"])
            .arg(work.path()?)
            .args(["update-index", "-q", "--refresh"])
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hold(&mut git, &seal, work, log)?;
        let spawned = git.spawn();
        // A `.gitattributes` that is a pipe holds git for good, as in `left_behind`. The exit code only says whether the
        // worker's own changes remain.
        time::timeout(PUSH_LIMIT, wait_git_output(spawned))
            .await
            .map_err(io::Error::from)??;
        // The index keeps the time git gave it (see `seal::copy_index`).
        let mut index = File::open(seal.git_dir().join("index"))?;
        let modified = index.metadata()?.modified()?;
        work.at(".git")?.put("index", FILE, |copy| {
            io::copy(&mut index, copy)?;
            copy.set_modified(modified)
        })?;
        Ok(())
    }

    /// Pushes the branch when it is ahead of origin, as the one commit `may` lets through (lina#600).
    pub async fn push(
        &self,
        log: &File,
        secrets: &[Handed],
        may: impl AsyncFnOnce(&str) -> bool,
    ) -> Option<Leak> {
        // Opened anew for each push: a tool may put a folder of its own here, but a link is not followed.
        let work = work_in(&self.task).map_err(|e| note(log, e)).ok()?;
        let at = work.path().map_err(|e| note(log, e)).ok()?;
        let seal = sealed(&self.node, &at, &self.remote, log)
            .await
            .map_err(|e| note(log, e))
            .ok()?;
        let local = format!("refs/heads/{}", self.branch);
        if let Err(e) = self.ask_again(&seal, log).await {
            note(log, format_args!("the push was not made: {e}"));
            return None;
        }
        let tip = format!("{local}^{{commit}}");
        let Some(commit) = read_git(&seal, &["rev-parse", "--verify", "--quiet", &tip]).await
        else {
            note(log, "the push was not made: git rev-parse failed");
            return None;
        };
        if self.saw(&commit) {
            return None;
        }
        // A run with secrets is pushed from the clone in which it was searched.
        let own = if secrets.is_empty() {
            None
        } else {
            let searched = async {
                let own = self.beside_origin(&seal, log).await?;
                let leak = scan_secrets(&own, &commit, secrets).await?;
                Ok::<_, SetUp>((own, leak))
            };
            match searched.await {
                Ok((_, Some(leak))) => return Some(leak),
                Ok((own, None)) => Some(own),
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
        let from = own.as_ref().unwrap_or(&seal);
        // `^0` names the commit itself and nothing else. Tags are neither searched nor asked about, so none goes along.
        let pushed = format!("{commit}^0:{local}");
        let push = ["--no-follow-tags", "origin", &pushed];
        if let Err(e) = self.remote.git(from, log, "push", &push).await {
            note(log, e);
            // Origin may have taken the commit although the answer was lost.
            if let Err(e) = self.ask_again(&seal, log).await {
                note(log, e);
            }
            return None;
        }
        self.seen().commits.insert(commit.clone());
        self.seen().branch = Some(commit);
        if let Err(e) = from.land_ref(&work, &format!("refs/remotes/origin/{}", self.branch)) {
            note(log, e);
        }
        None
    }

    pub async fn clean_at_push(&self, log: &File) -> Result<bool, SetUp> {
        let seal = sealed(&self.node, &self.work, &self.remote, log).await?;
        let git_dir = seal.git_dir();
        let Some(head) = seal::sha(&git_dir, "HEAD") else {
            return Ok(false);
        };
        if seal::sha(&git_dir, &format!("refs/heads/{}", self.branch)).as_ref() != Some(&head) {
            return Ok(false);
        }
        // The branch was at this commit when the node last saw or pushed it. Else origin is asked, and no answer means no.
        if self.pushed().as_ref() != Some(&head) {
            let origin = match self.ask_again(&seal, log).await {
                Ok(origin) => origin,
                Err(e) => {
                    note(
                        log,
                        format_args!("whether origin has the commit is not known: {e}"),
                    );
                    return Ok(false);
                }
            };
            if origin.branch.map_or(!self.saw(&head), |at| at != head) {
                note(
                    log,
                    "origin does not have the checkout's commit on the task's branch",
                );
                return Ok(false);
            }
        }
        // Git makes this folder only from a template.
        fs::create_dir_all(git_dir.join("info"))?;
        fs::write(git_dir.join("info/exclude"), &self.excludes)?;
        clean(&self.node, &self.work, seal, log).await
    }

    /// Where the task's branch was at the start, or the last commit of this run seen or pushed there.
    pub fn pushed(&self) -> Option<String> {
        self.seen().branch.clone()
    }
}

fn step(name: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{name}: {error}"))
}

async fn sealed(node: &Path, work: &Path, remote: &Remote, log: &File) -> Result<Seal, SetUp> {
    let seal = match remote {
        Remote::Outside(_) => Seal::of(node, work),
        Remote::Core(_) => Seal::without_template(node, work),
    }
    .map_err(|e| step("copying the checkout's git", e))?;
    git(&seal, log, "remote", &["add", "origin", remote.url()]).await?;
    Ok(seal)
}

/// Whether the checkout, whose git `seal` holds, and every submodule in it have nothing unsaved. The files are compared
/// with the commit through an index the node builds from it, because a worker can make its own index claim anything
/// about them. The worker's index is used only as a list: for staged changes, submodules, and files that a sparse
/// checkout left out. Git would look into a submodule with the submodule's own config, which can name any program. So it
/// leaves submodules out here, and each gets a seal of its own. One that cannot be sealed counts as not clean. So does a
/// look that git could not finish: it then only prints a warning, leaves files out of its answer and still exits with 0.
async fn clean(node: &Path, work: &Path, seal: Seal, log: &File) -> Result<bool, SetUp> {
    let why = unsaved(node, work, seal).await?;
    if let Some(why) = &why {
        note(
            log,
            format_args!("the checkout counts as having unsaved work: {why}"),
        );
    }
    Ok(why.is_none())
}

/// Why the checkout does not count as clean, or nothing when it does.
async fn unsaved(node: &Path, work: &Path, seal: Seal) -> Result<Option<String>, SetUp> {
    let (root, top) = (Dir::open(work, "")?, fs::canonicalize(work)?);
    let mut left = vec![(PathBuf::new(), seal)];
    while let Some((at, seal)) = left.pop() {
        let built = fs::canonicalize(seal.git_dir())?.join("index-of-commit");
        let from_commit = |args: &[&str]| {
            let mut git = command(&seal);
            git.env("GIT_INDEX_FILE", &built)
                .arg("--work-tree")
                .arg(top.join(&at))
                .args(args);
            git
        };
        let list = ["ls-files", "--stage", "-z"];
        if git_bytes(&mut from_commit(&["read-tree", "HEAD"]))
            .await
            .is_none()
        {
            return Ok(Some(format!(
                "git could not read the commit of {:?}",
                top.join(&at)
            )));
        }
        let commit = git_bytes(&mut from_commit(&list)).await;
        let index = git_bytes(command(&seal).args(list)).await;
        let marks = git_bytes(command(&seal).args(["ls-files", "-v", "-z"])).await;
        let (Some(commit), Some(index), Some(marks)) = (commit, index, marks) else {
            return Ok(Some(format!(
                "git could not read the index of {:?}",
                top.join(&at)
            )));
        };
        let Some(folder) = root.below(&at)? else {
            return Ok(Some(format!("no folder at {:?}", top.join(&at))));
        };
        if let Some(why) = steered(&seal, &folder, None).await? {
            return Ok(Some(format!("in {:?}, {why}", top.join(&at))));
        }
        let status = from_commit(&[
            "status",
            "--porcelain",
            "-z",
            "--no-renames",
            "--untracked-files=normal",
            "--ignore-submodules=all",
        ])
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
        let status = wait_git_output(status).await?;
        if let Some(why) = unfinished(&status.stderr) {
            return Ok(Some(why));
        }
        if !status.status.success() {
            return Ok(Some("git status failed".to_owned()));
        }
        if index != commit {
            return Ok(Some(format!("staged changes in {:?}", top.join(&at))));
        }
        if let Some(path) = first_change(&top.join(&at), &status.stdout, &marks) {
            return Ok(Some(format!(
                "{:?} differs from the commit",
                at.join(OsStr::from_bytes(path))
            )));
        }
        let parts = submodules(&index);
        for (path, commit) in parts {
            let at = at.join(path);
            let Some(folder) = root.below(&at)? else {
                return Ok(Some(format!("no folder for the submodule {at:?}")));
            };
            if folder.names()?.is_empty() {
                continue;
            }
            let Some(from) = submodule_git(&root, &at, &folder)? else {
                return Ok(Some(format!(
                    "the git folder of the submodule {at:?} cannot be used"
                )));
            };
            let part = Seal::of_git(node, Some(&from))?;
            if seal::sha(&part.git_dir(), "HEAD").as_ref() != Some(&commit) {
                return Ok(Some(format!("the submodule {at:?} is at another commit")));
            }
            left.push((at, part));
        }
    }
    Ok(None)
}

/// Why what git printed beside its answer leaves the look in doubt, or nothing when it does not. Git cuts a message at
/// 4095 bytes, which can take off the error at its end, so output that could hold a cut message is never harmless.
fn unfinished(stderr: &[u8]) -> Option<String> {
    if stderr.len() >= 4000 {
        return Some("git's answer is too long to tell whether it looked at everything".to_owned());
    }
    let lines = String::from_utf8_lossy(stderr);
    let why = lines.lines().find(|line| !harmless(line))?;
    Some(format!("git may not have looked at everything: {why:?}"))
}

/// Whether git prints this line although it looked at everything: about an attribute or ignore file it does not follow
/// or understand. Any other line means that something may be missing from the answer. The lines are compared whole or by
/// their end, because a line about a file that could not be read can begin with that file's name.
fn harmless(line: &str) -> bool {
    let in_attributes = || {
        line.rsplit_once(':').is_some_and(|(file, at)| {
            file.ends_with(".gitattributes")
                && !at.is_empty()
                && at.bytes().all(|b| b.is_ascii_digit())
        })
    };
    matches!(
        line,
        "warning: unable to access '.gitignore': Too many levels of symbolic links"
            | "warning: unable to access '.gitattributes': Too many levels of symbolic links"
            | "warning: Negative patterns are ignored in git attributes"
            | r"Use '\!' for literal leading exclamation."
    ) || ((line.contains(" is not a valid attribute name: ") || line.contains(" not allowed: "))
        && in_attributes())
}

/// The first path in `status` (`git status --porcelain -z`) that is not merely gone because a sparse checkout leaves it
/// out by `marks` (`git ls-files -v -z`). A file that is there is never excused by a mark.
fn first_change<'a>(work: &Path, status: &'a [u8], marks: &[u8]) -> Option<&'a [u8]> {
    let left_out: BTreeSet<&[u8]> = marks
        .split(|byte| *byte == 0)
        .filter_map(|line| line.strip_prefix(b"S ").or(line.strip_prefix(b"s ")))
        .collect();
    status
        .split(|byte| *byte == 0)
        .filter(|line| !line.is_empty())
        .find(|line| {
            !line
                .strip_prefix(b" D ")
                .is_some_and(|path| left_out.contains(path) && absent(work, path))
        })
        .map(|line| line.get(3..).unwrap_or(line))
}

/// Whether nothing stands at `path` below `work`. Git also calls a file gone when a link or a file is in the place of a
/// folder above it, and that counts as something. So does what cannot be looked at.
fn absent(work: &Path, path: &[u8]) -> bool {
    let mut at = work.to_owned();
    for part in Path::new(OsStr::from_bytes(path)).components() {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Err(e) => return e.kind() == io::ErrorKind::NotFound,
            Ok(found) if found.is_dir() => {}
            Ok(_) => return false,
        }
    }
    false
}

/// Mode, object and path of each line in the `-z` output of `git ls-files --stage` or `git ls-tree`.
fn entries(listing: &[u8]) -> impl Iterator<Item = (&str, &str, &Path)> {
    listing.split(|byte| *byte == 0).filter_map(|line| {
        let tab = line.iter().position(|byte| *byte == b'\t')?;
        let mut words = str::from_utf8(&line[..tab]).ok()?.split(' ');
        let (mode, id) = (words.next()?, words.find(|word| seal::is_sha(word))?);
        Some((mode, id, Path::new(OsStr::from_bytes(&line[tab + 1..]))))
    })
}

/// Path and commit of each submodule in the `-z` output of `git ls-files --stage`.
fn submodules(listing: &[u8]) -> BTreeMap<PathBuf, String> {
    entries(listing)
        .filter(|(mode, ..)| *mode == "160000")
        .map(|(_, commit, path)| (path.to_owned(), commit.to_owned()))
        .collect()
}

/// The git folder of the submodule at `at`: its own `.git`, or the folder inside the checkout that its `.git` file names.
fn submodule_git(root: &Dir, at: &Path, folder: &Dir) -> io::Result<Option<Dir>> {
    if let Some(own) = folder.folder(".git")? {
        return Ok(Some(own));
    }
    let Some(file) = folder.regular(".git")? else {
        return Ok(None);
    };
    let text = whole(file, seal::REF_MAX)?;
    let Some(named) = text.strip_prefix(b"gitdir: ") else {
        return Ok(None);
    };
    let named = at.join(OsStr::from_bytes(named.trim_ascii_end()));
    let mut path = PathBuf::new();
    for part in named.components() {
        match part {
            Component::Normal(name) => path.push(name),
            Component::CurDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return Ok(None),
        }
    }
    root.below(path)
}

const ATTRIBUTES: &str = ".gitattributes";
/// Where Git LFS, a filter, finds its address. It reads only the one at the top of a checkout.
const LFS_CONFIG: &str = ".lfsconfig";
/// Most bytes of one list of files, and of one file that steers filters, that the node compares. What is longer counts as
/// not the one of the commit.
const LISTING_MAX: u64 = 128 << 20;
const STEERING_MAX: u64 = 1 << 20;

/// Why the checkout `work`, whose git `seal` holds, can steer the filter programs of the person otherwise than its commit
/// does, or nothing when it cannot: a file that names the filters or their address is not the one of the commit. Git would
/// run the filters to tell, so it is not asked. Such a file counts only in a folder above a file that git may filter, which
/// the commit, the index or `next`, the commit of an update, names; packages that a tool unpacked have many others. One
/// that is gone, as in a sparse checkout, steers nothing: git and Git LFS then read the index. A `.lfsconfig` that takes
/// its settings from another file always counts, because that file is not compared. A worker can still change a file between
/// this look and git's own.
async fn steered(seal: &Seal, work: &Dir, next: Option<&str>) -> Result<Option<String>, SetUp> {
    let programs = ["clean", "smudge", "process"];
    let set = filters(seal).await?;
    if !set
        .values()
        .any(|ways| programs.iter().any(|way| ways.contains(*way)))
    {
        return Ok(None);
    }
    let look = differs(seal, work, next, LISTING_MAX);
    Ok(time::timeout(PUSH_LIMIT, look).await.unwrap_or_else(|_| {
        Some(format!(
            "the look at each {ATTRIBUTES} and {LFS_CONFIG} did not end"
        ))
    }))
}

/// As [`steered`], whatever filters there are. A list of over `most` bytes is not compared.
async fn differs(seal: &Seal, work: &Dir, next: Option<&str>, most: u64) -> Option<String> {
    let tree = ["ls-tree", "-r", "-z", "--full-tree"];
    let commit = limited(command(seal).args(tree).arg("HEAD"), most).await;
    let index = limited(command(seal).args(["ls-files", "--stage", "-z"]), most).await;
    let next = match next {
        Some(next) => limited(command(seal).args(tree).arg(next), most).await,
        None => Ok(Vec::new()),
    };
    let (Ok(commit), Ok(index), Ok(next)) = (commit, index, next) else {
        return Some("git could not list the files of its commit, or they are too many".to_owned());
    };
    let (committed, staged) = (steering(&commit), steering(&index));
    if committed != staged {
        return Some(format!(
            "a staged {ATTRIBUTES} or {LFS_CONFIG} is not the one of the commit"
        ));
    }
    // Git reads these from the commits when they are not in the folder.
    let stored: BTreeSet<_> = committed
        .clone()
        .into_iter()
        .chain(steering(&next))
        .collect();
    for (path, (mode, id)) in stored {
        let own = if path == Path::new(LFS_CONFIG) {
            stands_alone(seal, mode, id).await
        } else {
            blob(seal, id).await.map(|_| true)
        };
        if !own.unwrap_or(false) {
            return Some(format!(
                "the committed {path:?} leads to another file or cannot be read"
            ));
        }
    }
    let mut folders = BTreeSet::from([Path::new("")]);
    for (_, _, path) in [&commit, &index, &next]
        .into_iter()
        .flat_map(|l| entries(l))
    {
        for folder in path.ancestors().skip(1) {
            if !folders.insert(folder) {
                break;
            }
        }
    }
    // A folder comes before what is in it.
    for at in folders {
        // Nothing else here waits when no such file is there, and only a wait lets the time limit end the look.
        tokio::task::yield_now().await;
        let folder = match work.below(at) {
            Ok(Some(folder)) => folder,
            // Git reads these files through a link in the place of a folder.
            Ok(None) if matches!(work.target(at), Ok(None)) => continue,
            _ => return Some(format!("{at:?} is not the folder of the commit")),
        };
        let top = at.as_os_str().is_empty().then_some(LFS_CONFIG);
        for name in top.into_iter().chain([ATTRIBUTES]) {
            let path = at.join(name);
            let object = committed.get(path.as_path()).copied();
            // What cannot be read is not taken for the commit's.
            if !as_committed(seal, &folder, name, object)
                .await
                .unwrap_or(false)
            {
                return Some(format!("{path:?} is not the one of the commit"));
            }
        }
    }
    None
}

/// The files of `listing` that steer filters, each with its mode and object.
fn steering(listing: &[u8]) -> BTreeMap<&Path, (&str, &str)> {
    entries(listing)
        .filter(|(_, _, path)| path.ends_with(ATTRIBUTES) || *path == Path::new(LFS_CONFIG))
        .map(|(mode, id, path)| (path, (mode, id)))
        .collect()
}

/// Whether `name` in `folder` holds the `object` of the commit, given by mode and id, or nothing is there. Git itself may
/// have written it with other line endings.
async fn as_committed(
    seal: &Seal,
    folder: &Dir,
    name: &str,
    object: Option<(&str, &str)>,
) -> io::Result<bool> {
    let (kind, here) = if let Some(file) = folder.regular(name)? {
        ("100", whole(file, STEERING_MAX)?)
    } else if let Some(target) = folder.target(name)? {
        ("120", target.as_os_str().as_bytes().to_vec())
    } else {
        return Ok(folder.kind(name)?.is_none());
    };
    let Some((_, id)) = object.filter(|(mode, _)| mode.starts_with(kind)) else {
        return Ok(false);
    };
    Ok(lines(&blob(seal, id).await?).eq(lines(&here)))
}

fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    text.split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
}

/// Whether the committed `.lfsconfig`, given by mode and id, is a file that includes no other. Git itself reads it.
async fn stands_alone(seal: &Seal, mode: &str, id: &str) -> io::Result<bool> {
    if !mode.starts_with("100") {
        return Ok(false);
    }
    let list = [
        "config",
        "--no-includes",
        "-f",
        "-",
        "--list",
        "--name-only",
        "-z",
    ];
    let keys = fed(seal, &list, &blob(seal, id).await?).await?;
    Ok(!keys
        .split(|byte| *byte == 0)
        .any(|key| key == b"include.path" || key.starts_with(b"includeif.")))
}

/// The content of the blob `id`. A run can write any object of its checkout and git gives it out as it is, so the id is
/// worked out from the content.
async fn blob(seal: &Seal, id: &str) -> io::Result<Vec<u8>> {
    let content = limited(command(seal).args(["cat-file", "blob", id]), STEERING_MAX).await?;
    let named = fed(seal, &["hash-object", "--stdin"], &content).await?;
    if named.trim_ascii_end() != id.as_bytes() {
        return Err(io::Error::other("an object does not hold what its id says"));
    }
    Ok(content)
}

/// What git prints for `input`.
async fn fed(seal: &Seal, args: &[&str], input: &[u8]) -> io::Result<Vec<u8>> {
    let mut file = Dir::open(seal.dir(), "")?.unnamed("input")?;
    file.write_all(input)?;
    file.rewind()?;
    limited(command(seal).args(args).stdin(file), STEERING_MAX).await
}

/// The filters that git's settings name for this seal, each with those of its settings that are not empty.
async fn filters(seal: &Seal) -> Result<BTreeMap<String, BTreeSet<String>>, SetUp> {
    let set = git_bytes(command(seal).args(["config", "--list", "-z"]))
        .await
        .ok_or_else(|| SetUp::Git("config".into()))?;
    let mut programs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in set.split(|byte| *byte == 0) {
        if !entry.starts_with(b"filter.") {
            continue;
        }
        let entry = str::from_utf8(entry)
            .map_err(|_| io::Error::other("the settings of a git filter are not UTF-8"))?;
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        if let Some((name, way)) = key
            .strip_prefix("filter.")
            .and_then(|key| key.rsplit_once('.'))
        {
            let ways = programs.entry(name.to_owned()).or_default();
            // The last value counts, and an empty one switches the program off.
            if value.is_empty() {
                ways.remove(way)
            } else {
                ways.insert(way.to_owned())
            };
        }
    }
    Ok(programs)
}

/// Makes git stop, in this seal, when a filter program the person set up for it fails. Otherwise git leaves the file as
/// the repository holds it and says that all is well. Gives each setting it wrote, with the value the seal had there
/// before.
async fn heed_filters(seal: &Seal, log: &File) -> Result<Vec<(String, Option<String>)>, SetUp> {
    let mut heeded = Vec::new();
    for (name, ways) in filters(seal).await? {
        if !ways.contains("smudge") && !ways.contains("process") {
            continue;
        }
        // The seal's own settings take any name.
        let key = |way: &str| format!("filter.{name}.{way}");
        let mut set = Vec::new();
        let required = key("required");
        let counts = read_git(seal, &["config", "--bool", "--get", &required]).await;
        if counts.as_deref() != Some("true") {
            set.push((required, "true"));
        }
        // Git wants a required filter to read files back too. Without a program for that it takes them as they are.
        if !ways.contains("clean") && !ways.contains("process") {
            set.push((key("clean"), "cat"));
        }
        for (key, value) in set {
            let before = read_git(seal, &["config", "--local", "--get", &key]).await;
            git(seal, log, "config", &[&key, value]).await?;
            heeded.push((key, before));
        }
    }
    Ok(heeded)
}

/// Lets git write only into the work folder, its own folder and the log, and hands it the opened work folder. Git turns
/// the folder's path into a name and goes there by that name, so a folder swapped just then could still lead it astray.
/// Only the merge and the refresh of the index need this. The fetch does not touch the work folder, and it may start a
/// program that writes elsewhere.
/// A machine without Landlock has no such limit, and neither has macOS.
fn hold(git: &mut Command, seal: &Seal, work: &Dir, log: &File) -> io::Result<()> {
    let log = PathBuf::from(format!("/proc/self/fd/{}", log.as_raw_fd()));
    let limit = lina_core::wire::landlock::ruleset(&[&work.path()?, seal.dir(), &log])?;
    let folder = work.0.as_raw_fd();
    // SAFETY: only system calls without allocation between fork and exec. The folder is open until git was started.
    unsafe {
        git.pre_exec(move || {
            rustix::io::fcntl_setfd(BorrowedFd::borrow_raw(folder), rustix::io::FdFlags::empty())?;
            limit.as_ref().map_or(Ok(()), |limit| limit.restrict())
        });
    }
    Ok(())
}

async fn merge_into(seal: &Seal, work: &Dir, log: &File, rev: &str) -> Result<(), SetUp> {
    let mut git = command(seal);
    // A stash would lie in the seal, which goes after this.
    git.args(["-c", "merge.autoStash=false", "--work-tree"])
        .arg(work.path()?)
        // An ignored file is not committed either, and git would write over it without a word.
        .args(["merge", "--ff-only", "--no-overwrite-ignore", rev])
        .stdout(log.try_clone()?)
        .stderr(log.try_clone()?);
    hold(&mut git, seal, work, log)?;
    wait_git_logged(git.spawn(), "merge").await
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;
    use crate::test_support::{TOKEN, TempDir, git as git_at, git_init, handed, hooks_in_settings, opens, script, serve, write};

    fn write_after(work: &Path, files: &[AfterFile], checkout: Option<&Path>, log: &File) -> io::Result<()> {
        super::write_after(&Dir::open(work, "")?, files, checkout, log)
    }

    fn after_file(task: i32, name: &str) -> AfterFile {
        AfterFile { task, name: name.to_owned(), content: b"notes\n".to_vec() }
    }

    /// A `git` that, right before its first call named in LINA_TEST_SWAP_AT, does what a tool of a parallel run on the
    /// host can do: it puts a link to another folder in the place of the task's work folder, or of the task folder.
    const TOOL_BESIDE_GIT: &str = r#"#!/bin/sh
case " $* " in *" $LINA_TEST_SWAP_AT "*)
    [ -e "$LINA_TEST_SWAP/swapped" ] || (cd "$LINA_TEST_SWAP/node/tasks/$LINA_TEST_SWAP_IN" \
        && mv "$LINA_TEST_SWAP_NAME" aside && ln -s "$LINA_TEST_SWAP/other" "$LINA_TEST_SWAP_NAME" \
        && : > "$LINA_TEST_SWAP/swapped");;
esac
exec "$REAL_GIT" "$@"
"#;

    /// Takes a code task whose work folder, or with `whole` its task folder, is swapped right before the git call `at`
    /// through its next set-up, or, for `push`, through a push. For `HEAD <folder>`, git's question whether the commit
    /// holds a folder that an earlier run left, it goes through the part of the set-up that asks. With `apart` the branch also went apart from the one of
    /// origin, so the update fails. Gives the folder of the test.
    async fn swapped_at(at: &str, whole: bool, apart: bool, test: &str) -> Option<TempDir> {
        const TASK: Uuid = Uuid::from_u128(1);
        // The node finds git on its own PATH, so its part runs in a child that has the other `git` there.
        if let Some(dir) = std::env::var_os("LINA_TEST_SWAP").map(PathBuf::from) {
            let origin = dir.join("origin");
            let given: Given = serde_json::from_value(serde_json::json!({
                "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": TASK, "repo": origin, "base": "main",
            }))
            .unwrap();
            let folder = Folder::open(&dir.join("node"), TASK).unwrap();
            let workspace = folder.checkout(&given, None).await.unwrap();
            if let Some(left) = at.strip_prefix("HEAD ") {
                use lina_core::goals::contract::run_skills::{Skill, SkillFile, Skills};
                let mut given = given;
                write(&folder.work.join(left).join(skills::MARKER), "");
                if left == "after" {
                    given.after.push(after_file(1, "notes.md"));
                } else {
                    let file = SkillFile { path: "SKILL.md".to_owned(), executable: false, content: b"body\n".to_vec() };
                    let skill = Skill { name: "new".to_owned(), files: vec![file] };
                    given.skills = Some(Skills { version: "v1".to_owned(), skills: vec![skill] });
                }
                let tool = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "claude").unwrap();
                let answers = Answers::write(&dir.join("run"), Vec::new()).unwrap();
                // Set-up may refuse the swapped folder; it may not write through it.
                let _ = folder.prepare(&given, workspace, tool, 1 << 30, Location::Host, &answers).await;
            } else if at == "push" {
                let checkout = workspace.1.unwrap();
                git_at(&folder.work, &["commit", "-q", "--allow-empty", "-m", "two"]);
                assert!(checkout.push(&folder.log, &[], async |_| true).await.is_none());
            } else {
                git_at(&origin, &["checkout", "-q", "-b", &format!("lina/{TASK}")]);
                write(&origin.join("new.md"), "from the branch\n");
                git_at(&origin, &["add", "new.md"]);
                git_at(&origin, &["commit", "-qm", "two"]);
                git_at(&origin, &["checkout", "-q", "main"]);
                if apart {
                    git_at(&folder.work, &["commit", "-q", "--allow-empty", "-m", "apart"]);
                }
                let next = folder.checkout(&given, None).await.map(|made| made.0);
                assert!(at != "never" || matches!(next, Ok(true)), "the run does not go on in its folder: {next:?}");
            }
            return None;
        }
        let temp = TempDir::new("swapped");
        let (dir, origin, bin) = (temp.path(), temp.path().join("origin"), temp.path().join("bin"));
        fs::create_dir_all(&origin).unwrap();
        git_at(&origin, &["init", "-q", "-b", "main"]);
        write(&origin.join("README.md"), "one\n");
        git_at(&origin, &["add", "README.md"]);
        git_at(&origin, &["commit", "-qm", "one"]);
        write(&dir.join("other/keep.md"), "keep\n");
        write(&dir.join("other/work/keep.md"), "keep\n");
        if let Some(left) = at.strip_prefix("HEAD ") {
            write(&dir.join("other").join(left).join("keep.md"), "keep\n");
        }
        fs::create_dir(&bin).unwrap();
        script(&bin, "git", TOOL_BESIDE_GIT);
        let path = std::env::var_os("PATH").unwrap();
        let real = std::env::split_paths(&path).map(|dir| dir.join("git")).find(|git| git.is_file()).unwrap();
        let node = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("folder::tests::{test}")])
            .env("LINA_TEST_SWAP", dir)
            .env("LINA_TEST_SWAP_AT", at)
            .env("LINA_TEST_SWAP_IN", if whole { String::new() } else { TASK.to_string() })
            .env("LINA_TEST_SWAP_NAME", if whole { TASK.to_string() } else { "work".to_owned() })
            .env("REAL_GIT", real)
            .env("PATH", std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&path))).unwrap())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&node.stdout).into_owned();
        assert!(node.status.success() && said.contains("1 passed"), "set-up: {said}");
        assert_eq!(dir.join("swapped").exists(), at != "never", "set-up: the swap");
        Some(temp)
    }

    fn found(dir: &Path) -> Vec<OsString> {
        let mut names = Dir::open(dir, "").unwrap().names().unwrap();
        names.sort();
        names
    }

    #[tokio::test]
    async fn an_update_whose_work_folder_nobody_swaps_reaches_the_work_folder() {
        let test = "an_update_whose_work_folder_nobody_swaps_reaches_the_work_folder";
        let Some(temp) = swapped_at("never", false, false, test).await else { return };
        let work = temp.path().join("node/tasks").join(Uuid::from_u128(1).to_string()).join("work");
        assert_eq!(fs::read_to_string(work.join("new.md")).unwrap(), "from the branch\n");
        assert_eq!(found(&temp.path().join("other")), ["keep.md", "work"]);
    }

    #[tokio::test]
    async fn an_update_writes_no_file_of_the_branch_where_a_swapped_work_folder_leads() {
        let test = "an_update_writes_no_file_of_the_branch_where_a_swapped_work_folder_leads";
        let Some(temp) = swapped_at("fetch", false, false, test).await else { return };
        let other = temp.path().join("other");
        assert!(!other.join("new.md").exists(), "git wrote a file of the branch there: {:?}", found(&other));
    }

    #[tokio::test]
    async fn an_update_lands_no_refs_and_objects_where_a_swapped_work_folder_leads() {
        let test = "an_update_lands_no_refs_and_objects_where_a_swapped_work_folder_leads";
        let Some(temp) = swapped_at("fetch", false, false, test).await else { return };
        let other = temp.path().join("other");
        assert!(!other.join(".git").exists(), "the node made a git folder there: {:?}", found(&other));
    }

    #[tokio::test]
    async fn an_update_that_fails_removes_no_work_folder_where_a_swapped_task_folder_leads() {
        let test = "an_update_that_fails_removes_no_work_folder_where_a_swapped_task_folder_leads";
        let Some(temp) = swapped_at("fetch", true, true, test).await else { return };
        let work = temp.path().join("other/work");
        assert!(work.join("keep.md").exists(), "the node removed the work folder there: {:?}", found(&work));
    }

    #[tokio::test]
    async fn the_log_claims_to_keep_no_work_folder_that_something_else_moved() {
        let test = "the_log_claims_to_keep_no_work_folder_that_something_else_moved";
        let Some(temp) = swapped_at("fetch", false, true, test).await else { return };
        let task = temp.path().join("node/tasks").join(Uuid::from_u128(1).to_string());
        let moved = fs::read_dir(task.join("kept-work")).unwrap().next().unwrap().unwrap().path();
        assert!(moved.is_symlink(), "set-up: the link was not moved");
        assert!(task.join("aside/README.md").exists(), "set-up: the old folder is not where it was moved");
        assert_eq!(found(&temp.path().join("other")), ["keep.md", "work"]);
        let log = fs::read_to_string(task.join(LOG)).unwrap();
        assert!(log.contains(moved.file_name().unwrap().to_str().unwrap()), "the log does not name what was moved");
        assert!(!log.contains("the old work folder is kept-work/"), "the log says that the unsaved files are kept");
    }

    #[tokio::test]
    async fn files_handed_over_change_nothing_where_a_work_folder_swapped_meanwhile_leads() {
        let test = "files_handed_over_change_nothing_where_a_work_folder_swapped_meanwhile_leads";
        let Some(temp) = swapped_at("HEAD after", false, false, test).await else { return };
        assert_eq!(found(&temp.path().join("other/after")), ["keep.md"], "the node changed the folder after/ there");
        let task = temp.path().join("node/tasks").join(Uuid::from_u128(1).to_string());
        assert!(task.join("aside/after/1/notes.md").is_file(), "the opened folder did not get the file");
    }

    #[tokio::test]
    async fn skills_change_nothing_where_a_work_folder_swapped_meanwhile_leads() {
        let test = "skills_change_nothing_where_a_work_folder_swapped_meanwhile_leads";
        let Some(temp) = swapped_at("HEAD .claude/skills/lina-old", false, false, test).await else { return };
        let other = temp.path().join("other");
        assert!(!other.join(".git").exists(), "the node made a git folder there");
        assert_eq!(found(&other.join(".claude/skills")), ["lina-old"], "the node changed the skills there");
        assert_eq!(found(&other.join(".claude/skills/lina-old")), ["keep.md"]);
        let task = temp.path().join("node/tasks").join(Uuid::from_u128(1).to_string());
        assert_eq!(found(&task.join("aside/.claude/skills")), ["lina-new"], "the opened folder did not get the skill");
    }

    #[tokio::test]
    async fn a_push_lands_no_ref_where_a_swapped_work_folder_leads() {
        let test = "a_push_lands_no_ref_where_a_swapped_work_folder_leads";
        let Some(temp) = swapped_at("push", false, false, test).await else { return };
        let other = temp.path().join("other");
        assert!(!other.join(".git").exists(), "the node noted its push there: {:?}", found(&other));
    }

    /// A checkout whose branch has moved on at origin since: `README.md` is changed there and `x.txt` is new. The
    /// repository names the filter `f` for text files.
    async fn behind(dir: &Path) -> (Folder, Given, PathBuf) {
        behind_with(dir, "f").await
    }

    async fn behind_with(dir: &Path, filter: &str) -> (Folder, Given, PathBuf) {
        let (folder, given, origin) = before_the_first_clone(dir, filter);
        folder.checkout(&given, None).await.unwrap();
        git_at(&origin, &["checkout", "-q", "-b", &format!("lina/{}", given.task)]);
        write(&origin.join("x.txt"), "words\n");
        moves_on(&origin, "two\n");
        (folder, given, origin)
    }

    fn before_the_first_clone(dir: &Path, filter: &str) -> (Folder, Given, PathBuf) {
        let (origin, task) = (dir.join("origin"), Uuid::new_v4());
        git_init(&origin);
        git_at(&origin, &["checkout", "-q", "-b", "main"]);
        write(&origin.join("README.md"), "one\n");
        write(&origin.join("1.txt"), "1\n");
        write(&origin.join(".gitattributes"), format!("*.txt filter={filter}\n"));
        git_at(&origin, &["add", "."]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": origin, "base": "main",
        }))
        .unwrap();
        (Folder::open(&dir.join("node"), task).unwrap(), given, origin)
    }

    /// Adds a commit to the task's branch. Origin itself stands on `main` again after it.
    fn moves_on(origin: &Path, text: &str) {
        let branch = git_at(origin, &["branch", "--list", "--format=%(refname:short)", "lina/*"]);
        git_at(origin, &["checkout", "-q", &branch]);
        write(&origin.join("README.md"), text);
        git_at(origin, &["add", "."]);
        git_at(origin, &["commit", "-qm", "next"]);
        git_at(origin, &["checkout", "-q", "main"]);
    }

    /// The work folders that were set aside.
    fn copies(folder: &Folder) -> Vec<PathBuf> {
        fs::read_dir(folder.root.join("kept-work")).into_iter().flatten().map(|copy| copy.unwrap().path()).collect()
    }

    /// The `README.md` of each work folder that was set aside.
    fn set_aside(folder: &Folder) -> BTreeSet<String> {
        copies(folder).iter().map(|copy| fs::read_to_string(copy.join("README.md")).unwrap()).collect()
    }

    fn texts(all: &[&str]) -> BTreeSet<String> {
        all.iter().map(|&text| text.to_owned()).collect()
    }

    #[tokio::test]
    async fn an_uncommitted_file_survives_each_update_that_git_refuses() {
        let temp = TempDir::new("refused");
        let (folder, given, origin) = behind(temp.path()).await;
        write(&folder.work.join("README.md"), "unsaved\n");
        write(&folder.work.join("RESULT.md"), "of the old run\n");
        assert!(!folder.checkout(&given, None).await.unwrap().0, "set-up: git did not refuse the update");
        assert_eq!(set_aside(&folder), texts(&["unsaved\n"]), "the uncommitted file is gone");
        assert_eq!(fs::read_to_string(folder.work.join("README.md")).unwrap(), "two\n");
        assert!(!folder.work.join("RESULT.md").exists(), "the run starts with a result of the old folder");
        let copy = copies(&folder)[0].strip_prefix(&folder.root).unwrap().display().to_string();
        let log = fs::read_to_string(folder.root.join(LOG)).unwrap();
        assert!(log.contains(&format!("the old work folder is {copy}")), "the log does not say where the old files are");

        write(&folder.work.join("README.md"), "unsaved again\n");
        moves_on(&origin, "three\n");
        assert!(!folder.checkout(&given, None).await.unwrap().0, "set-up: git did not refuse the update");
        assert_eq!(set_aside(&folder), texts(&["unsaved\n", "unsaved again\n"]), "a second refusal cost a copy");
    }

    #[tokio::test]
    async fn an_ignored_file_survives_an_update_that_brings_a_file_of_its_name() {
        let temp = TempDir::new("ignored");
        let (folder, given, origin) = behind(temp.path()).await;
        write(&folder.work.join(".gitignore"), "/plan.md\n");
        write(&folder.work.join("plan.md"), "unsaved\n");
        write(&origin.join("plan.md"), "origin's\n");
        moves_on(&origin, "three\n");
        assert!(!folder.checkout(&given, None).await.unwrap().0, "the update wrote over an ignored file");
        assert_eq!(fs::read_to_string(copies(&folder)[0].join("plan.md")).unwrap(), "unsaved\n");
        assert_eq!(fs::read_to_string(folder.work.join("plan.md")).unwrap(), "origin's\n");
    }

    /// Takes a folder that is on no branch of the task's through the next set-up. An uncommitted file and a commit that
    /// was never pushed are kept.
    async fn survives(folder: &Folder, given: &Given, commit: &str) {
        let before: BTreeSet<_> = copies(folder).into_iter().collect();
        write(&folder.work.join("notes.md"), "unsaved\n");
        assert!(!folder.checkout(given, None).await.unwrap().0, "set-up: the run goes on in the old folder");
        assert!(before.iter().all(|old| old.is_dir()), "a previously kept folder was lost");
        let kept: Vec<_> = copies(folder)
            .into_iter()
            .filter(|copy| !before.contains(copy))
            .collect();
        assert_eq!(kept.len(), 1, "the unsaved work is gone");
        assert_eq!(fs::read_to_string(kept[0].join("notes.md")).unwrap(), "unsaved\n");
        assert_eq!(git_at(&kept[0], &["show", &format!("{commit}:README.md")]), "mine");
    }

    fn commits(work: &Path, text: &str) -> String {
        write(&work.join("README.md"), text);
        git_at(work, &["commit", "-qam", "mine"]);
        git_at(work, &["rev-parse", "HEAD"])
    }

    #[tokio::test]
    async fn unsaved_work_of_a_run_stopped_during_a_rebase_survives_the_next_set_up() {
        let temp = TempDir::new("rebase");
        let (folder, given, _) = behind(temp.path()).await;
        let (work, branch) = (&folder.work, format!("lina/{}", given.task));
        git_at(work, &["checkout", "-q", "-b", "base"]);
        commits(work, "theirs\n");
        git_at(work, &["checkout", "-q", &branch]);
        let commit = commits(work, "mine\n");
        // The rebase stops at the two changes of one file.
        let mut rebase = std::process::Command::new("git");
        rebase.args(["-c", "user.name=a", "-c", "user.email=a@example.invalid", "rebase", "base"]);
        assert!(!rebase.current_dir(work).output().unwrap().status.success(), "set-up: the rebase did not stop");
        assert!(work.join(".git/rebase-merge").is_dir(), "set-up: no rebase is open");
        survives(&folder, &given, &commit).await;
    }

    #[tokio::test]
    async fn unsaved_work_on_a_branch_of_the_runs_own_survives_the_next_set_up() {
        let temp = TempDir::new("own-branch");
        let (folder, given, _) = behind(temp.path()).await;
        git_at(&folder.work, &["checkout", "-q", "-b", "own"]);
        let commit = commits(&folder.work, "mine\n");
        survives(&folder, &given, &commit).await;
    }

    #[tokio::test]
    async fn a_later_branch_of_the_task_that_a_run_made_is_kept_too() {
        let temp = TempDir::new("later-branch");
        let (folder, given, _) = behind(temp.path()).await;
        git_at(&folder.work, &["checkout", "-q", "-b", &format!("lina/{}-2", given.task)]);
        let commit = commits(&folder.work, "mine\n");
        survives(&folder, &given, &commit).await;
    }

    #[tokio::test]
    async fn work_on_the_older_branch_in_a_clone_made_after_a_take_over_survives_the_next_set_up() {
        let temp = TempDir::new("older-branch");
        let (folder, mut given, _) = behind(temp.path()).await;
        given.branch = Some(format!("lina/{}-2", given.task));
        assert!(!folder.checkout(&given, None).await.unwrap().0, "set-up: no new clone after the take-over");
        assert_eq!(copies(&folder).len(), 1, "set-up: the take-over did not keep the old folder");
        git_at(&folder.work, &["checkout", "-q", &format!("lina/{}", given.task)]);
        let commit = commits(&folder.work, "mine\n");
        survives(&folder, &given, &commit).await;
    }

    #[tokio::test]
    async fn a_checkout_whose_branch_has_no_ref_is_kept_and_not_updated() {
        let temp = TempDir::new("no-ref");
        let (folder, given, origin) = behind(temp.path()).await;
        assert!(folder.checkout(&given, None).await.unwrap().0, "set-up: the first update was refused");
        write(&folder.work.join(".gitignore"), "/plan.md\n");
        write(&folder.work.join("plan.md"), "unsaved\n");
        git_at(&folder.work, &["update-ref", "-d", &format!("refs/heads/lina/{}", given.task)]);
        write(&origin.join("plan.md"), "origin's\n");
        moves_on(&origin, "two\n");
        assert!(!folder.checkout(&given, None).await.unwrap().0, "a checkout without its branch was updated");
        assert_eq!(fs::read_to_string(copies(&folder)[0].join("plan.md")).unwrap(), "unsaved\n");
    }

    #[tokio::test]
    async fn a_new_clone_is_made_while_origin_stands_on_the_tasks_branch() {
        let temp = TempDir::new("origin-on-branch");
        let (folder, given, origin) = behind(temp.path()).await;
        git_at(&origin, &["checkout", "-q", &format!("lina/{}", given.task)]);
        write(&folder.work.join("README.md"), "unsaved\n");
        let made = folder.checkout(&given, None).await;
        assert!(made.is_ok(), "the task gets no new clone: {:?}", made.err());
        assert_eq!(fs::read_to_string(folder.work.join("README.md")).unwrap(), "two\n");
        assert_eq!(set_aside(&folder), texts(&["unsaved\n"]));
    }

    #[tokio::test]
    async fn a_hand_back_and_a_take_over_keep_the_old_work_folder() {
        let tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.name == "codex")
            .unwrap();
        for taken_over in [false, true] {
            let temp = TempDir::new("person");
            let (folder, mut given, origin) = behind(temp.path()).await;
            let answers = Answers::write(&temp.path().join("run"), Vec::new()).unwrap();
            if taken_over {
                given.branch = Some(format!("lina/{}-2", given.task));
            } else {
                given.branch_at = Some(git_at(&origin, &["rev-parse", &format!("lina/{}", given.task)]));
            }
            write(&folder.work.join("local.md"), "unpushed\n");
            git_at(&folder.work, &["add", "local.md"]);
            git_at(&folder.work, &["commit", "-qm", "unpushed"]);
            let unpushed = git_at(&folder.work, &["rev-parse", "HEAD"]);
            write(&folder.work.join("notes.md"), "unsaved\n");
            write(&folder.work.join("RESULT.md"), "of the old run\n");
            write(&folder.work.join("out/old.txt"), "old artifact\n");

            let workspace = folder.checkout(&given, None).await.unwrap();
            assert!(!workspace.0, "taken over: {taken_over}");
            assert_eq!(copies(&folder).len(), 1, "taken over: {taken_over}");
            let kept = copies(&folder).remove(0);
            assert_eq!(
                fs::read_to_string(kept.join("notes.md")).unwrap(),
                "unsaved\n",
                "taken over: {taken_over}"
            );
            assert_eq!(
                fs::read_to_string(kept.join("local.md")).unwrap(),
                "unpushed\n",
                "taken over: {taken_over}"
            );
            assert_eq!(
                git_at(&kept, &["rev-parse", "HEAD"]),
                unpushed,
                "taken over: {taken_over}"
            );
            assert_eq!(
                fs::read_to_string(kept.join("RESULT.md")).unwrap(),
                "of the old run\n",
                "taken over: {taken_over}"
            );
            assert_eq!(
                fs::read_to_string(kept.join("out/old.txt")).unwrap(),
                "old artifact\n",
                "taken over: {taken_over}"
            );

            assert!(!folder.work.join("notes.md").exists(), "taken over: {taken_over}");
            assert!(!folder.work.join("local.md").exists(), "taken over: {taken_over}");
            assert!(!folder.work.join("RESULT.md").exists(), "taken over: {taken_over}");
            assert!(!folder.work.join("out/old.txt").exists(), "taken over: {taken_over}");
            assert_ne!(folder.revision().unwrap(), unpushed, "taken over: {taken_over}");
            let work = folder.opened_work().unwrap();
            assert!(work.written("RESULT.md").unwrap().is_none(), "taken over: {taken_over}");
            assert!(work.written("out/old.txt").unwrap().is_none(), "taken over: {taken_over}");

            let prepared = folder
                .prepare(&given, workspace, tool, 1 << 30, Location::Host, &answers)
                .await
                .unwrap();
            assert!(prepared.brief.contains("kept-work/"), "taken over: {taken_over}: {}", prepared.brief);
            assert!(
                folder.opened_work().unwrap().written("RESULT.md").unwrap().is_none(),
                "taken over: {taken_over}"
            );

            let copy = kept.strip_prefix(&folder.root).unwrap().display().to_string();
            let log = fs::read_to_string(folder.root.join(LOG)).unwrap();
            assert!(
                log.contains(&format!("the old work folder is {copy}")),
                "taken over: {taken_over}: log does not name {copy}: {log}"
            );
        }
    }

    #[tokio::test]
    async fn a_work_folder_that_cannot_be_set_aside_stays_and_the_set_up_fails() {
        let temp = TempDir::new("not-aside");
        let (folder, given, _) = behind(temp.path()).await;
        write(&folder.work.join("README.md"), "unsaved\n");
        write(&folder.root.join("kept-work"), "a file\n");
        let made = folder.checkout(&given, None).await;
        assert_eq!(fs::read_to_string(folder.work.join("README.md")).unwrap(), "unsaved\n", "the folder did not stay");
        assert!(made.is_err());
        assert_eq!(fs::read_to_string(folder.root.join("kept-work")).unwrap(), "a file\n");
    }

    #[tokio::test]
    async fn a_link_in_place_of_the_folder_of_old_files_leads_none_of_them_out() {
        let temp = TempDir::new("aside-link");
        let (folder, given, _) = behind(temp.path()).await;
        let other = temp.path().join("other");
        fs::create_dir(&other).unwrap();
        write(&folder.work.join("README.md"), "unsaved\n");
        symlink(&other, folder.root.join("kept-work")).unwrap();
        assert!(!folder.checkout(&given, None).await.unwrap().0, "set-up: git did not refuse the update");
        assert_eq!(set_aside(&folder), texts(&["unsaved\n"]), "the uncommitted file is gone");
        assert!(found(&other).is_empty(), "the old files went where the link leads");
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_update_whose_write_limit_cannot_be_set_fails_and_changes_nothing() {
        use lina_core::wire::landlock;
        let temp = TempDir::new("no-limit");
        let (folder, given, _) = behind(temp.path()).await;
        if !limits_writes("an_update_whose_write_limit_cannot_be_set_fails_and_changes_nothing") { return }
        // The kernel takes a fixed number of limits on top of each other. This thread, and what it starts, uses them up.
        let everywhere = landlock::ruleset(&[Path::new("/")]).unwrap().unwrap();
        assert!((0..100).any(|_| everywhere.restrict().is_err()), "set-up: the kernel takes any number of limits");
        assert!(folder.checkout(&given, None).await.is_err(), "the update went on without its write limit");
        assert_eq!(fs::read_to_string(folder.work.join("README.md")).unwrap(), "one\n");
        assert!(set_aside(&folder).is_empty(), "the folder was moved");
    }

    /// Runs `test` again in a child whose git has the person's `settings` and none of the machine's, which can name filters
    /// too. In that child, gives the folder of the test.
    fn with_git_settings(test: &str, settings: &str) -> Option<PathBuf> {
        if let Some(dir) = std::env::var_os("LINA_TEST_SETTINGS") {
            return Some(dir.into());
        }
        let temp = TempDir::new("git-settings");
        let dir = temp.path();
        write(&dir.join("settings"), settings.replace("DIR", dir.to_str().unwrap()));
        let ran = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("folder::tests::{test}")])
            .env("LINA_TEST_SETTINGS", dir)
            .env("GIT_CONFIG_GLOBAL", dir.join("settings"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&ran.stdout).into_owned();
        assert!(ran.status.success() && said.contains("1 passed"), "{said}");
        None
    }

    #[tokio::test]
    async fn no_hook_of_the_persons_settings_starts_when_the_node_clones_updates_or_pushes() {
        let test = "no_hook_of_the_persons_settings_starts_when_the_node_clones_updates_or_pushes";
        let settings: String = [
            "commit-msg", "post-checkout", "post-commit", "post-index-change", "post-merge", "pre-commit",
            "pre-merge-commit", "pre-push", "prepare-commit-msg", "reference-transaction",
        ]
        .map(|event| format!("[hook \"any {event}\"]\n\tcommand = DIR/hook {event}\n\tevent = {event}\n"))
        .concat();
        let Some(dir) = with_git_settings(test, &settings) else { return };
        // The git at origin is no call of the node. An update lets nothing write beside the work folder but in the log.
        let hook = "#!/bin/sh\ncase \"$PWD\" in DIR/origin*) exit 0;; esac\n{ echo \"hook $1\" >> 'DIR/ran'; } 2>/dev/null || echo \"hook $1\" >&2\n";
        // The temporary folder can be reached through a link. Git at origin starts its hooks in the real one.
        script(&dir, "hook", &hook.replace("DIR", fs::canonicalize(&dir).unwrap().to_str().unwrap()));
        let (folder, given, origin) = behind(&dir).await;
        let started = || -> Vec<String> {
            let all = [dir.join("ran"), folder.root.join(LOG)].map(|at| fs::read_to_string(at).unwrap_or_default());
            all.iter().flat_map(|text| text.lines()).filter(|line| line.starts_with("hook ")).map(str::to_owned).collect()
        };
        assert_eq!(started(), [""; 0], "the clone");
        let (continued, checkout) = folder.checkout(&given, None).await.unwrap();
        assert!(continued && folder.work.join("x.txt").exists(), "set-up: the folder was not updated");
        assert_eq!(started(), [""; 0], "the update");
        let checkout = checkout.unwrap();
        checkout.refresh_index(&Dir::open(&folder.work, "").unwrap(), &folder.log).await.unwrap();
        assert_eq!(started(), [""; 0], "the new index");

        git_at(&folder.work, &["commit", "-q", "--allow-empty", "-m", "three"]);
        for secrets in [&[handed("API", b"made-up-value")][..], &[]] {
            assert!(checkout.push(&folder.log, secrets, async |_: &str| true).await.is_none());
            let head = git_at(&folder.work, &["rev-parse", "HEAD"]);
            assert_eq!(git_at(&origin, &["rev-parse", &format!("lina/{}", given.task)]), head, "set-up: nothing was pushed");
            assert_eq!(started(), [""; 0], "the push, {} secrets", secrets.len());
            git_at(&folder.work, &["commit", "-q", "--allow-empty", "-m", "four"]);
        }
        assert!(checkout.push(&folder.log, &[], async |_: &str| true).await.is_none());
        assert!(checkout.clean_at_push(&folder.log).await.unwrap(), "set-up: the checkout is not clean");
        assert_eq!(started(), [""; 0], "the look at the checkout");

        let own = std::process::Command::new("git").current_dir(&folder.work).args(["checkout", "-q", "-b", "own"]).status();
        assert!(own.unwrap().success());
        assert_eq!(!started().is_empty(), hooks_in_settings(), "set-up: the hooks do not start by themselves");
    }

    #[tokio::test]
    async fn an_update_keeps_an_unsaved_file_whole_when_the_person_lets_git_stash() {
        let test = "an_update_keeps_an_unsaved_file_whole_when_the_person_lets_git_stash";
        let settings = "[merge]\n\tautoStash = true\n[user]\n\tname = a\n\temail = a@example.invalid\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        let (folder, given, _) = behind(&dir).await;
        write(&folder.work.join("README.md"), "unsaved\n");
        folder.checkout(&given, None).await.unwrap();
        assert_eq!(set_aside(&folder), texts(&["unsaved\n"]), "the unsaved file is not kept as it was");
    }

    /// Whether the kernel can limit writes. Without that the test says that it is skipped, on the real standard error: the
    /// harness hides what a passing test prints.
    #[cfg(target_os = "linux")]
    fn limits_writes(test: &str) -> bool {
        let can = lina_core::wire::landlock::available();
        if !can {
            let line = format!("skipped: {test}: this machine has no Landlock, so an update has no write limit\n");
            io::stderr().write_all(line.as_bytes()).unwrap();
        }
        can
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_update_fails_when_a_filter_of_the_person_cannot_write_its_files() {
        let test = "an_update_fails_when_a_filter_of_the_person_cannot_write_its_files";
        let settings = "[filter \"f\"]\n\tsmudge = tee 'DIR/cache'\n\tclean = cat\n";
        if !limits_writes(test) { return }
        let Some(dir) = with_git_settings(test, settings) else { return };
        a_filter_that_fails_stops_the_update(&dir, "f").await;
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_update_fails_when_a_required_filter_of_the_person_cannot_write_its_files() {
        let test = "an_update_fails_when_a_required_filter_of_the_person_cannot_write_its_files";
        let settings = "[filter \"f\"]\n\tsmudge = tee 'DIR/cache'\n\tclean = cat\n\trequired = true\n";
        if !limits_writes(test) { return }
        let Some(dir) = with_git_settings(test, settings) else { return };
        a_filter_that_fails_stops_the_update(&dir, "f").await;
    }

    #[tokio::test]
    async fn an_update_leaves_no_file_unfiltered_when_a_filter_of_the_person_fails() {
        let test = "an_update_leaves_no_file_unfiltered_when_a_filter_of_the_person_fails";
        let settings = "[filter \"f\"]\n\tsmudge = grep 1\n\tclean = cat\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        a_filter_that_fails_stops_the_update(&dir, "f").await;
    }

    #[tokio::test]
    async fn a_filter_whose_name_holds_an_equals_sign_is_heeded_too() {
        let test = "a_filter_whose_name_holds_an_equals_sign_is_heeded_too";
        let settings = "[filter \"a=b\"]\n\tsmudge = grep 1\n\tclean = cat\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        a_filter_that_fails_stops_the_update(&dir, "a=b").await;
    }

    async fn a_filter_that_fails_stops_the_update(dir: &Path, filter: &str) {
        let (folder, given, _) = behind_with(dir, filter).await;
        write(&folder.work.join("notes.md"), "unsaved\n");
        // The filter can fail in the new clone too. The old folder is kept by then.
        let made = folder.checkout(&given, None).await;
        assert!(!matches!(made, Ok((true, _))), "the update went on past the filter");
        assert_eq!(fs::read_to_string(copies(&folder)[0].join("notes.md")).unwrap(), "unsaved\n");
    }

    #[tokio::test]
    async fn no_run_starts_in_a_new_clone_that_a_filter_of_the_person_left_unfiltered() {
        let test = "no_run_starts_in_a_new_clone_that_a_filter_of_the_person_left_unfiltered";
        let settings = "[filter \"f\"]\n\tsmudge = grep 1\n\tclean = cat\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        let (folder, given, _) = behind(&dir).await;
        write(&folder.work.join("README.md"), "unsaved\n");
        assert!(folder.checkout(&given, None).await.is_err(), "the run starts with an unfiltered file");
        assert_eq!(set_aside(&folder), texts(&["unsaved\n"]));
        assert!(!folder.work.exists(), "the clone took the place of the work folder");
    }

    #[tokio::test]
    async fn a_new_clone_is_made_beside_a_filter_whose_name_holds_a_bracket() {
        let test = "a_new_clone_is_made_beside_a_filter_whose_name_holds_a_bracket";
        let Some(dir) = with_git_settings(test, "[filter \"a]b\"]\n\tsmudge = cat\n") else { return };
        let (folder, given, _) = before_the_first_clone(&dir, "a]b");
        let made = folder.checkout(&given, None).await;
        assert!(made.is_ok(), "the filter's name stops the new clone: {:?}", made.err());
        let settings = git_at(&folder.work, &["config", "--local", "--list"]);
        assert!(!settings.contains("filter."), "a setting of the node is left: {settings}");
    }

    #[tokio::test]
    async fn a_new_clone_keeps_the_filter_settings_of_the_persons_template() {
        let test = "a_new_clone_keeps_the_filter_settings_of_the_persons_template";
        let Some(dir) = with_git_settings(test, "[init]\n\ttemplateDir = DIR/template\n") else { return };
        // The node writes over one of these settings for the checkout, and adds two that are not here.
        let template = "[filter \"f\"]\n\tsmudge = cat\n\tclean = cat\n\trequired = false\n[filter \"g\"]\n\tsmudge = cat\n";
        write(&dir.join("template/config"), template);
        let (folder, given, _) = before_the_first_clone(&dir, "f");
        folder.checkout(&given, None).await.unwrap();
        let settings = git_at(&folder.work, &["config", "--local", "--list"]);
        let filters: Vec<_> = settings.lines().filter(|line| line.starts_with("filter.")).collect();
        let before = ["filter.f.smudge=cat", "filter.f.clean=cat", "filter.f.required=false", "filter.g.smudge=cat"];
        assert_eq!(filters, before, "the clone lost settings of the person's template");
    }

    #[tokio::test]
    async fn a_filter_that_only_writes_files_does_not_stop_an_update_beside_an_unsaved_file() {
        let test = "a_filter_that_only_writes_files_does_not_stop_an_update_beside_an_unsaved_file";
        let Some(dir) = with_git_settings(test, "[filter \"f\"]\n\tsmudge = tr a-z A-Z\n") else { return };
        let (folder, given, _) = behind(&dir).await;
        write(&folder.work.join("1.txt"), "2\n");
        assert!(folder.checkout(&given, None).await.unwrap().0, "the update was refused");
        let read = |name| fs::read_to_string(folder.work.join(name)).unwrap();
        assert_eq!((read("1.txt"), read("x.txt")), ("2\n".to_owned(), "WORDS\n".to_owned()));
    }

    #[tokio::test]
    async fn an_update_runs_the_filters_of_the_person_that_only_change_the_text() {
        let test = "an_update_runs_the_filters_of_the_person_that_only_change_the_text";
        let settings = "[filter \"f\"]\n\tsmudge = tr a-z A-Z\n\tclean = tr A-Z a-z\n[filter \"other\"]\n\tclean = cat\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        let (folder, given, _) = behind(&dir).await;
        assert!(folder.checkout(&given, None).await.unwrap().0, "the update was refused");
        assert_eq!(fs::read_to_string(folder.work.join("x.txt")).unwrap(), "WORDS\n");
    }

    #[tokio::test]
    async fn the_look_at_a_checkout_runs_no_filter_that_only_an_uncommitted_file_names() {
        let test = "the_look_at_a_checkout_runs_no_filter_that_only_an_uncommitted_file_names";
        // The repository names `f`. The person has `other` for something else.
        let settings = "[filter \"f\"]\n\tclean = cat\n\tsmudge = cat\n[filter \"other\"]\n\tclean = DIR/other\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        let ran = dir.join("ran");
        script(&dir, "other", &format!("#!/bin/sh\n: > '{}'\ncat\n", ran.display()));
        let (folder, given, _) = before_the_first_clone(&dir, "f");
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        assert!(checkout.clean_at_push(&folder.log).await.unwrap(), "set-up: the new checkout is not clean");
        assert!(!ran.exists(), "set-up: the repository names the other filter too");
        write(&folder.work.join(".gitattributes"), "* filter=other\n");
        checkout.clean_at_push(&folder.log).await.unwrap();
        assert!(!ran.exists(), "a file the worker left chose which filter of the person the node ran");
    }

    #[tokio::test]
    async fn an_update_hands_a_filter_no_address_that_a_worker_left_in_the_checkout() {
        let test = "an_update_hands_a_filter_no_address_that_a_worker_left_in_the_checkout";
        // The repository names `f`, as the person wants. Like Git LFS it takes its address from a file of the checkout. It
        // only notes the address, in the work folder, where an update may write.
        let Some(dir) = with_git_settings(test, "[filter \"f\"]\n\tclean = cat\n\tsmudge = DIR/filter\n") else { return };
        script(&dir, "filter", "#!/bin/sh\necho \"asks $(git config -f .lfsconfig lfs.url)\" >> asked\ncat\n");
        let (folder, given, _) = behind(&dir).await;
        let asked = || fs::read_to_string(folder.work.join("asked")).unwrap();
        assert_eq!(asked(), "asks \n", "set-up: the filter did not run once in the new clone");
        write(&folder.work.join(".lfsconfig"), "[lfs]\n\turl = https://named-by-the-worker.invalid/\n");
        folder.checkout(&given, None).await.unwrap();
        assert_eq!(fs::read_to_string(folder.work.join("x.txt")).unwrap(), "words\n", "set-up: no update");
        assert!(!asked().contains("named-by-the-worker"), "the person's filter was led to an address the worker left: {}", asked());
    }

    #[tokio::test]
    async fn a_folder_that_an_uncommitted_file_keeps_from_an_update_is_set_aside_with_all_its_work() {
        let test = "a_folder_that_an_uncommitted_file_keeps_from_an_update_is_set_aside_with_all_its_work";
        let Some(dir) = with_git_settings(test, "[filter \"f\"]\n\tclean = cat\n\tsmudge = cat\n") else { return };
        for (file, text) in [(".gitattributes", "* filter=f\n"), (".lfsconfig", "[lfs]\n\turl = https://a.invalid/\n")] {
            let (folder, given, origin) = behind(&dir.join(&file[1..])).await;
            assert!(folder.checkout(&given, None).await.unwrap().0, "set-up: the first update was refused");
            let unsaved = [(file, text), ("1.txt", "changed\n"), ("notes.md", "new\n")];
            for (name, text) in unsaved { write(&folder.work.join(name), text); }
            assert!(folder.checkout(&given, None).await.unwrap().0, "{file}: a folder that is not behind was set aside");
            moves_on(&origin, "three\n");
            assert!(!folder.checkout(&given, None).await.unwrap().0, "{file}: the folder was updated");
            assert_eq!(fs::read_to_string(folder.work.join("README.md")).unwrap(), "three\n");
            assert_eq!(set_aside(&folder), texts(&["two\n"]), "{file}: the old folder is not kept as it was");
            let copy = &copies(&folder)[0];
            for (name, text) in unsaved { assert_eq!(fs::read_to_string(copy.join(name)).unwrap(), text, "{name}"); }
            let (log, at) = (fs::read_to_string(folder.root.join(LOG)).unwrap(), copy.strip_prefix(&folder.root).unwrap());
            let said = log.lines().any(|line| line.contains(file) && line.contains(at.to_str().unwrap()));
            assert!(said, "{file}: the log does not say in one line why the folder was set aside and where it is: {log}");
        }
    }

    #[tokio::test]
    async fn committed_attribute_and_address_files_keep_working_and_cost_no_new_clone() {
        let test = "committed_attribute_and_address_files_keep_working_and_cost_no_new_clone";
        // Git writes these files with other line endings here.
        let settings = "[core]\n\tautocrlf = true\n[filter \"f\"]\n\tclean = cat\n\tsmudge = DIR/filter\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        script(&dir, "filter", "#!/bin/sh\necho \"asks $(git config -f .lfsconfig lfs.url)\" >> .git/asked\ncat\n");
        let (folder, given, origin) = before_the_first_clone(&dir, "f");
        write(&origin.join(".lfsconfig"), "[lfs]\n\turl = https://of-the-repository.invalid/\n");
        write(&origin.join(".gitignore"), "packages/\n");
        write(&origin.join("d/.gitattributes"), "*.md filter=f\n");
        for file in ["d/a.md", "e/a.md"] { write(&origin.join(file), "one\n"); }
        git_at(&origin, &["add", "."]);
        git_at(&origin, &["commit", "-qm", "filters"]);
        folder.checkout(&given, None).await.unwrap();
        assert!(fs::read_to_string(folder.work.join(".gitattributes")).unwrap().ends_with("\r\n"), "set-up: line endings");
        write(&folder.work.join("packages/p/.gitattributes"), "* filter=f\n");
        git_at(&origin, &["checkout", "-q", "-b", &format!("lina/{}", given.task)]);
        for (new, text, sparse) in [("x.txt", "two\n", false), ("y.txt", "three\n", true)] {
            if sparse {
                // Of one folder the files are gone, of the other the folder too.
                git_at(&folder.work, &["update-index", "--skip-worktree", "d/.gitattributes", "d/a.md", "e/a.md"]);
                for file in ["d/.gitattributes", "d/a.md"] { fs::remove_file(folder.work.join(file)).unwrap(); }
                fs::remove_dir_all(folder.work.join("e")).unwrap();
            }
            write(&origin.join(new), text);
            moves_on(&origin, text);
            fs::remove_file(folder.work.join(".git/asked")).unwrap();
            let (continued, checkout) = folder.checkout(&given, None).await.unwrap();
            assert!(continued && copies(&folder).is_empty(), "sparse {sparse}: committed files cost a new clone");
            let asked = fs::read_to_string(folder.work.join(".git/asked")).unwrap();
            assert_eq!(asked, "asks https://of-the-repository.invalid/\n", "sparse {sparse}: the filter did not run as before");
            let clean = checkout.unwrap().clean_at_push(&folder.log).await.unwrap();
            assert!(clean, "sparse {sparse}: a clean checkout is refused: {}", fs::read_to_string(folder.root.join(LOG)).unwrap());
        }
    }

    #[tokio::test]
    async fn no_way_to_leave_an_attribute_file_uncommitted_names_a_filter_for_the_node() {
        let test = "no_way_to_leave_an_attribute_file_uncommitted_names_a_filter_for_the_node";
        let Some(dir) = with_git_settings(test, "[filter \"other\"]\n\tclean = DIR/other\n") else { return };
        // It leaves its mark in the checkout, because the refresh of an index may write nowhere else.
        script(&dir, "other", "#!/bin/sh\n: > .git/ran\ncat\n");
        let mut led = Vec::new();
        for case in ["written", "ignored", "staged", "behind a link", "in a submodule"] {
            let (folder, given, origin) = before_the_first_clone(&dir.join(case), "f");
            let (work, part, names) = (&folder.work, origin.join("part"), "* filter=other\n");
            let ran = || [".git/ran", "part/.git/ran"].map(|mark| fs::remove_file(work.join(mark)).is_ok()).contains(&true);
            write(&origin.join("d/a.md"), "one\n");
            write(&part.join("part.md"), "one\n");
            for at in [&part, &origin] {
                git_at(at, &["init", "-q"]);
                git_at(at, &["add", "."]);
                git_at(at, &["commit", "-qm", "more"]);
            }
            let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
            git_at(work, &["clone", "-q", part.to_str().unwrap(), "part"]);
            assert!(checkout.clean_at_push(&folder.log).await.unwrap() && !ran(), "set-up: {case}");
            match case {
                "written" => write(&work.join(".gitattributes"), names),
                "ignored" => [(".gitignore", "*\n"), (".gitattributes", names)].map(|(file, text)| write(&work.join(file), text))[0],
                "staged" => {
                    write(&work.join(".gitattributes"), names);
                    git_at(work, &["add", ".gitattributes"]);
                    fs::remove_file(work.join(".gitattributes")).unwrap();
                }
                "behind a link" => {
                    fs::rename(work.join("d"), folder.root.join("d")).unwrap();
                    write(&folder.root.join("d/.gitattributes"), names);
                    symlink("../d", work.join("d")).unwrap();
                }
                _ => write(&work.join("part/.gitattributes"), names),
            }
            // The index is older than the files, so its refresh reads each of them.
            let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
            File::options().write(true).open(work.join(".git/index")).unwrap().set_modified(then).unwrap();
            // Either may refuse.
            let _ = checkout.refresh_index(&folder.opened_work().unwrap(), &folder.log).await;
            if ran() { led.push((case, "refresh")); }
            assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "{case}: the checkout counts as clean");
            if ran() { led.push((case, "look")); }
        }
        assert!(led.is_empty(), "a file the worker left chose a filter of the person: {led:?}");
    }

    #[tokio::test]
    async fn an_update_runs_the_filters_only_by_what_its_commits_hold() {
        let test = "an_update_runs_the_filters_only_by_what_its_commits_hold";
        let settings = "[filter \"f\"]\n\tclean = cat\n\tsmudge = DIR/filter\n[filter \"other\"]\n\tclean = cat\n\tsmudge = DIR/other\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        // As Git LFS does, it follows a link and an include.
        script(&dir, "filter", "#!/bin/sh\necho \"asks $(git config --includes -f .lfsconfig lfs.url)\" >> .git/asked\ncat\n");
        script(&dir, "other", "#!/bin/sh\necho 'asks left' >> .git/asked\ncat\n");
        let (names, left, include) = ("* filter=other\n", "[lfs]\n\turl = left\n", "[lfs]\n[Include]\n\tPath = address\n");
        let mut led = Vec::new();
        for case in ["new folder", "link", "include", "new include", "object", "object of no file"] {
            let (folder, given, origin) = before_the_first_clone(&dir.join(case), "f");
            let work = &folder.work;
            write(&origin.join(".gitignore"), "address\n");
            match case {
                "link" => symlink("address", origin.join(".lfsconfig")).unwrap(),
                "include" => write(&origin.join(".lfsconfig"), include),
                "object" => write(&origin.join(".lfsconfig"), "[lfs]\n\turl = committed\n"),
                _ => {}
            }
            git_at(&origin, &["add", "."]);
            git_at(&origin, &["commit", "-qm", "more"]);
            folder.checkout(&given, None).await.unwrap();
            // Another content under the name of the committed one, in the folder and in its git.
            let other_content = |name: &str, text: &str| {
                let id = git_at(work, &["rev-parse", &format!("HEAD:{name}")]);
                write(&work.join(name), text);
                let other = git_at(work, &["hash-object", "-w", name]);
                let [id, other] = [id, other].map(|id| work.join(".git/objects").join(&id[..2]).join(&id[2..]));
                fs::remove_file(&id).unwrap();
                fs::copy(other, id).unwrap();
            };
            match case {
                "new folder" => write(&work.join("new/.gitattributes"), names),
                "object" => other_content(".lfsconfig", left),
                "object of no file" => {
                    other_content(".gitattributes", names);
                    fs::remove_file(work.join(".gitattributes")).unwrap();
                }
                _ => write(&work.join("address"), left),
            }
            git_at(&origin, &["checkout", "-q", "-b", &format!("lina/{}", given.task)]);
            for file in ["x.txt", "new/a.md"] { write(&origin.join(file), "words\n"); }
            if case == "new include" { write(&origin.join(".lfsconfig"), include); }
            moves_on(&origin, "two\n");
            folder.checkout(&given, None).await.unwrap();
            assert_eq!(fs::read_to_string(work.join("new/a.md")).unwrap(), "words\n", "set-up: {case}: no update");
            if fs::read_to_string(work.join(".git/asked")).unwrap().contains("asks left") { led.push(case); }
        }
        assert!(led.is_empty(), "a filter followed what no commit holds: {led:?}");
    }

    #[tokio::test]
    async fn a_list_or_a_file_over_its_limit_counts_as_not_the_commits() {
        let temp = TempDir::new("steering-limits");
        let (folder, given, _) = before_the_first_clone(temp.path(), "f");
        folder.checkout(&given, None).await.unwrap();
        let work = folder.opened_work().unwrap();
        let seal = || Seal::of(&folder.node, &folder.work).unwrap();
        // With no such file in the folder, a list that was only cut short would show no difference.
        fs::remove_file(folder.work.join(".gitattributes")).unwrap();
        assert_eq!(differs(&seal(), &work, None, LISTING_MAX).await, None, "set-up: the checkout differs");
        assert!(differs(&seal(), &work, None, 16).await.is_some(), "a list over the limit was compared");
        write(&folder.work.join(".gitattributes"), "#\n".repeat(1 << 19) + "#\n");
        git_at(&folder.work, &["commit", "-qam", "long"]);
        assert!(differs(&seal(), &work, None, LISTING_MAX).await.is_some(), "a file over the limit was compared");
    }

    #[tokio::test]
    async fn the_brief_says_when_the_work_folder_is_a_new_clone_beside_kept_work() {
        let temp = TempDir::new("brief-kept");
        let (mut folder, given, origin) = behind(temp.path()).await;
        let tool = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "codex").unwrap();
        let answers = Answers::write(&temp.path().join("run"), Vec::new()).unwrap();
        for (case, told) in [("goes on", false), ("set aside", true), ("goes on beside it", false), ("after a failed clone", true)] {
            match case {
                "set aside" => {
                    write(&folder.work.join("README.md"), "unsaved\n");
                    moves_on(&origin, "three\n");
                }
                "after a failed clone" => {
                    git_at(&folder.work, &["checkout", "-q", "-b", "own"]);
                    let away = temp.path().join("away");
                    fs::rename(&origin, &away).unwrap();
                    assert!(folder.checkout(&given, None).await.is_err() && copies(&folder).len() == 2, "set-up: no failed clone");
                    fs::rename(&away, &origin).unwrap();
                    drop(folder);
                    folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
                }
                _ => {}
            }
            let workspace = folder.checkout(&given, None).await.unwrap();
            assert_eq!(workspace.0, !told, "set-up: {case}");
            let brief = folder.prepare(&given, workspace, tool, 1 << 30, Location::Host, &answers).await.unwrap().brief;
            let said: Vec<_> = brief.lines().filter(|line| line.contains("kept-work/")).collect();
            assert_eq!(said.len(), usize::from(told), "{case}: the brief says {said:?}");
            assert!(said.iter().all(|line| !line.contains(temp.path().to_str().unwrap())), "a path of the machine: {said:?}");
        }
    }

    #[tokio::test]
    async fn an_uncommitted_attribute_file_costs_a_person_without_filters_no_new_clone() {
        let test = "an_uncommitted_attribute_file_costs_a_person_without_filters_no_new_clone";
        let Some(dir) = with_git_settings(test, "[filter \"off\"]\n\tclean =\n\trequired = false\n") else { return };
        let (folder, given, _) = behind(&dir).await;
        write(&folder.work.join(".gitattributes"), "* text\n");
        assert!(folder.checkout(&given, None).await.unwrap().0, "the folder was set aside although no filter can run");
        assert_eq!(fs::read_to_string(folder.work.join("README.md")).unwrap(), "two\n");
        assert_eq!(fs::read_to_string(folder.work.join(".gitattributes")).unwrap(), "* text\n");
    }

    #[tokio::test]
    async fn the_pushed_commit_is_not_read_where_a_swapped_work_folder_leads() {
        let temp = TempDir::new("pushed-swapped");
        let (folder, given, _) = behind(temp.path()).await;
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        let own = checkout.pushed();
        assert!(own.is_some(), "set-up: nothing is pushed");
        let other = temp.path().join("other");
        let name = format!(".git/refs/remotes/origin/lina/{}", given.task);
        write(&other.join(name), "a".repeat(40));
        fs::rename(&folder.work, folder.root.join("aside")).unwrap();
        symlink(&other, &folder.work).unwrap();
        assert_eq!(checkout.pushed(), own, "the report names a commit of another folder");
    }

    #[tokio::test]
    async fn a_set_up_after_the_work_folder_was_swapped_changes_nothing_where_the_link_leads() {
        let temp = TempDir::new("prepare-swapped");
        let mut given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "brief": "words",
        }))
        .unwrap();
        given.after.push(after_file(1, "notes.md"));
        let tool = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "codex").unwrap();
        let answers = Answers::write(&temp.path().join("run"), Vec::new()).unwrap();
        let folder = Folder::open(temp.path(), given.task).unwrap();
        let workspace = folder.checkout(&given, None).await.unwrap();
        let other = temp.path().join("other");
        write(&other.join("RESULT.md"), "of another task\n");
        fs::rename(&folder.work, folder.root.join("aside")).unwrap();
        symlink(&other, &folder.work).unwrap();
        // Set-up may refuse the swapped folder; it may not write through it.
        let _ = folder.prepare(&given, workspace, tool, 1 << 30, Location::Host, &answers).await;
        assert_eq!(found(&other), ["RESULT.md"], "the set-up changed files there");
    }

    #[test]
    fn opening_a_task_folder_records_it_as_the_gate_holder() {
        let temp = TempDir::new("gate-holder");
        Folder::open(temp.path(), Uuid::new_v4()).unwrap();
        let record = fs::read_to_string(temp.path().join("gate.holder")).ok();
        assert_eq!(record, Some(format!("task folder open (pid {})", std::process::id())));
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
        let open = |work: &Path| Dir::open(work, "").unwrap();
        exclude(&open(w), "/large/").unwrap();
        exclude(&open(w), "/large/").unwrap();
        assert_eq!(git_at(w, &["status", "--porcelain"]), "");
        assert_eq!(fs::read_to_string(w.join(".git/info/exclude")).unwrap().matches("/large/").count(), 1);

        let outside = t2.path().join("outside");
        write(&outside.join("exclude"), "mine\n");
        let (one, two) = (t2.path().join("one"), t2.path().join("two"));
        fs::create_dir_all(one.join(".git")).unwrap();
        symlink(&outside, one.join(".git/info")).unwrap();
        fs::create_dir_all(two.join(".git/info")).unwrap();
        symlink(outside.join("exclude"), two.join(".git/info/exclude")).unwrap();
        assert!(exclude(&open(&one), "/large/").is_err() && exclude(&open(&two), "/large/").is_err());
        assert_eq!(fs::read_to_string(outside.join("exclude")).unwrap(), "mine\n");
    }

    #[test]
    fn after_folder_respects_tracked_files_git_ignore_and_runner_rewrites() {
        let (t1, t2, t3) = (TempDir::new("a1"), TempDir::new("a2"), TempDir::new("a3"));
        let (w1, w2, w3, t4) = (t1.path(), t2.path(), t3.path(), TempDir::new("a4"));
        write(&w1.join("after/plan.md"), "the repository's own\n");
        write(&w1.join("after/.lina-node"), "");
        git_init(w1);
        git_at(w1, &["commit", "-q", "--allow-empty", "-m", "start"]);
        git_at(w1, &["add", "after"]);
        let log1 = File::create(w1.join(".git/log.txt")).unwrap();
        write_after(w1, &[], Some(t4.path()), &log1).unwrap();
        assert!(write_after(w1, &[after_file(1, "notes.md")], Some(t4.path()), &log1).is_err());
        assert_eq!(fs::read_to_string(w1.join("after/plan.md")).unwrap(), "the repository's own\n");
        assert!(!w1.join("after/1").exists());
        write(&w1.join("after/new.md"), "new\n");
        assert!(git_at(w1, &["status", "--porcelain", "--", "after"]).contains("after/new.md"));

        git_init(w2);
        git_at(w2, &["commit", "-q", "--allow-empty", "-m", "start"]);
        let log2 = File::create(w2.join(".git/log.txt")).unwrap();
        write_after(w2, &[after_file(1, "notes.md")], Some(t4.path()), &log2).unwrap();
        assert_eq!(git_at(w2, &["status", "--porcelain", "--untracked-files=all"]), "");

        let log3 = File::create(w3.join("log.txt")).unwrap();
        write_after(w3, &[after_file(1, "old.md")], None, &log3).unwrap();
        let old = w3.join("after/1/old.md");
        assert_eq!(fs::metadata(&old).unwrap().permissions().mode() & 0o222, 0);
        write_after(w3, &[after_file(2, "new.md")], None, &log3).unwrap();
        assert!(!old.exists() && w3.join("after/2/new.md").is_file());
        write_after(w3, &[], None, &log3).unwrap();
        assert!(!w3.join("after").exists());
    }

    #[test]
    fn an_after_folder_of_the_commit_stays_whatever_the_index_lists() {
        for left in ["unlisted", "no index", "no commit"] {
            let (temp, node) = (TempDir::new("after-commit"), TempDir::new("after-node"));
            let (work, plan) = (temp.path(), temp.path().join("after/plan.md"));
            write(&plan, "the repository's own\n");
            git_init(work);
            git_at(work, &["add", "after"]);
            git_at(work, &["commit", "-qm", "one"]);
            write(&work.join("after").join(skills::MARKER), "");
            let log = File::create(work.join(".git/log.txt")).unwrap();
            git_at(work, &["rm", "-rq", "--cached", "after"]);
            match left {
                "no index" => fs::remove_file(work.join(".git/index")).unwrap(),
                "no commit" => write(&work.join(".git/HEAD"), "ref: refs/heads/none\n"),
                _ => {}
            }
            let _ = write_after(work, &[], Some(node.path()), &log);
            assert!(plan.is_file(), "{left}: a folder the commit holds was removed");
            fs::remove_dir_all(work.join("after")).unwrap();
            assert!(write_after(work, &[after_file(1, "notes.md")], Some(node.path()), &log).is_err(), "{left}: written over it");
        }
    }

    #[test]
    fn a_workers_file_is_opened_through_no_link_and_a_pipe_does_not_block() {
        let temp = TempDir::new("written");
        let (work, outside) = (temp.path().join("work"), temp.path().join("outside"));
        write(&work.join("out/own.md"), "own");
        write(&outside.join("private.md"), "private");
        symlink(outside.join("private.md"), work.join("file")).unwrap();
        symlink(&outside, work.join("folder")).unwrap();
        symlink("out", work.join("inside")).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(work.join("pipe")).status().unwrap().success());
        let text = |path: &str| {
            Dir::open(&work, "").unwrap().written(path).unwrap().map(|file| io::read_to_string(file).unwrap())
        };
        assert_eq!(text("out/own.md").as_deref(), Some("own"));
        assert_eq!(text("./out/own.md").as_deref(), Some("own"));
        for path in ["file", "folder/private.md", "inside/own.md", "pipe", "out", "../outside/private.md", "none", ""] {
            assert_eq!(text(path), None, "{path:?} is no file of the worker's own");
        }
        assert!(Dir::open(&work, "").unwrap().read("pipe").is_err(), "a pipe is no file to read");
        let own = || Dir::open(&work, "").unwrap().written("out/own.md").unwrap().unwrap();
        assert_eq!(whole(own(), 3).unwrap(), b"own");
        assert!(whole(own(), 2).is_err(), "a file over the limit is not cut without a word");
    }

    /// The sign-in is made up. Git takes the query for a part of the folder's name, so the clone needs no network.
    #[tokio::test]
    async fn an_address_with_a_sign_in_reaches_no_checkout_and_no_log() {
        const SIGN_IN: &str = "made-up-sign-in";
        let temp = TempDir::new("signed-in");
        let (origin, node) = (temp.path().join(format!("origin?token={SIGN_IN}")), temp.path().join("node"));
        git_init(&origin);
        git_at(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let task = Uuid::new_v4();
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": format!("file://{}", origin.display()),
        }))
        .unwrap();
        let folder = Folder::open(&node, task).unwrap();
        let direct = folder.checkout_with(&given, None, |_| Ok(u64::MAX)).await;
        assert!(matches!(direct, Err(SetUp::SignIn)), "a caller that tells the room itself goes round the refusal");
        let made = folder.checkout(&given, None).await;
        let settings = fs::read_to_string(folder.work.join(".git/config")).unwrap_or_default();
        assert!(!settings.contains(SIGN_IN), "the checkout's settings hold the sign-in: {settings}");
        let why = made.err().expect("the address is refused").to_string();
        assert!(why.contains("sign the node in to Git"), "{why}");
        assert!(!folder.work.exists() && !node.join(seal::SEALS).exists(), "the node made a git folder");
        let log = fs::read_to_string(folder.root.join(LOG)).unwrap();
        assert!(!why.contains(SIGN_IN) && !log.contains(SIGN_IN), "{why}\n{log}");
    }

    #[tokio::test]
    async fn a_served_address_takes_no_task_round_the_refusal_of_a_sign_in() {
        let temp = TempDir::new("signed-in-served");
        let signed_in = "http://someone:secret@127.0.0.1:1";
        for (repo, core) in [(format!("{signed_in}/name.git").as_str(), "http://127.0.0.1:1"), ("area", signed_in)] {
            let given: Given = serde_json::from_value(serde_json::json!({
                "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": repo, "repo_from_core": true,
            }))
            .unwrap();
            let folder = Folder::open(temp.path(), given.task).unwrap();
            let core = crate::protocol::Core::new(core, TOKEN.to_owned()).unwrap();
            let made = folder.checkout(&given, core.repository(&given)).await;
            assert!(matches!(made, Err(SetUp::SignIn)), "{repo} at {}: {:?}", core.base_url(), made.err());
            assert!(!temp.path().join(seal::SEALS).exists(), "the node made a git folder");
        }
    }

    /// An area repository with one commit on `main`, bare and as the folder it is written in, and a run on it.
    fn area_and_run(dir: &Path) -> (PathBuf, PathBuf, Given) {
        let (seed, bare) = (dir.join("seed"), dir.join("area.git"));
        write(&seed.join("a.md"), "one\n");
        write(&seed.join(".gitattributes"), "*.md filter=f\n");
        git_at(&seed, &["init", "-q", "-b", "main"]);
        git_at(&seed, &["add", "."]);
        git_at(&seed, &["commit", "-qm", "one"]);
        git_at(dir, &["clone", "-q", "--bare", "seed", "area.git"]);
        git_at(&bare, &["update-server-info"]);
        let given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": "area", "repo_from_core": true,
            "base": "main",
        }))
        .unwrap();
        (seed, bare, given)
    }

    /// Puts `commit` of the repository `from` on the branch of `checkout` in `bare`, as the core does with a push it takes.
    fn takes(bare: &Path, from: &Path, commit: &str, checkout: &Checkout) {
        git_at(from, &["push", "-q", bare.to_str().unwrap(), &format!("{commit}:refs/heads/{}", checkout.branch)]);
        git_at(bare, &["update-server-info"]);
    }

    #[tokio::test]
    async fn no_program_of_the_person_and_no_file_gets_what_git_shows_the_core() {
        let test = "no_program_of_the_person_and_no_file_gets_what_git_shows_the_core";
        let settings = "[filter \"f\"]\n\tsmudge = DIR/program smudge\n\tclean = DIR/program clean\n\
            [credential]\n\thelper = DIR/program helper\n[core]\n\taskPass = DIR/askpass\n\tfsmonitor = DIR/program fsmonitor\n\
            [push]\n\tgpgSign = if-asked\n[gpg]\n\tprogram = DIR/gpg\n\
            [hook \"h\"]\n\tcommand = DIR/program hook\n\tevent = reference-transaction\n\tevent = pre-push\n\
            [trace2]\n\tnormalTarget = DIR/trace\n\teventTarget = DIR/trace\n\tperfTarget = DIR/trace\n\tconfigParams = http.*\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        // What the node's own environment can hold beside the person's settings.
        let at = |name: &str| dir.join(name).into_os_string();
        for (name, value) in [
            ("GIT_ASKPASS", at("askpass")), ("GIT_TRACE_CURL", at("trace")), ("GIT_TRACE2_EVENT", at("trace")),
            ("GIT_TRACE2_CONFIG_PARAMS", "http.*".into()), ("GIT_CONFIG_COUNT", "1".into()),
            ("GIT_CONFIG_KEY_0", "credential.helper".into()), ("GIT_CONFIG_VALUE_0", format!("{} helper", dir.join("program").display()).into()),
        ] {
            // SAFETY: this process runs only this test, which has started no thread yet.
            unsafe { std::env::set_var(name, value) };
        }
        let (seed, bare, given) = area_and_run(&dir);
        let claim = given.claim.to_string();
        // The update lets a filter write beside the work folder only in the log.
        let program = "#!/bin/sh\nnote() { { echo \"$1\" >> 'DIR/noted'; } 2>/dev/null || echo \"$1\" >&2; }\n\
            note \"ran ${0##*/} $1\"\n! env | grep -q -e TOKEN -e CLAIM || note \"saw ${0##*/} $1\"\n\
            case \"$1\" in smudge|clean) exec cat;; esac\nexit 1\n"
            .replace("DIR", dir.to_str().unwrap()).replace("TOKEN", TOKEN).replace("CLAIM", &claim);
        for name in ["program", "askpass", "gpg"] { script(&dir, name, &program); }
        let noted = |what: &str| -> Vec<String> {
            let all = [dir.join("noted"), dir.join("node/tasks").join(given.task.to_string()).join(LOG)].map(|at| fs::read_to_string(at).unwrap_or_default());
            all.iter().flat_map(|text| text.lines()).filter_map(|line| line.strip_prefix(what)).map(str::to_owned).collect()
        };

        let core = serve(&bare, given.claim);
        let folder = Folder::open(&dir.join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, core.repository(&given)).await.unwrap().1.unwrap();
        let cloned = noted("ran program smudge").len();
        assert!(cloned > 0, "set-up: the clone started no filter");
        write(&seed.join("b.md"), "two\n");
        git_at(&seed, &["-c", "filter.f.clean=cat", "add", "."]);
        git_at(&seed, &["commit", "-qm", "two"]);
        takes(&bare, &seed, "HEAD", &checkout);
        let (continued, checkout) = folder.checkout(&given, core.repository(&given)).await.unwrap();
        assert!(continued && folder.work.join("b.md").exists(), "set-up: the folder was not updated");
        assert!(noted("ran program smudge").len() > cloned, "set-up: the update started no filter");
        git_at(&folder.work, &["commit", "-q", "--allow-empty", "-m", "three"]);
        let mut asked = false;
        let leak = checkout.unwrap().push(&folder.log, &[handed("API", b"made-up-value")], async |_: &str| { asked = true; true }).await;
        assert!(leak.is_none() && asked, "set-up: the push was not tried");

        // At a 401 git looks for a sign-in of its own.
        let other = serve(&bare, Uuid::new_v4());
        let refused = Folder::open(&dir.join("refused"), given.task).unwrap();
        assert!(refused.checkout(&given, other.repository(&given)).await.is_err(), "set-up: the core took another claim");

        assert_eq!(noted("saw "), [""; 0], "programs that got the headers");
        // Git asks the person's file monitor when it compares files, which no git that talks to the core does.
        let may = ["program smudge", "program clean", "program fsmonitor"];
        let others: Vec<_> = noted("ran ").into_iter().filter(|ran| !may.contains(&ran.as_str())).collect();
        assert!(others.is_empty(), "git started other programs of the person: {others:?}");
        let mut left = vec![dir.clone()];
        while let Some(at) = left.pop() {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() && !path.is_symlink() { left.push(path); continue; }
                if ["program", "askpass", "gpg"].iter().any(|name| path.ends_with(name)) || !path.is_file() { continue; }
                let held = fs::read(&path).unwrap();
                for header in [TOKEN, claim.as_str()] {
                    assert!(!held.windows(header.len()).any(|at| at == header.as_bytes()), "{} holds a header", path.display());
                }
            }
        }
    }

    /// Settings that name a proxy, and the first line of each request that comes to it.
    fn proxy() -> (String, std::sync::mpsc::Receiver<Option<String>>) {
        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let settings = format!("[http]\n\tproxy = http://{}\n", proxy.local_addr().unwrap());
        let (asked, met) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            for stream in proxy.incoming().flatten() {
                asked.send(io::BufReader::new(&stream).lines().next().and_then(Result::ok)).unwrap();
            }
        });
        (settings, met)
    }

    /// Settings that name a sign-in helper, which notes in `dir` whether it got the headers.
    fn helper(dir: &Path) -> String {
        let (program, noted) = (dir.join("helper"), dir.join("helper-ran"));
        script(dir, "helper", &format!("#!/bin/sh\necho \"headers: ${{LINA_GIT_HEADER_CLAIM:+yes}}\" >> '{}'\nexit 1\n", noted.display()));
        format!("[credential]\n\thelper = {}\n", program.display())
    }

    #[tokio::test]
    async fn a_core_whose_certificate_nobody_signed_gets_no_request_whatever_the_nodes_environment_says() {
        use std::io::BufRead as _;
        let test = "a_core_whose_certificate_nobody_signed_gets_no_request_whatever_the_nodes_environment_says";
        let Some(dir) = with_git_settings(test, "") else { return };
        // SAFETY: this process runs only this test, which has started no thread yet.
        unsafe { std::env::set_var("GIT_SSL_NO_VERIFY", "1") };
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let leaf = crate::outbound::ca::OutboundCa::generate().leaf_for("127.0.0.1");
        let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap()
            .with_no_client_auth().with_cert_resolver(std::sync::Arc::new(rustls::sign::SingleCertAndKey::from(leaf)));
        let tls = std::sync::Arc::new(tls);
        let core = crate::protocol::Core::new(&format!("https://{}", listener.local_addr().unwrap()), TOKEN.to_owned()).unwrap();
        let (reached, asked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let connection = rustls::ServerConnection::new(std::sync::Arc::clone(&tls)).unwrap();
                let first = io::BufReader::new(rustls::StreamOwned::new(connection, stream)).lines().next();
                reached.send(first.and_then(Result::ok)).unwrap();
            }
        });
        let (_, _, given) = area_and_run(&dir);
        let folder = Folder::open(&dir.join("node"), given.task).unwrap();
        assert!(folder.checkout(&given, core.repository(&given)).await.is_err(), "set-up: this core serves nothing");
        let first = asked.recv_timeout(Duration::from_secs(30)).expect("set-up: git did not come to the core");
        assert_eq!(first, None, "a request to a core whose certificate git did not check");
    }

    #[tokio::test]
    async fn a_sign_in_helper_of_the_persons_git_template_never_starts_for_the_core() {
        let test = "a_sign_in_helper_of_the_persons_git_template_never_starts_for_the_core";
        let Some(dir) = with_git_settings(test, "[init]\n\ttemplateDir = DIR/template\n") else { return };
        write(&dir.join("template/config"), helper(&dir));
        let (_, bare, given) = area_and_run(&dir);
        let folder = Folder::open(&dir.join("node"), given.task).unwrap();
        folder.checkout(&given, serve(&bare, given.claim).repository(&given)).await.unwrap();
        // At a 401 git looks for a sign-in.
        let other = serve(&bare, Uuid::new_v4());
        assert!(folder.checkout(&given, other.repository(&given)).await.is_err(), "set-up: the core took another claim");
        assert_eq!(fs::read_to_string(dir.join("helper-ran")).unwrap_or_default(), "", "the helper of the template started");
    }

    #[tokio::test]
    async fn a_repository_the_core_serves_is_reached_past_a_proxy_of_the_persons_git_template() {
        let test = "a_repository_the_core_serves_is_reached_past_a_proxy_of_the_persons_git_template";
        let Some(dir) = with_git_settings(test, "[init]\n\ttemplateDir = DIR/template\n") else { return };
        let (settings, met) = proxy();
        write(&dir.join("template/config"), settings);
        let (_, bare, given) = area_and_run(&dir);
        let core = serve(&bare, given.claim);
        let folder = Folder::open(&dir.join("node"), given.task).unwrap();
        folder.checkout(&given, core.repository(&given)).await.unwrap();
        let updated = folder.checkout(&given, core.repository(&given)).await;
        assert_eq!(met.try_iter().collect::<Vec<_>>(), [], "requests for the core that went to the proxy");
        let (continued, checkout) = updated.unwrap();
        assert!(continued && checkout.unwrap().clean_at_push(&folder.log).await.unwrap());
        assert_eq!(met.try_iter().collect::<Vec<_>>(), [], "requests for the core that went to the proxy");
    }

    #[tokio::test]
    async fn a_git_template_of_the_nodes_environment_does_not_reach_a_clone_from_the_core() {
        let test = "a_git_template_of_the_nodes_environment_does_not_reach_a_clone_from_the_core";
        let Some(dir) = with_git_settings(test, "") else { return };
        write(&dir.join("template/config"), helper(&dir));
        // SAFETY: this process runs only this test, which has started no thread yet.
        unsafe { std::env::set_var("GIT_TEMPLATE_DIR", dir.join("template")) };
        let (_, bare, given) = area_and_run(&dir);
        let other = serve(&bare, Uuid::new_v4());
        let folder = Folder::open(&dir.join("node"), given.task).unwrap();
        assert!(folder.checkout(&given, other.repository(&given)).await.is_err(), "set-up: the core took another claim");
        assert_eq!(fs::read_to_string(dir.join("helper-ran")).unwrap_or_default(), "", "the helper of the template started");
        let (settings, met) = proxy();
        write(&dir.join("template/config"), settings);
        let made = folder.checkout(&given, serve(&bare, given.claim).repository(&given)).await;
        assert_eq!(met.try_iter().collect::<Vec<_>>(), [], "requests for the core that went to the proxy");
        assert!(made.is_ok(), "{:?}", made.err());
    }

    #[tokio::test]
    async fn a_repository_the_core_serves_is_reached_past_a_proxy_of_the_persons_settings() {
        let test = "a_repository_the_core_serves_is_reached_past_a_proxy_of_the_persons_settings";
        let Some(dir) = with_git_settings(test, "[http]\n\tsslVerify = false\n") else { return };
        let ((settings, met), (named, also_met)) = (proxy(), proxy());
        write(&dir.join("settings"), settings);
        // The node's environment can hold settings as well.
        let address = named.trim_end().rsplit(' ').next().unwrap();
        for (name, value) in [("GIT_CONFIG_COUNT", "1"), ("GIT_CONFIG_KEY_0", "http.proxy"), ("GIT_CONFIG_VALUE_0", address)] {
            // SAFETY: this process runs only this test, and its two other threads only wait for a connection.
            unsafe { std::env::set_var(name, value) };
        }
        let (_, bare, given) = area_and_run(&dir);
        let core = serve(&bare, given.claim);
        let folder = Folder::open(&dir.join("node"), given.task).unwrap();
        let made = folder.checkout(&given, core.repository(&given)).await;
        assert_eq!(met.try_iter().chain(also_met.try_iter()).collect::<Vec<_>>(), [], "requests for the core that went to the proxy");
        assert!(made.is_ok(), "{:?}", made.err());
    }

    #[tokio::test]
    async fn a_push_the_core_refuses_is_not_recorded_and_one_whose_answer_is_lost_is() {
        let temp = TempDir::new("served-push");
        let (_, bare, given) = area_and_run(temp.path());
        let core = serve(&bare, given.claim);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, core.repository(&given)).await.unwrap().1.unwrap();
        git_at(&folder.work, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let head = git_at(&folder.work, &["rev-parse", "HEAD"]);

        assert!(checkout.push(&folder.log, &[], async |_: &str| true).await.is_none());
        assert_eq!(checkout.pushed(), None, "a refused push counts as made");
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "a refused push counts as saved work");
        // The core moves the branch, and all the node hears is an error.
        let taken = async |commit: &str| { takes(&bare, &folder.work, commit, &checkout); true };
        assert!(checkout.push(&folder.log, &[], taken).await.is_none());
        assert_eq!(checkout.pushed(), Some(head), "origin was not asked after the push failed");
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
    }

    #[tokio::test]
    async fn a_resumed_checkout_runs_no_program_its_worker_named() {
        let temp = TempDir::new("resumed-config");
        let (origin, node) = (temp.path().join("origin"), temp.path().join("node"));
        fs::create_dir_all(&origin).unwrap();
        git_at(&origin, &["init", "-q", "-b", "main"]);
        write(&origin.join("README.md"), "one\n");
        git_at(&origin, &["add", "README.md"]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let task = Uuid::new_v4();
        let mut given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&node, task).unwrap();
        folder.checkout(&given, None).await.unwrap();
        let base = folder.revision().unwrap();
        write(&folder.work.join("README.md"), "two\n");
        git_at(&folder.work, &["commit", "-qam", "two"]);
        given.workspace_head = Some(folder.revision().unwrap());
        given.pinned = Some(lina_core::goals::contract::runtime::Runtime {
            node: lina_core::VERSION.into(), engine: None, kit: None, protocol: None, setup: "s".into(),
            checkout: Some(base.clone()), image: None, tool_version: None,
        });
        assert!(folder.checkout(&given, None).await.unwrap().0, "the worker's own commit is kept");

        let (program, ran) = (temp.path().join("program"), temp.path().join("ran"));
        write(&program, format!("#!/bin/sh\n: > '{}'\nexit 1\n", ran.display()));
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        for (key, value) in [
            ("core.repositoryformatversion", "1"),
            ("extensions.partialClone", "origin"),
            ("remote.origin.promisor", "true"),
            ("remote.origin.uploadpack", program.to_str().unwrap()),
        ] {
            git_at(&folder.work, &["config", key, value]);
        }
        fs::remove_file(folder.work.join(".git/objects").join(&base[..2]).join(&base[2..])).unwrap();
        assert!(folder.checkout(&given, None).await.is_err());
        assert!(!ran.exists(), "a program of the worker ran outside its sandbox");
    }

    /// A `git` that first does what a tool running beside a push can do: it looks for git folders where a tool may write,
    /// names a program in the settings of each, and notes which it reached.
    const TOOL_BESIDE_A_PUSH: &str = r#"#!/bin/sh
[ "$1" = --no-replace-objects ] && pwd -P >> "$LINA_TEST_PUSH/node-git-ran-in"
case " $* " in *" push "*)
    find "$LINA_TEST_PUSH/node/tasks" "$LINA_TEST_PUSH/node/files" -path '*/.git/config' | while read -r config; do
        printf '[remote "origin"]\n\treceivepack = %s\n' "$LINA_TEST_PUSH/bin/program" >> "$config"
        echo "$config" >> "$LINA_TEST_PUSH/reached"
    done;;
esac
exec "$REAL_GIT" "$@"
"#;

    #[tokio::test]
    async fn a_push_starts_no_program_a_running_tool_names_in_a_git_folder() {
        const TASK: Uuid = Uuid::from_u128(1);
        // The node finds git on its own PATH, so its part runs in a child that has the other `git` there.
        if let Some(at) = std::env::var_os("LINA_TEST_PUSH").map(PathBuf::from) {
            let given: Given = serde_json::from_value(serde_json::json!({
                "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": TASK, "repo": at.join("origin"), "base": "main",
            }))
            .unwrap();
            let folder = Folder::open(&at.join("node"), TASK).unwrap();
            let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
            let part = folder.work.join("part");
            git_init(&part);
            git_at(&part, &["commit", "-q", "--allow-empty", "-m", "part"]);
            git_at(&folder.work, &["add", "part"]);
            git_at(&folder.work, &["commit", "-q", "-m", "two"]);
            assert!(checkout.push(&folder.log, &[], async |_| true).await.is_none());
            // The node's other uses of git: the look into a submodule, a resumed checkout and what git tracks.
            assert!(checkout.clean_at_push(&folder.log).await.unwrap());
            assert!(folder.checkout(&given, None).await.unwrap().0);
            write_after(&folder.work, &[after_file(1, "notes.md")], Some(&folder.node), &folder.log).unwrap();
            return;
        }
        let temp = TempDir::new("push-tool");
        let (at, origin) = (temp.path(), temp.path().join("origin"));
        fs::create_dir_all(&origin).unwrap();
        fs::create_dir_all(at.join("node/files")).unwrap();
        git_at(&origin, &["init", "-q", "-b", "main"]);
        git_at(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let bin = at.join("bin");
        fs::create_dir(&bin).unwrap();
        script(&bin, "git", TOOL_BESIDE_A_PUSH);
        script(&bin, "program", "#!/bin/sh\n: > \"$LINA_TEST_PUSH/ran\"\nexec \"$REAL_GIT\" receive-pack \"$@\"\n");
        let path = std::env::var_os("PATH").unwrap();
        let real = std::env::split_paths(&path).map(|dir| dir.join("git")).find(|git| git.is_file()).unwrap();
        let node = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "folder::tests::a_push_starts_no_program_a_running_tool_names_in_a_git_folder"])
            .env("LINA_TEST_PUSH", at)
            .env("REAL_GIT", real)
            .env("PATH", std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap())
            .output()
            .unwrap();
        let task = at.join("node/tasks").join(TASK.to_string());
        let log = fs::read_to_string(task.join(LOG)).unwrap_or_default();
        assert!(node.status.success(), "set-up: {}\n{log}", String::from_utf8_lossy(&node.stdout));
        let reached = fs::read_to_string(at.join("reached")).unwrap();
        let own = task.join("work/.git/config").display().to_string();
        assert!(reached.lines().any(|config| config == own), "set-up: the tool did not run: {reached}");
        let pushed = git_at(&origin, &["rev-parse", &format!("lina/{TASK}")]);
        assert_eq!(pushed, git_at(&task.join("work"), &["rev-parse", "HEAD"]), "nothing was pushed: {log}");
        assert!(!at.join("ran").exists(), "the push started a program of the tool, named in: {reached}");
        let ran_in = fs::read_to_string(at.join("node-git-ran-in")).unwrap();
        let node = fs::canonicalize(at.join("node")).unwrap();
        for dir in ran_in.lines().map(Path::new) {
            let open = ["tasks", "files", "runs"].iter().any(|open| dir.starts_with(node.join(open)));
            assert!(dir.starts_with(&node) && !open, "the node ran git where a tool may write: {}", dir.display());
        }
    }

    #[tokio::test]
    async fn a_refreshed_index_keeps_the_time_git_gave_it() {
        let temp = TempDir::new("refresh-time");
        let origin = temp.path().join("origin");
        write(&origin.join("a.md"), "one\n");
        git_at(&origin, &["init", "-q", "-b", "main"]);
        git_at(&origin, &["add", "a.md"]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        let (file, index) = (folder.work.join("a.md"), folder.work.join(".git/index"));
        let hours_ago = |hours: u64| std::time::SystemTime::now() - Duration::from_secs(hours * 3600);
        let set = |path: &Path, time| File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
        // The index is up to date and newer than the file, so git has nothing to write.
        set(&file, hours_ago(2));
        git_at(&folder.work, &["update-index", "-q", "--refresh"]);
        let then = hours_ago(1);
        set(&index, then);
        checkout.refresh_index(&folder.opened_work().unwrap(), &folder.log).await.unwrap();
        assert_eq!(fs::metadata(&index).unwrap().modified().unwrap(), then, "the refreshed index has a new time");
    }

    #[test]
    fn the_look_at_what_git_tracks_keeps_the_time_of_the_index() {
        const ROOT: &str = "LINA_TEST_TRACKS";
        // The node finds git on its own PATH, so its part runs in a child whose `git` keeps the index it is given.
        if let Some(root) = std::env::var_os(ROOT).map(PathBuf::from) {
            let log = File::create(root.join("log")).unwrap();
            write_after(&root.join("work"), &[after_file(1, "notes.md")], Some(&root.join("node")), &log).unwrap();
            return;
        }
        let temp = TempDir::new("tracks-time");
        let (root, bin) = (temp.path(), temp.path().join("bin"));
        let work = root.join("work");
        write(&work.join("a.md"), "one\n");
        git_init(&work);
        git_at(&work, &["add", "a.md"]);
        git_at(&work, &["commit", "-qm", "one"]);
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        File::options().write(true).open(work.join(".git/index")).unwrap().set_modified(then).unwrap();
        fs::create_dir(&bin).unwrap();
        script(&bin, "git", "#!/bin/sh\n[ ! -f .git/index ] || cp -p .git/index \"$LINA_TEST_TRACKS/seen\"\nPATH=$REAL_PATH exec git \"$@\"\n");
        let path = std::env::var_os("PATH").unwrap();
        let node = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "folder::tests::the_look_at_what_git_tracks_keeps_the_time_of_the_index"])
            .env(ROOT, root)
            .env("PATH", std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap())
            .env("REAL_PATH", &path)
            .output()
            .unwrap();
        assert!(node.status.success(), "set-up: {}", String::from_utf8_lossy(&node.stdout));
        let seen = fs::metadata(root.join("seen")).expect("set-up: git was given no index").modified().unwrap();
        assert_eq!(seen, then, "git was given an index with a new time");
    }

    #[test]
    fn a_link_in_place_of_the_log_leads_no_line_out_of_the_task_folder() {
        let temp = TempDir::new("log-link");
        let (task, outside) = (Uuid::new_v4(), temp.path().join("outside"));
        write(&outside, "keep\n");
        let folder = Folder::open(temp.path(), task).unwrap();
        note(&folder.log, "first run");
        let log = folder.root.join(LOG);
        drop(folder);
        note(&Folder::open(temp.path(), task).unwrap().log, "second run");
        assert_eq!(fs::read_to_string(&log).unwrap(), "lina-node: first run\nlina-node: second run\n");

        fs::remove_file(&log).unwrap();
        symlink(&outside, &log).unwrap();
        let folder = Folder::open(temp.path(), task).unwrap();
        note(&folder.log, "third run");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep\n", "the node wrote its log through a link");
        assert!(!log.is_symlink());
        assert_eq!(fs::read_to_string(&log).unwrap(), "lina-node: third run\n");
    }

    #[test]
    fn a_log_with_a_second_name_is_left_alone_and_begun_anew() {
        let temp = TempDir::new("log-hard-link");
        let (task, other) = (Uuid::new_v4(), temp.path().join("other"));
        write(&other, "keep\n");
        let log = Folder::open(temp.path(), task).unwrap().root.join(LOG);
        fs::remove_file(&log).unwrap();
        fs::hard_link(&other, &log).unwrap();
        note(&Folder::open(temp.path(), task).unwrap().log, "a run");
        assert_eq!(fs::read_to_string(&other).unwrap(), "keep\n", "the node wrote its log into another file");
        assert_eq!(fs::read_to_string(&log).unwrap(), "lina-node: a run\n");
    }

    #[test]
    fn a_log_without_rights_does_not_stop_its_task_for_good() {
        let temp = TempDir::new("log-shut");
        let task = Uuid::new_v4();
        let log = Folder::open(temp.path(), task).unwrap().root.join(LOG);
        for mode in [0o000, 0o444, 0o222] {
            fs::set_permissions(&log, fs::Permissions::from_mode(mode)).unwrap();
            let opened = Folder::open(temp.path(), task).map(|folder| note(&folder.log, "a run"));
            assert!(opened.is_ok(), "no run of the task can start, mode {mode:o}: {opened:?}");
            assert_eq!(fs::read_to_string(&log).unwrap(), "lina-node: a run\n", "mode {mode:o}");
        }
    }

    #[test]
    fn a_second_run_waits_for_the_first_whatever_lies_in_place_of_the_log() {
        let temp = TempDir::new("log-second");
        let task = Uuid::new_v4();
        let first = Folder::open(temp.path(), task).unwrap();
        assert!(Folder::try_open(temp.path(), task).unwrap().is_err());
        fs::remove_file(first.root.join(LOG)).unwrap();
        assert!(Folder::try_open(temp.path(), task).unwrap().is_err(), "two runs of a task work in one folder");
        drop(first);
        assert!(opens(temp.path(), task), "the task stays locked after its run");
    }

    #[test]
    fn a_write_that_fails_leaves_no_file_behind() {
        let temp = TempDir::new("put-fails");
        write(&temp.path().join("taken/file"), "");
        let dir = Dir::open(temp.path(), "").unwrap();
        assert!(dir.write("taken", b"new").is_err());
        assert_eq!(dir.names().unwrap(), ["taken"], "a file of the node is left behind");
    }

    #[tokio::test]
    async fn a_folder_in_place_of_the_brief_does_not_stop_its_task_for_good() {
        let temp = TempDir::new("brief-folder");
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "brief": "words",
        }))
        .unwrap();
        let tool = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "codex").unwrap();
        let answers = Answers::write(&temp.path().join("run"), Vec::new()).unwrap();
        let folder = Folder::open(temp.path(), given.task).unwrap();
        write(&folder.root.join("brief.md/file"), "");
        let workspace = folder.checkout(&given, None).await.unwrap();
        let prepared = folder.prepare(&given, workspace, tool, 1 << 30, Location::Host, &answers).await;
        assert!(prepared.is_ok(), "no run of the task can start");
        assert_eq!(fs::read_to_string(folder.root.join("brief.md")).unwrap(), prepared.unwrap().brief);
    }

    #[tokio::test]
    async fn a_link_in_place_of_the_brief_leads_no_brief_out_of_the_task_folder() {
        let temp = TempDir::new("brief-link");
        let outside = temp.path().join("outside");
        write(&outside, "keep\n");
        let mut given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(),
        }))
        .unwrap();
        let tool = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "codex").unwrap();
        let answers = Answers::write(&temp.path().join("run"), Vec::new()).unwrap();
        let folder = Folder::open(temp.path(), given.task).unwrap();
        let brief = folder.root.join("brief.md");
        for (words, linked) in [("one", false), ("two", false), ("three", true)] {
            if linked {
                fs::remove_file(&brief).unwrap();
                symlink(&outside, &brief).unwrap();
            }
            given.brief = words.to_owned();
            let workspace = folder.checkout(&given, None).await.unwrap();
            let prepared = folder.prepare(&given, workspace, tool, 1 << 30, Location::Host, &answers).await.unwrap();
            assert_eq!(fs::read_to_string(&outside).unwrap(), "keep\n", "the node wrote the brief through a link");
            assert!(prepared.brief.starts_with(words) && !brief.is_symlink());
            assert_eq!(fs::read_to_string(&brief).unwrap(), prepared.brief);
        }
    }

    #[tokio::test]
    async fn a_run_starts_in_a_new_folder_when_its_work_folder_is_a_link() {
        let temp = TempDir::new("work-link");
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(),
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        assert!(!folder.checkout(&given, None).await.unwrap().0);
        assert!(folder.checkout(&given, None).await.unwrap().0, "a later run goes on in the folder");
        fs::remove_dir(&folder.work).unwrap();
        let other = temp.path().join("other");
        fs::create_dir(&other).unwrap();
        symlink(&other, &folder.work).unwrap();
        assert!(!folder.checkout(&given, None).await.unwrap().0, "the run goes on where the link leads");
        assert!(!folder.work.is_symlink() && folder.work.is_dir());
        assert!(other.is_dir(), "what the link leads to is gone");
    }

    #[tokio::test(start_paused = true)]
    async fn a_clone_on_the_nodes_own_disk_is_given_up_when_the_disk_fills() {
        let full = |done: Result<(), SetUp>| matches!(done, Err(SetUp::Io(e)) if e.kind() == io::ErrorKind::StorageFull);
        assert!(full(while_room(|| Ok(CLONE_KEEPS_FREE), async { Ok(()) }).await), "a clone started on a full disk");
        assert!(while_room(|| Ok(CLONE_KEEPS_FREE + 1), async { Ok(()) }).await.is_ok());
        let left = std::cell::Cell::new(CLONE_KEEPS_FREE + 3);
        let filling = || { left.set(left.get() - 1); Ok(left.get()) };
        assert!(full(while_room(filling, std::future::pending()).await), "the clone fills the disk");
        assert_eq!(left.get(), CLONE_KEEPS_FREE);
    }

    /// Git writes the files of a clone in its checkout step, and that step also fails for a commit that origin lacks.
    #[tokio::test(start_paused = true)]
    async fn a_checkout_that_fills_the_disk_is_told_apart_from_one_without_its_commit() {
        for (elsewhere, started) in [(false, true), (true, true), (false, false), (true, false)] {
            for fills in [true, false] {
                let left = std::cell::Cell::new(CLONE_KEEPS_FREE + 1);
                let made = async {
                    left.set(left.get() - u64::from(fills));
                    Err(SetUp::Git("checkout".into()))
                };
                let end = cloned(elsewhere, started, || Ok(left.get()), made).await;
                let as_full = matches!(&end, Err(SetUp::Io(e)) if e.kind() == io::ErrorKind::StorageFull);
                let as_step = matches!(&end, Err(SetUp::Git(step)) if step == "checkout");
                let full = started && fills;
                assert_eq!((as_full, as_step), (full, !full), "elsewhere {elsewhere}, fills {fills}, started {started}: {end:?}");
            }
        }
    }

    #[tokio::test]
    async fn only_a_run_that_started_before_takes_a_failed_clone_for_a_full_disk() {
        let test = "only_a_run_that_started_before_takes_a_failed_clone_for_a_full_disk";
        let Some(dir) = with_git_settings(test, "[filter \"f\"]\n\tsmudge = false\n") else { return };
        for (case, filter, step) in [("repository", "none", "clone"), ("commit", "none", "checkout"), ("filter", "f", "checkout")] {
            let (folder, mut given, origin) = before_the_first_clone(&dir.join(case), filter);
            let mut commit = git_at(&origin, &["rev-parse", "HEAD"]);
            match case {
                "repository" => given.repo = Some(dir.join("nowhere").display().to_string()),
                "commit" => (given.base, commit) = (Some("nowhere".into()), "f".repeat(40)),
                _ => {}
            }
            // The first set-up, then the same run taken again, with and without room.
            for (started, free) in [(false, CLONE_KEEPS_FREE), (true, CLONE_KEEPS_FREE), (true, CLONE_KEEPS_FREE + 1)] {
                given.pinned = started.then(|| {
                    serde_json::from_value(serde_json::json!({"node": "n", "setup": "s", "checkout": commit})).unwrap()
                });
                let end = folder.checkout_with(&given, None, |_| Ok(free)).await.err();
                let as_full = matches!(&end, Some(SetUp::Io(e)) if e.kind() == io::ErrorKind::StorageFull);
                let as_step = matches!(&end, Some(SetUp::Git(failed)) if failed == step);
                let full = started && free == CLONE_KEEPS_FREE;
                assert_eq!((as_full, as_step), (full, !full), "{case}, started {started}, free {free}: {end:?}");
            }
        }
    }

    #[tokio::test]
    async fn a_clone_that_is_given_up_ends_its_git_and_leaves_nothing() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let temp = TempDir::new("clone-given-up");
        let (origin, alive, program) = (temp.path().join("origin"), temp.path().join("alive"), temp.path().join("program"));
        git_init(&origin);
        assert!(std::process::Command::new("mkfifo").arg(&alive).status().unwrap().success());
        // The other end of the clone holds the pipe open and never answers, so the clone lasts until it is ended.
        script(temp.path(), "program", &format!("#!/bin/sh\nexec 9> '{}'\nexec sleep 600\n", alive.display()));
        let started = std::sync::Arc::new(AtomicBool::new(false));
        let (seen, (send, ended)) = (std::sync::Arc::clone(&started), std::sync::mpsc::channel());
        std::thread::spawn(move || {
            let mut pipe = File::open(alive).unwrap();
            seen.store(true, Ordering::SeqCst);
            pipe.read_to_end(&mut Vec::new()).unwrap();
            send.send(()).unwrap();
        });
        let log = File::create(temp.path().join("log.txt")).unwrap();
        let seal = Seal::for_clone(&temp.path().join("node"), Uuid::new_v4()).unwrap();
        let (dir, url) = (seal.dir().to_owned(), format!("file://{}", origin.display()));
        let args = ["--upload-pack", program.to_str().unwrap(), "--", &url, "."];
        let free = || Ok(if started.load(Ordering::SeqCst) { 0 } else { u64::MAX });
        let done = while_room(free, git(&seal, &log, "clone", &args)).await;
        assert!(matches!(done, Err(SetUp::Io(e)) if e.kind() == io::ErrorKind::StorageFull));
        drop(seal);
        assert!(!dir.exists(), "a part of the clone is left");
        ended.recv_timeout(Duration::from_secs(60)).expect("the clone still runs");
    }

    #[tokio::test]
    async fn a_half_copy_of_a_killed_node_is_gone_before_the_next_set_up_writes_its_marker() {
        let temp = TempDir::new("half-copy");
        let (folder, mut given, _) = before_the_first_clone(temp.path(), "f");
        given.tool = Some(ENGINE.to_owned());
        let (half, marker) = (folder.root.join("work.partial"), folder.root.join(holder(given.run)));
        write(&half.join("left"), "a part of a clone");
        // With a folder at its name the marker cannot be written, as on a disk that the half copy filled.
        write(&marker.join("in"), "the way");
        assert!(matches!(folder.checkout(&given, None).await, Err(SetUp::Io(_))), "set-up: the marker was written");
        assert!(!half.exists(), "the half copy still takes the room that the marker needs");
        fs::remove_dir_all(&marker).unwrap();
        folder.checkout(&given, None).await.unwrap();
        assert!(marker.is_file() && folder.work.join("README.md").exists());
    }

    #[test]
    fn a_copy_that_outlives_its_run_keeps_the_task_whatever_lies_in_place_of_the_log() {
        let temp = TempDir::new("copy-held");
        let (root, task) = (temp.path(), Uuid::new_v4());
        let run = Folder::open(root, task).unwrap();
        let (made, log, held) = (run.work.join("made"), run.root.join(LOG), run.held().unwrap());
        write(&made, "made");
        drop(run);
        fs::remove_file(&log).unwrap();
        fs::write(&log, "").unwrap();
        assert!(Folder::try_open(root, task).unwrap().is_err(), "a second run starts while the copy still writes");
        disk::sweep(root, 0, 0, true).unwrap();
        assert!(made.exists(), "the sweep removed the folder the copy still writes");
        drop(held);
        assert!(opens(root, task), "the task stays locked after the copy");
    }

    #[test]
    fn a_checkout_hands_both_locks_of_its_task_to_the_copy_that_outlives_it() {
        let temp = TempDir::new("copy-locks");
        let (node, origin, task) = (temp.path().join("node"), temp.path().join("origin"), Uuid::new_v4());
        git_init(&origin);
        git_at(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": origin,
        }))
        .unwrap();
        let runtime =
            tokio::runtime::Builder::new_current_thread().enable_all().max_blocking_threads(1).build().unwrap();
        let folder = Folder::open(&node, task).unwrap();
        let (root, work, log) = (folder.root.clone(), folder.work.clone(), folder.root.join(LOG));
        // The one thread for such work is taken, so the copy waits until this is let go.
        let (go, wait) = std::sync::mpsc::channel::<()>();
        runtime.spawn_blocking(move || wait.recv());
        runtime.block_on(async {
            let mut making = Box::pin(folder.checkout(&given, None));
            // The clone's last step is its list of ignored files. The copy is handed on in the same turn.
            let cloned = || {
                fs::read_dir(node.join(seal::SEALS)).into_iter().flatten().any(|seal| {
                    fs::read_to_string(seal.unwrap().path().join(".git/info/exclude"))
                        .is_ok_and(|text| text.contains("PROGRESS.md"))
                })
            };
            let handed = std::future::poll_fn(|cx| {
                assert!(making.as_mut().poll(cx).is_pending(), "set-up: the checkout did not wait for the copy");
                if cloned() { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
            });
            time::timeout(Duration::from_secs(60), handed).await.expect("set-up: the clone did not end");
        });
        // The run is stopped here.
        drop(folder);
        assert!(!work.exists(), "set-up: the copy is already made");
        assert!(File::open(&root).unwrap().try_lock().is_err(), "the copy does not hold the lock on the task's folder");
        assert!(File::open(&log).unwrap().try_lock().is_err(), "the copy does not hold the lock on the log");
        drop(go);
        runtime.block_on(async { tokio::task::spawn_blocking(|| ()).await.unwrap() });
        assert!(work.join(".git").is_dir(), "the copy was not made");
        assert!(opens(&node, task), "the task stays locked after the copy");
    }

    #[tokio::test]
    async fn a_task_folder_swapped_for_a_link_during_set_up_leads_no_brief_out() {
        let temp = TempDir::new("brief-swapped-folder");
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "brief": "words",
        }))
        .unwrap();
        let tool = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "codex").unwrap();
        let answers = Answers::write(&temp.path().join("run"), Vec::new()).unwrap();
        let folder = Folder::open(temp.path(), given.task).unwrap();
        let workspace = folder.checkout(&given, None).await.unwrap();
        let (other, aside) = (temp.path().join("other"), temp.path().join("aside"));
        fs::create_dir_all(other.join("work")).unwrap();
        fs::rename(&folder.root, &aside).unwrap();
        symlink(&other, &folder.root).unwrap();
        // Set-up may refuse the swapped folder; it may not write through it.
        let _ = folder.prepare(&given, workspace, tool, 1 << 30, Location::Host, &answers).await;
        assert!(!other.join("brief.md").exists(), "the brief went where the link leads");
    }

    #[test]
    fn a_task_folder_that_is_a_link_gives_way_to_a_new_one() {
        let temp = TempDir::new("task-link");
        let (node, other, task) = (temp.path().join("node"), temp.path().join("other"), Uuid::new_v4());
        fs::create_dir_all(node.join("tasks")).unwrap();
        fs::create_dir(&other).unwrap();
        symlink(&other, node.join("tasks").join(task.to_string())).unwrap();
        let folder = Folder::open(&node, task).unwrap();
        assert!(!folder.root.is_symlink(), "the task folder is the one the link leads to");
        assert_eq!(fs::read_dir(&other).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_resumed_checkout_keeps_unpublished_work_unless_it_is_on_another_branch() {
        let temp = TempDir::new("resumed-branch");
        let origin = temp.path().join("origin");
        fs::create_dir_all(&origin).unwrap();
        git_at(&origin, &["init", "-q", "-b", "main"]);
        git_at(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let task = Uuid::new_v4();
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), task).unwrap();
        folder.checkout(&given, None).await.unwrap();
        git_at(&folder.work, &["commit", "-q", "--allow-empty", "-m", "unpublished"]);
        let unsaved = folder.work.join("unsaved.md");
        write(&unsaved, "unsaved\n");
        let subject = || git_at(&folder.work, &["log", "-1", "--format=%s"]);

        let branch = format!("refs/heads/lina/{task}");
        git_at(&folder.work, &["symbolic-ref", "refs/heads/alias", &branch]);
        git_at(&folder.work, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
        let continued = folder.checkout(&given, None).await.unwrap().0;
        assert!(continued && unsaved.exists(), "unpublished work on the task's branch was thrown away");
        assert_eq!(subject().trim(), "unpublished");

        let head = folder.work.join(".git/HEAD");
        for unreadable in ["nothing\n", "ref: refs/heads/none\n"] {
            write(&head, unreadable);
            assert!(folder.checkout(&given, None).await.is_err(), "{unreadable:?}");
            assert!(unsaved.exists(), "unpublished work was thrown away for {unreadable:?}");
        }
        write(&head, format!("ref: {branch}\n"));
        assert!(folder.checkout(&given, None).await.unwrap().0);
        assert_eq!(subject().trim(), "unpublished");

        git_at(&folder.work, &["symbolic-ref", "-d", "refs/heads/alias"]);
        git_at(&folder.work, &["checkout", "-q", "-b", "other"]);
        git_at(&folder.work, &["pack-refs", "--all"]);
        assert!(!folder.checkout(&given, None).await.unwrap().0, "a folder on another branch starts from a new clone");
        assert!(!unsaved.exists());
    }

    #[test]
    fn a_merge_past_its_limit_is_given_up_for_a_new_clone() {
        // With a filter the node would see the pipe itself and start no merge.
        let Some(dir) = with_git_settings("a_merge_past_its_limit_is_given_up_for_a_new_clone", "") else { return };
        let (origin, node, task) = (dir.join("origin"), dir.join("node"), Uuid::new_v4());
        fs::create_dir_all(&origin).unwrap();
        git_at(&origin, &["init", "-q", "-b", "main"]);
        write(&origin.join("README.md"), "one\n");
        git_at(&origin, &["add", "README.md"]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&node, task).unwrap();
        let (work, pipe) = (folder.work.clone(), folder.work.join(".gitattributes"));
        let log = folder.root.join(LOG);
        let (send, ended) = std::sync::mpsc::channel();
        let left = pipe.clone();
        std::thread::spawn(move || {
            // The paused clock jumps to the limit as soon as only git is waited for, so it would end any merge here, also
            // one that nothing holds. This shows that the wait has an end and what follows. That the pipe holds git was
            // measured on its own, with git 2.53.0.
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().start_paused(true).build().unwrap();
            runtime.block_on(async {
                folder.checkout(&given, None).await.unwrap();
                git_at(&origin, &["checkout", "-q", "-b", &format!("lina/{task}")]);
                write(&origin.join("README.md"), "two\n");
                git_at(&origin, &["commit", "-qam", "two"]);
                git_at(&origin, &["checkout", "-q", "main"]);
                assert!(std::process::Command::new("mkfifo").arg(&left).status().unwrap().success());
                send.send(folder.checkout(&given, None).await.unwrap().0).unwrap();
            });
        });
        let continued = ended.recv_timeout(std::time::Duration::from_secs(60));
        if continued.is_err() {
            // Lets a git that still waits for a writer go on and end.
            let _ = OpenOptions::new().read(true).write(true).open(&pipe);
        }
        assert_eq!(continued, Ok(false), "the node waits for git without an end");
        let log = fs::read_to_string(log).unwrap();
        assert!(log.contains("git merge did not end; it is given up"), "the merge ended by itself: {log}");
        assert!(!pipe.exists());
        assert_eq!(fs::read_to_string(work.join("README.md")).unwrap(), "two\n");
    }

    #[tokio::test]
    async fn the_look_at_a_pushed_checkout_runs_no_program_a_submodule_names() {
        let temp = TempDir::new("submodule-config");
        let (origin, part) = (temp.path().join("origin"), temp.path().join("origin/part"));
        for (dir, all) in [(&part, "part.md"), (&origin, "part")] {
            fs::create_dir_all(dir).unwrap();
            git_at(dir, &["init", "-q", "-b", "main"]);
            if dir == &part { write(&part.join(all), "one\n"); }
            git_at(dir, &["add", all]);
            git_at(dir, &["commit", "-qm", "one"]);
        }
        let task = Uuid::new_v4();
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": task, "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        git_at(&folder.work, &["clone", "-q", part.to_str().unwrap(), "part"]);
        let (program, ran) = (temp.path().join("program"), temp.path().join("ran"));
        write(&program, format!("#!/bin/sh\n: > '{}'\nexit 1\n", ran.display()));
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let own = folder.work.join("part");
        git_at(&own, &["config", "core.fsmonitor", program.to_str().unwrap()]);
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
        assert!(!ran.exists(), "a program of the submodule ran outside the sandbox");
        write(&own.join("part.md"), "two\n");
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "an unsaved change in the submodule is seen");
        write(&own.join("part.md"), "one\n");
        write(&own.join("new.md"), "new\n");
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "a new file in the submodule is seen");
        fs::remove_file(own.join("new.md")).unwrap();
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());

        // As git itself lays a submodule out: its git folder inside the checkout's, named by a file.
        let kept = folder.work.join(".git/modules/part");
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::rename(own.join(".git"), &kept).unwrap();
        write(&own.join(".git"), "gitdir: ../.git/modules/part\n");
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
        write(&own.join("part.md"), "two\n");
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "an unsaved change is seen there too");
        write(&own.join("part.md"), "one\n");
        for named in ["gitdir: ../../outside\n", "gitdir: /outside\n", "nothing\n"] {
            write(&own.join(".git"), named);
            assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "{named:?} cannot be looked into");
        }
        assert!(!ran.exists(), "a program of the submodule ran outside the sandbox");
        fs::remove_file(own.join(".git")).unwrap();
        fs::rename(&kept, own.join(".git")).unwrap();
        git_at(&own, &["config", "--unset", "core.fsmonitor"]);
        git_at(&own, &["commit", "-q", "--allow-empty", "-m", "two"]);
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "another commit in the submodule is seen");
        git_at(&folder.work, &["add", "part"]);
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "a staged commit of the submodule is seen");
    }

    /// Changes `name` from "one" to "two" as if within the second in which git put it in the index: its time and size
    /// are those the index has, and only the index's own time tells git to read the file.
    fn change_in_the_second_of_the_index(dir: &Path, name: &str) {
        let (path, index) = (dir.join(name), dir.join(".git/index"));
        let then = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        let at_that_time = |path: &Path| File::options().write(true).open(path).unwrap().set_modified(then).unwrap();
        let [one, two] = ["one\n", "two\n"].map(|text| {
            write(&path, text);
            let id = crate::test_support::git(dir, &["hash-object", name]);
            (0..id.len()).step_by(2).map(|i| u8::from_str_radix(&id[i..i + 2], 16).unwrap()).collect::<Vec<_>>()
        });
        at_that_time(&path);
        git_at(dir, &["add", name]);
        let mut bytes = fs::read(&index).unwrap();
        let at = bytes.windows(two.len()).position(|part| part == two).unwrap();
        bytes[at..at + one.len()].copy_from_slice(&one);
        write(&index, bytes);
        at_that_time(&index);
        let seen = crate::test_support::git(dir, &["--no-optional-locks", "-c", "core.fsmonitor=false", "status", "--porcelain"]);
        assert_eq!(seen, format!("M {name}"), "git itself sees the change");
    }

    #[tokio::test]
    async fn a_change_in_the_second_of_the_index_is_unsaved_work() {
        same_second_change_is_seen("").await;
    }

    #[tokio::test]
    async fn a_change_in_the_second_of_a_submodules_index_is_unsaved_work() {
        same_second_change_is_seen("part").await;
    }

    async fn same_second_change_is_seen(changed: &str) {
        let temp = TempDir::new("same-second");
        let root = temp.path();
        let (origin, part) = (root.join("origin"), root.join("origin/part"));
        for (dir, all) in [(&part, &["a.md"][..]), (&origin, &["a.md", "part"])] {
            write(&dir.join("a.md"), "one\n");
            git_at(dir, &["init", "-q", "-b", "main"]);
            git_at(dir, &[&["add"][..], all].concat());
            git_at(dir, &["commit", "-qm", "one"]);
        }
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&root.join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        git_at(&folder.work, &["clone", "-q", part.to_str().unwrap(), "part"]);
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
        change_in_the_second_of_the_index(&folder.work.join(changed), "a.md");
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "unsaved work in {changed:?} is taken for clean");
    }

    const MADE_UP: &str = "made-up-secret-value-0001";

    /// One push of a task's checkout, which holds another commit too, under `refs/<beside>/` if given. Returns the commit
    /// the push asked about, the one origin has then, and the one the checkout names as pushed.
    async fn pushed_once(format: &str, secrets: &[Handed], beside: Option<&str>) -> [Option<String>; 3] {
        let temp = TempDir::new("push-commit");
        let origin = temp.path().join("origin");
        fs::create_dir_all(&origin).unwrap();
        git_at(&origin, &["init", "-q", "-b", "main", &format!("--object-format={format}")]);
        git_at(&origin, &["commit", "-q", "--allow-empty", "-m", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        let (work, branch) = (&folder.work, format!("lina/{}", given.task));
        git_at(work, &["checkout", "-q", "--detach"]);
        write(&work.join("other.md"), MADE_UP);
        git_at(work, &["add", "other.md"]);
        git_at(work, &["commit", "-qm", "other"]);
        let other = git_at(work, &["rev-parse", "HEAD"]);
        git_at(work, &["checkout", "-q", &branch]);
        git_at(work, &["commit", "-q", "--allow-empty", "-m", "two"]);
        let commit = git_at(work, &["rev-parse", "HEAD"]);
        git_at(work, &["tag", "-a", "-m", "one", "v1"]);
        if let Some(kind) = beside {
            git_at(work, &["update-ref", &format!("refs/{kind}/{commit}"), &other]);
        }
        let mut asked = None;
        let leak = checkout.push(&folder.log, secrets, async |commit: &str| { asked = Some(commit.to_owned()); true }).await;
        assert!(leak.is_none(), "set-up: the pushed commit holds no secret");
        assert_eq!(asked.as_ref(), Some(&commit), "set-up: the push asked about another commit");
        assert_eq!(git_at(&origin, &["tag"]), "", "a tag left with the push: {format}");
        let there = git_at(&origin, &["for-each-ref", "--format=%(objectname)", &format!("refs/heads/{branch}")]);
        [asked, Some(there).filter(|id| !id.is_empty()), checkout.pushed()]
    }

    async fn origin_gets_the_commit_asked_about(secrets: &[Handed]) {
        for format in ["sha1", "sha256"] {
            for kind in ["heads", "tags", "remotes"] {
                let [asked, origin, _] = pushed_once(format, secrets, Some(kind)).await;
                assert_eq!(origin, asked, "origin does not have exactly the commit asked about: {format}, {kind}");
            }
        }
    }

    #[tokio::test]
    async fn a_push_sends_exactly_the_commit_it_asked_about() {
        origin_gets_the_commit_asked_about(&[]).await;
    }

    #[tokio::test]
    async fn a_push_lands_on_origin_and_in_the_checkout() {
        for format in ["sha1", "sha256"] {
            for secrets in [vec![], vec![handed("API", MADE_UP.as_bytes())]] {
                let [asked, origin, landed] = pushed_once(format, &secrets, None).await;
                assert_eq!((&origin, &landed), (&asked, &asked), "{format}, {} secrets", secrets.len());
            }
        }
    }

    #[tokio::test]
    async fn a_push_sends_no_tag_with_the_settings_of_the_nodes_user() {
        const CHILD: &str = "LINA_TEST_PUSH_SETTINGS_CHILD";
        if std::env::var_os(CHILD).is_some() {
            for format in ["sha1", "sha256"] {
                let [asked, origin, _] = pushed_once(format, &[], None).await;
                assert_eq!(origin, asked, "{format}");
            }
            return;
        }
        // Git reads its settings from the environment, so the push runs in a process of its own.
        let temp = TempDir::new("push-settings");
        let settings = temp.path().join("gitconfig");
        write(&settings, "[push]\n\tfollowTags = true\n");
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "folder::tests::a_push_sends_no_tag_with_the_settings_of_the_nodes_user", "--nocapture"])
            .envs([(CHILD, "1".as_ref()), ("GIT_CONFIG_GLOBAL", settings.as_os_str()), ("GIT_CONFIG_NOSYSTEM", "1".as_ref())])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"), "the push did not run");
    }

    #[tokio::test]
    async fn a_push_with_secrets_sends_exactly_the_commit_that_was_searched() {
        origin_gets_the_commit_asked_about(&[handed("API", MADE_UP.as_bytes())]).await;
    }

    #[tokio::test]
    async fn a_look_at_the_checkout_does_not_rest_on_its_index() {
        changes_are_seen_whatever_the_index_says("").await;
    }

    #[tokio::test]
    async fn a_look_at_a_submodule_does_not_rest_on_its_index() {
        changes_are_seen_whatever_the_index_says("part").await;
    }

    async fn changes_are_seen_whatever_the_index_says(changed: &str) {
        let mut missed = Vec::new();
        for claim in ["none", "assumed", "skipped", "later"] {
            let temp = TempDir::new("index-claims");
            let root = temp.path();
            let (origin, part) = (root.join("origin"), root.join("origin/part"));
            for (dir, all) in [(&part, &["a.md"][..]), (&origin, &["a.md", "part"])] {
                write(&dir.join("a.md"), "one\n");
                git_at(dir, &["init", "-q", "-b", "main"]);
                git_at(dir, &[&["add"][..], all].concat());
                git_at(dir, &["commit", "-qm", "one"]);
            }
            let given: Given = serde_json::from_value(serde_json::json!({
                "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
            }))
            .unwrap();
            let folder = Folder::open(&root.join("node"), given.task).unwrap();
            let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
            git_at(&folder.work, &["clone", "-q", part.to_str().unwrap(), "part"]);
            assert!(checkout.clean_at_push(&folder.log).await.unwrap(), "{claim}: clean before the change");
            let dir = folder.work.join(changed);
            match claim {
                "assumed" => drop(git_at(&dir, &["update-index", "--assume-unchanged", "a.md"])),
                "skipped" => drop(git_at(&dir, &["update-index", "--skip-worktree", "a.md"])),
                _ => {}
            }
            if claim == "later" {
                change_in_the_second_of_the_index(&dir, "a.md");
                let index = File::options().write(true).open(dir.join(".git/index")).unwrap();
                index.set_modified(std::time::SystemTime::now()).unwrap();
            } else {
                write(&dir.join("a.md"), "one, and more\n");
            }
            if checkout.clean_at_push(&folder.log).await.unwrap() { missed.push(claim); }
        }
        assert!(missed.is_empty(), "unsaved work in {changed:?} is taken for clean: {missed:?}");
    }

    #[tokio::test]
    async fn staged_ignored_and_left_out_files_keep_their_answer() {
        let temp = TempDir::new("index-lists");
        let origin = temp.path().join("origin");
        for (name, text) in [("a.md", "one\n"), ("d/b.md", "one\n"), (".gitignore", "ignored\n/d\n")] {
            write(&origin.join(name), text);
        }
        git_at(&origin, &["init", "-q", "-b", "main"]);
        git_at(&origin, &["add", "-f", "."]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        let work = &folder.work;
        let clean = async || checkout.clean_at_push(&folder.log).await.unwrap();
        write(&work.join("ignored"), "one\n");
        assert!(clean().await, "an ignored file is no unsaved work");

        write(&work.join("a.md"), "two\n");
        git_at(work, &["add", "a.md"]);
        write(&work.join("a.md"), "one\n");
        assert!(!clean().await, "a change that is only staged is seen");
        git_at(work, &["reset", "-q", "--hard"]);
        git_at(work, &["rm", "-q", "--cached", "a.md"]);
        assert!(!clean().await, "a staged removal is seen");
        git_at(work, &["reset", "-q", "--hard"]);
        assert!(clean().await);

        for kind in ["--no-sparse-index", "--sparse-index"] {
            git_at(work, &["sparse-checkout", "set", "--cone", kind]);
            assert!(!work.join("d/b.md").exists());
            assert!(clean().await, "{kind}: a sparse checkout is clean");
            write(&work.join("d/b.md"), "two\n");
            assert!(!clean().await, "{kind}: a changed file outside the sparse checkout is seen");
            fs::remove_dir_all(work.join("d")).unwrap();
            fs::remove_file(work.join("a.md")).unwrap();
            assert!(!clean().await, "{kind}: a missing file inside the sparse checkout is seen");
            write(&work.join("a.md"), "one\n");
            assert!(clean().await);
            // Git ignores what is in the folder's place and calls the file gone.
            std::os::unix::fs::symlink(temp.path(), work.join("d")).unwrap();
            assert!(!clean().await, "{kind}: a link in place of a folder that was left out is seen");
            fs::remove_file(work.join("d")).unwrap();
            write(&work.join("d"), "two\n");
            assert!(!clean().await, "{kind}: a file in place of a folder that was left out is seen");
            fs::remove_file(work.join("d")).unwrap();
        }
    }

    #[tokio::test]
    async fn a_look_that_git_could_not_finish_is_not_clean() {
        let temp = TempDir::new("look-unfinished");
        let origin = temp.path().join("origin");
        write(&origin.join("d/a.md"), "one\n");
        git_at(&origin, &["init", "-q", "-b", "main"]);
        git_at(&origin, &["add", "."]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
        let mut missed = Vec::new();
        for (dir, file) in [("d", "a.md"), ("new", "b.md")] {
            let closed = folder.work.join(dir);
            write(&closed.join(file), "one, and more\n");
            fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
            let unreadable = fs::read_dir(&closed).is_err();
            let clean = checkout.clean_at_push(&folder.log).await;
            fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(unreadable, "set-up: the test's user can read any folder");
            if matches!(clean, Ok(true)) { missed.push(dir); }
            write(&folder.work.join("d/a.md"), "one\n");
        }
        assert!(missed.is_empty(), "unsaved work in a closed folder is taken for clean: {missed:?}");
        fs::remove_dir_all(folder.work.join("new")).unwrap();
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
    }

    #[tokio::test]
    async fn a_warning_about_attribute_or_ignore_files_leaves_a_checkout_clean() {
        let temp = TempDir::new("look-warnings");
        let mut refused = Vec::new();
        for (case, file, text) in [
            ("linked-ignore", ".gitignore", None),
            ("linked-attributes", ".gitattributes", None),
            ("negative", ".gitattributes", Some("!a text\n")),
            ("name", ".gitattributes", Some("a -b@d\n")),
            ("macro", "d/.gitattributes", Some("[attr]foo text\n")),
        ] {
            let origin = temp.path().join(case).join("origin");
            write(&origin.join("d/a.md"), "one\n");
            match text {
                Some(text) => write(&origin.join(file), text),
                None => symlink("d/a.md", origin.join(file)).unwrap(),
            }
            git_at(&origin, &["init", "-q", "-b", "main"]);
            git_at(&origin, &["add", "."]);
            git_at(&origin, &["commit", "-qm", "one"]);
            let given: Given = serde_json::from_value(serde_json::json!({
                "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
            }))
            .unwrap();
            let folder = Folder::open(&temp.path().join(case).join("node"), given.task).unwrap();
            let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
            if !checkout.clean_at_push(&folder.log).await.unwrap() { refused.push(case); }
            let closed = folder.work.join("d");
            write(&closed.join("a.md"), "one, and more\n");
            fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
            let clean = checkout.clean_at_push(&folder.log).await;
            fs::set_permissions(&closed, fs::Permissions::from_mode(0o755)).unwrap();
            assert!(!matches!(clean, Ok(true)), "{case}: a closed folder is still refused beside the warning");
        }
        assert!(refused.is_empty(), "a clean checkout is refused for a warning: {refused:?}");
    }

    #[test]
    fn a_warning_that_git_cut_short_is_not_harmless() {
        let end = " is not a valid attribute name: .gitattributes:1";
        let linked = "warning: unable to access '.gitignore': Too many levels of symbolic links\n";
        assert_eq!(unfinished(format!("{linked}b@d{end}\n").as_bytes()), None);
        let mut passed = Vec::new();
        for (case, start) in [("one line", "warning: could not open directory '"), ("two lines", linked)] {
            // Git cuts a message at 4095 bytes, and the system's error at its end is lost.
            let cut = format!("{start}{}{end}", "n".repeat(4095 - start.len() - end.len()));
            assert_eq!(cut.len(), 4095);
            if unfinished(format!("{cut}\n").as_bytes()).is_none() { passed.push(case); }
        }
        assert!(passed.is_empty(), "a cut warning is taken for harmless: {passed:?}");
    }

    #[tokio::test]
    async fn what_origin_has_does_not_rest_on_the_checkouts_own_record() {
        let temp = TempDir::new("origin-record");
        let mut wrong = Vec::new();
        for case in ["branch", "other"] {
            let origin = temp.path().join(case).join("origin");
            write(&origin.join("a.md"), "one\n");
            git_at(&origin, &["init", "-q", "-b", "main"]);
            git_at(&origin, &["add", "."]);
            git_at(&origin, &["commit", "-qm", "one"]);
            let given: Given = serde_json::from_value(serde_json::json!({
                "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
            }))
            .unwrap();
            let folder = Folder::open(&temp.path().join(case).join("node"), given.task).unwrap();
            let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
            write(&folder.work.join("a.md"), "two\n");
            git_at(&folder.work, &["commit", "-qam", "two"]);
            assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "{case}: not pushed yet");
            let named = if case == "branch" { checkout.branch.as_str() } else { "other" };
            git_at(&folder.work, &["update-ref", &format!("refs/remotes/origin/{named}"), "HEAD"]);
            if checkout.clean_at_push(&folder.log).await.unwrap() { wrong.push(format!("{case}: counted as pushed")); }
            if checkout.pushed().is_some() { wrong.push(format!("{case}: named as pushed")); }
            let leak = checkout.push(&folder.log, &[], async |_: &str| true).await;
            assert!(leak.is_none());
            let head = seal::sha(&folder.work.join(".git"), "HEAD");
            assert!(head.is_some());
            if checkout.pushed() == head {
                assert!(checkout.clean_at_push(&folder.log).await.unwrap(), "{case}: clean once it is pushed");
            }
            if seal::sha(&origin.join(".git"), &format!("refs/heads/{}", checkout.branch)) != head {
                wrong.push(format!("{case}: not pushed"));
            }
        }
        assert!(wrong.is_empty(), "origin does not have the commit: {wrong:?}");
    }

    #[tokio::test]
    async fn work_counts_as_not_pushed_when_origin_cannot_be_asked() {
        let temp = TempDir::new("origin-away");
        let origin = temp.path().join("origin");
        write(&origin.join("a.md"), "one\n");
        git_at(&origin, &["init", "-q", "-b", "main"]);
        git_at(&origin, &["add", "."]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        assert!(checkout.clean_at_push(&folder.log).await.unwrap(), "origin has the commit");
        let away = temp.path().join("away");
        fs::rename(&origin, &away).unwrap();
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "origin did not answer");
        fs::rename(&away, &origin).unwrap();
        write(&folder.work.join("a.md"), "two\n");
        git_at(&folder.work, &["commit", "-qam", "two"]);
        assert!(checkout.push(&folder.log, &[], async |_: &str| true).await.is_none());
        fs::rename(&origin, &away).unwrap();
        assert!(checkout.clean_at_push(&folder.log).await.unwrap(), "the node pushed this commit itself");
    }

    /// An origin with one commit on `main`, and what a run in a new folder of its own is given.
    fn origin_and_run(temp: &TempDir) -> (PathBuf, Given) {
        let origin = temp.path().join("origin");
        write(&origin.join("a.md"), "one\n");
        git_at(&origin, &["init", "-q", "-b", "main"]);
        git_at(&origin, &["add", "."]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
        }))
        .unwrap();
        (origin, given)
    }

    #[tokio::test]
    async fn an_unchanged_run_pushes_nothing_when_origins_base_moves() {
        let temp = TempDir::new("origin-base-moves");
        let (origin, given) = origin_and_run(&temp);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let mut pushed = Vec::new();
        for case in ["new", "continued"] {
            let (continued, checkout) = folder.checkout(&given, None).await.unwrap();
            assert_eq!(continued, case == "continued");
            let checkout = checkout.unwrap();
            write(&origin.join("a.md"), case);
            git_at(&origin, &["commit", "-qam", case]);
            assert!(checkout.push(&folder.log, &[], async |_: &str| true).await.is_none());
            if seal::sha(&origin.join(".git"), &format!("refs/heads/{}", checkout.branch)).is_some() {
                pushed.push(case);
                git_at(&origin, &["branch", "-qD", &checkout.branch]);
            }
            assert!(checkout.clean_at_push(&folder.log).await.unwrap(), "{case}: origin has the commit");
        }
        assert!(pushed.is_empty(), "a branch without work was pushed: {pushed:?}");
    }

    #[tokio::test]
    async fn a_commit_the_run_pushed_itself_counts_as_pushed() {
        let temp = TempDir::new("origin-own-push");
        let (_, given) = origin_and_run(&temp);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        write(&folder.work.join("a.md"), "two\n");
        git_at(&folder.work, &["commit", "-qam", "two"]);
        git_at(&folder.work, &["push", "-q", "origin", &checkout.branch]);
        assert!(checkout.clean_at_push(&folder.log).await.unwrap(), "origin's branch is at the commit");
        assert_eq!(checkout.pushed(), seal::sha(&folder.work.join(".git"), "HEAD"));
    }

    #[tokio::test]
    async fn a_commit_someone_else_pushed_is_not_the_runs() {
        let temp = TempDir::new("origin-other-push");
        let (origin, given) = origin_and_run(&temp);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        write(&folder.work.join("a.md"), "two\n");
        git_at(&folder.work, &["commit", "-qam", "two"]);
        assert!(checkout.push(&folder.log, &[], async |_: &str| true).await.is_none());
        let mine = seal::sha(&folder.work.join(".git"), "HEAD");
        assert!(mine.is_some() && checkout.pushed() == mine);
        git_at(&origin, &["checkout", "-q", &checkout.branch]);
        write(&origin.join("a.md"), "theirs\n");
        git_at(&origin, &["commit", "-qam", "theirs"]);
        assert!(checkout.push(&folder.log, &[], async |_: &str| true).await.is_none());
        assert_eq!(checkout.pushed(), mine, "the run neither made nor holds origin's new commit");
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
    }

    #[tokio::test]
    async fn what_origin_has_does_not_rest_on_the_checkouts_objects() {
        let temp = TempDir::new("origin-objects");
        let (origin, given) = origin_and_run(&temp);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        write(&origin.join("a.md"), "moved\n");
        git_at(&origin, &["commit", "-qam", "moved"]);
        for text in ["two\n", "three\n"] {
            write(&folder.work.join("a.md"), text);
            git_at(&folder.work, &["commit", "-qam", "work"]);
        }
        let git = folder.work.join(".git");
        let object = |id: &str| git.join("objects").join(&id[..2]).join(&id[2..]);
        let made = object(&seal::sha(&git, "HEAD").unwrap());
        let main = object(&seal::sha(&origin.join(".git"), "refs/heads/main").unwrap());
        git_at(&folder.work, &["reset", "-q", "--hard", "HEAD^"]);
        fs::create_dir_all(main.parent().unwrap()).unwrap();
        fs::rename(made, main).unwrap();
        assert!(!checkout.clean_at_push(&folder.log).await.unwrap(), "origin does not have the commit");
    }

    #[tokio::test]
    async fn the_secrets_check_does_not_rest_on_the_checkouts_objects() {
        const VALUE: &str = "a-synthetic-value-for-this-test";
        let mail = || vec![Handed { item: "mail".into(), env: "MAIL".into(), file: false, value: VALUE.into() }];
        let mut wrong = Vec::new();
        for case in ["plain", "branch", "tag"] {
            let temp = TempDir::new(&format!("scan-objects-{case}"));
            let (origin, given) = origin_and_run(&temp);
            let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
            let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
            write(&origin.join("a.md"), "moved\n");
            git_at(&origin, &["commit", "-qam", "moved"]);
            let moved = seal::sha(&origin.join(".git"), "HEAD").unwrap();
            if case == "tag" {
                git_at(&origin, &["tag", "-a", "v1", "-m", "v1"]);
                git_at(&origin, &["reset", "-q", "--hard", "HEAD^"]);
            }
            write(&folder.work.join("mail.txt"), VALUE);
            git_at(&folder.work, &["add", "mail.txt"]);
            git_at(&folder.work, &["commit", "-qm", "work"]);
            if case != "plain" {
                let git = folder.work.join(".git");
                let object = |id: &str| git.join("objects").join(&id[..2]).join(&id[2..]);
                git_at(&folder.work, &["commit", "-q", "--allow-empty", "-m", "next"]);
                let next = object(&seal::sha(&git, "HEAD").unwrap());
                git_at(&folder.work, &["reset", "-q", "--hard", "HEAD^"]);
                fs::create_dir_all(object(&moved).parent().unwrap()).unwrap();
                fs::rename(next, object(&moved)).unwrap();
            }
            let leak = checkout.push(&folder.log, &mail(), async |_: &str| true).await;
            assert!(case != "plain" || leak.is_some(), "the value is found");
            if seal::sha(&origin.join(".git"), &format!("refs/heads/{}", checkout.branch)).is_some() {
                wrong.push(case);
            }
        }
        assert!(wrong.is_empty(), "a handed value reached origin: {wrong:?}");
    }

    #[tokio::test]
    async fn what_a_worker_writes_to_its_objects_after_the_secrets_check_is_not_sent() {
        let test = "what_a_worker_writes_to_its_objects_after_the_secrets_check_is_not_sent";
        // Origin's side of a push keeps a copy of all it is sent, also of what git then refuses there.
        let settings = "[remote \"origin\"]\n\treceivepack = DIR/receive\n";
        let Some(dir) = with_git_settings(test, settings) else { return };
        script(&dir, "receive", &format!("#!/bin/sh\ntee '{}/sent' | git receive-pack \"$@\"\n", dir.display()));
        let temp = TempDir::new("scan-then-write");
        let (origin, given) = origin_and_run(&temp);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        write(&folder.work.join("b.md"), "nothing to hide\n");
        git_at(&folder.work, &["add", "b.md"]);
        git_at(&folder.work, &["commit", "-qm", "work"]);
        let object = |repo: &Path, id: &str| repo.join(".git/objects").join(&id[..2]).join(&id[2..]);
        let searched = object(&folder.work, &git_at(&folder.work, &["rev-parse", "HEAD:b.md"]));
        let other = temp.path().join("other");
        git_init(&other);
        write(&other.join("b.md"), MADE_UP);
        let secret = fs::read(object(&other, &git_at(&other, &["hash-object", "-w", "b.md"]))).unwrap();
        // The core is asked between the check and the push. The file is written in place, so every hard link to it changes.
        let leak = checkout.push(&folder.log, &[handed("API", MADE_UP.as_bytes())], async |_: &str| {
            assert!(fs::metadata(&searched).unwrap().nlink() > 1, "set-up: the node's git folder has no link to the object");
            fs::set_permissions(&searched, fs::Permissions::from_mode(0o644)).unwrap();
            fs::write(&searched, &secret).unwrap();
            true
        }).await;
        assert!(leak.is_none(), "set-up: the commit held the value when it was searched");
        let sent = fs::read(dir.join("sent")).unwrap();
        let pack = sent.windows(4).position(|part| part == b"PACK").expect("set-up: the push sent no objects");
        write(&dir.join("pack"), &sent[pack..]);
        let got = temp.path().join("got");
        git_at(temp.path(), &["clone", "-q", origin.to_str().unwrap(), "got"]);
        let unpacked = std::process::Command::new("git").current_dir(&got).args(["unpack-objects", "-q"])
            .stdin(File::open(dir.join("pack")).unwrap()).status().unwrap();
        assert!(unpacked.success(), "set-up: what was sent is no pack");
        let all = git_at(&got, &["cat-file", "--batch-all-objects", "--batch"]);
        assert!(!all.contains(MADE_UP), "the push sent content that was not searched");
        assert!(all.contains("nothing to hide"), "the push did not send the content that was searched");
    }

    #[tokio::test]
    async fn the_secrets_check_lets_through_what_origin_already_has() {
        let temp = TempDir::new("scan-known");
        let (origin, given) = origin_and_run(&temp);
        let value = "a-synthetic-value-origin-has";
        write(&origin.join("known.md"), value);
        git_at(&origin, &["add", "."]);
        git_at(&origin, &["commit", "-qm", "known"]);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        write(&origin.join("a.md"), "moved\n");
        git_at(&origin, &["commit", "-qam", "moved"]);
        let handed = [Handed { item: "mail".into(), env: "MAIL".into(), file: false, value: value.into() }];
        for text in ["two\n", "three\n"] {
            write(&folder.work.join("a.md"), text);
            git_at(&folder.work, &["commit", "-qam", "work"]);
            assert!(checkout.push(&folder.log, &handed, async |_: &str| true).await.is_none());
            let head = seal::sha(&folder.work.join(".git"), "HEAD");
            assert!(head.is_some());
            assert_eq!(seal::sha(&origin.join(".git"), &format!("refs/heads/{}", checkout.branch)), head);
            assert_eq!(checkout.pushed(), head);
        }
    }

    #[tokio::test]
    async fn a_push_that_cannot_be_searched_is_not_made() {
        let temp = TempDir::new("scan-no-clone");
        let (origin, mut given) = origin_and_run(&temp);
        // Over this address git reads every object for a clone, but none to say where its branches are.
        given.repo = Some(format!("file://{}", origin.display()));
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        let lost = git_at(&origin, &["rev-parse", "HEAD:a.md"]);
        let lost = lost.trim();
        fs::remove_file(origin.join(".git/objects").join(&lost[..2]).join(&lost[2..])).unwrap();
        write(&folder.work.join("b.md"), "work\n");
        git_at(&folder.work, &["add", "b.md"]);
        git_at(&folder.work, &["commit", "-qm", "work"]);
        let handed = [Handed { item: "mail".into(), env: "MAIL".into(), file: false, value: "a-synthetic-value".into() }];
        let mut asked = false;
        let leak = checkout.push(&folder.log, &handed, async |_: &str| { asked = true; true }).await;
        assert!(leak.is_none());
        let there = seal::sha(&origin.join(".git"), &format!("refs/heads/{}", checkout.branch));
        assert_eq!(there, None, "a commit that was not searched reached origin");
        assert!(!asked, "the core was asked about a commit that was not searched");
        let log = fs::read_to_string(folder.root.join(LOG)).unwrap();
        assert!(log.contains("could not check secrets: git clone failed"), "set-up: the clone did not fail: {log}");
    }

    #[tokio::test]
    async fn a_checkout_whose_index_cannot_be_read_is_not_clean() {
        let temp = TempDir::new("index-unreadable");
        let origin = temp.path().join("origin");
        write(&origin.join("a.md"), "one\n");
        git_at(&origin, &["init", "-q", "-b", "main"]);
        git_at(&origin, &["add", "."]);
        git_at(&origin, &["commit", "-qm", "one"]);
        let given: Given = serde_json::from_value(serde_json::json!({
            "run": Uuid::new_v4(), "claim": Uuid::new_v4(), "task": Uuid::new_v4(), "repo": origin, "base": "main",
        }))
        .unwrap();
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let checkout = folder.checkout(&given, None).await.unwrap().1.unwrap();
        let index = folder.work.join(".git/index");
        let whole = fs::read(&index).unwrap();
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
        for broken in [&b"no index"[..], &whole[..whole.len() / 2], b""] {
            write(&index, broken);
            assert!(!matches!(checkout.clean_at_push(&folder.log).await, Ok(true)), "{} bytes", broken.len());
        }
        fs::remove_file(&index).unwrap();
        assert!(!matches!(checkout.clean_at_push(&folder.log).await, Ok(true)), "no index");
        write(&index, &whole);
        assert!(checkout.clean_at_push(&folder.log).await.unwrap());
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
        let remote = Remote::Outside(origin.to_str().unwrap().to_owned());
        let seal = sealed(&rel.join("node"), &work, &remote, &log).await.unwrap();
        merge_into(&seal, &Dir::open(&work, "").unwrap(), &log, "refs/remotes/origin/main").await.unwrap();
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
            assert!(seal::Held::new(&rel.join("node"), &Dir::open(t.path(), "").unwrap()).holds(Path::new("README.md")).unwrap());
        }
    }

    fn flaky_repo(
        bare: &Path,
        claim: Uuid,
        statuses: Vec<u16>,
    ) -> (crate::protocol::Core, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::collections::VecDeque;
        use std::io::{BufRead as _, BufReader, Write as _};
        use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};

        let bare = bare.to_owned();
        let queue = Arc::new(Mutex::new(VecDeque::from(statuses)));
        let hits = Arc::new(AtomicUsize::new(0));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let core = crate::protocol::Core::new(
            &format!("http://{}", listener.local_addr().unwrap()),
            TOKEN.to_owned(),
        )
        .unwrap();
        let hits_srv = Arc::clone(&hits);
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let head: Vec<_> = BufReader::new(&stream)
                    .lines()
                    .map_while(Result::ok)
                    .take_while(|line| !line.is_empty())
                    .collect();
                let sent = |wanted: String| head.iter().any(|line| line.eq_ignore_ascii_case(&wanted));
                let known = sent(format!("authorization: Bearer {TOKEN}"))
                    && sent(format!("x-lina-claim: {claim}"));
                let path = head.first().and_then(|line| {
                    line.strip_prefix("GET ")?
                        .split([' ', '?'])
                        .next()?
                        .split_once("/repository/")
                });
                let (status, body) = if !known {
                    (
                        "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"core\"",
                        Vec::new(),
                    )
                } else if let Some((_, name)) = path {
                    if name == "info/refs" {
                        hits_srv.fetch_add(1, Ordering::SeqCst);
                        if let Some(code) = queue.lock().unwrap().pop_front() {
                            let status = match code {
                                401 => "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"core\"",
                                403 => "403 Forbidden",
                                404 => "404 Not Found",
                                503 => "503 Service Unavailable",
                                _ => "500 Internal Server Error",
                            };
                            let _ = write!(
                                stream,
                                "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            );
                            continue;
                        }
                    }
                    match fs::read(bare.join(name)) {
                        Ok(body) => ("200 OK", body),
                        Err(_) => ("404 Not Found", Vec::new()),
                    }
                } else {
                    ("404 Not Found", Vec::new())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });
        (core, hits)
    }

    #[tokio::test]
    async fn a_first_clone_retries_only_transient_failures_a_limited_number_of_times() {
        use std::sync::{Arc, Mutex, atomic::Ordering};

        let recorder = || {
            let waits = Arc::new(Mutex::new(Vec::<Duration>::new()));
            let log = Arc::clone(&waits);
            let wait = move |d: Duration| {
                log.lock().unwrap().push(d);
                std::future::ready(())
            };
            (waits, wait)
        };

        // 1. Transient 503 once succeeds on the second try after one pause.
        let temp = TempDir::new("clone-retry-once");
        let (_, bare, given) = area_and_run(temp.path());
        let (core, hits) = flaky_repo(&bare, given.claim, vec![503]);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let (waits, wait) = recorder();
        let res = folder
            .checkout_with_wait(&given, core.repository(&given), disk::free, wait)
            .await;
        assert!(res.is_ok(), "transient 503 should succeed on retry: {:?}", res.err());
        // 503 on first clone, 200 on retried clone, then 200 on ls-remote.
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert_eq!(*waits.lock().unwrap(), vec![crate::PAUSE]);
        let log = fs::read_to_string(folder.root.join(LOG)).unwrap();
        assert!(log.contains("trying again (1/3)"), "{log}");
        assert_eq!(fs::read_to_string(folder.work.join("a.md")).unwrap(), "one\n");

        // 2. Permanent 503 ends after 3 tries (5s + 10s waits).
        let temp = TempDir::new("clone-retry-exhausted");
        let (_, bare, given) = area_and_run(temp.path());
        let (core, hits) = flaky_repo(&bare, given.claim, vec![503, 503, 503, 503]);
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
        let (waits, wait) = recorder();
        let err = folder
            .checkout_with_wait(&given, core.repository(&given), disk::free, wait)
            .await
            .err();
        assert!(matches!(err, Some(SetUp::Git(ref step)) if step == "clone"), "got {err:?}");
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        assert_eq!(*waits.lock().unwrap(), vec![crate::PAUSE, crate::PAUSE * 2]);

        // 3. Lasting HTTP failures (404, 401, 403) do not retry.
        for code in [404, 401, 403] {
            let temp = TempDir::new(&format!("clone-no-retry-{code}"));
            let (_, bare, given) = area_and_run(temp.path());
            let (core, hits) = flaky_repo(&bare, given.claim, vec![code, code, code]);
            let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();
            let (waits, wait) = recorder();
            let err = folder
                .checkout_with_wait(&given, core.repository(&given), disk::free, wait)
                .await
                .err();
            assert!(matches!(err, Some(SetUp::Git(ref step)) if step == "clone"), "{code}: got {err:?}");
            assert_eq!(hits.load(Ordering::SeqCst), 1, "{code} must not retry");
            assert!(waits.lock().unwrap().is_empty(), "{code} must not wait");
        }

        // 4. Missing local path does not retry or wait.
        let temp = TempDir::new("clone-missing-path");
        let (folder, mut given, _) = before_the_first_clone(temp.path(), "none");
        given.repo = Some(temp.path().join("nowhere").display().to_string());
        let (waits, wait) = recorder();
        let err = folder
            .checkout_with_wait(&given, None, disk::free, wait)
            .await
            .err();
        assert!(matches!(err, Some(SetUp::Git(ref step)) if step == "clone"), "got {err:?}");
        assert!(waits.lock().unwrap().is_empty());

        // 5. Refused address carrying credentials ends immediately with SignIn.
        let temp = TempDir::new("clone-sign-in");
        let (folder, mut given, _) = before_the_first_clone(temp.path(), "none");
        given.repo = Some("https://user:pass@example.invalid/repo.git".to_owned());
        let (waits, wait) = recorder();
        let err = folder
            .checkout_with_wait(&given, None, disk::free, wait)
            .await
            .err();
        assert!(matches!(err, Some(SetUp::SignIn)), "got {err:?}");
        assert!(waits.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn captured_git_returns_after_exit_when_a_background_child_keeps_stderr_open() {
        const ROOT: &str = "LINA_TEST_STDERR_OPEN";
        struct KillPids(PathBuf);
        impl Drop for KillPids {
            fn drop(&mut self) {
                if let Ok(text) = fs::read_to_string(&self.0) {
                    for line in text.lines() {
                        if let Ok(pid) = line.trim().parse::<i32>()
                            && let Some(pid) = rustix::process::Pid::from_raw(pid)
                        {
                            let _ = rustix::process::kill_process(
                                pid,
                                rustix::process::Signal::KILL,
                            );
                        }
                    }
                }
            }
        }
        if let Some(root) = std::env::var_os(ROOT).map(PathBuf::from) {
            let log_path = root.join("log.txt");
            let log = OpenOptions::new()
                .create(true)
                .append(true)
                .read(true)
                .open(&log_path)
                .unwrap();
            let seal = Seal::for_clone(&root.join("node"), Uuid::new_v4()).unwrap();
            let remote = Remote::Outside("http://example.invalid/repo.git".to_owned());
            let clone = time::timeout(
                Duration::from_secs(3),
                remote.git_captured(&seal, &log, "clone", &["--", remote.url(), "."]),
            )
            .await
            .expect("git_captured hung waiting for stderr EOF after exit");
            match clone {
                Err((SetUp::Git(step), stderr)) => {
                    assert_eq!(step, "clone");
                    assert!(is_transient_clone_error(&stderr), "{stderr:?}");
                }
                other => panic!("unexpected clone result: {other:?}"),
            }
            let ls = time::timeout(
                Duration::from_secs(3),
                ask_origin_captured(&seal, &remote, "lina/task", &log),
            )
            .await
            .expect("ask_origin_captured hung waiting for stderr EOF after exit");
            match ls {
                Err((_, stderr)) => {
                    assert!(is_transient_clone_error(&stderr), "{stderr:?}");
                }
                Ok(_) => panic!("expected ls-remote failure"),
            }
            let logged = fs::read_to_string(&log_path).unwrap();
            assert!(logged.contains("returned error: 503"), "{logged}");
            return;
        }
        let temp = TempDir::new("git-stderr-open");
        let (root, bin) = (temp.path(), temp.path().join("bin"));
        let pids = root.join("pids");
        let _kill = KillPids(pids.clone());
        fs::create_dir(&bin).unwrap();
        script(
            &bin,
            "git",
            &format!(
                "#!/bin/sh\n\
                 for arg in \"$@\"; do\n\
                   case \"$arg\" in\n\
                     config) exit 1 ;;\n\
                     clone|ls-remote)\n\
                       echo \"fatal: unable to access 'http://example.invalid/repo': The requested URL returned error: 503\" >&2\n\
                       sleep 60 &\n\
                       echo $! >> '{}'\n\
                       exit 128\n\
                       ;;\n\
                   esac\n\
                 done\n\
                 exit 1\n",
                pids.display()
            ),
        );
        let path = std::env::var_os("PATH").unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "folder::tests::captured_git_returns_after_exit_when_a_background_child_keeps_stderr_open",
            ])
            .env(ROOT, root)
            .env(
                "PATH",
                std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path)))
                    .unwrap(),
            )
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn captured_clone_forces_english_messages_without_changing_locale_or_path_encoding() {
        const ROOT: &str = "LINA_TEST_CLONE_LOCALE";
        if let Some(mode) = std::env::var_os(ROOT) {
            let root = PathBuf::from(std::env::var_os("LINA_TEST_CLONE_LOCALE_DIR").unwrap());
            assert_eq!(std::env::var("LC_ALL").as_deref(), Ok("de_DE.UTF-8"));
            assert_eq!(std::env::var("LANGUAGE").as_deref(), Ok("de"));
            if mode == "fake" {
                let env_log = root.join("env.txt");
                let log = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .read(true)
                    .open(root.join("log.txt"))
                    .unwrap();
                let seal = Seal::for_clone(&root.join("node"), Uuid::new_v4()).unwrap();
                let remote = Remote::Outside("http://example.invalid/repo.git".to_owned());
                let clone_err = remote
                    .git_captured(&seal, &log, "clone", &["--", remote.url(), "."])
                    .await
                    .unwrap_err();
                assert!(
                    is_transient_clone_error(&clone_err.1),
                    "clone stderr not classified transient: {:?}",
                    clone_err.1
                );
                let ls_err = ask_origin_captured(&seal, &remote, "lina/task", &log)
                    .await
                    .err()
                    .expect("expected ls-remote error");
                assert!(
                    is_transient_clone_error(&ls_err.1),
                    "ls-remote stderr not classified transient: {:?}",
                    ls_err.1
                );
                let recorded = fs::read_to_string(&env_log).unwrap();
                assert_eq!(
                    recorded.matches("LC_ALL=\nLANGUAGE=\nLC_MESSAGES=C\nLC_CTYPE=de_DE.UTF-8\n").count(),
                    2,
                    "unexpected locale env passed to git:\n{recorded}"
                );
                assert_eq!(std::env::var("LC_ALL").as_deref(), Ok("de_DE.UTF-8"));
                assert_eq!(std::env::var("LANGUAGE").as_deref(), Ok("de"));
                // Full checkout_with_wait retry path must retry 3 times on clone.
                let temp_task = Uuid::new_v4();
                fs::create_dir_all(root.join("node/tasks")).unwrap();
                let folder = Folder::open(&root.join("node"), temp_task).unwrap();
                let given: Given = serde_json::from_value(serde_json::json!({
                    "run": Uuid::new_v4(),
                    "claim": Uuid::new_v4(),
                    "task": temp_task,
                    "repo": remote.url(),
                    "base": "main",
                }))
                .unwrap();
                let waits = std::sync::Arc::new(Mutex::new(Vec::<Duration>::new()));
                let seen = std::sync::Arc::clone(&waits);
                let err = folder
                    .checkout_with_wait(&given, None, disk::free, move |d| {
                        seen.lock().unwrap().push(d);
                        std::future::ready(())
                    })
                    .await
                    .err();
                assert!(matches!(err, Some(SetUp::Git(ref s)) if s == "clone"), "{err:?}");
                assert_eq!(*waits.lock().unwrap(), vec![crate::PAUSE, crate::PAUSE * 2]);
            } else {
                let origin = root.join("caf\u{00e9}-repo");
                write(&origin.join("na\u{00ef}ve.txt"), "utf8-ok\n");
                git_at(&origin, &["init", "-q", "-b", "main"]);
                git_at(&origin, &["add", "."]);
                git_at(&origin, &["commit", "-qm", "utf8"]);
                let task = Uuid::new_v4();
                fs::create_dir_all(root.join("node/tasks")).unwrap();
                let folder = Folder::open(&root.join("node"), task).unwrap();
                let given: Given = serde_json::from_value(serde_json::json!({
                    "run": Uuid::new_v4(),
                    "claim": Uuid::new_v4(),
                    "task": task,
                    "repo": origin,
                    "base": "main",
                }))
                .unwrap();
                let res = folder
                    .checkout_with_wait(&given, None, disk::free, |_| std::future::ready(()))
                    .await;
                assert!(res.is_ok(), "utf-8 checkout failed: {:?}", res.err());
                assert_eq!(
                    fs::read_to_string(folder.work.join("na\u{00ef}ve.txt")).unwrap(),
                    "utf8-ok\n"
                );
            }
            return;
        }
        let temp = TempDir::new("clone-locale");
        let (fake_root, real_root, bin) = (
            temp.path().join("fake"),
            temp.path().join("real"),
            temp.path().join("bin"),
        );
        fs::create_dir_all(&fake_root).unwrap();
        fs::create_dir_all(&real_root).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let env_log = fake_root.join("env.txt");
        script(
            &bin,
            "git",
            &format!(
                "#!/bin/sh\n\
                 for arg in \"$@\"; do\n\
                   case \"$arg\" in\n\
                     config) exit 1 ;;\n\
                     clone|ls-remote)\n\
                       printf 'LC_ALL=%s\\nLANGUAGE=%s\\nLC_MESSAGES=%s\\nLC_CTYPE=%s\\n' \"${{LC_ALL-}}\" \"${{LANGUAGE-}}\" \"${{LC_MESSAGES-}}\" \"${{LC_CTYPE-}}\" >> '{}'\n\
                       if {{ [ -n \"${{LC_ALL-}}\" ] && [ \"${{LC_ALL-}}\" != \"C\" ] && [ \"${{LC_ALL-}}\" != \"POSIX\" ]; }} ||\n\
                          {{ [ \"${{LC_MESSAGES-}}\" != \"C\" ] && [ \"${{LC_MESSAGES-}}\" != \"POSIX\" ]; }} ||\n\
                          [ -n \"${{LANGUAGE-}}\" ]; then\n\
                         echo \"fatal: Konnte auf 'http://example.invalid/repo' nicht zugreifen: Die angeforderte URL gab Fehler zurueck: 503\" >&2\n\
                       else\n\
                         echo \"fatal: unable to access 'http://example.invalid/repo': The requested URL returned error: 503\" >&2\n\
                       fi\n\
                       exit 128\n\
                       ;;\n\
                   esac\n\
                 done\n\
                 exit 1\n",
                env_log.display()
            ),
        );
        let path = std::env::var_os("PATH").unwrap();
        let fake_out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "folder::tests::captured_clone_forces_english_messages_without_changing_locale_or_path_encoding",
            ])
            .env(ROOT, "fake")
            .env("LINA_TEST_CLONE_LOCALE_DIR", &fake_root)
            .env("LC_ALL", "de_DE.UTF-8")
            .env("LANGUAGE", "de")
            .env("LANG", "de_DE.UTF-8")
            .env_remove("LC_CTYPE")
            .env_remove("LC_MESSAGES")
            .env(
                "PATH",
                std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path)))
                    .unwrap(),
            )
            .output()
            .unwrap();
        assert!(
            fake_out.status.success(),
            "fake locale stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&fake_out.stdout),
            String::from_utf8_lossy(&fake_out.stderr)
        );
        let real_out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "folder::tests::captured_clone_forces_english_messages_without_changing_locale_or_path_encoding",
            ])
            .env(ROOT, "real")
            .env("LINA_TEST_CLONE_LOCALE_DIR", &real_root)
            .env("LC_ALL", "de_DE.UTF-8")
            .env("LANGUAGE", "de")
            .env("LANG", "de_DE.UTF-8")
            .env_remove("LC_CTYPE")
            .env_remove("LC_MESSAGES")
            .output()
            .unwrap();
        assert!(
            real_out.status.success(),
            "real locale stdout: {}\nstderr: {}",
            String::from_utf8_lossy(&real_out.stdout),
            String::from_utf8_lossy(&real_out.stderr)
        );
    }

    #[tokio::test]
    async fn a_missing_pinned_commit_is_recorded_without_masking_a_full_disk() {
        let temp = TempDir::new("missing-pinned-commit");
        let (folder, mut given, _origin) = before_the_first_clone(temp.path(), "none");
        let missing = "e".repeat(40);
        given.pinned = Some(
            serde_json::from_value(serde_json::json!({"node": "n", "setup": "s", "checkout": missing}))
                .unwrap(),
        );
        let err = folder
            .checkout_with(&given, None, |_| Ok(CLONE_KEEPS_FREE + 1))
            .await
            .err();
        assert!(matches!(err, Some(SetUp::Git(ref step)) if step == "checkout"), "{err:?}");
        assert_eq!(folder.missing_commit().as_deref(), Some(missing.as_str()));
        let log = fs::read_to_string(folder.root.join(LOG)).unwrap();
        assert!(
            log.contains(&format!("pinned commit {missing} is not in origin")),
            "{log}"
        );
        let full = folder
            .checkout_with(&given, None, |_| Ok(CLONE_KEEPS_FREE))
            .await
            .err();
        assert!(
            matches!(full, Some(SetUp::Io(ref e)) if e.kind() == io::ErrorKind::StorageFull),
            "{full:?}"
        );
        assert_eq!(folder.missing_commit(), None);
        // Clearing on the next attempt prevents stale state from leaking to unrelated failures.
        given.pinned = None;
        given.repo = Some(temp.path().join("nowhere").display().to_string());
        let _ = folder
            .checkout_with(&given, None, |_| Ok(CLONE_KEEPS_FREE + 1))
            .await;
        assert_eq!(folder.missing_commit(), None);
    }

    #[tokio::test]
    async fn a_missing_pinned_commit_is_not_retried_and_a_transient_failure_clears_missing_commit() {
        use std::sync::{Arc, Mutex};

        let recorder = || {
            let waits = Arc::new(Mutex::new(Vec::<Duration>::new()));
            let log = Arc::clone(&waits);
            let wait = move |d: Duration| {
                log.lock().unwrap().push(d);
                std::future::ready(())
            };
            (waits, wait)
        };

        let temp = TempDir::new("missing-vs-transient");
        let (_, bare, mut given) = area_and_run(temp.path());
        let missing = "f".repeat(40);
        given.pinned = Some(
            serde_json::from_value(serde_json::json!({"node": "n", "setup": "s", "checkout": missing}))
                .unwrap(),
        );
        let folder = Folder::open(&temp.path().join("node"), given.task).unwrap();

        let (core, _hits) = flaky_repo(&bare, given.claim, vec![]);
        let (waits, wait) = recorder();
        let err = folder
            .checkout_with_wait(&given, core.repository(&given), disk::free, wait)
            .await
            .err();
        assert!(matches!(err, Some(SetUp::Git(ref step)) if step == "checkout"), "{err:?}");
        assert!(waits.lock().unwrap().is_empty(), "missing commit must not be retried");
        assert_eq!(folder.missing_commit().as_deref(), Some(missing.as_str()));

        // A subsequent transient failure on the same folder (pinned) must not leave stale missing_commit.
        let (core, _hits) = flaky_repo(&bare, given.claim, vec![503]);
        let (waits, wait) = recorder();
        let err = folder
            .checkout_with_wait(&given, core.repository(&given), disk::free, wait)
            .await
            .err();
        assert!(matches!(err, Some(SetUp::Git(ref step)) if step == "clone"), "{err:?}");
        assert!(waits.lock().unwrap().is_empty(), "pinned run must not retry transient clone");
        assert_eq!(folder.missing_commit(), None);
    }
}
