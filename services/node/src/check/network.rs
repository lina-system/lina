//! Only the forked child enters the namespaces. Report setup failures before exec
//! on a close-on-exec pipe that the checked program cannot write.

use std::ffi::CStr;
use std::io::{self, PipeReader, Read};
use std::os::fd::{FromRawFd, OwnedFd};
use std::process::Stdio;

use tokio::process::Command;

use super::{UNSEALED, deny, socket_filter};

/// The step AppArmor refuses when it restricts user namespaces: `unshare` itself still succeeds.
pub(super) const LO_UP: &str = "lo SIOCSIFFLAGS";
const STEPS: [&str; 8] = [
    "unshare",
    "lo socket",
    "lo SIOCGIFFLAGS",
    LO_UP,
    "uid_map",
    "setgroups",
    "gid_map",
    "Landlock bind",
];
/// The one step after the namespaces are complete.
const BIND: u8 = 7;
const REFUSED: &str = "the node could not create the check's private user and network namespace";

fn write_map(path: &CStr, bytes: &[u8]) -> Result<(), i32> {
    // SAFETY: path is NUL terminated and the returned descriptor is uniquely owned.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(errno());
    }
    // SAFETY: open succeeded and no other owner exists.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    rustix::io::write(fd, bytes)
        .map_err(|e| e.raw_os_error())
        .and_then(|n| (n == bytes.len()).then_some(()).ok_or(libc::EIO))
}

fn errno() -> i32 {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

fn setup(uid: &[u8], gid: &[u8]) -> Result<(), (u8, i32)> {
    // SAFETY: integer flags only. Never open the control socket in the parent network.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNET) } < 0 {
        return Err((0, errno()));
    }
    // SAFETY: integer arguments only.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err((1, errno()));
    }
    // SAFETY: the newly opened socket has one owner.
    let socket = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: zero is valid for ifreq's name and flags, including the trailing NUL.
    let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
    req.ifr_name[0] = b'l' as libc::c_char;
    req.ifr_name[1] = b'o' as libc::c_char;
    // SAFETY: both ioctls take a live, aligned ifreq. GET initializes the flags member.
    if unsafe { libc::ioctl(fd, libc::SIOCGIFFLAGS, &raw mut req) } < 0 {
        return Err((2, errno()));
    }
    // SAFETY: the successful GET selected this union member.
    unsafe { req.ifr_ifru.ifru_flags |= libc::IFF_UP as libc::c_short };
    // SAFETY: same socket and initialized ifreq as above.
    if unsafe { libc::ioctl(fd, libc::SIOCSIFFLAGS, &raw mut req) } < 0 {
        return Err((3, errno()));
    }
    drop(socket);
    write_map(c"/proc/self/uid_map", uid).map_err(|e| (4, e))?;
    write_map(c"/proc/self/setgroups", b"deny").map_err(|e| (5, e))?;
    write_map(c"/proc/self/gid_map", gid).map_err(|e| (6, e))
}

pub(super) enum Mode {
    Private,
    Offline,
}

pub(super) fn prepare(cmd: &mut Command, mode: Mode) -> io::Result<Option<PipeReader>> {
    let filter = socket_filter(matches!(mode, Mode::Private));
    // SAFETY: only allocation-free syscalls and stack data between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let report = match mode {
        Mode::Private => Some(private(cmd)?),
        Mode::Offline => None,
    };
    // SAFETY: the capability buffers and filter stay live throughout their syscalls.
    unsafe {
        cmd.pre_exec(move || {
            // Linux capability v3 uses a two-word header and two triples of u32.
            let header = [0x2008_0522_u32, 0];
            let empty = [0_u32; 6];
            if libc::syscall(libc::SYS_capset, header.as_ptr(), empty.as_ptr()) < 0 {
                return Err(io::Error::last_os_error());
            }
            deny(&filter)
        });
    }
    Ok(report)
}

fn private(cmd: &mut Command) -> io::Result<PipeReader> {
    let (reader, writer) = io::pipe()?;
    // Map only the invoking IDs to non-root IDs so exec loses namespace capabilities.
    let uid = format!("1000 {} 1\n", rustix::process::geteuid().as_raw());
    let gid = format!("1000 {} 1\n", rustix::process::getegid().as_raw());
    let bind = lina_core::wire::landlock::ephemeral_bind();
    // SAFETY: only allocation-free syscalls and stack data between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            let result = setup(uid.as_bytes(), gid.as_bytes()).and_then(|()| {
                bind.as_ref()
                    .map_err(|e| (BIND, e.raw_os_error().unwrap_or(libc::EOPNOTSUPP)))?
                    .restrict()
                    .map_err(|e| (BIND, e.raw_os_error().unwrap_or(libc::EIO)))
            });
            if let Err((step, error)) = result {
                // A partial user namespace may lack ID maps. Never exec there:
                // make cannot reset IDs when it starts a recipe shell.
                let mut msg = [step; 5];
                msg[1..].copy_from_slice(&error.to_ne_bytes());
                if rustix::io::write(&writer, &msg)? != msg.len() {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                return Err(io::Error::from_raw_os_error(error));
            }
            Ok(())
        });
    }
    Ok(reader)
}

pub(super) fn failure(mut reader: PipeReader) -> io::Result<Option<String>> {
    let mut msg = [0; 5];
    match reader.read(&mut msg)? {
        0 => Ok(None),
        5 => {
            let [step, a, b, c, d] = msg;
            let error = i32::from_ne_bytes([a, b, c, d]);
            let what = if step == BIND {
                String::new()
            } else {
                format!("{REFUSED}: ")
            };
            Ok(Some(format!(
                "sockets denied: {what}{} failed (errno {error})",
                STEPS[usize::from(step)]
            )))
        }
        _ => Err(io::Error::from_raw_os_error(libc::EIO)),
    }
}

/// Starts a command that does nothing in the private network a check gets.
pub(super) async fn ready() -> Result<(), String> {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", ":"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let report = prepare(&mut cmd, Mode::Private).map_err(|e| format!("{UNSEALED}: {e}"))?;
    let ran = cmd.status().await;
    // Close the parent's end of the pipe, or reading a report that never comes would not end.
    drop(cmd);
    if let Some(report) = report
        && let Some(reason) = failure(report).map_err(|e| format!("{UNSEALED}: {e}"))?
    {
        return Err(reason);
    }
    match ran {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{UNSEALED}: {status}")),
        Err(e) => Err(format!("{UNSEALED}: {e}")),
    }
}
