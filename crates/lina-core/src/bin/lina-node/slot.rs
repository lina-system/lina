//! Linux container slot execution and one-sweep reclaim (docs/core/machines.md, docs/core/nodes.md, lina#1039).
//!
//! When container slot mode is enabled, each worker run (`lina-engine` or external tool), its tools,
//! preview server, and any spawned descendants execute inside one container with the slot's memory
//! and CPU limits, `#1035` owner labels (`lina.run`, `lina.goal`, `lina.expires`), write-ahead
//! ledger recording (`ledger.jsonl`), an empty per-run home, and no published host ports.
//! One sweep (`sweep_once`) removes all containers, volumes, networks, and temp folders left by
//! runs that ended normally, were stopped, or survived a node kill.

#![allow(dead_code)]

use std::collections::{BTreeSet, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::owner::{
    ContainerOp, EXPIRES_LABEL, Ledger, ObjectKind, ObjectSpec, Owner, OwnerError, RUN_LABEL,
    RUNS_DIR, RunTemp, Runtime,
};

pub const DEFAULT_SLOT_MEMORY_MIB: u64 = 4096;
pub const DEFAULT_SLOT_CPUS: f64 = 2.0;
pub const NODE_BIN_IN_CONTAINER: &str = "/run/lina-node-bin";

const DEFAULT_RUNTIMES: [&str; 2] = ["docker", "podman"];
const SYSTEM_BIN_DIRS: [&str; 6] = [
    "/bin",
    "/usr/bin",
    "/sbin",
    "/usr/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
];

#[derive(Debug, thiserror::Error)]
pub enum SlotError {
    #[error("invalid container slot configuration: {0}")]
    Config(String),
    #[error("no container runtime (docker or podman) found on PATH")]
    NoRuntime,
    #[error(transparent)]
    Owner(#[from] OwnerError),
    #[error("could not prepare container slot: {0}")]
    Io(#[from] io::Error),
}

/// Per-node container slot configuration stored in `state.json` or passed on the CLI.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ContainerConfig {
    /// OCI image used for container slots.
    pub image: String,
    /// Container runtime binary name or path; auto-detects `docker` then `podman` when omitted.
    #[serde(default)]
    pub runtime: Option<PathBuf>,
    /// Memory limit per slot in MiB.
    #[serde(default = "default_slot_memory_mib")]
    pub memory_mib: u64,
    /// CPU limit per slot (passed as `--cpus`).
    #[serde(default = "default_slot_cpus")]
    pub cpus: f64,
}

pub fn default_slot_memory_mib() -> u64 {
    DEFAULT_SLOT_MEMORY_MIB
}

pub fn default_slot_cpus() -> f64 {
    DEFAULT_SLOT_CPUS
}

impl ContainerConfig {
    pub fn validate(&self) -> Result<(), SlotError> {
        if self.image.trim().is_empty() {
            return Err(SlotError::Config("container image is empty".to_owned()));
        }
        if self.memory_mib == 0 {
            return Err(SlotError::Config(
                "slot memory_mib must be greater than zero".to_owned(),
            ));
        }
        if !self.cpus.is_finite() || self.cpus <= 0.0 {
            return Err(SlotError::Config(
                "slot cpus must be a positive finite number".to_owned(),
            ));
        }
        Ok(())
    }

    pub fn resolve_runtime(&self) -> Result<Runtime, SlotError> {
        self.validate()?;
        if let Some(bin) = &self.runtime {
            if bin.components().count() > 1 || bin.is_absolute() {
                if bin.is_file() {
                    return Ok(Runtime::new(bin.clone()));
                }
                return Err(SlotError::Config(format!(
                    "container runtime {} does not exist",
                    bin.display()
                )));
            }
            if let Some(name) = bin.to_str()
                && let Some(found) = find_on_path(name)
            {
                return Ok(Runtime::new(found));
            }
            return Err(SlotError::Config(format!(
                "container runtime {} was not found on PATH",
                bin.display()
            )));
        }
        for name in DEFAULT_RUNTIMES {
            if let Some(found) = find_on_path(name) {
                return Ok(Runtime::new(found));
            }
        }
        Err(SlotError::NoRuntime)
    }
}

pub fn container_name(run: Uuid) -> String {
    format!("lina-slot-{run}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotMount {
    pub source: PathBuf,
    pub target: PathBuf,
    pub readonly: bool,
}

/// Complete specification for creating one run's isolated container slot.
#[derive(Clone, Debug)]
pub struct SlotSpec {
    pub name: String,
    pub image: String,
    pub memory_mib: u64,
    pub cpus: f64,
    pub workdir: PathBuf,
    pub mounts: Vec<SlotMount>,
    /// Non-secret environment variables set on the container.
    pub env: Vec<(String, String)>,
    /// Secret environment variables passed by key name only (`-e KEY`) with values supplied via the
    /// runtime process environment so secrets never appear in process argv.
    pub secret_env: Vec<(String, String)>,
    pub gpu: Option<u32>,
    pub user: Option<String>,
    pub command: Vec<String>,
}

impl SlotSpec {
    pub fn to_object_spec(&self) -> ObjectSpec {
        let mut args = vec![
            "--init".to_owned(),
            "--interactive".to_owned(),
            "--memory".to_owned(),
            format!("{}m", self.memory_mib),
            "--cpus".to_owned(),
            format_cpus(self.cpus),
            "--workdir".to_owned(),
            self.workdir.to_string_lossy().into_owned(),
        ];
        if let Some(user) = &self.user {
            args.push("--user".to_owned());
            args.push(user.clone());
        }
        if let Some(gpu) = self.gpu {
            args.push("--gpus".to_owned());
            args.push(format!("device={gpu}"));
        }
        for mount in &self.mounts {
            let mut spec = format!(
                "type=bind,source={},target={}",
                mount.source.to_string_lossy(),
                mount.target.to_string_lossy()
            );
            if mount.readonly {
                spec.push_str(",readonly");
            }
            args.push("--mount".to_owned());
            args.push(spec);
        }
        for (key, value) in &self.env {
            args.push("-e".to_owned());
            args.push(format!("{key}={value}"));
        }
        for (key, _) in &self.secret_env {
            args.push("-e".to_owned());
            args.push(key.clone());
        }
        args.push(self.image.clone());
        args.extend(self.command.iter().cloned());
        ObjectSpec::Container {
            name: self.name.clone(),
            op: ContainerOp::Create,
            args,
        }
    }
}

/// Resolves how a host binary path should be invoked inside the container.
///
/// Binaries in standard system directories resolve by filename from the container image's `PATH`;
/// binaries outside system directories (such as custom installs or test stand-ins) are bind-mounted
/// read-only at their own path.
pub fn container_binary(binary: &Path) -> (String, Option<SlotMount>) {
    let in_system = binary
        .parent()
        .and_then(Path::to_str)
        .is_some_and(|dir| SYSTEM_BIN_DIRS.contains(&dir));
    if in_system && let Some(name) = binary.file_name().and_then(|n| n.to_str()) {
        return (name.to_owned(), None);
    }
    let path = fs::canonicalize(binary).unwrap_or_else(|_| binary.to_path_buf());
    let cmd = path.to_string_lossy().into_owned();
    let mount = SlotMount {
        source: path.clone(),
        target: path,
        readonly: true,
    };
    (cmd, Some(mount))
}

/// Returns a read-only mount for the current `lina-node` binary so in-container preview forwarding
/// can use `lina-node preview-connect` when ABI-compatible.
pub fn node_binary_mount() -> Option<SlotMount> {
    let exe = env::current_exe().ok()?;
    let real = fs::canonicalize(exe).ok()?;
    real.is_file().then(|| SlotMount {
        source: real,
        target: PathBuf::from(NODE_BIN_IN_CONTAINER),
        readonly: true,
    })
}

/// Current process `uid:gid` string on Unix so bind-mounted files keep the node user's ownership.
pub fn current_uid_gid() -> String {
    let uid = rustix::process::getuid().as_raw();
    let gid = rustix::process::getgid().as_raw();
    format!("{uid}:{gid}")
}

/// Owned handle to one run's container slot. Dropping it force-removes the container if it has not
/// already been removed.
pub struct SlotContainer {
    runtime: Runtime,
    name: String,
    removed: AtomicBool,
}

impl SlotContainer {
    pub fn create(
        node_folder: &Path,
        config: &ContainerConfig,
        owner: &Owner,
        spec: &SlotSpec,
    ) -> Result<Self, SlotError> {
        let runtime = config.resolve_runtime()?;
        let ledger = Ledger::in_folder(node_folder);
        runtime.create_object_with_env(&ledger, owner, &spec.to_object_spec(), &spec.secret_env)?;
        Ok(Self {
            runtime,
            name: spec.name.clone(),
            removed: AtomicBool::new(false),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    pub fn start_args(&self) -> Vec<OsString> {
        vec![
            "start".into(),
            "-a".into(),
            "-i".into(),
            self.name.clone().into(),
        ]
    }

    pub fn start_command(&self) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(&self.runtime.binary);
        cmd.args(self.start_args());
        cmd
    }

    /// Force-removes the container (killing all processes inside its PID namespace and cgroup).
    /// Idempotent: calling more than once is a no-op.
    pub fn remove(&self) {
        if self.removed.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = remove_container(&self.runtime, &self.name);
    }

    pub async fn remove_async(&self) {
        if self.removed.swap(true, Ordering::AcqRel) {
            return;
        }
        let runtime = self.runtime.clone();
        let name = self.name.clone();
        let _ = tokio::task::spawn_blocking(move || remove_container(&runtime, &name)).await;
    }
}

impl Drop for SlotContainer {
    fn drop(&mut self) {
        self.remove();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub removed_containers: Vec<String>,
    pub removed_volumes: Vec<String>,
    pub removed_networks: Vec<String>,
    pub removed_temp_dirs: Vec<PathBuf>,
    pub errors: Vec<String>,
}

impl SweepReport {
    pub fn total_removed(&self) -> usize {
        self.removed_containers.len()
            + self.removed_volumes.len()
            + self.removed_networks.len()
            + self.removed_temp_dirs.len()
    }
}

/// Reclaims every container, volume, network, and per-run temp directory owned by an ended or
/// expired run in a single sweep.
///
/// Sources unioned:
/// 1. `ledger.jsonl` (write-ahead owner ledger)
/// 2. Live container runtime labelled objects (`lina.run`)
/// 3. `runs/<run_id>` directories on disk
///
/// Active runs in `active_runs` whose expiry has not passed are left untouched.
pub fn sweep_once(
    node_folder: &Path,
    runtime: Option<&Runtime>,
    active_runs: &HashSet<Uuid>,
    now: i64,
) -> SweepReport {
    let mut report = SweepReport::default();
    let ledger = Ledger::in_folder(node_folder);

    let mut containers = BTreeSet::new();
    let mut volumes = BTreeSet::new();
    let mut networks = BTreeSet::new();
    let mut temp_dirs = BTreeSet::new();

    match ledger.read_all() {
        Ok(entries) => {
            for entry in entries {
                if !should_reclaim(entry.owner.run, entry.owner.expires, active_runs, now) {
                    continue;
                }
                match entry.kind {
                    ObjectKind::Container => {
                        containers.insert(entry.id);
                    }
                    ObjectKind::Volume => {
                        volumes.insert(entry.id);
                    }
                    ObjectKind::Network => {
                        networks.insert(entry.id);
                    }
                    ObjectKind::TempDir => {
                        temp_dirs.insert(PathBuf::from(entry.id));
                    }
                    ObjectKind::Image => {}
                }
            }
        }
        Err(err) => {
            report.errors.push(format!("ledger read failed: {err}"));
        }
    }

    if let Some(rt) = runtime {
        for (name, run, expires) in query_labelled_containers(rt) {
            if should_reclaim(run, expires, active_runs, now) {
                containers.insert(name);
            }
        }
        for (name, run, expires) in query_labelled_volumes(rt) {
            if should_reclaim(run, expires, active_runs, now) {
                volumes.insert(name);
            }
        }
        for (name, run, expires) in query_labelled_networks(rt) {
            if should_reclaim(run, expires, active_runs, now) {
                networks.insert(name);
            }
        }
    }

    let runs_dir = node_folder.join(RUNS_DIR);
    if let Ok(entries) = fs::read_dir(&runs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let reclaim = match RunTemp::read_owner(&path) {
                Ok(owner) => should_reclaim(owner.run, owner.expires, active_runs, now),
                Err(_) => path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .is_some_and(|run| !active_runs.contains(&run)),
            };
            if reclaim {
                temp_dirs.insert(fs::canonicalize(&path).unwrap_or(path));
            }
        }
    }

    let mut reclaimed_keys: HashSet<(ObjectKind, String)> = HashSet::new();

    // Remove containers first so volumes and networks attached to them can be removed in this sweep.
    if let Some(rt) = runtime {
        for name in containers {
            match remove_container(rt, &name) {
                Ok(()) => {
                    reclaimed_keys.insert((ObjectKind::Container, name.clone()));
                    report.removed_containers.push(name);
                }
                Err(err) => report
                    .errors
                    .push(format!("remove container {name}: {err}")),
            }
        }
        for name in volumes {
            match remove_volume(rt, &name) {
                Ok(()) => {
                    reclaimed_keys.insert((ObjectKind::Volume, name.clone()));
                    report.removed_volumes.push(name);
                }
                Err(err) => report.errors.push(format!("remove volume {name}: {err}")),
            }
        }
        for name in networks {
            match remove_network(rt, &name) {
                Ok(()) => {
                    reclaimed_keys.insert((ObjectKind::Network, name.clone()));
                    report.removed_networks.push(name);
                }
                Err(err) => report.errors.push(format!("remove network {name}: {err}")),
            }
        }
    }

    for dir in temp_dirs {
        match fs::remove_dir_all(&dir) {
            Ok(()) => {
                reclaimed_keys.insert((ObjectKind::TempDir, dir.to_string_lossy().into_owned()));
                report.removed_temp_dirs.push(dir);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                reclaimed_keys.insert((ObjectKind::TempDir, dir.to_string_lossy().into_owned()));
            }
            Err(err) => report
                .errors
                .push(format!("remove temp dir {}: {err}", dir.display())),
        }
    }

    if !reclaimed_keys.is_empty()
        && let Err(err) =
            ledger.retain(|entry| !reclaimed_keys.contains(&(entry.kind, entry.id.clone())))
    {
        report.errors.push(format!("ledger compact failed: {err}"));
    }

    report
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn should_reclaim(run: Uuid, expires: i64, active_runs: &HashSet<Uuid>, now: i64) -> bool {
    !active_runs.contains(&run) || (expires > 0 && expires <= now)
}

fn query_labelled_containers(runtime: &Runtime) -> Vec<(String, Uuid, i64)> {
    let format = format!(
        "{{{{.Names}}}}\t{{{{.Label \"{RUN_LABEL}\"}}}}\t{{{{.Label \"{EXPIRES_LABEL}\"}}}}"
    );
    query_labelled(
        runtime,
        &[
            "ps",
            "-a",
            "--filter",
            &format!("label={RUN_LABEL}"),
            "--format",
            &format,
        ],
    )
}

fn query_labelled_volumes(runtime: &Runtime) -> Vec<(String, Uuid, i64)> {
    let format = format!(
        "{{{{.Name}}}}\t{{{{.Label \"{RUN_LABEL}\"}}}}\t{{{{.Label \"{EXPIRES_LABEL}\"}}}}"
    );
    query_labelled(
        runtime,
        &[
            "volume",
            "ls",
            "--filter",
            &format!("label={RUN_LABEL}"),
            "--format",
            &format,
        ],
    )
}

fn query_labelled_networks(runtime: &Runtime) -> Vec<(String, Uuid, i64)> {
    let format = format!(
        "{{{{.Name}}}}\t{{{{.Label \"{RUN_LABEL}\"}}}}\t{{{{.Label \"{EXPIRES_LABEL}\"}}}}"
    );
    query_labelled(
        runtime,
        &[
            "network",
            "ls",
            "--filter",
            &format!("label={RUN_LABEL}"),
            "--format",
            &format,
        ],
    )
}

fn query_labelled(runtime: &Runtime, args: &[&str]) -> Vec<(String, Uuid, i64)> {
    let Ok(output) = Command::new(&runtime.binary)
        .args(args)
        .stdin(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_labelled_rows(&String::from_utf8_lossy(&output.stdout))
}

fn parse_labelled_rows(stdout: &str) -> Vec<(String, Uuid, i64)> {
    let mut rows = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.split('\t');
        let Some(name) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(run) = parts
            .next()
            .map(str::trim)
            .and_then(|s| Uuid::parse_str(s).ok())
        else {
            continue;
        };
        let expires = parts
            .next()
            .map(str::trim)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        rows.push((name.to_owned(), run, expires));
    }
    rows
}

fn remove_container(runtime: &Runtime, name: &str) -> Result<(), String> {
    run_remove(runtime, &["rm", "-f", name])
}

fn remove_volume(runtime: &Runtime, name: &str) -> Result<(), String> {
    run_remove(runtime, &["volume", "rm", "-f", name])
}

fn remove_network(runtime: &Runtime, name: &str) -> Result<(), String> {
    run_remove(runtime, &["network", "rm", name])
}

fn run_remove(runtime: &Runtime, args: &[&str]) -> Result<(), String> {
    let output = Command::new(&runtime.binary)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such") || lower.contains("not found") {
        return Ok(());
    }
    Err(if stderr.is_empty() {
        format!("exit status {}", output.status)
    } else {
        stderr
    })
}

fn format_cpus(cpus: f64) -> String {
    if cpus.fract() == 0.0 {
        format!("{}", cpus as u64)
    } else {
        format!("{cpus}")
    }
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use super::*;
    use crate::owner::{GOAL_LABEL, prepare_run_temp};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(tag: &str) -> Self {
            let p = env::temp_dir().join(format!(
                "lina-slot-{tag}-{}-{}",
                std::process::id(),
                Uuid::new_v4()
            ));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_exec(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn fake_slot_runtime(dir: &Path, state_dir: &Path, log: &Path) -> PathBuf {
        fs::create_dir_all(state_dir).unwrap();
        let bin = dir.join("fake-docker");
        let script = format!(
            r#"#!/bin/sh
set -eu
STATE="{state}"
LOG="{log}"
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  printf 'sha256:slot-image\n'
  exit 0
fi
printf '%s\n' "$*" >> "$LOG"
case "${{1:-}}" in
  create)
    name=""
    run_id=""
    expires="0"
    shift
    while [ $# -gt 0 ]; do
      case "$1" in
        --name) name="$2"; shift 2 ;;
        --label)
          case "$2" in
            {run_lbl}=*) run_id="${{2#{run_lbl}=}}" ;;
            {exp_lbl}=*) expires="${{2#{exp_lbl}=}}" ;;
          esac
          shift 2 ;;
        *) shift ;;
      esac
    done
    printf '%s\t%s\t%s\n' "$name" "$run_id" "$expires" > "$STATE/$name.container"
    ;;
  ps)
    for f in "$STATE"/*.container; do
      [ -f "$f" ] || continue
      cat "$f"
    done
    ;;
  rm)
    shift
    [ "${{1:-}}" = "-f" ] && shift
    rm -f "$STATE/$1.container"
    ;;
  volume|network)
    exit 0
    ;;
esac
"#,
            state = state_dir.display(),
            log = log.display(),
            run_lbl = RUN_LABEL,
            exp_lbl = EXPIRES_LABEL,
        );
        write_exec(&bin, &script);
        bin
    }

    #[test]
    fn config_validation_rejects_invalid_values() {
        let base = ContainerConfig {
            image: "alpine:3.20".to_owned(),
            runtime: None,
            memory_mib: 4096,
            cpus: 2.0,
        };
        assert!(base.validate().is_ok());
        assert!(
            ContainerConfig {
                image: "   ".to_owned(),
                ..base.clone()
            }
            .validate()
            .is_err()
        );
        assert!(
            ContainerConfig {
                memory_mib: 0,
                ..base.clone()
            }
            .validate()
            .is_err()
        );
        for bad_cpu in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert!(
                ContainerConfig {
                    cpus: bad_cpu,
                    ..base.clone()
                }
                .validate()
                .is_err()
            );
        }
    }

    #[test]
    fn slot_spec_applies_limits_no_host_ports_and_hides_secrets_from_argv() {
        let run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let owner = Owner::for_run(run, Some(goal), Duration::from_secs(600)).unwrap();
        let spec = SlotSpec {
            name: container_name(run),
            image: "lina-slot:test".to_owned(),
            memory_mib: 8192,
            cpus: 4.0,
            workdir: PathBuf::from("/work"),
            mounts: vec![SlotMount {
                source: PathBuf::from("/host/work"),
                target: PathBuf::from("/work"),
                readonly: false,
            }],
            env: vec![("LINA_PREVIEW_PORT".to_owned(), "18080".to_owned())],
            secret_env: vec![("API_KEY".to_owned(), "super-secret-value".to_owned())],
            gpu: None,
            user: Some("1000:1000".to_owned()),
            command: vec!["lina-engine".to_owned(), "lina".to_owned()],
        };
        let (_, _, argv) = spec.to_object_spec().build_args(&owner).unwrap();
        let joined = argv.join(" ");
        assert!(joined.contains("--init"));
        assert!(joined.contains("--memory 8192m"));
        assert!(joined.contains("--cpus 4"));
        assert!(joined.contains(&format!("--label {RUN_LABEL}={run}")));
        assert!(joined.contains(&format!("--label {GOAL_LABEL}={goal}")));
        assert!(joined.contains("-e LINA_PREVIEW_PORT=18080"));
        assert!(joined.contains("-e API_KEY"));
        assert!(
            !joined.contains("super-secret-value"),
            "secret value must never appear in container argv"
        );
        assert!(
            !argv
                .iter()
                .any(|a| a == "-p" || a == "--publish" || a == "--publish-all"),
            "container slot must never publish host ports"
        );
    }

    #[test]
    fn sweep_once_reclaims_ended_and_expired_runs_but_keeps_active_ones() {
        let temp = TestDir::new("slot_sweep");
        let node = temp.path().join("node");
        let state_dir = temp.path().join("rt_state");
        let log = temp.path().join("rt.log");
        let rt_bin = fake_slot_runtime(temp.path(), &state_dir, &log);
        let config = ContainerConfig {
            image: "lina-slot:test".to_owned(),
            runtime: Some(rt_bin),
            memory_mib: 4096,
            cpus: 2.0,
        };
        let runtime = config.resolve_runtime().unwrap();

        let active_run = Uuid::new_v4();
        let ended_run = Uuid::new_v4();
        let expired_run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let now = unix_now();

        let active_owner = Owner::new(active_run, Some(goal), now + 3600).unwrap();
        let ended_owner = Owner::new(ended_run, Some(goal), now + 3600).unwrap();
        let expired_owner = Owner::new(expired_run, Some(goal), now - 10).unwrap();

        let active_temp = prepare_run_temp(&node, &active_owner).unwrap();
        let ended_temp = prepare_run_temp(&node, &ended_owner).unwrap();
        let expired_temp = prepare_run_temp(&node, &expired_owner).unwrap();

        for (run, owner) in [
            (active_run, &active_owner),
            (ended_run, &ended_owner),
            (expired_run, &expired_owner),
        ] {
            let spec = SlotSpec {
                name: container_name(run),
                image: config.image.clone(),
                memory_mib: config.memory_mib,
                cpus: config.cpus,
                workdir: temp.path().to_path_buf(),
                mounts: Vec::new(),
                env: Vec::new(),
                secret_env: Vec::new(),
                gpu: None,
                user: None,
                command: vec!["true".to_owned()],
            };
            let slot = SlotContainer::create(&node, &config, owner, &spec).unwrap();
            // Simulate a crash / SIGKILL by disarming the drop guard.
            slot.removed.store(true, Ordering::Release);
        }

        let active_set = HashSet::from([active_run, expired_run]);
        let report = sweep_once(&node, Some(&runtime), &active_set, now);
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        assert_eq!(report.removed_containers.len(), 2);
        assert!(
            report
                .removed_containers
                .contains(&container_name(ended_run))
        );
        assert!(
            report
                .removed_containers
                .contains(&container_name(expired_run))
        );
        assert!(
            !report
                .removed_containers
                .contains(&container_name(active_run))
        );
        assert!(active_temp.root.exists());
        assert!(!ended_temp.root.exists());
        assert!(!expired_temp.root.exists());

        // Ledger was compacted to keep only the active run's entries.
        let remaining = Ledger::in_folder(&node).read_all().unwrap();
        assert!(remaining.iter().all(|e| e.owner.run == active_run));
        assert_eq!(remaining.len(), 2);

        // Second sweep is a no-op.
        let second = sweep_once(&node, Some(&runtime), &active_set, now);
        assert_eq!(second.total_removed(), 0);
    }
}
