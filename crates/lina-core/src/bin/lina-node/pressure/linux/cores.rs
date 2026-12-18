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

pub(super) fn pin(cpus: &str, server: &Path) -> Option<()> {
    let run = |args: &[&str]| {
        Command::new("timeout")
            .arg("1")
            .args(args)
            .output()
            .ok()?
            .status
            .success()
            .then_some(())
    };
    for pid in read(server, "cgroup.procs")?.lines() {
        run(&["taskset", "-apc", cpus, pid])?;
    }
    run(&[
        "docker",
        "update",
        "--cpuset-cpus",
        cpus,
        "lina-server-db-1",
    ])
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
