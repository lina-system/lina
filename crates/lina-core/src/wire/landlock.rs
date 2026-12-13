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

    pub struct Ruleset {
        fd: OwnedFd,
        handled: u64,
    }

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
        let ruleset = Ruleset {
            fd: owned(fd)?,
            handled,
        };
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
            self.rule(&open_path(path, 0)?, access)
        }

        fn rule(&self, parent: &OwnedFd, access: u64) -> io::Result<()> {
            let attr = PathBeneathAttr {
                allowed_access: access,
                parent_fd: parent.as_raw_fd(),
            };
            // SAFETY: attr outlives the call; the kernel reads it whole.
            let added = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    self.fd.as_raw_fd(),
                    RULE_PATH_BENEATH,
                    &raw const attr,
                    0,
                )
            };
            checked(added)
        }

        /// Allow writes to the one existing path the person allowed this run (lina#403): a file takes only the rights
        /// a file has, a folder takes all. `path` must be canonical. The rule is made on the descriptor opened here,
        /// never on a link: the last part may not be one, and the descriptor must still be at `path`.
        pub fn allow_target(&self, path: &Path) -> io::Result<()> {
            let target = open_path(path, libc::O_NOFOLLOW)?;
            let at = std::fs::read_link(format!("/proc/self/fd/{}", target.as_raw_fd()))?;
            if at != path {
                return Err(io::Error::other(format!(
                    "the allowed path {} is not where it was checked",
                    path.display()
                )));
            }
            // SAFETY: fstat fills the zeroed struct it is given.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            checked(unsafe { libc::fstat(target.as_raw_fd(), &raw mut st) }.into())?;
            let access = match st.st_mode & libc::S_IFMT {
                libc::S_IFDIR => self.handled,
                libc::S_IFREG => self.handled & (WRITE_FILE | TRUNCATE),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "the allowed path {} is not a file or a folder",
                            path.display()
                        ),
                    ));
                }
            };
            self.rule(&target, access)
        }

        /// Child fd and `pre_exec` closure clearing `CLOEXEC` (kernel returns ruleset descriptors closed on exec).
        pub fn inherited(&self) -> (i32, impl FnMut() -> io::Result<()> + Send + Sync + 'static) {
            let fd = self.fd.as_raw_fd();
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
                libc::syscall(libc::SYS_landlock_restrict_self, self.fd.as_raw_fd(), 0)
            })
        }
    }

    fn open_path(path: &Path, flags: libc::c_int) -> io::Result<OwnedFd> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: path is a NUL-ended string that outlives the call.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC | flags) };
        owned(fd.into())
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
        pub fn allow_target(&self, _: &Path) -> io::Result<()> { match *self {} }
    }
    pub fn ruleset(_: &[&Path]) -> io::Result<Option<Ruleset>> { Ok(None) }
}
