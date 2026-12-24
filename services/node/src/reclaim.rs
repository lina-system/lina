//! Per-assignment resource tracking (`RunResources`), safe native process identity checks,
//! and cleanup reports (docs/core/machines.md, lina#1036).

#![allow(
    dead_code,
    reason = "reclaim helpers are shared across node binaries, slot modules, and integration tests"
)]

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourcePhase {
    #[default]
    Preparing,
    Active,
    Reclaiming,
    Reclaimed,
}

/// Stable kernel identity captured while the node owns a native child process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessIdentity {
    pub boot_id: String,
    pub pid: i32,
    pub start_ticks: u64,
    /// Empty when the kernel hides it: Linux lets no process of the same user read this of one that is not dumpable, as
    /// the engine is. The first three name one process instance alone.
    pub executable: String,
}

/// Summary of one assignment's local resource cleanup sent over the node's authenticated poll.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CleanupReport {
    pub run_id: Uuid,
    pub claim_generation: i64,
    pub phase: ResourcePhase,
    pub remaining_ids: Vec<String>,
    pub reclaimed_bytes: u64,
    pub last_checked_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_error: Option<String>,
}

/// A signal sent through a stable process handle after identity verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcSignal {
    Term,
    Kill,
}

/// Outcome of reconciling and optionally signaling a recorded native process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessSweep {
    /// Confirmed absent across reboot (different boot_id); all descendants from prior boot are gone.
    Gone,
    /// Same boot: leader is gone or returned ESRCH; callers must verify process-group descendants exited.
    LeaderGone,
    /// Current process at `pid` has a different boot, pid, or start time; ruled out with zero signals.
    Mismatched,
    /// Same `(boot_id, pid, start_ticks)` with a different executable (e.g. `exec`); zero signals, exit unproven.
    ExecutableChanged,
    /// Identity matched and signal was delivered through the stable handle.
    Signaled,
}

/// Handle bound to one kernel process instance so signaling cannot follow PID reuse.
pub trait ProcessHandle {
    fn identity(&self) -> io::Result<Option<ProcessIdentity>>;
    fn signal(&self, signal: ProcSignal) -> io::Result<()>;
}

/// Injectable process table routing boot ID reads, handle opens, identity reads, group checks, and signals.
pub trait ProcessTable: Send + Sync {
    fn current_boot_id(&self) -> Option<String>;
    fn open(&self, pid: i32) -> io::Result<Option<Box<dyn ProcessHandle>>>;
    /// Read-only check for surviving processes in process group `pgid` (never signals).
    /// Returns `Ok(None)` when descendant absence cannot be confirmed.
    fn group_members_present(&self, pgid: i32) -> io::Result<Option<bool>>;
}

/// Verifies `(boot_id, pid, start_ticks)` through a stable handle before signaling, and the executable where it could be
/// read both times.
/// Never falls back to bare-PID signaling when identity or handle targeting is unavailable.
pub fn signal_if_matches(
    expected: &ProcessIdentity,
    table: &dyn ProcessTable,
    signal: ProcSignal,
) -> io::Result<ProcessSweep> {
    if expected.pid <= 0 || expected.boot_id.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incomplete recorded process identity",
        ));
    }
    let Some(current_boot) = table.current_boot_id() else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "current boot_id unavailable for process verification",
        ));
    };
    if current_boot != expected.boot_id {
        return Ok(ProcessSweep::Gone);
    }
    let Some(handle) = table.open(expected.pid)? else {
        return Ok(ProcessSweep::LeaderGone);
    };
    let Some(actual) = handle.identity()? else {
        return Ok(ProcessSweep::LeaderGone);
    };
    if (&actual.boot_id, actual.pid, actual.start_ticks)
        != (&expected.boot_id, expected.pid, expected.start_ticks)
    {
        return Ok(ProcessSweep::Mismatched);
    }
    let known = !actual.executable.is_empty() && !expected.executable.is_empty();
    if known && actual.executable != expected.executable {
        return Ok(ProcessSweep::ExecutableChanged);
    }
    match handle.signal(signal) {
        Ok(()) => Ok(ProcessSweep::Signaled),
        Err(err) if err.raw_os_error() == Some(libc::ESRCH) => Ok(ProcessSweep::LeaderGone),
        Err(err) => Err(err),
    }
}

