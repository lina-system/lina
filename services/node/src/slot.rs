//! Linux container slot execution and one-sweep reclaim (docs/core/machines.md, docs/core/nodes.md, lina#1039).
//!
//! When container slot mode is enabled, each worker run (`lina-agent-runtime` or external tool), its tools,
//! preview server, and any spawned descendants execute inside one container with the slot's memory
//! and CPU limits, `#1035` owner labels (`lina.run`, `lina.goal`, `lina.expires`), write-ahead
//! ledger recording (`ledger.jsonl`), an empty per-run home, and no published host ports.
//! One sweep (`sweep_once`) removes all containers, volumes, networks, and temp folders left by
//! runs that ended normally, were stopped, or survived a node kill.

#![allow(
    dead_code,
    reason = "Linux container slot implementation also exercised by integration tests on non-Linux hosts"
)]

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lina_core::nodes::GpuVendor;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::owner::{
    CLAIM_GEN_LABEL, ContainerOp, EXPIRES_LABEL, Ledger, LedgerEntry, NODE_LABEL, OCI_RUNTIMES,
    ObjectKind, ObjectSpec, Owner, OwnerError, RUN_LABEL, RUNS_DIR, RunTemp, Runtime,
    node_id_for_folder,
};
use crate::reclaim::{
    CleanupReport, OsProcessTable, ProcSignal, ProcessIdentity, ProcessSweep, ProcessTable,
    ResourcePhase, dir_size, signal_if_matches,
};

pub const DEFAULT_SLOT_MEMORY_MIB: u64 = 4096;
pub const DEFAULT_SLOT_CPUS: f64 = 2.0;
pub const NODE_BIN_IN_CONTAINER: &str = "/run/lina-node-bin";
pub const FETCH_SOCK_IN_CONTAINER: &str = "/run/lina-fetch.sock";
pub const OUTBOUND_SOCK_IN_CONTAINER: &str = "/run/lina-outbound.sock";
pub const OUTBOUND_CA_IN_CONTAINER: &str = "/run/lina-outbound-ca.pem";

const AMD_PCI_VENDOR_ID: &str = "0x1002";
const AMD_KFD_DEVICE: &str = "/dev/kfd";
const AMD_DRI_DIR: &str = "/dev/dri";
const DRM_SYSFS_DIR: &str = "/sys/class/drm";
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
                    // The ledger keeps this path, and a later node may start in another folder.
                    return Ok(Runtime::new(std::path::absolute(bin)?));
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
        for name in OCI_RUNTIMES {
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

pub fn container_name_for_gen(run: Uuid, claim_generation: i64) -> String {
    if claim_generation > 1 {
        format!("lina-slot-{run}-g{claim_generation}")
    } else {
        container_name(run)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotMount {
    pub source: PathBuf,
    pub target: PathBuf,
    pub readonly: bool,
}

/// GPU passthrough configuration for a Linux container slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotGpu {
    /// NVIDIA GPU passed via `--gpus device=<device_index>`, re-indexed to ordinal 0 inside the
    /// container.
    Nvidia { device_index: u32 },
    /// AMD ROCm GPU passed via `--device /dev/kfd` and its mapped DRM device nodes (or `/dev/dri`
    /// fallback), with non-root device-access groups via `--group-add <gid>`.
    Amd {
        device_index: u32,
        devices: Vec<String>,
        group_ids: Vec<u32>,
    },
}

impl SlotGpu {
    pub fn nvidia(device_index: u32) -> Self {
        Self::Nvidia { device_index }
    }

    pub fn amd(device_index: u32) -> Self {
        Self::amd_from_host(
            device_index,
            Path::new(DRM_SYSFS_DIR),
            Path::new(AMD_DRI_DIR),
            Path::new(AMD_KFD_DEVICE),
        )
    }

    pub fn amd_from_sysfs(device_index: u32, drm_sysfs: &Path, dev_dri: &Path) -> Self {
        Self::amd_from_host(device_index, drm_sysfs, dev_dri, Path::new(AMD_KFD_DEVICE))
    }

    pub fn amd_from_host(
        device_index: u32,
        drm_sysfs: &Path,
        dev_dri: &Path,
        kfd_path: &Path,
    ) -> Self {
        let devices = resolve_amd_container_devices(drm_sysfs, dev_dri, device_index);
        let group_ids = resolve_amd_device_groups(kfd_path, dev_dri, &devices);
        Self::Amd {
            device_index,
            devices,
            group_ids,
        }
    }

    pub fn amd_with_devices(device_index: u32, devices: Vec<String>, group_ids: Vec<u32>) -> Self {
        Self::Amd {
            device_index,
            devices,
            group_ids,
        }
    }

    pub fn from_vendor(vendor: Option<GpuVendor>, device_index: u32) -> Option<Self> {
        match vendor {
            Some(GpuVendor::Nvidia) | None => Some(Self::nvidia(device_index)),
            Some(GpuVendor::Amd) => Some(Self::amd(device_index)),
            Some(GpuVendor::Apple) => None,
        }
    }
}

/// Resolves the host device paths to expose for an assigned AMD ROCm GPU.
///
/// Always includes `/dev/kfd`. When `drm_sysfs` maps `device_index` (0-based across AMD cards
/// sorted by DRM card number) to existing `renderD*` (and optional `card*`) nodes under
/// `dev_dri`, exposes only those nodes; otherwise falls back to `/dev/dri`.
pub fn resolve_amd_container_devices(
    drm_sysfs: &Path,
    dev_dri: &Path,
    device_index: u32,
) -> Vec<String> {
    let mut devices = vec![AMD_KFD_DEVICE.to_owned()];
    if let Some(mapped) = map_amd_drm_devices(drm_sysfs, dev_dri, device_index) {
        devices.extend(mapped);
    } else {
        devices.push(AMD_DRI_DIR.to_owned());
    }
    devices
}

/// Resolves sorted, deduplicated non-root GIDs owning `/dev/kfd` and the exposed `/dev/dri`
/// device nodes so non-root (`--user uid:gid`) container slots retain device access.
pub fn resolve_amd_device_groups(kfd_path: &Path, dev_dri: &Path, devices: &[String]) -> Vec<u32> {
    let mut paths = Vec::new();
    for device in devices {
        if device == AMD_KFD_DEVICE {
            paths.push(kfd_path.to_path_buf());
        } else if device == AMD_DRI_DIR {
            if let Ok(entries) = fs::read_dir(dev_dri) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if let Some(text) = name.to_str()
                        && (is_numbered_node(text, "renderD") || is_numbered_node(text, "card"))
                    {
                        paths.push(entry.path());
                    }
                }
            }
        } else if let Some(node) = device.strip_prefix("/dev/dri/") {
            paths.push(dev_dri.join(node));
        } else {
            paths.push(PathBuf::from(device));
        }
    }
    collect_non_root_gids(&paths)
}

fn is_numbered_node(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn amd_uses_single_render_node(devices: &[String]) -> bool {
    let mut render_nodes = 0usize;
    for device in devices {
        if device == AMD_DRI_DIR {
            return false;
        }
        if let Some(node) = device.strip_prefix("/dev/dri/")
            && is_numbered_node(node, "renderD")
        {
            render_nodes += 1;
        }
    }
    render_nodes == 1
}

#[cfg(unix)]
fn collect_non_root_gids(paths: &[PathBuf]) -> Vec<u32> {
    use std::os::unix::fs::MetadataExt;

    let gids: std::collections::BTreeSet<u32> = paths
        .iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|meta| meta.gid())
        .filter(|&gid| gid != 0)
        .collect();
    gids.into_iter().collect()
}

#[cfg(not(unix))]
fn collect_non_root_gids(_paths: &[PathBuf]) -> Vec<u32> {
    Vec::new()
}

fn map_amd_drm_devices(drm_sysfs: &Path, dev_dri: &Path, device_index: u32) -> Option<Vec<String>> {
    let entries = fs::read_dir(drm_sysfs).ok()?;
    let mut cards: Vec<(u32, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let text = name.to_str()?;
            let rest = text.strip_prefix("card")?;
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some((rest.parse::<u32>().ok()?, entry.path()))
        })
        .collect();
    cards.sort_by_key(|(n, _)| *n);
    let (card_num, card_path) = cards
        .into_iter()
        .filter(|(_, path)| {
            fs::read_to_string(path.join("device/vendor"))
                .is_ok_and(|v| v.trim().eq_ignore_ascii_case(AMD_PCI_VENDOR_ID))
        })
        .nth(usize::try_from(device_index).ok()?)?;

    let mut render_nodes: Vec<(u32, String)> = fs::read_dir(card_path.join("device/drm"))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let text = name.to_str()?;
            let rest = text.strip_prefix("renderD")?;
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let num = rest.parse::<u32>().ok()?;
            dev_dri
                .join(text)
                .exists()
                .then(|| (num, format!("{AMD_DRI_DIR}/{text}")))
        })
        .collect();
    render_nodes.sort_by_key(|(n, _)| *n);
    if render_nodes.is_empty() {
        return None;
    }

    let mut nodes = Vec::with_capacity(render_nodes.len() + 1);
    let card_name = format!("card{card_num}");
    if dev_dri.join(&card_name).exists() {
        nodes.push(format!("{AMD_DRI_DIR}/{card_name}"));
    }
    nodes.extend(render_nodes.into_iter().map(|(_, path)| path));
    Some(nodes)
}

/// Complete specification for creating one run's isolated container slot.
#[derive(Clone, Debug)]
pub struct SlotSpec {
    pub reservation: Option<lina_core::goals::contract::sizing::capacity::Reservation>,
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
    pub gpu: Option<SlotGpu>,
    pub user: Option<String>,
    pub command: Vec<String>,
}

/// Returns GPU visibility environment variables for a container slot.
///
/// For NVIDIA, `--gpus device=<host_gpu>` exposes only that single physical GPU into the
/// container, so it is re-indexed to ordinal `0` inside the container namespace. For AMD ROCm,
/// when a single `/dev/dri/renderD*` node is mapped into the container, ROCr filters inaccessible
/// render nodes first so the mapped GPU is container-local ordinal `0`; when falling back to the
/// full `/dev/dri` directory, `ROCR_VISIBLE_DEVICES` selects the vendor-local host index while
/// `HIP_VISIBLE_DEVICES=0` addresses the single ROCR-filtered device.
pub fn container_gpu_env(gpu: Option<&SlotGpu>) -> Vec<(String, String)> {
    match gpu {
        Some(SlotGpu::Nvidia { .. }) => vec![
            ("CUDA_DEVICE_ORDER".to_owned(), "PCI_BUS_ID".to_owned()),
            ("CUDA_VISIBLE_DEVICES".to_owned(), "0".to_owned()),
        ],
        Some(SlotGpu::Amd {
            device_index,
            devices,
            ..
        }) => {
            let rocr_index = if amd_uses_single_render_node(devices) {
                "0".to_owned()
            } else {
                device_index.to_string()
            };
            vec![
                ("ROCR_VISIBLE_DEVICES".to_owned(), rocr_index),
                ("HIP_VISIBLE_DEVICES".to_owned(), "0".to_owned()),
            ]
        }
        None => Vec::new(),
    }
}

/// Normalizes a path to an absolute path suitable for container bind mounts and `--workdir`.
///
/// Uses `fs::canonicalize` when the path exists; otherwise joins with `env::current_dir()` and
/// lexically collapses `.` and `..` components so relative node folders never produce invalid
/// relative bind targets.
pub fn absolute_mount_path(path: &Path) -> PathBuf {
    if let Ok(real) = fs::canonicalize(path) {
        return real;
    }
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    };
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

