use super::{Command, Path, fs, read};

// Local graphical sessions identify a shared desktop. Remote shells do not.
pub(super) fn desktop() -> Option<Option<bool>> {
    let sessions = match fs::read_dir("/run/systemd/sessions") {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(None),
        result => result.ok()?,
    };
    let mut desktop = None;
    for entry in sessions {
        let path = entry.ok()?.path();
        let text = fs::read_to_string(&path).ok()?;
        if text
            .lines()
            .any(|s| matches!(s, "TYPE=x11" | "TYPE=wayland"))
            && text.lines().any(|s| s == "REMOTE=0")
        {
            let idle = Command::new("timeout")
                .args([
                    "1",
                    "loginctl",
                    "show-session",
                    path.file_name()?.to_str()?,
                    "-p",
                    "IdleHint",
                    "--value",
                ])
                .output()
                .ok()?;
            if !idle.status.success() {
                return None;
            }
            desktop = Some(desktop.unwrap_or(false) || idle.stdout != b"yes\n");
        }
    }
    Some(desktop)
}

fn run(args: &[&str]) -> Option<()> {
    Command::new("timeout")
        .arg("1")
        .args(args)
        .output()
        .ok()?
        .status
        .success()
        .then_some(())
}

#[derive(Default)]
pub(super) struct Affinity {
    cpus: String,
    members: String,
}

impl Affinity {
    pub(super) fn apply(&mut self, cpus: &str, server: &Path) -> Option<()> {
        // A restart can replace every PID without changing the unit path or CPU set.
        let members = read(server, "cgroup.procs")?;
        if members.trim().is_empty() {
            self.members.clear();
            return None;
        }
        if self.cpus != cpus || self.members != members {
            for pid in members.lines() {
                run(&["taskset", "-apc", cpus, pid])?;
            }
            self.cpus = cpus.to_owned();
            self.members = members;
        }
        Some(())
    }
}

pub(super) fn pin_database(cpus: &str) -> Option<()> {
    run(&[
        "docker",
        "update",
        "--cpuset-cpus",
        cpus,
        "lina-server-db-1",
    ])
}

#[cfg(test)]
#[test]
fn replacement_process_in_the_same_service_inherits_the_partition() {
    let dir = crate::test_support::TempDir::new("affinity");
    let mut affinity = Affinity::default();
    let allowed = |pid: u32| {
        let text = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        text.lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
            .unwrap()
            .trim()
            .to_owned()
    };
    let initial = allowed(std::process::id());
    let first = initial.split([',', '-']).next().unwrap();
    for _ in 0..2 {
        let mut child = Command::new("sleep").arg("10").spawn().unwrap();
        fs::write(dir.path().join("cgroup.procs"), child.id().to_string()).unwrap();
        let pinned = affinity.apply(first, dir.path());
        let result = allowed(child.id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(pinned.is_some());
        assert_eq!(result, first);
    }
}

pub(super) fn partition(wanted: u32) -> Option<(u32, String, String)> {
    let mut processors = Vec::new();
    for entry in fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
        if let Some(id) = entry
            .file_name()
            .to_str()?
            .strip_prefix("cpu")
            .and_then(|v| v.parse::<u32>().ok())
            && read(&entry.path(), "online").as_deref() != Some("0\n")
        {
            processors.push((id, read(&entry.path(), "topology/thread_siblings_list")?));
        }
    }
    processors.sort_unstable();
    let mut service = Vec::new();
    while service.len() < wanted as usize && !processors.is_empty() {
        let siblings = processors[0].1.clone();
        processors.retain(|(id, group)| {
            if *group == siblings {
                service.push(id.to_string());
                false
            } else {
                true
            }
        });
    }
    let cpus = processors
        .iter()
        .map(|(id, _)| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    (!cpus.is_empty()).then_some((u32::try_from(service.len()).ok()?, service.join(","), cpus))
}