/// Best-effort recursive apparent byte size of a directory tree without following symlinks.
pub fn dir_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    total
}

/// Real OS process table. Uses `pidfd_open`/`pidfd_send_signal` on Linux; on macOS, compares
/// identity to rule out mismatches or reboots and refuses bare-PID post-restart signals.
#[derive(Clone, Copy, Debug, Default)]
pub struct OsProcessTable;

#[cfg(target_os = "linux")]
pub fn capture_process_identity(pid: i32) -> io::Result<ProcessIdentity> {
    let boot_id = current_boot_id_os().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "could not read /proc/sys/kernel/random/boot_id",
        )
    })?;
    read_linux_identity(pid, &boot_id)?.ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH))
}

#[cfg(target_os = "linux")]
fn current_boot_id_os() -> Option<String> {
    let text = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(target_os = "linux")]
fn read_linux_identity(pid: i32, boot_id: &str) -> io::Result<Option<ProcessIdentity>> {
    let stat = match fs::read(format!("/proc/{pid}/stat")) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let start_ticks = parse_linux_stat_start_ticks(&stat)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed /proc/<pid>/stat"))?;
    let exe = match fs::read_link(format!("/proc/{pid}/exe")) {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => String::new(),
        Err(err) => return Err(err),
    };
    Ok(Some(ProcessIdentity {
        boot_id: boot_id.to_owned(),
        pid,
        start_ticks,
        executable: exe,
    }))
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_linux_stat_start_ticks(stat: &[u8]) -> Option<u64> {
    // Parse after the last `)` because `comm` may contain spaces or `)`.
    let after = stat.rsplit(|b| *b == b')').next()?;
    let fields: Vec<&[u8]> = after
        .split(u8::is_ascii_whitespace)
        .filter(|f| !f.is_empty())
        .collect();
    std::str::from_utf8(fields.get(19)?).ok()?.parse().ok()
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_linux_stat_pgrp(stat: &[u8]) -> Option<i32> {
    let after = stat.rsplit(|b| *b == b')').next()?;
    let fields: Vec<&[u8]> = after
        .split(u8::is_ascii_whitespace)
        .filter(|f| !f.is_empty())
        .collect();
    std::str::from_utf8(fields.get(2)?).ok()?.parse().ok()
}

#[cfg(target_os = "linux")]
struct PidfdHandle {
    fd: std::os::fd::OwnedFd,
    pid: i32,
    boot_id: String,
}

#[cfg(target_os = "linux")]
impl ProcessHandle for PidfdHandle {
    fn identity(&self) -> io::Result<Option<ProcessIdentity>> {
        read_linux_identity(self.pid, &self.boot_id)
    }

    fn signal(&self, signal: ProcSignal) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let sig = match signal {
            ProcSignal::Term => libc::SIGTERM,
            ProcSignal::Kill => libc::SIGKILL,
        };
        // SAFETY: `self.fd` is an open pidfd owned by `self`, and the siginfo pointer is null.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                sig,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(target_os = "linux")]
impl ProcessTable for OsProcessTable {
    fn current_boot_id(&self) -> Option<String> {
        current_boot_id_os()
    }

    fn open(&self, pid: i32) -> io::Result<Option<Box<dyn ProcessHandle>>> {
        use std::os::fd::FromRawFd;
        if pid <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pid must be positive",
            ));
        }
        let boot_id = current_boot_id_os().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "could not read /proc/sys/kernel/random/boot_id",
            )
        })?;
        // SAFETY: `SYS_pidfd_open` accepts a pid and flags (0) and returns a new fd or -1.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0 as libc::c_uint) };
        if fd < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ESRCH) {
                return Ok(None);
            }
            return Err(err);
        }
        // SAFETY: `fd` is a newly created valid file descriptor owned exclusively by `PidfdHandle`.
        let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as libc::c_int) };
        Ok(Some(Box::new(PidfdHandle {
            fd: owned,
            pid,
            boot_id,
        })))
    }

    fn group_members_present(&self, pgid: i32) -> io::Result<Option<bool>> {
        if pgid <= 0 {
            return Ok(None);
        }
        let entries = fs::read_dir("/proc")?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let Some(text) = name.to_str() else {
                continue;
            };
            if !text.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            match fs::read(entry.path().join("stat")) {
                Ok(stat) => {
                    if parse_linux_stat_pgrp(&stat) == Some(pgid) {
                        return Ok(Some(true));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) if err.kind() == io::ErrorKind::PermissionDenied => return Ok(None),
                Err(err) => return Err(err),
            }
        }
        Ok(Some(false))
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn proc_pidpath(pid: libc::c_int, buffer: *mut libc::c_void, buffersize: u32) -> libc::c_int;
}

