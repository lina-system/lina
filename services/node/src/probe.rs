//! The probe: the owner's check that this node can run a pinned set of tools, use its folder and give a result
//! check its private network, with no model and no conversation.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lina_core::goals::contract::node_tools::{Kind, Tool};
use tokio::fs;
use tokio::time::timeout;
use uuid::Uuid;

use crate::protocol::ProbeReport;
use crate::{check, upkeep};

/// A tool the core pinned for the probe, with its row and program when this node has it.
pub type Pinned = (String, Option<(&'static Tool, PathBuf)>);

const LIMIT: Duration = Duration::from_secs(30);
/// Not `tasks/`: secrets.rs and the disk sweep read every folder there.
const SCRATCH: &str = "probes";

/// Reason codes are fixed ASCII (`^[a-z0-9_:.-]{1,64}$`); the first failure wins: tools, scratch steps, network.
/// `host_checks`: result checks run on this machine, not in a container, so they need its private network.
pub async fn run(folder: &Path, probe: Uuid, pinned: &[Pinned], host_checks: bool) -> ProbeReport {
    let started = Instant::now();
    let dir = folder.join(SCRATCH).join(probe.to_string());
    let steps = async {
        if let Some(reason) = tools_and_folder(&dir, probe, pinned).await {
            return Some(reason);
        }
        if host_checks && let Err(why) = check::network_ready().await {
            eprintln!("lina-node: probe {probe}: {why}");
            return Some("check_network".to_owned());
        }
        None
    };
    let reason = match timeout(LIMIT, steps).await {
        Ok(reason) => reason,
        Err(_) => {
            // The cut-off step may have left the scratch folder behind.
            let _ = cleanup(&dir).await;
            Some("timeout".to_owned())
        }
    };
    ProbeReport {
        passed: reason.is_none(),
        reason,
        elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

async fn tools_and_folder(dir: &Path, probe: Uuid, pinned: &[Pinned]) -> Option<String> {
    for (name, found) in pinned {
        let Some((tool, binary)) = found else {
            return Some(format!("missing:{name}"));
        };
        // The engine and an external agent get a home inside the scratch folder, which cleanup removes.
        let home = matches!(tool.kind, Kind::Engine | Kind::Agent).then(|| dir.join("home"));
        if upkeep::version(tool, binary, home.as_deref())
            .await
            .is_err()
        {
            let _ = cleanup(dir).await;
            return Some(format!("version:{name}"));
        }
    }
    let used = scratch(dir, probe).await;
    // Cleanup runs even when a step failed, so a failed probe leaves no files behind.
    let cleaned = cleanup(dir).await;
    used.and(cleaned).err().map(str::to_owned)
}

async fn scratch(dir: &Path, probe: Uuid) -> Result<(), &'static str> {
    let (file, known) = (dir.join("probe"), probe.to_string());
    fs::create_dir_all(dir).await.map_err(|_| "scratch_write")?;
    fs::write(&file, &known)
        .await
        .map_err(|_| "scratch_write")?;
    match fs::read_to_string(&file).await {
        Ok(read) if read == known => Ok(()),
        _ => Err("scratch_read"),
    }
}

async fn cleanup(dir: &Path) -> Result<(), &'static str> {
    match fs::remove_dir_all(dir).await {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err("scratch_cleanup"),
    }
    if fs::try_exists(dir).await.unwrap_or(true) {
        return Err("scratch_cleanup");
    }
    if let Some(parent) = dir.parent() {
        // Another probe may hold the folder; the first one to finish removes it.
        let _ = fs::remove_dir(parent).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use lina_core::goals::contract::node_tools::TOOLS;

    use super::*;
    use crate::test_support::TempDir;

    // System programs, not scripts written by the test: exec of a file just written races other tests' forks.
    const WORKS: &str = "/usr/bin/true";
    const FAILS: &str = "/usr/bin/false";

    fn pinned(tools: &[(&str, Option<&str>)]) -> Vec<Pinned> {
        tools
            .iter()
            .map(|(name, binary)| {
                let tool = TOOLS.iter().find(|t| t.name == *name).unwrap();
                ((*name).to_owned(), binary.map(|b| (tool, PathBuf::from(b))))
            })
            .collect()
    }

    #[tokio::test]
    async fn a_probe_of_working_tools_passes_and_leaves_no_scratch_behind() {
        let node = TempDir::new("probe-pass");
        let report = run(
            node.path(),
            Uuid::new_v4(),
            &pinned(&[("claude", Some(WORKS))]),
            false,
        )
        .await;
        assert!(report.passed, "{:?}", report.reason);
        assert_eq!(report.reason, None);
        assert!(!node.path().join("probes").exists());
    }

    #[tokio::test]
    async fn a_probe_pinning_a_tool_the_node_lacks_fails_as_missing_and_leaves_nothing() {
        let node = TempDir::new("probe-missing");
        let tools = pinned(&[("claude", Some(WORKS)), ("codex", None)]);
        let report = run(node.path(), Uuid::new_v4(), &tools, false).await;
        assert!(!report.passed);
        assert_eq!(report.reason.as_deref(), Some("missing:codex"));
        assert!(!node.path().join("probes").exists());
    }

    #[tokio::test]
    async fn a_probe_of_a_tool_whose_version_command_fails_fails_as_version() {
        let node = TempDir::new("probe-version");
        let report = run(
            node.path(),
            Uuid::new_v4(),
            &pinned(&[("codex", Some(FAILS))]),
            false,
        )
        .await;
        assert!(!report.passed);
        assert_eq!(report.reason.as_deref(), Some("version:codex"));
        assert!(!node.path().join("probes").exists());
    }

    #[tokio::test]
    async fn a_probe_of_shell_passes_with_posix_sh_and_leaves_no_scratch_behind() {
        let node = TempDir::new("probe-shell");
        let report = run(
            node.path(),
            Uuid::new_v4(),
            &pinned(&[("shell", Some("/bin/sh"))]),
            false,
        )
        .await;
        assert!(report.passed, "{:?}", report.reason);
        assert_eq!(report.reason, None);
        assert!(!node.path().join("probes").exists());
    }

    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn only_a_node_that_checks_on_the_host_fails_when_namespaces_are_refused() {
        crate::check::tests::refuse_unshare();
        let node = TempDir::new("probe-namespace");
        let tools = pinned(&[("claude", Some(WORKS))]);
        let host = run(node.path(), Uuid::new_v4(), &tools, true).await;
        assert_eq!(host.reason.as_deref(), Some("check_network"));
        assert!(!host.passed);
        let container = run(node.path(), Uuid::new_v4(), &tools, false).await;
        assert!(container.passed, "{:?}", container.reason);
    }
}
