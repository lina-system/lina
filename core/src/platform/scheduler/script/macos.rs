use std::ffi::{CString, OsStr};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use rustix::fs::{AtFlags, Mode, OFlags, fstat, linkat, open, statat, unlinkat};
use uuid::Uuid;

// Darwin denies execve on /dev/fd. Keep a private name for the approved inode until
// the interpreter has finished opening it, even if the installed name is replaced.
pub(super) struct Executable {
    dir: OwnedFd,
    name: String,
    path: CString,
}

impl Executable {
    pub(super) fn pin(
        home: &Path,
        parent: &OwnedFd,
        leaf: &OsStr,
        file: &std::fs::File,
    ) -> Option<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let dir = open(home, flags, Mode::empty()).ok()?;
        let name = format!(".check-{}", Uuid::new_v4());
        let path = CString::new(home.join(&name).as_os_str().as_bytes()).ok()?;
        linkat(parent, leaf, &dir, &name, AtFlags::empty()).ok()?;
        let link = Self { dir, name, path };
        let pinned = statat(&link.dir, &link.name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        let opened = fstat(file).ok()?;
        (pinned.st_dev == opened.st_dev && pinned.st_ino == opened.st_ino).then_some(link)
    }

    pub(super) fn as_ptr(&self) -> *const libc::c_char {
        self.path.as_ptr()
    }
}

impl Drop for Executable {
    fn drop(&mut self) {
        if let Err(error) = unlinkat(&self.dir, &self.name, AtFlags::empty()) {
            eprintln!("lina-core: removing a temporary routine check link: {error}");
        }
    }
}
