//! Ending a command: its whole process group, and when it still runs, each descendant that left the group.

use std::collections::HashMap;

use rustix::process::{Pid, Signal, kill_process, kill_process_group};

/// A process: its pid, its parent's, and when it started, which tells a reused pid apart.
type Process = (i32, i32, String);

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
