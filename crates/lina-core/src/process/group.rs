//! Ending a command: its whole process group, and when it still runs, each descendant that left the group.

use std::collections::HashMap;
use std::thread;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process, kill_process_group, test_kill_process_group};
use tokio::process::Child;

/// How long the group has to end on SIGTERM before SIGKILL.
const GRACE: Duration = Duration::from_secs(1);
/// How long the shell is waited for after SIGKILL, in steps.
const REAP_STEPS: u32 = 100;
const REAP_STEP: Duration = Duration::from_millis(20);

/// A process: its pid, its parent's, and when it started, which tells a reused pid apart.
type Process = (i32, i32, String);

/// Ends the shell `child`, the leader of its own group, with everything it started; it blocks, so it runs on a thread
/// of its own. The shell is reaped only after the last signal to the group: until then its pid, which is the group's
/// id, cannot be reused, so the signals never reach a stranger's group.
pub fn end(mut child: Child) {
    let Some(shell) = child.id().and_then(|id| i32::try_from(id).ok()) else {
        return;
    };
    let Some(group) = Pid::from_raw(shell) else {
        return;
    };
    // Once the shell dies its children move to another parent, so they are found before the first signal.
    let descendants = descendants(shell, &processes());
    end_group(group);
    kill_same(&descendants);
    for _ in 0..REAP_STEPS {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(REAP_STEP);
    }
}

/// Kills each of `listed` that still runs: the same pid with the same start time.
fn kill_same(listed: &[Process]) {
    let running = processes();
    for (process, _, started) in listed {
        let same = running
            .iter()
            .any(|(pid, _, now)| pid == process && now == started);
        if let Some(pid) = Pid::from_raw(*process).filter(|_| same) {
            let _ = kill_process(pid, Signal::KILL);
        }
    }
}

/// Kills each group of `groups` at once, with every process its leader started that left the group, as a command an
/// engine's shell starts does: each is a session of its own. It blocks. The leaders are not reaped here, so the caller
/// holds each as a child until after.
pub fn kill_trees(groups: &[Pid]) {
    let listed = processes();
    // Once a leader dies its children move to another parent, so they are found before the first signal.
    let descendants: Vec<Process> = groups
        .iter()
        .flat_map(|group| descendants(group.as_raw_nonzero().get(), &listed))
        .collect();
    for group in groups {
        let _ = kill_process_group(*group, Signal::KILL);
    }
    kill_same(&descendants);
}

/// Ends the group `group`: SIGTERM, then SIGKILL when it has not emptied within GRACE. It blocks. Called for a shell
/// that exited, the group's id stays its own while any process is left in the group, and a check every REAP_STEP stops
/// the signals once none is.
pub fn end_group(group: Pid) {
    // An empty group answers ESRCH, and macOS answers EPERM for a group of zombies: both mean nothing is left to end.
    if kill_process_group(group, Signal::TERM).is_err() {
        return;
    }
    let deadline = Instant::now() + GRACE;
    while Instant::now() < deadline {
        thread::sleep(REAP_STEP);
        if test_kill_process_group(group).is_err() {
            return;
        }
    }
    let _ = kill_process_group(group, Signal::KILL);
}

#[cfg(target_os = "linux")]
pub(super) fn started(pid: i32) -> Option<String> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    parsed_stat(&stat).map(|(_, started)| started)
}

#[cfg(target_os = "macos")]
pub(super) fn started(pid: i32) -> Option<String> {
    let listed = std::process::Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "lstart="])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&listed.stdout);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Ends each group whose leader still has the recorded start time, or whose leader is already gone. A live process
/// with a different start time has reused the id and is left alone. It blocks.
pub fn end_recorded(groups: &[(i32, String)]) {
    thread::scope(|scope| {
        for (group, started_at) in groups {
            let group = *group;
            let started_at = started_at.clone();
            scope.spawn(move || end_if_same(group, &started_at));
        }
    });
}

fn end_if_same(group: i32, started_at: &str) {
    match started(group) {
        Some(now) if now == started_at => {}
        Some(_) => return,
        // On Linux the shell dies with the core, and a child can remain in its group.
        None => {}
    }
    if let Some(pid) = Pid::from_raw(group) {
        end_group(pid);
    }
}

/// Asks, in the shell between fork and exec, for SIGKILL when the core dies, so a crash leaves no shell behind. The
/// request is tied to the thread that forked, a runtime worker that lives as long as the core; a core that died before
/// it was made is seen as a new parent. Processes the shell starts do not inherit it.
#[cfg(target_os = "linux")]
pub fn die_with(core: u32) -> std::io::Result<()> {
    // SAFETY: plain syscalls on integers, safe after fork.
    if unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    if u32::try_from(unsafe { libc::getppid() }) != Ok(core) {
        return Err(std::io::Error::from_raw_os_error(libc::ESRCH));
    }
    Ok(())
}

/// macOS has no parent-death signal; the core's shutdown still ends the groups.
#[cfg(not(target_os = "linux"))]
pub fn die_with(_: u32) -> std::io::Result<()> {
    Ok(())
}

/// Every process below `root` in `processes`.
fn descendants(root: i32, processes: &[Process]) -> Vec<Process> {
    let mut children: HashMap<i32, Vec<&Process>> = HashMap::new();
    for process in processes {
        children.entry(process.1).or_default().push(process);
    }
    let mut found: Vec<Process> = Vec::new();
    let mut parents = vec![root];
    while let Some(parent) = parents.pop() {
        for child in children.get(&parent).into_iter().flatten() {
            // A pid is its own ancestor only in a list read while it changed.
            if child.0 != root && !found.iter().any(|(pid, ..)| *pid == child.0) {
                parents.push(child.0);
                found.push((*child).clone());
            }
        }
    }
    found
}

/// The parent pid and the start time in `/proc/<pid>/stat`: the parent is field 4 and the start time field 22,
/// counted after the last `)`, as the command's name may hold any byte.
#[cfg(target_os = "linux")]
fn parsed_stat(stat: &[u8]) -> Option<(i32, String)> {
    let after = stat.rsplit(|byte| *byte == b')').next()?;
    let fields: Vec<&[u8]> = after
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty())
        .collect();
    let parent = std::str::from_utf8(fields.get(1)?).ok()?.parse().ok()?;
    let started = String::from_utf8_lossy(fields.get(19)?).into_owned();
    Some((parent, started))
}

#[cfg(target_os = "linux")]
fn processes() -> Vec<Process> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let pid: i32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
            let (parent, started) = parsed_stat(&stat)?;
            Some((pid, parent, started))
        })
        .collect()
}

/// The processes of the machine, from `ps`, which macOS has in its base system.
#[cfg(target_os = "macos")]
fn processes() -> Vec<Process> {
    let Ok(listed) = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,ppid=,lstart="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let parent = words.next()?.parse().ok()?;
            Some((pid, parent, words.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}
