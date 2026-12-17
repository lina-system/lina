//! Landlock filesystem confinement on Linux. [`ruleset`] restricts writes to the scratch/target folders and leaves
//! reads and execution unchanged; the engine inherits its fd via [`Ruleset::inherited`]. [`sealed`] also restricts
//! reads and execution, for commands that must not see the rest of the machine.

#[cfg(target_os = "linux")]
pub use linux::{
    available, ephemeral_bind, net_available, outbound_only, ruleset, ruleset_with_outbound, sealed,
};

#[cfg(not(target_os = "linux"))]
pub use other::{available, net_available, outbound_only, ruleset, ruleset_with_outbound, sealed};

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
    const RULE_NET_PORT: libc::c_int = 2;
    const EXECUTE: u64 = 1 << 0;
    const WRITE_FILE: u64 = 1 << 1;
    const READ_FILE: u64 = 1 << 2;
    const READ_DIR: u64 = 1 << 3;
    const READ: u64 = EXECUTE | READ_FILE | READ_DIR;
    const CHANGES: u64 = WRITE_FILE | 0b1_1111_1111 << 4;
    const REFER: u64 = 1 << 13;
    const TRUNCATE: u64 = 1 << 14;
    const FILE_RIGHTS: u64 = EXECUTE | WRITE_FILE | READ_FILE | TRUNCATE;
    const NET_BIND_TCP: u64 = 1;
    const NET_CONNECT_TCP: u64 = 1 << 1;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
        handled_access_net: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    #[repr(C, packed)]
    struct NetPortAttr {
        allowed_access: u64,
        port: u64,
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

    /// Whether Landlock ABI v4+ (TCP port confinement) is supported by this kernel.
    pub fn net_available() -> bool {
        *ABI >= 4
    }

    pub struct Ruleset {
        fd: OwnedFd,
        handled: u64,
    }

    fn changes() -> u64 {
        CHANGES | if *ABI >= 2 { REFER } else { 0 } | if *ABI >= 3 { TRUNCATE } else { 0 }
    }

    fn create(handled_fs: u64, handled_net: u64) -> io::Result<Ruleset> {
        let attr = RulesetAttr {
            handled_access_fs: handled_fs,
            handled_access_net: handled_net,
        };
        let attr_size = if handled_net != 0 {
            size_of::<RulesetAttr>()
        } else {
            size_of::<u64>()
        };
        // SAFETY: attr outlives the call, and attr_size is <= size_of::<RulesetAttr>().
        let fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &raw const attr,
                attr_size,
                0,
            )
        };
        Ok(Ruleset {
            fd: owned(fd)?,
            handled: handled_fs,
        })
    }

    pub fn ruleset(folders: &[&Path]) -> io::Result<Option<Ruleset>> {
        if !available() {
            return Ok(None);
        }
        let handled = changes();
        let ruleset = create(handled, 0)?;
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

    /// Command listeners may request a kernel-assigned port, never reserve a known service port.
    pub fn ephemeral_bind() -> io::Result<Ruleset> {
        let ruleset = create(0, NET_BIND_TCP)?;
        ruleset.allow_tcp_port(NET_BIND_TCP, 0)?;
        Ok(ruleset)
    }

    /// Filesystem write confinement combined with outbound TCP restriction to `ports`.
    /// Fails closed with `Unsupported` when the kernel lacks Landlock ABI v4+.
    pub fn ruleset_with_outbound(folders: &[&Path], ports: &[u16]) -> io::Result<Ruleset> {
        if !net_available() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "whole-device outbound gate requires Landlock ABI v4+ (Linux 6.7+) or a container slot",
            ));
        }
        let handled = changes();
        let ruleset = create(handled, NET_CONNECT_TCP)?;
        for folder in folders {
            let access = if folder.is_dir() {
                handled
            } else {
                handled & (WRITE_FILE | TRUNCATE)
            };
            ruleset.allow(folder, access)?;
        }
        for device in ["/dev/null", "/dev/tty", "/dev/ptmx", "/dev/pts"] {
            ruleset.allow(Path::new(device), handled & (WRITE_FILE | TRUNCATE))?;
        }
        for &port in ports {
            ruleset.allow_tcp_port(NET_CONNECT_TCP, port)?;
        }
        Ok(ruleset)
    }

    /// Outbound TCP restriction to `ports` without filesystem rules (for tools that
    /// already confine their own writes). Fails closed when the kernel lacks Landlock ABI v4+.
    pub fn outbound_only(ports: &[u16]) -> io::Result<Ruleset> {
        if !net_available() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "whole-device outbound gate requires Landlock ABI v4+ (Linux 6.7+) or a container slot",
            ));
        }
        let ruleset = create(0, NET_CONNECT_TCP)?;
        for &port in ports {
            ruleset.allow_tcp_port(NET_CONNECT_TCP, port)?;
        }
        Ok(ruleset)
    }

    /// Reads and runs programs only beneath `read`, and also changes files beneath `write`. A path that is a file
    /// takes only the rights a file has. [`Ruleset::restrict_with_own_proc`] adds the process's own `/proc/self`.
    pub fn sealed(read: &[&Path], write: &[&Path]) -> io::Result<Option<Ruleset>> {
        if !available() {
            return Ok(None);
        }
        let changes = changes();
        let ruleset = create(READ | changes, 0)?;
        for (paths, access) in [(read, READ), (write, READ | changes)] {
            for path in paths {
                let access = if path.is_dir() {
                    access
                } else {
                    access & FILE_RIGHTS
                };
                ruleset.allow(path, access)?;
            }
        }
        Ok(Some(ruleset))
    }

    impl Ruleset {
        fn allow(&self, path: &Path, access: u64) -> io::Result<()> {
            self.add(&open_path(path, 0)?, access)
        }

        fn add(&self, parent: &OwnedFd, access: u64) -> io::Result<()> {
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
                libc::S_IFREG => self.handled & (READ_FILE | WRITE_FILE | TRUNCATE),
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
            self.add(&target, access)
        }

        /// Child fd and `pre_exec` closure clearing `CLOEXEC` (kernel returns ruleset descriptors closed on exec).
        pub fn inherited(&self) -> (i32, impl FnMut() -> io::Result<()> + Send + Sync + 'static) {
            let fd = self.fd.as_raw_fd();
            // SAFETY: one fcntl on an integer, which may run after fork.
            (fd, move || {
                checked(unsafe { libc::fcntl(fd, libc::F_SETFD, 0) }.into())
            })
        }

        fn allow_tcp_port(&self, access: u64, port: u16) -> io::Result<()> {
            let attr = NetPortAttr {
                allowed_access: access,
                port: u64::from(port),
            };
            // SAFETY: attr outlives the call; the kernel reads it whole.
            let added = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    self.fd.as_raw_fd(),
                    RULE_NET_PORT,
                    &raw const attr,
                    0,
                )
            };
            checked(added)
        }

        /// Confine this process permanently; two allocation-free syscalls safe after fork.
        pub fn restrict(&self) -> io::Result<()> {
            // SAFETY: plain syscalls on integers; Landlock needs no_new_privs without CAP_SYS_ADMIN.
            checked(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) }.into())?;
            checked(unsafe {
                libc::syscall(libc::SYS_landlock_restrict_self, self.fd.as_raw_fd(), 0)
            })
        }

        /// Confine this process with Landlock plus a seccomp filter that blocks non-TCP IPv4/IPv6
        /// sockets (UDP, raw), packet sockets, and `io_uring_setup`. Allocation-free for `pre_exec`.
        pub fn restrict_with_outbound(&self) -> io::Result<()> {
            self.restrict()?;
            let filter = outbound_socket_filter();
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_ptr().cast_mut(),
            };
            // SAFETY: program points at the stack-resident filter, and `self.restrict()` set no_new_privs.
            checked(unsafe {
                libc::syscall(
                    libc::SYS_seccomp,
                    libc::SECCOMP_SET_MODE_FILTER,
                    0,
                    &raw const program,
                )
            })
        }

        /// [`Ruleset::restrict`] after letting the process read its own `/proc/self`, which names a different
        /// folder in each process and so can only be opened after fork. Allocation-free.
        pub fn restrict_with_own_proc(&self) -> io::Result<()> {
            // SAFETY: a NUL-ended literal path.
            let fd = unsafe { libc::open(c"/proc/self".as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            self.add(&owned(fd.into())?, READ)?;
            self.restrict()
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

    /// Allocation-free seccomp-bpf filter blocking `io_uring_setup`, `AF_PACKET`, and any
    /// non-`SOCK_STREAM` IPv4/IPv6 socket (closing UDP and raw socket bypasses alongside Landlock
    /// TCP port rules).
    fn outbound_socket_filter() -> [libc::sock_filter; 16] {
        #[cfg(target_arch = "x86_64")]
        const AUDIT_ARCH: u32 = 0xc000_003e;
        #[cfg(target_arch = "aarch64")]
        const AUDIT_ARCH: u32 = 0xc000_00b7;
        const X32: u32 = 0x4000_0000;
        let op = |code: u32, k: u32, jt: u8, jf: u8| libc::sock_filter {
            code: code as u16,
            jt,
            jf,
            k,
        };
        let (ld, jeq, jge, alu_and, ret) = (
            libc::BPF_LD | libc::BPF_W | libc::BPF_ABS,
            libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
            libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K,
            libc::BPF_ALU | libc::BPF_AND | libc::BPF_K,
            libc::BPF_RET | libc::BPF_K,
        );
        [
            op(ld, 4, 0, 0),
            op(jeq, AUDIT_ARCH, 1, 0),
            op(ret, libc::SECCOMP_RET_KILL_PROCESS, 0, 0),
            op(ld, 0, 0, 0),
            op(jge, X32, 10, 0),
            op(jeq, libc::SYS_io_uring_setup as u32, 9, 0),
            op(jeq, libc::SYS_socket as u32, 0, 7),
            op(ld, 16, 0, 0),
            op(jeq, libc::AF_PACKET as u32, 6, 0),
            op(jeq, libc::AF_INET as u32, 1, 0),
            op(jeq, libc::AF_INET6 as u32, 0, 3),
            op(ld, 24, 0, 0),
            op(alu_and, 0xff, 0, 0),
            op(jeq, libc::SOCK_STREAM as u32, 0, 1),
            op(ret, libc::SECCOMP_RET_ALLOW, 0, 0),
            op(ret, libc::SECCOMP_RET_ERRNO | libc::EACCES as u32, 0, 0),
        ]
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
    pub fn net_available() -> bool { false }
    pub enum Ruleset {}
    impl Ruleset {
        pub fn restrict(&self) -> io::Result<()> { match *self {} }
        pub fn restrict_with_outbound(&self) -> io::Result<()> { match *self {} }
        pub fn restrict_with_own_proc(&self) -> io::Result<()> { match *self {} }
        pub fn inherited(&self) -> (i32, fn() -> io::Result<()>) { match *self {} }
        pub fn allow_target(&self, _: &Path) -> io::Result<()> { match *self {} }
    }
    pub fn ruleset(_: &[&Path]) -> io::Result<Option<Ruleset>> { Ok(None) }
    pub fn ruleset_with_outbound(_: &[&Path], _: &[u16]) -> io::Result<Ruleset> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "whole-device outbound gate requires Landlock ABI v4+ (Linux 6.7+) or a container slot"))
    }
    pub fn outbound_only(_: &[u16]) -> io::Result<Ruleset> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "whole-device outbound gate requires Landlock ABI v4+ (Linux 6.7+) or a container slot"))
    }
    pub fn sealed(_: &[&Path], _: &[&Path]) -> io::Result<Option<Ruleset>> { Ok(None) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_enforcement_fails_closed_when_landlock_net_is_unavailable() {
        let res = outbound_only(&[43210, 43211]);
        if net_available() {
            assert!(
                res.is_ok(),
                "expected Landlock ABI v4+ ruleset: {:?}",
                res.err()
            );
        } else {
            let err = res
                .err()
                .expect("must fail closed without Landlock ABI v4+");
            assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        }
    }
}
