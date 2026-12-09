//! Writes the runner makes in a folder the tool also writes, such as work/. Each folder on the way is opened from the
//! one before it with no link followed, and the last name is made, replaced or removed inside that open folder. A link
//! the tool left there, or swaps in while the runner writes, ends the write with an error instead of leading it out.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Component, Path};

use rustix::fs::{self as at, AtFlags, CWD, Mode, OFlags};
use rustix::io::Errno;
use uuid::Uuid;

const FOLDER: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// The modes of the files the runner writes, before the umask.
pub const FILE: Mode = Mode::from_raw_mode(0o666);
pub const READ_ONLY: Mode = Mode::from_raw_mode(0o444);
pub const EXECUTABLE: Mode = Mode::from_raw_mode(0o777);

pub struct Dir(OwnedFd);

impl Dir {
    /// `relative` under `root`, each missing folder made. `root` is the runner's own and is opened by its path.
    pub fn open(root: &Path, relative: impl AsRef<Path>) -> io::Result<Self> {
        Self(at::openat(
            CWD,
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?)
        .at(relative)
    }

    /// `relative` under this folder, each missing folder made.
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

    /// The folder `name` in this one, made if it is missing.
    pub fn sub(&self, name: impl AsRef<OsStr>) -> io::Result<Self> {
        let name = name.as_ref();
        match at::mkdirat(&self.0, name, Mode::from_raw_mode(0o777)) {
            Ok(()) | Err(Errno::EXIST) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(Self(at::openat(&self.0, name, FOLDER, Mode::empty())?))
    }

    /// The file `name`, or None when there is none.
    pub fn read(&self, name: impl AsRef<OsStr>) -> io::Result<Option<Vec<u8>>> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match at::openat(&self.0, name.as_ref(), flags, Mode::empty()) {
            Ok(fd) => {
                let mut bytes = Vec::new();
                File::from(fd).read_to_end(&mut bytes)?;
                Ok(Some(bytes))
            }
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Makes `name` hold `bytes`. Written beside it and renamed over it, so what was there, a link or a file linked
    /// from elsewhere, is replaced and never written through.
    pub fn write(&self, name: impl AsRef<OsStr>, bytes: &[u8]) -> io::Result<()> {
        self.write_with(name, bytes, FILE)
    }

    /// [`Dir::write`] with the file's mode.
    pub fn write_with(&self, name: impl AsRef<OsStr>, bytes: &[u8], mode: Mode) -> io::Result<()> {
        let temporary = format!(".lina-runner-{}", Uuid::new_v4());
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = at::openat(&self.0, &temporary, flags, mode)?;
        if let Err(error) = File::from(fd).write_all(bytes) {
            let _ = at::unlinkat(&self.0, &temporary, AtFlags::empty());
            return Err(error);
        }
        at::renameat(&self.0, &temporary, &self.0, name.as_ref()).map_err(Into::into)
    }

    /// Links the file at `from`, a path of the runner's, in as `name`; a copy across filesystems. A name already
    /// there is kept: it is the same object.
    pub fn link(&self, from: &Path, name: impl AsRef<OsStr>) -> io::Result<()> {
        match at::linkat(CWD, from, &self.0, name.as_ref(), AtFlags::empty()) {
            Ok(()) | Err(Errno::EXIST) => Ok(()),
            Err(Errno::XDEV) => self.write(name, &fs::read(from)?),
            Err(error) => Err(error.into()),
        }
    }

    /// Removes `name` and, for a folder, everything in it. A link is removed, not followed.
    pub fn remove(&self, name: impl AsRef<OsStr>) -> io::Result<()> {
        let name = name.as_ref();
        match at::unlinkat(&self.0, name, AtFlags::empty()) {
            Ok(()) | Err(Errno::NOENT) => return Ok(()),
            // A folder: EISDIR on Linux, EPERM on macOS.
            Err(Errno::ISDIR | Errno::PERM) => {}
            Err(error) => return Err(error.into()),
        }
        let folder = Self(at::openat(&self.0, name, FOLDER, Mode::empty())?);
        let mut names = Vec::new();
        for entry in at::Dir::read_from(&folder.0)? {
            let entry = entry?;
            let entry = entry.file_name().to_bytes();
            if entry != b"." && entry != b".." {
                names.push(OsStr::from_bytes(entry).to_owned());
            }
        }
        for entry in names {
            folder.remove(entry)?;
        }
        at::unlinkat(&self.0, name, AtFlags::REMOVEDIR).map_err(Into::into)
    }
}