impl SlotSpec {
    pub fn to_object_spec(&self) -> ObjectSpec {
        let workdir = absolute_mount_path(&self.workdir);
        let (memory, cpu_option, cpu_value) = match self.reservation {
            Some(size) => (
                size.limit_mib,
                "--cpu-shares",
                format!("{:.0}", (size.parallelism * 1024.0).clamp(2.0, 262144.0)),
            ),
            None => (self.memory_mib, "--cpus", format_cpus(self.cpus)),
        };
        let mut args = vec![
            "--init".to_owned(),
            "--interactive".to_owned(),
            "--network".to_owned(),
            "none".to_owned(),
            "--memory".to_owned(),
            format!("{memory}m"),
            cpu_option.to_owned(),
            cpu_value,
            "--workdir".to_owned(),
            workdir.to_string_lossy().into_owned(),
        ];
        if self.gpu.is_none() && Path::new("/etc/systemd/system/linabuild.slice").is_file() {
            args.extend(["--cgroup-parent".to_owned(), "linabuild.slice".to_owned()]);
        }
        if let Some(user) = &self.user {
            args.push("--user".to_owned());
            args.push(user.clone());
        }
        match &self.gpu {
            Some(SlotGpu::Nvidia { device_index }) => {
                args.push("--gpus".to_owned());
                args.push(format!("device={device_index}"));
            }
            Some(SlotGpu::Amd {
                devices, group_ids, ..
            }) => {
                if devices.is_empty() {
                    args.push("--device".to_owned());
                    args.push(AMD_KFD_DEVICE.to_owned());
                    args.push("--device".to_owned());
                    args.push(AMD_DRI_DIR.to_owned());
                } else {
                    for device in devices {
                        args.push("--device".to_owned());
                        args.push(device.clone());
                    }
                }
                let mut gids = group_ids.clone();
                gids.retain(|&gid| gid != 0);
                gids.sort_unstable();
                gids.dedup();
                for gid in gids {
                    args.push("--group-add".to_owned());
                    args.push(gid.to_string());
                }
            }
            None => {}
        }
        for mount in &self.mounts {
            let source = absolute_mount_path(&mount.source);
            let target = absolute_mount_path(&mount.target);
            let mut spec = format!(
                "type=bind,source={},target={}",
                source.to_string_lossy(),
                target.to_string_lossy()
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
        Self::create_with_cache(node_folder, config, owner, spec, None)
    }

    pub fn create_with_cache(
        node_folder: &Path,
        config: &ContainerConfig,
        owner: &Owner,
        spec: &SlotSpec,
        cache: Option<&str>,
    ) -> Result<Self, SlotError> {
        Self::create_inner(node_folder, config, owner, spec, cache, &[])
    }

    pub fn create_check(
        node_folder: &Path,
        config: &ContainerConfig,
        owner: &Owner,
        spec: &SlotSpec,
        cache: Option<&str>,
    ) -> Result<Self, SlotError> {
        Self::create_inner(
            node_folder,
            config,
            owner,
            spec,
            cache,
            &["--cap-drop", "ALL", "--security-opt", "no-new-privileges"],
        )
    }

    fn create_inner(
        node_folder: &Path,
        config: &ContainerConfig,
        owner: &Owner,
        spec: &SlotSpec,
        cache: Option<&str>,
        extra_args: &[&str],
    ) -> Result<Self, SlotError> {
        let runtime = config.resolve_runtime()?;
        let ledger = Ledger::in_folder(node_folder);
        let owned = if owner.node.is_some() {
            owner.clone()
        } else {
            owner.clone().with_node(node_id_for_folder(node_folder))
        };
        let mut object = spec.to_object_spec();
        if let ObjectSpec::Container { args, .. } = &mut object {
            if let Some(volume) = cache {
                args.splice(0..0, ["--mount".into(), cache_mount(volume)]);
            }
            if !extra_args.is_empty() {
                args.splice(0..0, extra_args.iter().map(|s| (*s).to_owned()));
            }
        }
        runtime.create_object_with_env(&ledger, &owned, &object, &spec.secret_env)?;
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

    pub async fn remove_async(&self) -> bool {
        if self.removed.load(Ordering::Acquire) {
            return true;
        }
        let runtime = self.runtime.clone();
        let name = self.name.clone();
        let result = tokio::task::spawn_blocking(move || remove_container(&runtime, &name)).await;
        if matches!(result, Ok(Ok(()))) {
            self.removed.store(true, Ordering::Release);
            return true;
        }
        false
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
    pub removed_images: Vec<String>,
    pub removed_temp_dirs: Vec<PathBuf>,
    pub reclaimed_bytes: u64,
    pub remaining_ids: Vec<String>,
    pub reports: Vec<CleanupReport>,
    pub errors: Vec<String>,
    /// The entries of `errors` that name a failed runtime listing.
    pub listing_errors: Vec<String>,
}

impl SweepReport {
    /// The errors to log, given the failed listings of the sweep before, which this replaces.
    /// A stopped runtime fails every listing on every poll, so only a new or changed failure is logged.
    pub fn errors_to_log(&self, known: &mut Vec<String>) -> Vec<String> {
        let before = std::mem::replace(known, self.listing_errors.clone());
        self.errors
            .iter()
            .filter(|e| !(self.listing_errors.contains(e) && before.contains(e)))
            .cloned()
            .collect()
    }

    pub fn total_removed(&self) -> usize {
        self.removed_containers.len()
            + self.removed_volumes.len()
            + self.removed_networks.len()
            + self.removed_images.len()
            + self.removed_temp_dirs.len()
    }
}

#[derive(Default)]
struct AssignmentOutcome {
    reclaimed_bytes: u64,
    remaining_ids: Vec<String>,
    errors: Vec<String>,
}

/// Reclaims every container, volume, network, image, process, and per-run temp directory owned by
/// an ended or expired run in a single sweep.
///
/// Sources unioned:
/// 1. `ledger.jsonl` (write-ahead owner ledger / `RunResources`)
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
    sweep_once_with_active(node_folder, runtime, &|run| active_runs.contains(&run), now)
}

/// One-sweep reclaim that re-checks `is_active(run)` both during discovery and right before each
/// removal so a run registered concurrently cannot have its resources removed.
pub fn sweep_once_with_active<F>(
    node_folder: &Path,
    runtime: Option<&Runtime>,
    is_active: &F,
    now: i64,
) -> SweepReport
where
    F: Fn(Uuid) -> bool,
{
    sweep_once_with_assignments(
        node_folder,
        &runtime.map(OciRuntimes::only).unwrap_or_default(),
        &|run, _gen| is_active(run),
        &OsProcessTable,
        now,
    )
}

/// Container runtimes on this host that may hold a node's objects.
#[derive(Clone, Debug, Default)]
pub struct OciRuntimes {
    /// Runtimes the node's runs create objects in now.
    pub in_use: Vec<Runtime>,
    /// Other installed runtimes, asked only about ledger entries that name no runtime.
    pub other: Vec<Runtime>,
    /// Set in host mode, where a run may never have used a runtime: a sweep then runs only those the
    /// node's records can mean. Even a listing makes Podman create its storage in the home of the node's user.
    pub records_decide: bool,
}

impl OciRuntimes {
    pub fn only(runtime: &Runtime) -> Self {
        Self {
            in_use: vec![runtime.clone()],
            ..Self::default()
        }
    }

    /// A slot uses its configured runtime. A host-mode run can reach every installed one.
    pub fn on_host(container: Option<&ContainerConfig>) -> Self {
        let installed = OCI_RUNTIMES
            .iter()
            .filter_map(|name| find_on_path(name).map(|path| (Runtime::new(name), path)));
        let Some(container) = container else {
            return Self {
                in_use: installed.map(|(runtime, _)| runtime).collect(),
                other: Vec::new(),
                records_decide: true,
            };
        };
        let configured = container.resolve_runtime().ok();
        Self {
            other: installed
                .filter(|(_, path)| configured.as_ref().is_none_or(|rt| rt.binary != *path))
                .map(|(runtime, _)| runtime)
                .collect(),
            in_use: configured.into_iter().collect(),
            records_decide: false,
        }
    }
}

/// Identifies one object in a container runtime: kind, runtime binary, and name.
type ObjectKey = (ObjectKind, PathBuf, String);

/// Identifies one ledger entry: kind, id, run, claim generation, and recorded runtime.
type EntryKey = (ObjectKind, String, Uuid, i64, Option<PathBuf>);

/// Assignment-scoped reclaim distinguishing `(run_id, claim_generation)` so sweeping an older
/// assignment never touches a reassigned active generation of the same run.
///
/// Each container, volume, network and image is checked and removed in the runtime its ledger
/// entry names. An entry whose runtime cannot be asked stays in the ledger.
pub fn sweep_once_with_assignments<F>(
    node_folder: &Path,
    runtimes: &OciRuntimes,
    is_active_assignment: &F,
    process_table: &dyn ProcessTable,
    now: i64,
) -> SweepReport
where
    F: Fn(Uuid, i64) -> bool,
{
    let mut report = SweepReport::default();
    let ledger = Ledger::in_folder(node_folder);
    let node_id = node_id_for_folder(node_folder);

    // Value is (run_id, claim_generation, expires, recorded_bytes). Containers sort first, so nothing they use is still attached at its turn.
    let mut objects: BTreeMap<ObjectKey, (Uuid, i64, i64, u64)> = BTreeMap::new();
    // Entries from before the ledger named the runtime.
    let mut unplaced: Vec<LedgerEntry> = Vec::new();
    let mut named: Vec<Runtime> = Vec::new();
    // Whether the records can mean a runtime they do not name.
    let mut any_runtime = !runtimes.records_decide;
    // Value is (run_id, claim_generation, expires, runtime of a warm layer).
    let mut temp_dirs: BTreeMap<PathBuf, (Uuid, i64, i64, Option<PathBuf>)> = BTreeMap::new();
    let mut processes: BTreeMap<String, (Uuid, i64, i64, Option<ProcessIdentity>)> =
        BTreeMap::new();

    match ledger.read_all() {
        Ok(entries) => {
            for entry in entries {
                // A live run's entry counts too: the listing shows who owns a name now.
                if matches!(
                    entry.kind,
                    ObjectKind::Container
                        | ObjectKind::Volume
                        | ObjectKind::Network
                        | ObjectKind::Image
                ) {
                    match entry.runtime.as_ref().map(Runtime::new) {
                        Some(runtime) if !named.contains(&runtime) => named.push(runtime),
                        Some(_) => {}
                        None => any_runtime = true,
                    }
                }
                if !should_reclaim_assignment(
                    entry.owner.run,
                    entry.owner.claim_generation,
                    entry.owner.expires,
                    is_active_assignment,
                    now,
                ) {
                    continue;
                }
                match entry.kind {
                    ObjectKind::Container
                    | ObjectKind::Volume
                    | ObjectKind::Network
                    | ObjectKind::Image => {
                        let Some(binary) = entry.runtime else {
                            unplaced.push(entry);
                            continue;
                        };
                        objects.insert(
                            (entry.kind, binary, entry.id),
                            (
                                entry.owner.run,
                                entry.owner.claim_generation,
                                entry.owner.expires,
                                entry.bytes,
                            ),
                        );
                    }
                    ObjectKind::TempDir => {
                        temp_dirs.insert(
                            PathBuf::from(entry.id),
                            (
                                entry.owner.run,
                                entry.owner.claim_generation,
                                entry.owner.expires,
                                entry.runtime,
                            ),
                        );
                    }
                    ObjectKind::Process => {
                        processes.insert(
                            entry.id,
                            (
                                entry.owner.run,
                                entry.owner.claim_generation,
                                entry.owner.expires,
                                entry.process,
                            ),
                        );
                    }
                    ObjectKind::Account => {}
                }
            }
        }
        Err(err) => {
            any_runtime = true;
            report.errors.push(format!("ledger read failed: {err}"));
        }
    }
    let used = ledger.used_runtimes().unwrap_or_else(|err| {
        any_runtime = true;
        report
            .errors
            .push(format!("used runtimes read failed: {err}"));
        Vec::new()
    });
    let mut asked = runtimes.in_use.clone();
    if !any_runtime {
        asked.retain(|rt| {
            rt.binary
                .file_name()
                .is_some_and(|name| used.iter().any(|u| name == u.as_str()))
        });
    }
    for runtime in named {
        if !asked.contains(&runtime) {
            asked.push(runtime);
        }
    }
    if runtimes.records_decide {
        // An older node kept no names, and once its entries are gone only this leads to what is left.
        for runtime in &asked {
            if let Err(err) = ledger.remember_runtime(&runtime.binary) {
                report
                    .errors
                    .push(format!("used runtimes write failed: {err}"));
            }
        }
    }

    let mut placed = Vec::new();
    let mut unresolved = Vec::new();
    for entry in unplaced {
        match runtimes_holding(runtimes, &entry, &node_id) {
            Ok(holders) => {
                for runtime in &holders {
                    objects
                        .entry((entry.kind, runtime.binary.clone(), entry.id.clone()))
                        .or_insert((
                            entry.owner.run,
                            entry.owner.claim_generation,
                            entry.owner.expires,
                            entry.bytes,
                        ));
                }
                placed.push((entry, holders));
            }
            Err(err) => unresolved.push((entry, err)),
        }
    }

    for rt in &asked {
        for (kind, rows) in [
            (
                ObjectKind::Container,
                query_labelled_containers(rt, &node_id),
            ),
            (ObjectKind::Volume, query_labelled_volumes(rt, &node_id)),
            (ObjectKind::Network, query_labelled_networks(rt, &node_id)),
            (ObjectKind::Image, query_labelled_images(rt, &node_id)),
        ] {
            // A failed listing is reported and skipped: the ledger is re-read right before each removal,
            // so any name recorded by a live assignment stays until no live assignment holds it.
            let rows = rows.unwrap_or_else(|err| {
                report.listing_errors.push(format!("list {kind}s: {err}"));
                Vec::new()
            });
            for (name, run, expires, claim_gen) in rows {
                let object = (kind, rt.binary.clone(), name);
                if should_reclaim_assignment(run, claim_gen, expires, is_active_assignment, now) {
                    objects
                        .entry(object)
                        .or_insert((run, claim_gen, expires, 0));
                } else {
                    objects.remove(&object);
                }
            }
        }
    }
    report.errors.extend_from_slice(&report.listing_errors);

    let runs_dir = node_folder.join(RUNS_DIR);
    if let Ok(entries) = fs::read_dir(&runs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let meta = match RunTemp::read_owner(&path) {
                Ok(owner) => Some((owner.run, owner.claim_generation, owner.expires)),
                Err(_) => path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
                    .map(|run| (run, 0, 0)),
            };
            if let Some((run, claim_gen, expires)) = meta
                && should_reclaim_assignment(run, claim_gen, expires, is_active_assignment, now)
            {
                let canon = fs::canonicalize(&path).unwrap_or(path);
                temp_dirs
                    .entry(canon)
                    .or_insert((run, claim_gen, expires, None));
            }
        }
    }

    let mut reclaimed_keys: HashSet<EntryKey> = HashSet::new();
    let mut blocked: HashSet<(Uuid, i64)> = HashSet::new();
    let mut outcomes: BTreeMap<(Uuid, i64), AssignmentOutcome> = BTreeMap::new();
    let mut touched_keys: HashSet<EntryKey> = HashSet::new();

    let record_remaining = |outcomes: &mut BTreeMap<(Uuid, i64), AssignmentOutcome>,
                            remaining_all: &mut Vec<String>,
                            errors_all: &mut Vec<String>,
                            key: (Uuid, i64),
                            id: String,
                            err: Option<String>| {
        let entry = outcomes.entry(key).or_default();
        if !entry.remaining_ids.contains(&id) {
            entry.remaining_ids.push(id.clone());
        }
        if !remaining_all.contains(&id) {
            remaining_all.push(id);
        }
        if let Some(msg) = err {
            entry.errors.push(msg.clone());
            errors_all.push(msg);
        }
    };

    // Reconcile native child processes via injectable ProcessTable before removing temp folders.
    for (id, (run, claim_gen, expires, identity)) in processes {
        if !should_reclaim_assignment(run, claim_gen, expires, is_active_assignment, now) {
            continue;
        }
        let key = (run, claim_gen);
        touched_keys.insert((ObjectKind::Process, id.clone(), run, claim_gen, None));
        outcomes.entry(key).or_default();
        let Some(identity) = identity else {
            let msg = format!("process {id}: missing recorded identity; retaining entry");
            record_remaining(
                &mut outcomes,
                &mut report.remaining_ids,
                &mut report.errors,
                key,
                id,
                Some(msg),
            );
            continue;
        };
        match signal_if_matches(&identity, process_table, ProcSignal::Kill) {
            Ok(ProcessSweep::Gone | ProcessSweep::Mismatched) => {
                reclaimed_keys.insert((ObjectKind::Process, id, run, claim_gen, None));
            }
            Ok(ProcessSweep::ExecutableChanged) => {
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    id,
                    Some(format!(
                        "process {} executable changed while pid and start time match; retaining entry",
                        identity.pid
                    )),
                );
            }
            Ok(ProcessSweep::LeaderGone) => {
                match process_table.group_members_present(identity.pid) {
                    Ok(Some(false)) => {
                        reclaimed_keys.insert((ObjectKind::Process, id, run, claim_gen, None));
                    }
                    Ok(Some(true)) => {
                        record_remaining(
                            &mut outcomes,
                            &mut report.remaining_ids,
                            &mut report.errors,
                            key,
                            id,
                            Some(format!(
                                "process group {} still has surviving descendants",
                                identity.pid
                            )),
                        );
                    }
                    Ok(None) => {
                        record_remaining(
                            &mut outcomes,
                            &mut report.remaining_ids,
                            &mut report.errors,
                            key,
                            id,
                            Some(format!(
                                "cannot confirm descendants of process group {} exited",
                                identity.pid
                            )),
                        );
                    }
                    Err(err) => {
                        record_remaining(
                            &mut outcomes,
                            &mut report.remaining_ids,
                            &mut report.errors,
                            key,
                            id,
                            Some(format!("check process group {}: {err}", identity.pid)),
                        );
                    }
                }
            }
            Ok(ProcessSweep::Signaled) => {
                // Keep in remaining_ids until a later sweep confirms exit.
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    id,
                    None,
                );
            }
            Err(err) => {
                let msg = format!("reclaim process {id}: {err}");
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    id,
                    Some(msg),
                );
            }
        }
    }

    for ((kind, binary, name), (run, claim_gen, expires, bytes)) in objects {
        if !should_reclaim_assignment(run, claim_gen, expires, is_active_assignment, now) {
            continue;
        }
        let key = (run, claim_gen);
        if matches!(
            kind,
            ObjectKind::Container | ObjectKind::Volume | ObjectKind::Network
        ) {
            // Re-read the ledger right before removal so a live run that reused or recorded this
            // name since discovery (or a volume carrying an ended attempt's labels) stays intact.
            match ledger.has_live_entry(kind, &name, |owner| {
                !should_reclaim_assignment(
                    owner.run,
                    owner.claim_generation,
                    owner.expires,
                    is_active_assignment,
                    now,
                )
            }) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(err) => {
                    touched_keys.insert((kind, name.clone(), run, claim_gen, Some(binary)));
                    if kind != ObjectKind::Network {
                        blocked.insert(key);
                    }
                    let msg = format!("check {kind} {name}: {err}");
                    record_remaining(
                        &mut outcomes,
                        &mut report.remaining_ids,
                        &mut report.errors,
                        key,
                        name,
                        Some(msg),
                    );
                    continue;
                }
            }
        }
        let rt = Runtime::new(&binary);
        let removed = match kind {
            ObjectKind::Container => remove_container_counted(&rt, &name),
            ObjectKind::Volume => remove_volume_counted(&rt, &name),
            ObjectKind::Network => remove_network_counted(&rt, &name),
            ObjectKind::Image => {
                match inspect_ownership(&rt, kind, &name, (&node_id, run, claim_gen)) {
                    Ok(Ownership::Missing | Ownership::Foreign) => Ok(false),
                    Ok(Ownership::Owned) => remove_image_counted(&rt, &name),
                    Err(err) => Err(err),
                }
            }
            ObjectKind::TempDir | ObjectKind::Account | ObjectKind::Process => continue,
        };
        let entry_key = (kind, name.clone(), run, claim_gen, Some(binary));
        touched_keys.insert(entry_key.clone());
        let outcome = outcomes.entry(key).or_default();
        match removed {
            Ok(existed) => {
                reclaimed_keys.insert(entry_key);
                if existed {
                    outcome.reclaimed_bytes += bytes;
                    report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(bytes);
                }
                match kind {
                    ObjectKind::Container => report.removed_containers.push(name),
                    ObjectKind::Volume => report.removed_volumes.push(name),
                    ObjectKind::Network => report.removed_networks.push(name),
                    ObjectKind::Image if existed => report.removed_images.push(name),
                    _ => {}
                }
            }
            Err(err) => {
                if kind != ObjectKind::Network {
                    blocked.insert(key);
                }
                let msg = format!("remove {kind} {name}: {err}");
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    name,
                    Some(msg),
                );
            }
        }
    }

    // An entry without a runtime is done once every runtime that held its object let go of it.
    for (entry, holders) in placed {
        let owner = &entry.owner;
        if !should_reclaim_assignment(
            owner.run,
            owner.claim_generation,
            owner.expires,
            is_active_assignment,
            now,
        ) {
            continue;
        }
        let key = |runtime| {
            (
                entry.kind,
                entry.id.clone(),
                owner.run,
                owner.claim_generation,
                runtime,
            )
        };
        if holders
            .iter()
            .all(|rt| reclaimed_keys.contains(&key(Some(rt.binary.clone()))))
        {
            reclaimed_keys.insert(key(None));
            outcomes
                .entry((owner.run, owner.claim_generation))
                .or_default();
        } else {
            touched_keys.insert(key(None));
        }
    }
    for (entry, err) in unresolved {
        let (run, claim_gen) = (entry.owner.run, entry.owner.claim_generation);
        if !should_reclaim_assignment(
            run,
            claim_gen,
            entry.owner.expires,
            is_active_assignment,
            now,
        ) {
            continue;
        }
        touched_keys.insert((entry.kind, entry.id.clone(), run, claim_gen, None));
        blocked.insert((run, claim_gen));
        let msg = format!("remove {} {}: {err}", entry.kind, entry.id);
        record_remaining(
            &mut outcomes,
            &mut report.remaining_ids,
            &mut report.errors,
            (run, claim_gen),
            entry.id,
            Some(msg),
        );
    }

    for (dir, (run, claim_gen, expires, layer_runtime)) in temp_dirs {
        if !should_reclaim_assignment(run, claim_gen, expires, is_active_assignment, now) {
            continue;
        }
        let key = (run, claim_gen);
        let id = dir.to_string_lossy().into_owned();
        let entry_key = (
            ObjectKind::TempDir,
            id.clone(),
            run,
            claim_gen,
            layer_runtime.clone(),
        );
        touched_keys.insert(entry_key.clone());
        // A folder known only by its name has no expiry, and no generation to report on unless it is removed.
        if expires != 0 {
            outcomes.entry(key).or_default();
        }
        let safe_dir = match crate::owner::owned_run_temp_dir(node_folder, &dir) {
            Ok(Some(safe)) => safe,
            Ok(None) => {
                reclaimed_keys.insert(entry_key);
                continue;
            }
            Err(err) => {
                // Never delete or measure paths outside <node_folder>/runs; drop the invalid entry.
                reclaimed_keys.insert(entry_key);
                report.errors.push(err);
                continue;
            }
        };
        // Ask the ledger now, not when the sweep began: a run may have created this folder since.
        let _claim = match ledger.claim_dead_temp_dir(&safe_dir, |owner| {
            !should_reclaim_assignment(
                owner.run,
                owner.claim_generation,
                owner.expires,
                is_active_assignment,
                now,
            )
        }) {
            Ok(Some(claim)) => claim,
            Ok(None) => {
                reclaimed_keys.insert(entry_key);
                continue;
            }
            Err(err) => {
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    id,
                    Some(format!("check temp dir {}: {err}", safe_dir.display())),
                );
                continue;
            }
        };
        // Protect a reassigned live generation that now owns this per-run path.
        if let Ok(disk_owner) = RunTemp::read_owner(&safe_dir)
            && !should_reclaim_assignment(
                disk_owner.run,
                disk_owner.claim_generation,
                disk_owner.expires,
                is_active_assignment,
                now,
            )
        {
            reclaimed_keys.insert(entry_key);
            continue;
        }
        if safe_dir.ends_with(format!("warm-{run}")) && safe_dir.exists() {
            let Some(rt) = layer_runtime
                .map(Runtime::new)
                .or_else(|| runtimes.in_use.first().cloned())
            else {
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    id,
                    Some("remove warm layer: container runtime unavailable".to_owned()),
                );
                continue;
            };
            if blocked.contains(&key) || is_active_assignment(run, claim_gen) {
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    id,
                    Some(
                        "remove warm layer: deferred while run or sibling resource is active"
                            .to_owned(),
                    ),
                );
                continue;
            }
            if let Err(err) = clean_layer(&rt, &ledger, &safe_dir, run) {
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    id,
                    Some(format!("remove warm layer: {err}")),
                );
                continue;
            }
        }
        let freed = dir_size(&safe_dir);
        match fs::remove_dir_all(&safe_dir) {
            Ok(()) => {
                reclaimed_keys.insert(entry_key);
                outcomes.entry(key).or_default().reclaimed_bytes += freed;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(freed);
                report.removed_temp_dirs.push(safe_dir);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                reclaimed_keys.insert(entry_key);
            }
            Err(err) => {
                record_remaining(
                    &mut outcomes,
                    &mut report.remaining_ids,
                    &mut report.errors,
                    key,
                    id,
                    Some(format!("remove temp dir {}: {err}", safe_dir.display())),
                );
            }
        }
    }

    if (!reclaimed_keys.is_empty() || !outcomes.is_empty())
        && let Err(err) = ledger.mutate_entries(|entry| {
            let key = (entry.owner.run, entry.owner.claim_generation);
            let entry_key = (
                entry.kind,
                entry.id.clone(),
                key.0,
                key.1,
                entry.runtime.clone(),
            );
            if reclaimed_keys.contains(&entry_key) {
                return false;
            }
            if let Some(outcome) = outcomes.get(&key)
                && touched_keys.contains(&entry_key)
                && !outcome.remaining_ids.is_empty()
            {
                entry.phase = ResourcePhase::Reclaiming;
                entry.last_checked_at = Some(now);
                entry.remaining_ids.clone_from(&outcome.remaining_ids);
                entry.reclaimed_bytes = outcome.reclaimed_bytes;
                entry.cleanup_error = if outcome.errors.is_empty() {
                    None
                } else {
                    Some(outcome.errors.join("; "))
                };
            }
            true
        })
    {
        report.errors.push(format!("ledger compact failed: {err}"));
    }

    for ((run_id, claim_generation), outcome) in outcomes {
        let phase = if outcome.remaining_ids.is_empty() {
            ResourcePhase::Reclaimed
        } else {
            ResourcePhase::Reclaiming
        };
        let cleanup_error = (!outcome.errors.is_empty()).then(|| outcome.errors.join("; "));
        report.reports.push(CleanupReport {
            run_id,
            claim_generation,
            phase,
            remaining_ids: outcome.remaining_ids,
            reclaimed_bytes: outcome.reclaimed_bytes,
            last_checked_at: now,
            cleanup_error,
        });
    }

    report
}

