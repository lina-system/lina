use std::ffi::{CString, OsStr};
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{AtFlags, fstat, linkat, statat, unlinkat};
use uuid::Uuid;

// Darwin denies execve on /dev/fd. Keep a private name for the approved inode until
// the interpreter has finished opening it, even if the installed name is replaced.
pub(super) struct Executable {
    dir: OwnedFd,
    name: CString,
}

impl Executable {
    pub(super) fn pin(
        root: &OwnedFd,
        parent: &OwnedFd,
        leaf: &OsStr,
        file: &std::fs::File,
    ) -> Option<Self> {
        let dir = root.as_fd().try_clone_to_owned().ok()?;
        let name = CString::new(format!(".check-{}", Uuid::new_v4())).ok()?;
        linkat(parent, leaf, &dir, &name, AtFlags::empty()).ok()?;
        let link = Self { dir, name };
        let pinned = statat(&link.dir, &link.name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        let opened = fstat(file).ok()?;
        (pinned.st_dev == opened.st_dev && pinned.st_ino == opened.st_ino).then_some(link)
    }

    pub(super) fn as_ptr(&self) -> *const libc::c_char {
        self.name.as_ptr()
    }
}

impl Drop for Executable {
    fn drop(&mut self) {
        if let Err(error) = unlinkat(&self.dir, &self.name, AtFlags::empty()) {
            eprintln!("lina-core: removing a temporary routine check link: {error}");
        }
    }
}
