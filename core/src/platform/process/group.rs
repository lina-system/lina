//! Kills a command's process group and any descendants that left the group (session-creating shells).

use std::collections::HashMap;

use rustix::process::{Pid, Signal, kill_process, kill_process_group};

/// (pid, ppid, start_time) — start_time guards against PID reuse.
type Process = (i32, i32, String);

fn kill_same(listed: &[Process]) {
    let running = processes();
    for (proc_pid, _, started) in listed {
        let same = running
            .iter()
            .any(|(pid, _, now)| pid == proc_pid && now == started);
        if let Some(pid) = Pid::from_raw(*proc_pid).filter(|_| same) {
            let _ = kill_process(pid, Signal::KILL);
        }
    }
}

/// Blocks; caller keeps leaders until after so they are not reaped early.
pub fn kill_trees(groups: &[Pid]) {
    let listed = processes();
    // Snapshot descendants before killing leaders, or children reparent before traversal.
    let descendants: Vec<Process> = groups
        .iter()
        .flat_map(|g| descendants(g.as_raw_nonzero().get(), &listed))
        .collect();
    for group in groups {
        let _ = kill_process_group(*group, Signal::KILL);
    }
    kill_same(&descendants);
}

fn descendants(root: i32, processes: &[Process]) -> Vec<Process> {
    let mut children: HashMap<i32, Vec<&Process>> = HashMap::new();
    for p in processes {
        children.entry(p.1).or_default().push(p);
    }
    let (mut found, mut parents): (Vec<Process>, Vec<i32>) = (Vec::new(), vec![root]);
    while let Some(parent) = parents.pop() {
        for child in children.get(&parent).into_iter().flatten() {
            if child.0 != root && !found.iter().any(|(pid, ..)| *pid == child.0) {
                parents.push(child.0);
                found.push((*child).clone());
            }
        }
    }
    found
}

#[cfg(target_os = "linux")]
fn parsed_stat(stat: &[u8]) -> Option<(i32, String)> {
    // Parse after the last `)` because comm may hold spaces or `)`.
    let after = stat.rsplit(|b| *b == b')').next()?;
    let fields: Vec<&[u8]> = after
        .split(u8::is_ascii_whitespace)
        .filter(|f| !f.is_empty())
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
        .filter_map(|e| {
            let pid: i32 = e.ok()?.file_name().to_str()?.parse().ok()?;
            let (parent, started) = parsed_stat(&std::fs::read(format!("/proc/{pid}/stat")).ok()?)?;
            Some((pid, parent, started))
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn processes() -> Vec<Process> {
    let Ok(out) = std::process::Command::new("/bin/ps")
        .args(["-A", "-o", "pid=,ppid=,lstart="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let parent = words.next()?.parse().ok()?;
            Some((pid, parent, words.collect::<Vec<_>>().join(" ")))
        })
        .collect()
}