pub fn cache_mount(name: &str) -> String {
    format!("type=volume,source={name},target=/lina-cache,volume-nocopy")
}

fn clean_layer(rt: &Runtime, ledger: &Ledger, dir: &Path, run: Uuid) -> io::Result<()> {
    if !dir.symlink_metadata()?.is_dir() || dir.canonicalize()? != dir {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // A crash before writing the metadata cannot have mounted anything.
    if !dir.join("image").try_exists()? {
        return Ok(());
    }
    let owner = RunTemp::read_owner(dir)?;
    if owner.run != run {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let image = fs::read_to_string(dir.join("image"))?;
    let name = format!("lina-clean-{}", Uuid::new_v4());
    let helper = ObjectSpec::Container {
        name: name.clone(),
        op: ContainerOp::Run,
        args: vec![
            "--rm".into(),
            "--network=none".into(),
            "--user=0".into(),
            "--read-only".into(),
            "--entrypoint=/bin/rm".into(),
            "--mount".into(),
            format!("type=bind,source={},target=/layer", dir.display()),
            image,
            "-rf".into(),
            "/layer/upper".into(),
            "/layer/work".into(),
            "/layer/source".into(),
            "/layer/output".into(),
        ],
    };
    rt.create_object(ledger, &owner, &helper)
        .map_err(io::Error::other)?;
    ledger.retain(|e| e.kind != ObjectKind::Container || e.id != name)
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn should_reclaim_assignment<F>(
    run: Uuid,
    claim_generation: i64,
    expires: i64,
    is_active_assignment: &F,
    now: i64,
) -> bool
where
    F: Fn(Uuid, i64) -> bool,
{
    !is_active_assignment(run, claim_generation) || (expires > 0 && expires <= now)
}

fn query_labelled_containers(
    runtime: &Runtime,
    node_id: &str,
) -> Result<Vec<(String, Uuid, i64, i64)>, String> {
    let format = format!(
        "{{{{.Names}}}}\t{{{{.Label \"{RUN_LABEL}\"}}}}\t{{{{.Label \"{EXPIRES_LABEL}\"}}}}\t{{{{.Label \"{NODE_LABEL}\"}}}}\t{{{{.Label \"{CLAIM_GEN_LABEL}\"}}}}"
    );
    let run_filter = format!("label={RUN_LABEL}");
    let node_filter = format!("label={NODE_LABEL}={node_id}");
    query_labelled(
        runtime,
        &[
            "ps",
            "-a",
            "--filter",
            &run_filter,
            "--filter",
            &node_filter,
            "--format",
            &format,
        ],
        node_id,
    )
}

fn query_labelled_volumes(
    runtime: &Runtime,
    node_id: &str,
) -> Result<Vec<(String, Uuid, i64, i64)>, String> {
    let format = format!(
        "{{{{.Name}}}}\t{{{{.Label \"{RUN_LABEL}\"}}}}\t{{{{.Label \"{EXPIRES_LABEL}\"}}}}\t{{{{.Label \"{NODE_LABEL}\"}}}}\t{{{{.Label \"{CLAIM_GEN_LABEL}\"}}}}"
    );
    let run_filter = format!("label={RUN_LABEL}");
    let node_filter = format!("label={NODE_LABEL}={node_id}");
    query_labelled(
        runtime,
        &[
            "volume",
            "ls",
            "--filter",
            &run_filter,
            "--filter",
            &node_filter,
            "--format",
            &format,
        ],
        node_id,
    )
}

fn query_labelled_networks(
    runtime: &Runtime,
    node_id: &str,
) -> Result<Vec<(String, Uuid, i64, i64)>, String> {
    let format = format!(
        "{{{{.Name}}}}\t{{{{.Label \"{RUN_LABEL}\"}}}}\t{{{{.Label \"{EXPIRES_LABEL}\"}}}}\t{{{{.Label \"{NODE_LABEL}\"}}}}\t{{{{.Label \"{CLAIM_GEN_LABEL}\"}}}}"
    );
    let run_filter = format!("label={RUN_LABEL}");
    let node_filter = format!("label={NODE_LABEL}={node_id}");
    query_labelled(
        runtime,
        &[
            "network",
            "ls",
            "--filter",
            &run_filter,
            "--filter",
            &node_filter,
            "--format",
            &format,
        ],
        node_id,
    )
}

fn query_labelled_images(
    runtime: &Runtime,
    node_id: &str,
) -> Result<Vec<(String, Uuid, i64, i64)>, String> {
    // Docker's `image ls --format` does not expose `.Label`, so list matching image IDs first
    // and read labels via `image inspect --format` (supported by both Docker and Podman).
    let run_filter = format!("label={RUN_LABEL}");
    let node_filter = format!("label={NODE_LABEL}={node_id}");
    let listing = query_stdout(
        runtime,
        &[
            "image",
            "ls",
            "-q",
            "--no-trunc",
            "--filter",
            &run_filter,
            "--filter",
            &node_filter,
        ],
    )?;
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for line in listing.lines() {
        let id = line.trim();
        if !id.is_empty() && seen.insert(id.to_owned()) {
            ids.push(id.to_owned());
        }
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let format = format!(
        "{{{{.Id}}}}\t{{{{index .Config.Labels \"{RUN_LABEL}\"}}}}\t{{{{index .Config.Labels \"{EXPIRES_LABEL}\"}}}}\t{{{{index .Config.Labels \"{NODE_LABEL}\"}}}}\t{{{{index .Config.Labels \"{CLAIM_GEN_LABEL}\"}}}}\t{{{{range .RepoTags}}}}{{{{.}}}},{{{{end}}}}"
    );
    let mut args = vec!["image", "inspect", "--format", &format];
    for id in &ids {
        args.push(id);
    }
    let output = query(runtime, &args)?;
    // An image can vanish after the listing. Docker ("No such image") and Podman ("image not known")
    // then exit non-zero, but still print the rows of the others.
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let mut problems = stderr.lines().filter(|l| !l.trim().is_empty()).peekable();
    let only_vanished = problems.peek().is_some()
        && problems.all(|l| l.contains("no such image") || l.contains("image not known"));
    if !output.status.success() && !only_vanished {
        return Err(failure(runtime, &output));
    }
    Ok(parse_inspected_image_rows(
        &String::from_utf8_lossy(&output.stdout),
        node_id,
    ))
}

fn parse_inspected_image_rows(stdout: &str, expected_node: &str) -> Vec<(String, Uuid, i64, i64)> {
    let mut rows = Vec::new();
    for line in stdout.lines() {
        let mut parts = line.split('\t');
        let Some(image_id) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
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
        let node = parts.next().map(str::trim).unwrap_or_default();
        if node != expected_node {
            continue;
        }
        let claim_gen = parts
            .next()
            .map(str::trim)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        let tags: Vec<&str> = parts
            .next()
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains("<none>"))
            .collect();
        if tags.is_empty() {
            rows.push((image_id.to_owned(), run, expires, claim_gen));
        } else {
            for tag in tags {
                rows.push((tag.to_owned(), run, expires, claim_gen));
            }
        }
    }
    rows
}

fn query_labelled(
    runtime: &Runtime,
    args: &[&str],
    expected_node: &str,
) -> Result<Vec<(String, Uuid, i64, i64)>, String> {
    let listing = query_stdout(runtime, args)?;
    Ok(parse_labelled_rows(&listing, expected_node))
}

fn query_stdout(runtime: &Runtime, args: &[&str]) -> Result<String, String> {
    let output = query(runtime, args)?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(failure(runtime, &output))
    }
}

fn query(runtime: &Runtime, args: &[&str]) -> Result<Output, String> {
    Command::new(&runtime.binary)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", runtime.binary.display()))
}

fn parse_labelled_rows(stdout: &str, expected_node: &str) -> Vec<(String, Uuid, i64, i64)> {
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
        let node = parts.next().map(str::trim).unwrap_or_default();
        if node != expected_node {
            continue;
        }
        let claim_gen = parts
            .next()
            .map(str::trim)
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        rows.push((name.to_owned(), run, expires, claim_gen));
    }
    rows
}

fn remove_container(runtime: &Runtime, name: &str) -> Result<(), String> {
    remove_container_counted(runtime, name).map(drop)
}

fn remove_container_counted(runtime: &Runtime, name: &str) -> Result<bool, String> {
    run_remove_counted(runtime, ObjectKind::Container, &["rm", "-f", name])
}

fn remove_volume_counted(runtime: &Runtime, name: &str) -> Result<bool, String> {
    run_remove_counted(runtime, ObjectKind::Volume, &["volume", "rm", "-f", name])
}

enum Ownership {
    Missing,
    Owned,
    Foreign,
}

/// Compares the labels of the object now behind `name` with a `(node, run, claim_generation)`.
fn inspect_ownership(
    runtime: &Runtime,
    kind: ObjectKind,
    name: &str,
    (node, run, claim_generation): (&str, Uuid, i64),
) -> Result<Ownership, String> {
    let labels = match kind {
        ObjectKind::Volume | ObjectKind::Network => ".Labels",
        _ => ".Config.Labels",
    };
    let format = [RUN_LABEL, EXPIRES_LABEL, NODE_LABEL, CLAIM_GEN_LABEL]
        .iter()
        .fold(kind.to_string(), |format, label| {
            format!("{format}\t{{{{index {labels} \"{label}\"}}}}")
        });
    let output = Command::new(&runtime.binary)
        .args([&kind.to_string(), "inspect", "--format", &format, name])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", runtime.binary.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if says_missing(kind, &stderr) {
            return Ok(Ownership::Missing);
        }
        return Err(failure(runtime, &output));
    }
    let owned = parse_labelled_rows(&String::from_utf8_lossy(&output.stdout), node)
        .iter()
        .any(|&(_, r, _, generation)| r == run && generation == claim_generation);
    Ok(if owned {
        Ownership::Owned
    } else {
        Ownership::Foreign
    })
}

