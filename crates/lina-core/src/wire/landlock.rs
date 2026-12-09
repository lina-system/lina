//! A command's writes, held by the operating system to its conversation's scratch folder, or a run's to its folders
//! (the runner's `hold`): Landlock on Linux. Reads, runs and everything else stay as they were. The core makes the rules. Its own terminal puts them on its shell between
//! fork and exec; the engine inherits the ruleset as a descriptor ([`Ruleset::inherited`]) and puts it on the threads
//! its shell runs on, so the shell and every program it starts are held.

#[cfg(target_os = "linux")]
pub use linux::{available, ruleset};

#[cfg(not(target_os = "linux"))]
pub use other::{available, ruleset};

#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::LazyLock;

    // The kernel's Landlock ABI, from <linux/landlock.h>; libc has the syscall numbers only.
    const CREATE_RULESET_VERSION: u32 = 1;
    const RULE_PATH_BENEATH: libc::c_int = 1;
    const WRITE_FILE: u64 = 1 << 1;
    /// Every right that changes the file system, from ABI 1: write a file, remove and make entries of each kind.
    const CHANGES: u64 = WRITE_FILE | 0b1_1111_1111 << 4;
    /// Link or rename across folders, from ABI 2.
    const REFER: u64 = 1 << 13;
    /// Truncate, from ABI 3.
    const TRUNCATE: u64 = 1 << 14;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    /// The Landlock ABI of the running kernel, 0 when it has none or it is turned off.
    static ABI: LazyLock<i64> = LazyLock::new(|| {
        // SAFETY: the version query reads no memory.
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0,
                CREATE_RULESET_VERSION,
            )
        };
        abi.max(0)
    });

    pub fn available() -> bool {
        *ABI > 0
    }

    /// A ruleset made in the core, put on the shell between fork and exec.
    pub struct Ruleset(OwnedFd);

    /// The rules that let a process change only what is under `folders`, and write `/dev/null` and terminals, or None
    /// without Landlock.
    pub fn ruleset(folders: &[&Path]) -> io::Result<Option<Ruleset>> {
        if !available() {
            return Ok(None);
        }
        let handled =
            CHANGES | if *ABI >= 2 { REFER } else { 0 } | if *ABI >= 3 { TRUNCATE } else { 0 };
        let attr = RulesetAttr {
            handled_access_fs: handled,
        };
        // SAFETY: attr outlives the call, and its size is passed with it.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const attr,
                size_of::<RulesetAttr>(),
                0,
            )
        };
        let ruleset = Ruleset(owned(fd)?);
        for folder in folders {
            ruleset.allow(folder, handled)?;
        }
        // A terminal a tool opens for its commands is written through these: the pty pair is a file write too.
        for device in ["/dev/null", "/dev/tty", "/dev/ptmx", "/dev/pts"] {
            ruleset.allow(Path::new(device), handled & (WRITE_FILE | TRUNCATE))?;
        }
        Ok(Some(ruleset))
    }

    impl Ruleset {
        fn allow(&self, path: &Path, access: u64) -> io::Result<()> {
            let path = CString::new(path.as_os_str().as_bytes())?;
            // SAFETY: path is a NUL-ended string that outlives the call.
            let fd = unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            let parent = owned(fd.into())?;
            let attr = PathBeneathAttr {
                allowed_access: access,
                parent_fd: parent.as_raw_fd(),
            };
            // SAFETY: attr outlives the call; the kernel reads it whole.
            let added = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    self.0.as_raw_fd(),
                    RULE_PATH_BENEATH,
                    &raw const attr,
                    0,
                )
            };
            checked(added)
        }

        /// The descriptor's number in a child that inherits it. `inherit` runs in that child after fork and before
        /// exec: the kernel hands a ruleset out closed on exec.
        pub fn inherited(&self) -> (i32, impl FnMut() -> io::Result<()> + Send + Sync + 'static) {
            let fd = self.0.as_raw_fd();
            // SAFETY: one fcntl on an integer, which may run after fork.
            (fd, move || {
                checked(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }.into())
            })
        }

        /// Puts the rules on this process for good. Two syscalls and no allocation, so it may run after fork.
        pub fn restrict(&self) -> io::Result<()> {
            // SAFETY: plain syscalls on integers; Landlock needs no_new_privs from a process without CAP_SYS_ADMIN.
            checked(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }.into())?;
            checked(unsafe {
                libc::syscall(libc::SYS_landlock_restrict_self, self.0.as_raw_fd(), 0)
            })
        }
    }

    fn owned(fd: libc::c_long) -> io::Result<OwnedFd> {
        let fd = i32::try_from(fd).map_err(|_| io::Error::last_os_error())?;
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel just returned this descriptor, and nothing else owns it.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    fn checked(result: libc::c_long) -> io::Result<()> {
        if result < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod other {
    use std::io;
    use std::path::Path;

    pub fn available() -> bool {
        false
    }

    pub enum Ruleset {}

    impl Ruleset {
        pub fn restrict(&self) -> io::Result<()> {
            match *self {}
        }

        pub fn inherited(&self) -> (i32, fn() -> io::Result<()>) {
            match *self {}
        }
    }

    pub fn ruleset(_: &[&Path]) -> io::Result<Option<Ruleset>> {
        Ok(None)
    }
}