#[cfg(target_os = "macos")]
fn current_boot_id_os() -> Option<String> {
    let output = std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", "kern.bootsessionuuid"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(target_os = "macos")]
pub fn capture_process_identity(pid: i32) -> io::Result<ProcessIdentity> {
    let boot_id = current_boot_id_os().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "could not read kern.bootsessionuuid",
        )
    })?;
    read_macos_identity(pid, &boot_id)?.ok_or_else(|| io::Error::from_raw_os_error(libc::ESRCH))
}

#[cfg(target_os = "macos")]
fn read_macos_identity(pid: i32, boot_id: &str) -> io::Result<Option<ProcessIdentity>> {
    // SAFETY: `proc_bsdinfo` is a plain C struct initialized before `proc_pidinfo` writes to it.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let expected = libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdinfo>())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "proc_bsdinfo size overflow"))?;
    // SAFETY: `info` is writable for `expected` bytes.
    let rc = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&raw mut info).cast::<libc::c_void>(),
            expected,
        )
    };
    if rc <= 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(err);
    }
    if rc != expected || info.pbi_pid as i32 != pid {
        return Ok(None);
    }
    let start_ticks = info
        .pbi_start_tvsec
        .saturating_mul(1_000_000)
        .saturating_add(info.pbi_start_tvusec);

    const PATH_BUF: usize = 4096;
    let mut buf = vec![0u8; PATH_BUF];
    // SAFETY: `buf` is writable for `buf.len()` bytes.
    let len = unsafe {
        proc_pidpath(
            pid,
            buf.as_mut_ptr().cast::<libc::c_void>(),
            u32::try_from(buf.len()).unwrap_or(u32::MAX),
        )
    };
    if len <= 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ESRCH) {
            return Ok(None);
        }
        return Err(err);
    }
    let executable = String::from_utf8_lossy(&buf[..len as usize]).into_owned();
    Ok(Some(ProcessIdentity {
        boot_id: boot_id.to_owned(),
        pid,
        start_ticks,
        executable,
    }))
}

#[cfg(target_os = "macos")]
struct MacUnpinnedHandle {
    identity: io::Result<Option<ProcessIdentity>>,
}

#[cfg(target_os = "macos")]
impl ProcessHandle for MacUnpinnedHandle {
    fn identity(&self) -> io::Result<Option<ProcessIdentity>> {
        match &self.identity {
            Ok(id) => Ok(id.clone()),
            Err(err) => Err(io::Error::new(err.kind(), err.to_string())),
        }
    }

    fn signal(&self, _signal: ProcSignal) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "stable post-restart process handle unavailable on macOS",
        ))
    }
}

#[cfg(target_os = "macos")]
impl ProcessTable for OsProcessTable {
    fn current_boot_id(&self) -> Option<String> {
        current_boot_id_os()
    }