/// Finds the runtimes that hold the object of an entry that names none. The owner labels decide,
/// because another runtime can have someone else's object under the same name. A runtime that
/// cannot answer blocks nothing once another one holds the object. When none does, this fails: the
/// object may be in the one that cannot answer.
fn runtimes_holding(
    runtimes: &OciRuntimes,
    entry: &LedgerEntry,
    node_id: &str,
) -> Result<Vec<Runtime>, String> {
    if runtimes.in_use.is_empty() {
        return Err("container runtime unavailable".to_owned());
    }
    if let ([only], []) = (&runtimes.in_use[..], &runtimes.other[..]) {
        return Ok(vec![only.clone()]);
    }
    let owner = (node_id, entry.owner.run, entry.owner.claim_generation);
    let mut holders = Vec::new();
    let mut unanswered = Vec::new();
    for runtime in runtimes.in_use.iter().chain(&runtimes.other) {
        match inspect_ownership(runtime, entry.kind, &entry.id, owner) {
            Ok(Ownership::Owned) => holders.push(runtime.clone()),
            Ok(Ownership::Missing | Ownership::Foreign) => {}
            Err(err) => unanswered.push(err),
        }
    }
    if unanswered.is_empty() {
        return Ok(holders);
    }
    let unanswered = unanswered.join("; ");
    if holders.is_empty() {
        return Err(unanswered);
    }
    eprintln!(
        "lina-node: {} {} will be removed where it was found; a copy may be left in a runtime that does not answer: {unanswered}",
        entry.kind, entry.id
    );
    Ok(holders)
}

