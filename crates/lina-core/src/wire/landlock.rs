//! Landlock filesystem write confinement on Linux: restricts commands to the scratch/target folders while leaving
//! reads and execution unchanged. The engine inherits the ruleset fd via [`Ruleset::inherited`].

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

    const CREATE_RULESET_VERSION: u32 = 1;
    const RULE_PATH_BENEATH: libc::c_int = 1;
    const WRITE_FILE: u64 = 1 << 1;
    const CHANGES: u64 = WRITE_FILE | 0b1_1111_1111 << 4;
    const REFER: u64 = 1 << 13;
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

    static ABI: LazyLock<i64> = LazyLock::new(|| {
        // SAFETY: the version query reads no memory.
        unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0,
                CREATE_RULESET_VERSION,
            )
        }
        .max(0)
    });

    pub fn available() -> bool {
        *ABI > 0
    }

    pub struct Ruleset(OwnedFd);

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
            // A single file allowed to a run (lina#403) takes only the rights a file has; Landlock refuses the rest.
            let access = if folder.is_dir() {
                handled
            } else {
                handled & (WRITE_FILE | TRUNCATE)
            };
            ruleset.allow(folder, access)?;
        }
        // Terminals a tool opens for its commands write through these pty devices too.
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

        /// Child fd and `pre_exec` closure clearing `CLOEXEC` (kernel returns ruleset descriptors closed on exec).
        pub fn inherited(&self) -> (i32, impl FnMut() -> io::Result<()> + Send + Sync + 'static) {
            let fd = self.0.as_raw_fd();
            // SAFETY: one fcntl on an integer, which may run after fork.
            (fd, move || {
                checked(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }.into())
            })
        }

        /// Confine this process permanently; two allocation-free syscalls safe after fork.
        pub fn restrict(&self) -> io::Result<()> {
            // SAFETY: plain syscalls on integers; Landlock needs no_new_privs without CAP_SYS_ADMIN.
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
#[rustfmt::skip]
mod other {
    use std::io;
    use std::path::Path;

    pub fn available() -> bool { false }
    pub enum Ruleset {}
    impl Ruleset {
        pub fn restrict(&self) -> io::Result<()> { match *self {} }
        pub fn inherited(&self) -> (i32, fn() -> io::Result<()>) { match *self {} }
    }
    pub fn ruleset(_: &[&Path]) -> io::Result<Option<Ruleset>> { Ok(None) }
}