    fn open(&self, pid: i32) -> io::Result<Option<Box<dyn ProcessHandle>>> {
        if pid <= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pid must be positive",
            ));
        }
        let boot_id = current_boot_id_os().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "could not read kern.bootsessionuuid",
            )
        })?;
        match read_macos_identity(pid, &boot_id) {
            Ok(None) => Ok(None),
            other => Ok(Some(Box::new(MacUnpinnedHandle { identity: other }))),
        }
    }

    fn group_members_present(&self, pgid: i32) -> io::Result<Option<bool>> {
        if pgid <= 0 {
            return Ok(None);
        }
        let output = std::process::Command::new("/bin/ps")
            .args(["-A", "-o", "pgid="])
            .stdin(std::process::Stdio::null())
            .output()?;
        if !output.status.success() {
            return Ok(None);
        }
        let found = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().parse::<i32>().ok())
            .any(|seen| seen == pgid);
        Ok(Some(found))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn capture_process_identity(_pid: i32) -> io::Result<ProcessIdentity> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process identity capture unavailable on this platform",
    ))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
impl ProcessTable for OsProcessTable {
    fn current_boot_id(&self) -> Option<String> {
        None
    }

    fn open(&self, _pid: i32) -> io::Result<Option<Box<dyn ProcessHandle>>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "stable process handle unavailable on this platform",
        ))
    }

    fn group_members_present(&self, _pgid: i32) -> io::Result<Option<bool>> {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    struct FakeHandle {
        observed: io::Result<Option<ProcessIdentity>>,
        swapped_before_signal: bool,
        signals: Arc<Mutex<Vec<(i32, ProcSignal)>>>,
        pid: i32,
    }

    impl ProcessHandle for FakeHandle {
        fn identity(&self) -> io::Result<Option<ProcessIdentity>> {
            match &self.observed {
                Ok(id) => Ok(id.clone()),
                Err(err) => Err(io::Error::new(err.kind(), err.to_string())),
            }
        }

        fn signal(&self, signal: ProcSignal) -> io::Result<()> {
            if self.swapped_before_signal {
                // Simulate pidfd returning ESRCH because the original process exited and a new
                // process reused the PID after identity comparison.
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            self.signals.lock().unwrap().push((self.pid, signal));
            Ok(())
        }
    }

    struct FakeTable {
        boot_id: Option<String>,
        observed: Option<io::Result<Option<ProcessIdentity>>>,
        swapped_before_signal: bool,
        signals: Arc<Mutex<Vec<(i32, ProcSignal)>>>,
    }

    impl ProcessTable for FakeTable {
        fn current_boot_id(&self) -> Option<String> {
            self.boot_id.clone()
        }

        fn open(&self, pid: i32) -> io::Result<Option<Box<dyn ProcessHandle>>> {
            let Some(observed) = &self.observed else {
                return Ok(None);
            };
            let observed = match observed {
                Ok(id) => Ok(id.clone()),
                Err(err) => Err(io::Error::new(err.kind(), err.to_string())),
            };
            Ok(Some(Box::new(FakeHandle {
                observed,
                swapped_before_signal: self.swapped_before_signal,
                signals: Arc::clone(&self.signals),
                pid,
            })))
        }

        fn group_members_present(&self, _pgid: i32) -> io::Result<Option<bool>> {
            Ok(Some(false))
        }
    }

    fn base_identity() -> ProcessIdentity {
        ProcessIdentity {
            boot_id: "boot-1".to_owned(),
            pid: 4242,
            start_ticks: 100_000,
            executable: "/usr/bin/worker".to_owned(),
        }
    }

    #[test]
    fn pid_reuse_with_different_boot_start_or_executable_sends_zero_signals() {
        let expected = base_identity();

        // Different boot_id: confirmed gone (reboot), zero signals.
        let signals = Arc::new(Mutex::new(Vec::new()));
        let rebooted = FakeTable {
            boot_id: Some("boot-2".to_owned()),
            observed: Some(Ok(Some(expected.clone()))),
            swapped_before_signal: false,
            signals: Arc::clone(&signals),
        };
        assert_eq!(
            signal_if_matches(&expected, &rebooted, ProcSignal::Kill).unwrap(),
            ProcessSweep::Gone
        );
        assert!(signals.lock().unwrap().is_empty());

        // Different start_ticks: mismatched, zero signals.
        let diff_start = ProcessIdentity {
            start_ticks: expected.start_ticks + 1,
            ..expected.clone()
        };
        let table_start = FakeTable {
            boot_id: Some("boot-1".to_owned()),
            observed: Some(Ok(Some(diff_start))),
            swapped_before_signal: false,
            signals: Arc::clone(&signals),
        };
        assert_eq!(
            signal_if_matches(&expected, &table_start, ProcSignal::Kill).unwrap(),
            ProcessSweep::Mismatched
        );
        assert!(signals.lock().unwrap().is_empty());

        // Different executable with same (boot_id, pid, start_ticks): exec, zero signals, exit unproven.
        let diff_exe = ProcessIdentity {
            executable: "/usr/bin/unrelated".to_owned(),
            ..expected.clone()
        };
        let table_exe = FakeTable {
            boot_id: Some("boot-1".to_owned()),
            observed: Some(Ok(Some(diff_exe))),
            swapped_before_signal: false,
            signals: Arc::clone(&signals),
        };
        assert_eq!(
            signal_if_matches(&expected, &table_exe, ProcSignal::Kill).unwrap(),
            ProcessSweep::ExecutableChanged
        );
        assert!(signals.lock().unwrap().is_empty());
    }

    #[test]
    fn process_swap_after_compare_or_unreadable_identity_never_signals_replacement() {
        let expected = base_identity();
        let signals = Arc::new(Mutex::new(Vec::new()));

        let swapped = FakeTable {
            boot_id: Some("boot-1".to_owned()),
            observed: Some(Ok(Some(expected.clone()))),
            swapped_before_signal: true,
            signals: Arc::clone(&signals),
        };
        assert_eq!(
            signal_if_matches(&expected, &swapped, ProcSignal::Kill).unwrap(),
            ProcessSweep::LeaderGone
        );
        assert!(signals.lock().unwrap().is_empty());

        let unreadable = FakeTable {
            boot_id: Some("boot-1".to_owned()),
            observed: Some(Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unreadable procfs",
            ))),
            swapped_before_signal: false,
            signals: Arc::clone(&signals),
        };
        assert!(signal_if_matches(&expected, &unreadable, ProcSignal::Kill).is_err());
        assert!(signals.lock().unwrap().is_empty());

        let no_boot = FakeTable {
            boot_id: None,
            observed: Some(Ok(Some(expected.clone()))),
            swapped_before_signal: false,
            signals: Arc::clone(&signals),
        };
        assert!(signal_if_matches(&expected, &no_boot, ProcSignal::Kill).is_err());
        assert!(signals.lock().unwrap().is_empty());

        let matched = FakeTable {
            boot_id: Some("boot-1".to_owned()),
            observed: Some(Ok(Some(expected.clone()))),
            swapped_before_signal: false,
            signals: Arc::clone(&signals),
        };
        assert_eq!(
            signal_if_matches(&expected, &matched, ProcSignal::Term).unwrap(),
            ProcessSweep::Signaled
        );
        assert_eq!(*signals.lock().unwrap(), vec![(4242, ProcSignal::Term)]);
    }

    #[test]
    fn linux_stat_parser_handles_comm_with_spaces_and_parens() {
        let stat = b"1234 (my (weird) proc) S 1 1234 1234 0 -1 4194304 10 0 0 0 1 2 0 0 20 0 1 0 987654 1024 100";
        assert_eq!(parse_linux_stat_start_ticks(stat), Some(987_654));
        assert_eq!(parse_linux_stat_pgrp(stat), Some(1234));
    }
}