fn remove_image_counted(runtime: &Runtime, name: &str) -> Result<bool, String> {
    // Do not pass `-f` so images referenced by live runs or shared layers fail cleanly and retry.
    run_remove_counted(runtime, ObjectKind::Image, &["image", "rm", name])
}

fn remove_network_counted(runtime: &Runtime, name: &str) -> Result<bool, String> {
    run_remove_counted(runtime, ObjectKind::Network, &["network", "rm", name])
}

/// Whether a runtime's error says that the object does not exist. The kind must be named: a stopped
/// Docker daemon also reports "no such file or directory", for its socket.
fn says_missing(kind: ObjectKind, stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    stderr.contains(&format!("no such {kind}"))
        || stderr.contains(&format!("{kind} not known"))
        || (kind == ObjectKind::Network
            && stderr.contains("network")
            && stderr.contains("not found"))
}

fn run_remove_counted(runtime: &Runtime, kind: ObjectKind, args: &[&str]) -> Result<bool, String> {
    let output = Command::new(&runtime.binary)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", runtime.binary.display()))?;
    if output.status.success() {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if says_missing(kind, &stderr) {
        return Ok(false);
    }
    Err(failure(runtime, &output))
}

/// What a failed command of a runtime said, after the runtime's name: a stopped Podman may speak of a Docker socket.
fn failure(runtime: &Runtime, output: &Output) -> String {
    let runtime = runtime.binary.display();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        format!("{runtime}: {}", output.status)
    } else {
        format!("{runtime}: {stderr}")
    }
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

/// Writes an executable test script through a child process. A writable fd opened in
/// this multi-threaded test process can be inherited by another test's fork, and Linux
/// then rejects execve of the script with ETXTBSY. Shared with the `mac_slot` tests;
/// `main.rs`'s `test_support` is not part of the `node_suite` build that includes both.
#[cfg(test)]
pub(crate) fn write_exec(path: &Path, body: &str) {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    io::Write::write_all(child.stdin.as_mut().unwrap(), body.as_bytes()).unwrap();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
}

#[cfg(test)]
mod tests {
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
filter_rows() {{
  ext="$1"
  shift
  want_node=""
  while [ $# -gt 0 ]; do
    case "$1" in
      --filter)
        case "$2" in
          label={node_lbl}=*) want_node="${{2#label={node_lbl}=}}" ;;
        esac
        shift 2 ;;
      *) shift ;;
    esac
  done
  for f in "$STATE"/*."$ext"; do
    [ -f "$f" ] || continue
    if [ -n "$want_node" ]; then
      row_node=$(awk -F '\t' '{{print $4}}' "$f")
      [ "$row_node" = "$want_node" ] || continue
    fi
    cat "$f"
  done
}}
case "${{1:-}}" in
  create)
    name=""
    run_id=""
    expires="0"
    node_id=""
    shift
    while [ $# -gt 0 ]; do
      case "$1" in
        --name) name="$2"; shift 2 ;;
        --label)
          case "$2" in
            {run_lbl}=*) run_id="${{2#{run_lbl}=}}" ;;
            {exp_lbl}=*) expires="${{2#{exp_lbl}=}}" ;;
            {node_lbl}=*) node_id="${{2#{node_lbl}=}}" ;;
          esac
          shift 2 ;;
        *) shift ;;
      esac
    done
    printf '%s\t%s\t%s\t%s\n' "$name" "$run_id" "$expires" "$node_id" > "$STATE/$name.container"
    ;;
  ps)
    shift
    filter_rows container "$@"
    ;;
  rm)
    shift
    [ "${{1:-}}" = "-f" ] && shift
    rm -f "$STATE/$1.container"
    ;;
  volume)
    sub="${{2:-}}"
    shift 2 || true
    case "$sub" in
      ls) filter_rows volume "$@" ;;
      rm)
        [ "${{1:-}}" = "-f" ] && shift
        rm -f "$STATE/$1.volume"
        ;;
    esac
    ;;
  network)
    sub="${{2:-}}"
    shift 2 || true
    case "$sub" in
      ls) filter_rows network "$@" ;;
      rm)
        rm -f "$STATE/$1.network"
        ;;
    esac
    ;;
esac
"#,
            state = state_dir.display(),
            log = log.display(),
            run_lbl = RUN_LABEL,
            exp_lbl = EXPIRES_LABEL,
            node_lbl = NODE_LABEL,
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
            reservation: None,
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
            command: vec!["lina-agent-runtime".to_owned(), "lina".to_owned()],
        };
        let (_, _, argv) = spec.to_object_spec().build_args(&owner).unwrap();
        let joined = argv.join(" ");
        assert!(joined.contains("--init"));
        assert!(joined.contains("--network none"));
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
    fn slot_spec_maps_host_gpu_to_container_ordinal_zero() {
        assert!(container_gpu_env(None).is_empty());

        let run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let owner = Owner::for_run(run, Some(goal), Duration::from_secs(600)).unwrap();
        let gpu = SlotGpu::nvidia(1);
        let spec = SlotSpec {
            reservation: None,
            name: container_name(run),
            image: "lina-slot:test".to_owned(),
            memory_mib: 4096,
            cpus: 2.0,
            workdir: PathBuf::from("/work"),
            mounts: Vec::new(),
            env: container_gpu_env(Some(&gpu)),
            secret_env: Vec::new(),
            gpu: Some(gpu),
            user: None,
            command: vec!["true".to_owned()],
        };
        let (_, _, argv) = spec.to_object_spec().build_args(&owner).unwrap();
        let joined = argv.join(" ");
        assert!(joined.contains("--gpus device=1"), "{joined}");
        assert!(!joined.contains("--device /dev/kfd"), "{joined}");
        assert!(
            joined.contains("-e CUDA_DEVICE_ORDER=PCI_BUS_ID"),
            "{joined}"
        );
        assert!(joined.contains("-e CUDA_VISIBLE_DEVICES=0"), "{joined}");
        assert!(!joined.contains("CUDA_VISIBLE_DEVICES=1"), "{joined}");
        assert!(!joined.contains("ROCR_VISIBLE_DEVICES"), "{joined}");
    }

    #[test]
    fn slot_spec_passes_amd_rocm_devices_and_visibility_env() {
        let temp = TestDir::new("slot_amd_gpu");
        let sysfs = temp.path().join("sys_drm");
        let dev_dri = temp.path().join("dev_dri");
        fs::create_dir_all(&dev_dri).unwrap();

        // Non-AMD card0 (NVIDIA) should be skipped when indexing AMD devices.
        let card0 = sysfs.join("card0/device");
        fs::create_dir_all(card0.join("drm/renderD127")).unwrap();
        fs::write(card0.join("vendor"), "0x10de\n").unwrap();
        fs::write(dev_dri.join("card0"), "").unwrap();
        fs::write(dev_dri.join("renderD127"), "").unwrap();

        // AMD card1 -> device_index 0 (renderD128 + card1).
        let card1 = sysfs.join("card1/device");
        fs::create_dir_all(card1.join("drm/card1")).unwrap();
        fs::create_dir_all(card1.join("drm/renderD128")).unwrap();
        fs::write(card1.join("vendor"), "0x1002\n").unwrap();
        fs::write(dev_dri.join("card1"), "").unwrap();
        fs::write(dev_dri.join("renderD128"), "").unwrap();

        // AMD card2 -> device_index 1 (renderD129 + card2).
        let card2 = sysfs.join("card2/device");
        fs::create_dir_all(card2.join("drm/card2")).unwrap();
        fs::create_dir_all(card2.join("drm/renderD129")).unwrap();
        fs::write(card2.join("vendor"), "0x1002\n").unwrap();
        fs::write(dev_dri.join("card2"), "").unwrap();
        fs::write(dev_dri.join("renderD129"), "").unwrap();

        assert_eq!(
            resolve_amd_container_devices(&sysfs, &dev_dri, 0),
            vec!["/dev/kfd", "/dev/dri/card1", "/dev/dri/renderD128"]
        );
        assert_eq!(
            resolve_amd_container_devices(&sysfs, &dev_dri, 1),
            vec!["/dev/kfd", "/dev/dri/card2", "/dev/dri/renderD129"]
        );
        // Out-of-range AMD index falls back to /dev/dri.
        assert_eq!(
            resolve_amd_container_devices(&sysfs, &dev_dri, 2),
            vec!["/dev/kfd", "/dev/dri"]
        );
        // Missing sysfs directory falls back to /dev/dri.
        assert_eq!(
            resolve_amd_container_devices(&temp.path().join("missing"), &dev_dri, 0),
            vec!["/dev/kfd", "/dev/dri"]
        );

        // Render-only node (no card1 in dev_dri) still maps the render node.
        fs::remove_file(dev_dri.join("card1")).unwrap();
        assert_eq!(
            resolve_amd_container_devices(&sysfs, &dev_dri, 0),
            vec!["/dev/kfd", "/dev/dri/renderD128"]
        );
        // Missing render node falls back to /dev/dri.
        fs::remove_file(dev_dri.join("renderD128")).unwrap();
        assert_eq!(
            resolve_amd_container_devices(&sysfs, &dev_dri, 0),
            vec!["/dev/kfd", "/dev/dri"]
        );

        let run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let owner = Owner::for_run(run, Some(goal), Duration::from_secs(600)).unwrap();
        let kfd_file = temp.path().join("kfd");
        fs::write(&kfd_file, "").unwrap();
        let gpu = SlotGpu::amd_from_host(1, &sysfs, &dev_dri, &kfd_file);
        let spec = SlotSpec {
            reservation: None,
            name: container_name(run),
            image: "lina-slot:test".to_owned(),
            memory_mib: 4096,
            cpus: 2.0,
            workdir: PathBuf::from("/work"),
            mounts: Vec::new(),
            env: container_gpu_env(Some(&gpu)),
            secret_env: Vec::new(),
            gpu: Some(gpu),
            user: Some("1000:1000".to_owned()),
            command: vec!["true".to_owned()],
        };
        let (_, _, argv) = spec.to_object_spec().build_args(&owner).unwrap();
        let joined = argv.join(" ");
        assert!(joined.contains("--device /dev/kfd"), "{joined}");
        assert!(joined.contains("--device /dev/dri/card2"), "{joined}");
        assert!(joined.contains("--device /dev/dri/renderD129"), "{joined}");
        assert!(!joined.contains("/dev/dri/card1"), "{joined}");
        assert!(!joined.contains("/dev/dri/renderD128"), "{joined}");
        assert!(!joined.contains("--gpus"), "{joined}");
        // Single mapped renderD node re-indexes to container-local ROCr ordinal 0.
        assert!(joined.contains("-e ROCR_VISIBLE_DEVICES=0"), "{joined}");
        assert!(!joined.contains("ROCR_VISIBLE_DEVICES=1"), "{joined}");
        assert!(joined.contains("-e HIP_VISIBLE_DEVICES=0"), "{joined}");
        assert!(!joined.contains("CUDA_VISIBLE_DEVICES"), "{joined}");

        // Full /dev/dri fallback keeps host vendor-local device_index for ROCR_VISIBLE_DEVICES,
        // and --group-add flags are deduplicated, sorted, and omit root GID 0.
        let fallback_gpu = SlotGpu::amd_with_devices(
            1,
            vec!["/dev/kfd".to_owned(), "/dev/dri".to_owned()],
            vec![109, 44, 0, 109],
        );
        let fallback_spec = SlotSpec {
            env: container_gpu_env(Some(&fallback_gpu)),
            gpu: Some(fallback_gpu),
            ..spec.clone()
        };
        let (_, _, fallback_argv) = fallback_spec.to_object_spec().build_args(&owner).unwrap();
        let fallback_joined = fallback_argv.join(" ");
        assert!(
            fallback_joined.contains("--device /dev/kfd --device /dev/dri"),
            "{fallback_joined}"
        );
        assert!(
            fallback_joined.contains("--group-add 44 --group-add 109"),
            "{fallback_joined}"
        );
        assert!(
            !fallback_joined.contains("--group-add 0"),
            "{fallback_joined}"
        );
        assert!(
            fallback_joined.contains("-e ROCR_VISIBLE_DEVICES=1"),
            "{fallback_joined}"
        );
        assert!(
            fallback_joined.contains("-e HIP_VISIBLE_DEVICES=0"),
            "{fallback_joined}"
        );
        assert!(!fallback_joined.contains("--gpus"), "{fallback_joined}");

        // Empty devices fallback also emits /dev/kfd + /dev/dri and host device_index.
        let empty_gpu = SlotGpu::amd_with_devices(2, Vec::new(), Vec::new());
        let empty_spec = SlotSpec {
            env: container_gpu_env(Some(&empty_gpu)),
            gpu: Some(empty_gpu),
            ..spec
        };
        let (_, _, empty_argv) = empty_spec.to_object_spec().build_args(&owner).unwrap();
        let empty_joined = empty_argv.join(" ");
        assert!(
            empty_joined.contains("--device /dev/kfd --device /dev/dri"),
            "{empty_joined}"
        );
        assert!(
            empty_joined.contains("-e ROCR_VISIBLE_DEVICES=2"),
            "{empty_joined}"
        );
        assert!(
            empty_joined.contains("-e HIP_VISIBLE_DEVICES=0"),
            "{empty_joined}"
        );
        assert!(!empty_joined.contains("--group-add"), "{empty_joined}");

        // Verify resolve_amd_device_groups reads non-root GIDs from existing host nodes.
        let resolved_gids = resolve_amd_device_groups(
            &kfd_file,
            &dev_dri,
            &["/dev/kfd".to_owned(), "/dev/dri".to_owned()],
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let expected_gid = fs::metadata(&kfd_file).unwrap().gid();
            if expected_gid != 0 {
                assert_eq!(resolved_gids, vec![expected_gid]);
            } else {
                assert!(resolved_gids.is_empty());
            }
        }

        assert_eq!(
            SlotGpu::from_vendor(Some(GpuVendor::Nvidia), 2),
            Some(SlotGpu::nvidia(2))
        );
        assert_eq!(SlotGpu::from_vendor(None, 0), Some(SlotGpu::nvidia(0)));
        assert!(matches!(
            SlotGpu::from_vendor(Some(GpuVendor::Amd), 1),
            Some(SlotGpu::Amd {
                device_index: 1,
                ..
            })
        ));
        assert_eq!(SlotGpu::from_vendor(Some(GpuVendor::Apple), 0), None);
    }

    #[test]
    fn slot_spec_canonicalizes_relative_mounts_and_workdir() {
        let run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let owner = Owner::for_run(run, Some(goal), Duration::from_secs(600)).unwrap();
        let rel_task = PathBuf::from("./rel-node/tasks/t1");
        let rel_work = rel_task.join("work");
        let spec = SlotSpec {
            reservation: None,
            name: container_name(run),
            image: "lina-slot:test".to_owned(),
            memory_mib: 4096,
            cpus: 2.0,
            workdir: rel_work,
            mounts: vec![SlotMount {
                source: rel_task.clone(),
                target: rel_task,
                readonly: false,
            }],
            env: Vec::new(),
            secret_env: Vec::new(),
            gpu: None,
            user: None,
            command: vec!["true".to_owned()],
        };
        let (_, _, argv) = spec.to_object_spec().build_args(&owner).unwrap();
        let workdir_idx = argv.iter().position(|a| a == "--workdir").unwrap();
        let workdir_arg = &argv[workdir_idx + 1];
        assert!(
            Path::new(workdir_arg).is_absolute(),
            "workdir must be absolute: {workdir_arg}"
        );
        assert!(
            workdir_arg.ends_with("/rel-node/tasks/t1/work"),
            "unexpected workdir: {workdir_arg}"
        );
        assert!(!workdir_arg.contains("/./"), "{workdir_arg}");

        let mount_idx = argv.iter().position(|a| a == "--mount").unwrap();
        let mount_arg = &argv[mount_idx + 1];
        let mut src = None;
        let mut dst = None;
        for part in mount_arg.split(',') {
            if let Some(v) = part.strip_prefix("source=") {
                src = Some(v);
            } else if let Some(v) = part.strip_prefix("target=") {
                dst = Some(v);
            }
        }
        let src = src.expect("source= present");
        let dst = dst.expect("target= present");
        assert!(
            Path::new(src).is_absolute(),
            "source must be absolute: {src}"
        );
        assert!(
            Path::new(dst).is_absolute(),
            "target must be absolute: {dst}"
        );
        assert!(src.ends_with("/rel-node/tasks/t1"), "{src}");
        assert!(dst.ends_with("/rel-node/tasks/t1"), "{dst}");
        assert!(!src.contains("/./") && !dst.contains("/./"), "{mount_arg}");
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
                reservation: None,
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

    #[test]
    fn sweep_once_ignores_other_nodes_resources_on_shared_runtime() {
        let temp = TestDir::new("slot_shared_runtime");
        let node = temp.path().join("node-a");
        fs::create_dir_all(&node).unwrap();
        let state_dir = temp.path().join("rt_state");
        let log = temp.path().join("rt.log");
        let rt_bin = fake_slot_runtime(temp.path(), &state_dir, &log);
        let runtime = Runtime::new(&rt_bin);

        let now = unix_now();
        let this_node_id = node_id_for_folder(&node);
        let other_node_id = "other-node";
        let own_run = Uuid::new_v4();
        let other_run = Uuid::new_v4();

        // Seed ended objects belonging to this node (container, volume, network).
        fs::write(
            state_dir.join("own-c.container"),
            format!("own-c\t{own_run}\t{}\t{this_node_id}\n", now + 3600),
        )
        .unwrap();
        fs::write(
            state_dir.join("own-v.volume"),
            format!("own-v\t{own_run}\t{}\t{this_node_id}\n", now + 3600),
        )
        .unwrap();
        fs::write(
            state_dir.join("own-n.network"),
            format!("own-n\t{own_run}\t{}\t{this_node_id}\n", now + 3600),
        )
        .unwrap();

        // Seed objects belonging to another node on the same shared runtime.
        fs::write(
            state_dir.join("other-c.container"),
            format!("other-c\t{other_run}\t{}\t{other_node_id}\n", now + 3600),
        )
        .unwrap();
        fs::write(
            state_dir.join("other-v.volume"),
            format!("other-v\t{other_run}\t{}\t{other_node_id}\n", now + 3600),
        )
        .unwrap();
        fs::write(
            state_dir.join("other-n.network"),
            format!("other-n\t{other_run}\t{}\t{other_node_id}\n", now + 3600),
        )
        .unwrap();

        let report = sweep_once(&node, Some(&runtime), &HashSet::new(), now);
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        assert_eq!(report.removed_containers, vec!["own-c".to_owned()]);
        assert_eq!(report.removed_volumes, vec!["own-v".to_owned()]);
        assert_eq!(report.removed_networks, vec!["own-n".to_owned()]);

        // Other node's container, volume, and network must remain untouched.
        assert!(state_dir.join("other-c.container").exists());
        assert!(state_dir.join("other-v.volume").exists());
        assert!(state_dir.join("other-n.network").exists());
        assert!(!state_dir.join("own-c.container").exists());
        assert!(!state_dir.join("own-v.volume").exists());
        assert!(!state_dir.join("own-n.network").exists());

        let log_text = fs::read_to_string(&log).unwrap();
        assert!(
            log_text.contains(&format!("label={NODE_LABEL}={this_node_id}")),
            "runtime discovery must filter by lina.node: {log_text}"
        );
    }

    #[test]
    fn sweep_once_reports_a_runtime_that_cannot_list_its_objects() {
        let temp = TestDir::new("slot_list_failure");
        let node = temp.path().join("node");
        fs::create_dir_all(&node).unwrap();
        let refusing = temp.path().join("refusing-docker");
        write_exec(&refusing, "#!/bin/sh\necho 'daemon is down' >&2\nexit 1\n");

        // One runtime starts and fails, the other cannot be started at all.
        for binary in [refusing, temp.path().join("absent-docker")] {
            let runtime = Runtime::new(&binary);
            let report = sweep_once(&node, Some(&runtime), &HashSet::new(), unix_now());
            assert_eq!(report.total_removed(), 0);
            for kind in ["container", "volume", "network", "image"] {
                assert!(
                    report.errors.iter().any(|e| e.contains(kind)),
                    "{} must report the failed {kind} listing: {:?}",
                    binary.display(),
                    report.errors
                );
            }
        }
    }

    #[test]
    fn a_lasting_listing_failure_is_logged_once_until_it_changes_or_returns() {
        let temp = TestDir::new("slot_list_log");
        let down = temp.path().join("down");
        let bin = temp.path().join("docker");
        write_exec(
            &bin,
            &format!(
                "#!/bin/sh\n[ -f '{0}' ] || exit 0\ncat '{0}' >&2\nexit 1\n",
                down.display()
            ),
        );
        let runtime = Runtime::new(&bin);
        let mut known = Vec::new();
        for (reason, logged) in [
            (Some("stopped"), 4),
            (Some("stopped"), 0),
            (Some("refused"), 4),
            (None, 0),
            (Some("refused"), 4),
        ] {
            match reason {
                Some(text) => fs::write(&down, text).unwrap(),
                None => fs::remove_file(&down).unwrap(),
            }
            let mut report = sweep_once(temp.path(), Some(&runtime), &HashSet::new(), unix_now());
            let failed = if reason.is_some() { 4 } else { 0 };
            assert_eq!(report.errors.len(), failed, "{:?}", report.errors);
            report.errors.push("remove container c: busy".to_owned());
            let lines = report.errors_to_log(&mut known);
            // Any other error is logged every time.
            assert_eq!(lines.len(), logged + 1, "{reason:?}: {lines:?}");
            assert_eq!(lines.last(), report.errors.last());
        }
    }

    /// Names of the container, volume and network that both attempts recorded.
    const SHARED: [(ObjectKind, &str); 3] = [
        (ObjectKind::Container, "custom-c"),
        (ObjectKind::Volume, "custom-v"),
        (ObjectKind::Network, "custom-n"),
    ];

    /// A node whose ledger holds `SHARED` for attempts 1 and 2 of one run, in the given order. The
    /// objects carry the labels of attempt 2. Every listing fails while `down` exists; removals work.
    struct SharedNames {
        temp: TestDir,
        run: Uuid,
        now: i64,
        /// Whether the entries name their runtime. Those from before the ledger did name none.
        named: bool,
    }

    impl SharedNames {
        fn new(order: [i64; 2], named: bool) -> Self {
            let temp = TestDir::new("slot_shared_names");
            let (dir, run, now) = (temp.path(), Uuid::new_v4(), unix_now());
            let state = dir.join("state");
            let inner = fake_slot_runtime(dir, &state, &dir.join("log"));
            write_exec(
                &dir.join("docker"),
                &format!(
                    "#!/bin/sh\ncase \"$*\" in 'ps '*|*' ls '*) [ ! -f '{}' ] || {{ echo 'listing refused' >&2; exit 1; }} ;; esac\nexec '{}' \"$@\"\n",
                    dir.join("down").display(),
                    inner.display()
                ),
            );
            fs::write(dir.join("down"), "").unwrap();
            let shared = Self {
                temp,
                run,
                now,
                named,
            };
            for claim_gen in order {
                for (kind, name) in SHARED {
                    shared.record(kind, name, claim_gen);
                }
            }
            let node = node_id_for_folder(shared.temp.path());
            for (kind, name) in SHARED {
                fs::write(
                    state.join(format!("{name}.{kind}")),
                    format!("{name}\t{run}\t{}\t{node}\t2\n", now + 3600),
                )
                .unwrap();
            }
            shared
        }

        fn ledger(&self) -> Ledger {
            Ledger::in_folder(self.temp.path())
        }

        fn record(&self, kind: ObjectKind, name: &str, claim_gen: i64) {
            let owner = Owner::new(self.run, Some(self.run), self.now + 3600)
                .unwrap()
                .with_node(node_id_for_folder(self.temp.path()))
                .with_claim_generation(claim_gen);
            let ledger = self.ledger();
            if self.named {
                let runtime = self.temp.path().join("docker");
                ledger.record_in_runtime(kind, name, &owner, &runtime)
            } else {
                ledger.record_with_size(kind, name, &owner, 1)
            }
            .unwrap();
        }

        /// Sweeps once and returns the report with the removal commands the runtime got.
        fn sweep(&self, live: Option<i64>) -> (SweepReport, Vec<String>) {
            let log = self.temp.path().join("log");
            let _ = fs::remove_file(&log);
            let report = sweep_once_with_assignments(
                self.temp.path(),
                &OciRuntimes::only(&Runtime::new(self.temp.path().join("docker"))),
                &|run, claim_gen| run == self.run && Some(claim_gen) == live,
                &OsProcessTable,
                self.now,
            );
            let removals = fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .filter(|call| call.split(' ').any(|word| word == "rm"))
                .map(str::to_owned)
                .collect();
            (report, removals)
        }
    }

    #[test]
    fn a_failed_listing_never_removes_names_a_live_attempt_recorded() {
        for (order, named) in [
            ([1, 2], true),
            ([2, 1], true),
            ([1, 2], false),
            ([2, 1], false),
        ] {
            let shared = SharedNames::new(order, named);
            let before = shared.ledger().read_all().unwrap().len();
            // Names only the ended attempt recorded are still cleaned up during the failure.
            for (kind, name) in [
                (ObjectKind::Container, "old-c"),
                (ObjectKind::Volume, "old-v"),
                (ObjectKind::Network, "old-n"),
            ] {
                shared.record(kind, name, 1);
            }
            let (report, removals) = shared.sweep(Some(2));
            assert_eq!(
                removals,
                ["rm -f old-c", "volume rm -f old-v", "network rm old-n"],
                "ledger order {order:?}, runtime named {named}: only names without a live owner may be removed"
            );
            assert_eq!(report.total_removed(), 3);
            assert_eq!(report.errors, report.listing_errors);

            // The stale entries wait: nothing is removed, reported or added as an error again.
            let (report, removals) = shared.sweep(Some(2));
            assert_eq!(removals, [""; 0]);
            assert_eq!(report.total_removed(), 0);
            assert!(report.reports.is_empty(), "{:?}", report.reports);
            assert_eq!(report.errors, report.listing_errors);
            assert_eq!(shared.ledger().read_all().unwrap().len(), before);
        }
    }

    #[test]
    fn names_kept_during_a_failed_listing_are_removed_once_nobody_owns_them() {
        for (order, named) in [
            ([1, 2], true),
            ([2, 1], true),
            ([1, 2], false),
            ([2, 1], false),
        ] {
            let shared = SharedNames::new(order, named);
            let (_, removals) = shared.sweep(Some(2));
            assert_eq!(
                removals, [""; 0],
                "ledger order {order:?}, runtime named {named}: a failed listing must keep the live names"
            );
            fs::remove_file(shared.temp.path().join("down")).unwrap();

            // The listing works again while the attempt still runs.
            let (report, removals) = shared.sweep(Some(2));
            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
            assert_eq!(removals, [""; 0]);

            let (report, removals) = shared.sweep(None);
            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
            assert_eq!(
                removals,
                [
                    "rm -f custom-c",
                    "volume rm -f custom-v",
                    "network rm custom-n"
                ]
            );
            // One sweep retires one entry per name, so the other attempt's entries go in the next.
            shared.sweep(None);
            assert!(shared.ledger().read_all().unwrap().is_empty());
        }
    }

    #[test]
    fn sweep_once_tells_a_vanished_image_from_a_failed_inspect() {
        let run = Uuid::new_v4();
        for (stderr, removed) in [
            ("Error response from daemon: No such image: gone", true),
            ("Error: gone: image not known", true),
            ("Cannot connect to the daemon", false),
        ] {
            let temp = TestDir::new("slot_image_inspect");
            let bin = temp.path().join("docker");
            let row = format!(
                "kept\\t{run}\\t0\\t{}\\t0\\tkept:1,",
                node_id_for_folder(temp.path())
            );
            // Two images are listed; an inspect that names `gone` fails after the row of the other.
            write_exec(
                &bin,
                &format!(
                    "#!/bin/sh\ncase \"$*\" in\n'image ls '*) printf 'gone\\nkept\\n' ;;\n'image inspect '*)\n  printf '{row}\\n'\n  case \"$*\" in *gone*) echo '{stderr}' >&2; exit 1 ;; esac ;;\nesac\n"
                ),
            );
            let runtime = Runtime::new(&bin);
            let report = sweep_once(temp.path(), Some(&runtime), &HashSet::new(), unix_now());
            if removed {
                assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
                assert_eq!(report.removed_images, ["kept:1"]);
            } else {
                assert_eq!(
                    report.errors,
                    [format!("list images: {}: {stderr}", bin.display())]
                );
            }
        }
    }

    #[test]
    fn sweep_once_rechecks_active_runs_before_removing_newly_started_run() {
        use std::sync::{Arc, Mutex};

        let temp = TestDir::new("slot_sweep_race");
        let node = temp.path().join("node");
        fs::create_dir_all(&node).unwrap();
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

        let ended_run = Uuid::new_v4();
        let newly_active_run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let now = unix_now();
        let node_id = node_id_for_folder(&node);

        let ended_owner = Owner::new(ended_run, Some(goal), now + 3600)
            .unwrap()
            .with_node(node_id.clone());
        let new_owner = Owner::new(newly_active_run, Some(goal), now + 3600)
            .unwrap()
            .with_node(node_id);

        let ended_temp = prepare_run_temp(&node, &ended_owner).unwrap();
        let new_temp = prepare_run_temp(&node, &new_owner).unwrap();

        for (run, owner) in [(ended_run, &ended_owner), (newly_active_run, &new_owner)] {
            let spec = SlotSpec {
                reservation: None,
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
            slot.removed.store(true, Ordering::Release);
        }

        // Simulate newly_active_run becoming active after discovery has already seen it, right
        // before removal executes.
        let active = Arc::new(Mutex::new(HashSet::<Uuid>::new()));
        let seen_discovery = Arc::new(AtomicBool::new(false));
        let active_ref = Arc::clone(&active);
        let seen_ref = Arc::clone(&seen_discovery);

        let report = sweep_once_with_active(
            &node,
            Some(&runtime),
            &move |run| {
                let mut set = active_ref.lock().unwrap();
                if run == newly_active_run && !seen_ref.swap(true, Ordering::AcqRel) {
                    // First check (discovery) misses the run, then it registers as active.
                    set.insert(newly_active_run);
                    return false;
                }
                set.contains(&run)
            },
            now,
        );

        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        assert_eq!(report.removed_containers, vec![container_name(ended_run)]);
        assert!(!ended_temp.root.exists());
        assert!(
            new_temp.root.exists(),
            "newly active run temp dir must not be removed"
        );
        assert!(
            state_dir
                .join(format!("{}.container", container_name(newly_active_run)))
                .exists(),
            "newly active run container must not be removed"
        );
        let remaining = Ledger::in_folder(&node).read_all().unwrap();
        assert!(remaining.iter().all(|e| e.owner.run == newly_active_run));
        assert_eq!(remaining.len(), 2);
    }

    #[test]
    fn sweep_once_preserves_active_temp_dir_before_owner_file_is_written() {
        let temp = TestDir::new("slot_sweep_unowned_live");
        let node = temp.path().join("node");
        fs::create_dir_all(&node).unwrap();
        let abs_node = fs::canonicalize(&node).unwrap();
        let run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let now = unix_now();
        let node_id = node_id_for_folder(&abs_node);
        let gen1 = Owner::new(run, Some(goal), now + 3600)
            .unwrap()
            .with_node(node_id.clone())
            .with_claim_generation(1);
        let gen2 = Owner::new(run, Some(goal), now + 3600)
            .unwrap()
            .with_node(node_id)
            .with_claim_generation(2);
        let run_dir = abs_node.join(RUNS_DIR).join(run.to_string());
        let ledger = Ledger::in_folder(&abs_node);
        // Simulate prepare_run_temp right between ledger.record + create_dir_all and owner.json write.
        ledger
            .record(ObjectKind::TempDir, run_dir.to_string_lossy(), &gen1)
            .unwrap();
        fs::create_dir_all(&run_dir).unwrap();

        let report = sweep_once_with_assignments(
            &abs_node,
            &OciRuntimes::default(),
            &|r, g| r == run && g == 1,
            &OsProcessTable,
            now,
        );
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        assert!(
            run_dir.exists(),
            "active gen1 temp dir must survive before owner.json is written"
        );
        assert!(
            report.reports.is_empty(),
            "nothing of the live run was reclaimed: {:?}",
            report.reports
        );
        assert_eq!(ledger.read_all().unwrap().len(), 1);

        // Stale gen1 ledger entry must retire without removing active gen2's unlabelled temp dir.
        ledger
            .record(ObjectKind::TempDir, run_dir.to_string_lossy(), &gen2)
            .unwrap();
        let active_gen2 = |r: Uuid, g: i64| r == run && g == 2;
        let report = sweep_once_with_assignments(
            &abs_node,
            &OciRuntimes::default(),
            &active_gen2,
            &OsProcessTable,
            now,
        );
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        assert!(
            run_dir.exists(),
            "active gen2 temp dir must survive stale gen1 reclaim before owner.json is written"
        );
        let remaining = ledger.read_all().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].owner.claim_generation, 2);
    }

    #[test]
    fn sweep_once_keeps_a_run_dir_created_after_its_ledger_read() {
        let temp = TestDir::new("slot_sweep_mid_create");
        let node = fs::canonicalize(temp.path()).unwrap();
        let ledger = Ledger::in_folder(&node);
        let now = unix_now();
        let owner = |run, claim_generation| {
            Owner::new(run, Some(Uuid::new_v4()), now + 3600)
                .unwrap()
                .with_claim_generation(claim_generation)
        };
        // The live run is new to the node, or follows an ended generation that used the same path.
        for (ended, run) in [(Uuid::new_v4(), Uuid::new_v4()), {
            let run = Uuid::new_v4();
            (run, run)
        }] {
            let dir = |run: Uuid| node.join(RUNS_DIR).join(run.to_string());
            let record = |run, claim_generation| {
                let id = dir(run).to_string_lossy().into_owned();
                ledger
                    .record(ObjectKind::TempDir, id, &owner(run, claim_generation))
                    .unwrap();
            };
            record(ended, 1);
            let created = std::cell::Cell::new(false);
            // The first check comes from an entry the sweep has read. Do there what
            // prepare_run_temp does up to the write of owner.json.
            let is_active = |r: Uuid, claim_generation: i64| {
                if !created.replace(true) {
                    record(run, 2);
                    fs::create_dir_all(dir(run)).unwrap();
                }
                r == run && claim_generation == 2
            };
            let report = sweep_once_with_assignments(
                &node,
                &OciRuntimes::default(),
                &is_active,
                &OsProcessTable,
                now,
            );
            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
            assert!(dir(run).exists(), "the sweep removed a live run's dir");
            let kept = ledger.read_all().unwrap();
            assert!(kept.iter().any(|e| e.owner.run == run));
            assert!(kept.iter().all(|e| e.owner.claim_generation == 2));
        }
    }

    #[test]
    fn sweep_once_keeps_a_run_dir_reassigned_at_any_point() {
        let temp = TestDir::new("slot_sweep_reassigned");
        crate::owner::tests::reassign_at_every_check(temp.path(), |node, is_active| {
            let active = |run, claim_generation| is_active(run, claim_generation);
            let report = sweep_once_with_assignments(
                node,
                &OciRuntimes::default(),
                &active,
                &OsProcessTable,
                unix_now(),
            );
            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        });
    }

    #[test]
    fn sweep_once_removes_a_run_dir_that_a_process_locks() {
        let temp = TestDir::new("slot_sweep_held");
        crate::owner::tests::sweep_a_folder_a_process_locks(temp.path(), |node| {
            sweep_once_with_assignments(
                node,
                &OciRuntimes::default(),
                &|_, _| false,
                &OsProcessTable,
                unix_now(),
            )
            .errors
        });
    }

    #[test]
    fn sweep_once_keeps_reused_volume_labelled_for_ended_attempt() {
        for (order, named) in [
            ([1, 2], true),
            ([2, 1], true),
            ([1, 2], false),
            ([2, 1], false),
        ] {
            let temp = TestDir::new("slot_reused_volume");
            let (dir, run, now) = (temp.path(), Uuid::new_v4(), unix_now());
            let state = dir.join("state");
            let log = dir.join("log");
            let docker = fake_slot_runtime(dir, &state, &log);
            let node_id = node_id_for_folder(dir);
            let ledger = Ledger::in_folder(dir);
            for claim_gen in order {
                let owner = Owner::new(run, Some(run), now + 3600)
                    .unwrap()
                    .with_node(node_id.clone())
                    .with_claim_generation(claim_gen);
                if named {
                    ledger
                        .record_in_runtime(ObjectKind::Volume, "work", &owner, &docker)
                        .unwrap();
                } else {
                    ledger
                        .record_with_size(ObjectKind::Volume, "work", &owner, 1)
                        .unwrap();
                }
            }
            // The reused volume keeps attempt 1's labels while listing succeeds.
            fs::write(
                state.join("work.volume"),
                format!("work\t{run}\t{}\t{node_id}\t1\n", now + 3600),
            )
            .unwrap();

            let sweep = |live: Option<i64>| {
                let _ = fs::remove_file(&log);
                let report = sweep_once_with_assignments(
                    dir,
                    &OciRuntimes::only(&Runtime::new(&docker)),
                    &|r, g| r == run && Some(g) == live,
                    &OsProcessTable,
                    now,
                );
                let removals: Vec<String> = fs::read_to_string(&log)
                    .unwrap_or_default()
                    .lines()
                    .filter(|call| call.split(' ').any(|word| word == "rm"))
                    .map(str::to_owned)
                    .collect();
                (report, removals)
            };

            let (report, removals) = sweep(Some(2));
            assert!(
                report.errors.is_empty(),
                "order {order:?}, named {named}: {:?}",
                report.errors
            );
            assert!(
                removals.is_empty(),
                "order {order:?}, named {named}: sweep removed reused volume: {removals:?}"
            );
            assert!(
                state.join("work.volume").exists(),
                "order {order:?}, named {named}: volume state missing"
            );
            assert_eq!(report.total_removed(), 0);
            assert!(report.reports.is_empty(), "{:?}", report.reports);

            let (report, removals) = sweep(None);
            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
            assert_eq!(removals, ["volume rm -f work"]);
            assert!(!state.join("work.volume").exists());

            // One sweep retires one entry per name, so the other attempt's entry goes in the next.
            sweep(None);
            assert!(ledger.read_all().unwrap().is_empty());
        }
    }

    struct SignalGate {
        ready: fs::File,
        go: fs::File,
        released: bool,
    }

    impl SignalGate {
        fn new(dir: &Path) -> (Self, PathBuf, PathBuf) {
            let ready_path = dir.join("ready.fifo");
            let go_path = dir.join("go.fifo");
            for path in [&ready_path, &go_path] {
                assert!(Command::new("mkfifo").arg(path).status().unwrap().success());
            }
            let open = |path: &Path| {
                fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(path)
                    .unwrap()
            };
            (
                Self {
                    ready: open(&ready_path),
                    go: open(&go_path),
                    released: false,
                },
                ready_path,
                go_path,
            )
        }

        fn wait_ready(&mut self) {
            use std::io::Read as _;
            use std::os::fd::AsRawFd as _;

            let mut pfd = libc::pollfd {
                fd: self.ready.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: pfd references a valid open fd held by self.ready for the call duration.
            let ready = unsafe { libc::poll(&mut pfd, 1, 10_000) };
            assert!(
                ready > 0 && (pfd.revents & libc::POLLIN) != 0,
                "timed out waiting for sweep signal (poll={ready}, revents={})",
                pfd.revents
            );
            let mut buf = [0u8; 6];
            self.ready.read_exact(&mut buf).unwrap();
            assert_eq!(&buf, b"ready\n");
        }

        fn release(&mut self) {
            use std::io::Write as _;

            if !self.released {
                self.released = true;
                let _ = self.go.write_all(b"go\n");
            }
        }
    }

    impl Drop for SignalGate {
        fn drop(&mut self) {
            self.release();
        }
    }

    fn signaling_docker(
        dir: &Path,
        state: &Path,
        log: &Path,
        ready: &Path,
        go: &Path,
        down: Option<&Path>,
    ) -> PathBuf {
        let inner = fake_slot_runtime(dir, state, log);
        let once = dir.join("signaled");
        let docker = dir.join("docker");
        let fail_clause = down.map_or_else(String::new, |p| {
            format!(
                "case \"$*\" in 'ps '*|*' ls '*) [ ! -f '{}' ] || {{ echo 'listing refused' >&2; exit 1; }} ;; esac\n",
                p.display()
            )
        });
        write_exec(
            &docker,
            &format!(
                "#!/bin/sh\ncase \"$*\" in\n  'image ls '*)\n    if [ ! -f '{}' ]; then\n      : > '{}'\n      printf 'ready\\n' > '{}'\n      IFS= read -r _ < '{}'\n    fi\n    ;;\nesac\n{fail_clause}exec '{}' \"$@\"\n",
                once.display(),
                once.display(),
                ready.display(),
                go.display(),
                inner.display()
            ),
        );
        docker
    }

    fn removals_from_log(log: &Path) -> Vec<String> {
        fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|call| call.split(' ').any(|word| word == "rm"))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn sweep_once_keeps_names_recorded_after_first_look_when_listing_fails() {
        for named in [true, false] {
            let temp = TestDir::new("slot_race_fail");
            let (dir, run, now) = (temp.path(), Uuid::new_v4(), unix_now());
            let state = dir.join("state");
            let log = dir.join("log");
            let down = dir.join("down");
            fs::write(&down, "").unwrap();
            let (mut gate, ready, go) = SignalGate::new(dir);
            let docker = signaling_docker(dir, &state, &log, &ready, &go, Some(&down));
            let node_id = node_id_for_folder(dir);
            let ledger = Ledger::in_folder(dir);
            let record = |kind, name, claim_gen| {
                let owner = Owner::new(run, Some(run), now + 3600)
                    .unwrap()
                    .with_node(node_id.clone())
                    .with_claim_generation(claim_gen);
                if named {
                    ledger.record_in_runtime(kind, name, &owner, &docker)
                } else {
                    ledger.record_with_size(kind, name, &owner, 1)
                }
                .unwrap();
            };
            for (kind, name) in SHARED {
                record(kind, name, 1);
            }

            let report = std::thread::scope(|scope| {
                let writer = scope.spawn(|| {
                    gate.wait_ready();
                    for (kind, name) in SHARED {
                        record(kind, name, 2);
                        fs::write(
                            state.join(format!("{name}.{kind}")),
                            format!("{name}\t{run}\t{}\t{node_id}\t2\n", now + 3600),
                        )
                        .unwrap();
                    }
                    gate.release();
                });
                let report = sweep_once_with_assignments(
                    dir,
                    &OciRuntimes::only(&Runtime::new(&docker)),
                    &|r, g| r == run && g == 2,
                    &OsProcessTable,
                    now,
                );
                writer.join().unwrap();
                report
            });

            assert_eq!(
                removals_from_log(&log),
                [""; 0],
                "named {named}: sweep removed objects recorded after first ledger read"
            );
            assert_eq!(report.total_removed(), 0);
            assert_eq!(report.errors, report.listing_errors);
            for (kind, name) in SHARED {
                assert!(
                    state.join(format!("{name}.{kind}")).exists(),
                    "named {named}: missing {name}.{kind}"
                );
            }

            fs::remove_file(&down).unwrap();
            let _ = fs::remove_file(&log);
            let report = sweep_once_with_assignments(
                dir,
                &OciRuntimes::only(&Runtime::new(&docker)),
                &|_, _| false,
                &OsProcessTable,
                now,
            );
            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
            assert_eq!(
                removals_from_log(&log),
                [
                    "rm -f custom-c",
                    "volume rm -f custom-v",
                    "network rm custom-n"
                ]
            );
            sweep_once_with_assignments(
                dir,
                &OciRuntimes::only(&Runtime::new(&docker)),
                &|_, _| false,
                &OsProcessTable,
                now,
            );
            assert!(ledger.read_all().unwrap().is_empty());
        }
    }

    #[test]
    fn sweep_once_keeps_names_recorded_after_first_look_when_listing_misses_them() {
        for named in [true, false] {
            let temp = TestDir::new("slot_race_miss");
            let (dir, run, now) = (temp.path(), Uuid::new_v4(), unix_now());
            let state = dir.join("state");
            let log = dir.join("log");
            let (mut gate, ready, go) = SignalGate::new(dir);
            let docker = signaling_docker(dir, &state, &log, &ready, &go, None);
            let node_id = node_id_for_folder(dir);
            let ledger = Ledger::in_folder(dir);
            let record = |kind, name, claim_gen| {
                let owner = Owner::new(run, Some(run), now + 3600)
                    .unwrap()
                    .with_node(node_id.clone())
                    .with_claim_generation(claim_gen);
                if named {
                    ledger.record_in_runtime(kind, name, &owner, &docker)
                } else {
                    ledger.record_with_size(kind, name, &owner, 1)
                }
                .unwrap();
            };
            for (kind, name) in SHARED {
                record(kind, name, 1);
            }

            let report = std::thread::scope(|scope| {
                let writer = scope.spawn(|| {
                    gate.wait_ready();
                    for (kind, name) in SHARED {
                        record(kind, name, 2);
                        fs::write(
                            state.join(format!("{name}.{kind}")),
                            format!("{name}\t{run}\t{}\t{node_id}\t2\n", now + 3600),
                        )
                        .unwrap();
                    }
                    gate.release();
                });
                let report = sweep_once_with_assignments(
                    dir,
                    &OciRuntimes::only(&Runtime::new(&docker)),
                    &|r, g| r == run && g == 2,
                    &OsProcessTable,
                    now,
                );
                writer.join().unwrap();
                report
            });

            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
            assert_eq!(
                removals_from_log(&log),
                [""; 0],
                "named {named}: sweep removed objects recorded after listing missed them"
            );
            assert_eq!(report.total_removed(), 0);
            for (kind, name) in SHARED {
                assert!(
                    state.join(format!("{name}.{kind}")).exists(),
                    "named {named}: missing {name}.{kind}"
                );
            }

            let _ = fs::remove_file(&log);
            let report = sweep_once_with_assignments(
                dir,
                &OciRuntimes::only(&Runtime::new(&docker)),
                &|_, _| false,
                &OsProcessTable,
                now,
            );
            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
            assert_eq!(
                removals_from_log(&log),
                [
                    "rm -f custom-c",
                    "volume rm -f custom-v",
                    "network rm custom-n"
                ]
            );
            sweep_once_with_assignments(
                dir,
                &OciRuntimes::only(&Runtime::new(&docker)),
                &|_, _| false,
                &OsProcessTable,
                now,
            );
            assert!(ledger.read_all().unwrap().is_empty());
        }
    }

    #[test]
    fn sweep_once_keeps_objects_when_second_ledger_look_fails() {
        use std::io::Write as _;

        let temp = TestDir::new("slot_race_ledger_err");
        let (dir, run, now) = (temp.path(), Uuid::new_v4(), unix_now());
        let state = dir.join("state");
        let log = dir.join("log");
        let (mut gate, ready, go) = SignalGate::new(dir);
        let docker = signaling_docker(dir, &state, &log, &ready, &go, None);
        let node_id = node_id_for_folder(dir);
        let ledger = Ledger::in_folder(dir);
        let owner = Owner::new(run, Some(run), now + 3600)
            .unwrap()
            .with_node(node_id.clone())
            .with_claim_generation(1);
        for (kind, name) in SHARED {
            ledger
                .record_in_runtime(kind, name, &owner, &docker)
                .unwrap();
            fs::write(
                state.join(format!("{name}.{kind}")),
                format!("{name}\t{run}\t{}\t{node_id}\t1\n", now + 3600),
            )
            .unwrap();
        }

        let report = std::thread::scope(|scope| {
            let corrupter = scope.spawn(|| {
                gate.wait_ready();
                let mut f = fs::OpenOptions::new()
                    .append(true)
                    .open(ledger.path())
                    .unwrap();
                f.write_all(b"not valid json\n").unwrap();
                gate.release();
            });
            let report = sweep_once_with_assignments(
                dir,
                &OciRuntimes::only(&Runtime::new(&docker)),
                &|_, _| false,
                &OsProcessTable,
                now,
            );
            corrupter.join().unwrap();
            report
        });

        assert_eq!(removals_from_log(&log), [""; 0]);
        assert_eq!(report.total_removed(), 0);
        for (kind, name) in SHARED {
            assert!(state.join(format!("{name}.{kind}")).exists());
            assert!(
                report.remaining_ids.iter().any(|id| id == name),
                "{name} missing from remaining_ids: {:?}",
                report.remaining_ids
            );
        }
        assert!(
            !report.errors.is_empty(),
            "expected ledger check errors in report"
        );
    }
}
