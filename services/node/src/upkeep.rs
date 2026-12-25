//! Coding-tool upkeep (version, vendor updates, confined/unconfined/GPU proofs) and node probes
//! (GPUs, permissions).

use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

use lina_core::goals::contract::activity::privacy;
use lina_core::goals::contract::node_tools::{
    Brief, Kind, Mode, Proof as Check, SHELL, Tool, UPDATE, VERSION,
};
use lina_core::nodes::{Failure, FailureKind, Gpu, GpuVendor, Grants};
use lina_core::wire::frame::VERSION as PROTOCOL;
use lina_core::wire::pump::{HELLO_LIMIT, isolate};
use rustix::process::Signal;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time;
use uuid::Uuid;

use crate::drive::{agent_env, child_group, held_command, kill_group};
use crate::protocol::Failing;
use crate::slot::SlotGpu;

const UPDATE_LIMIT: Duration = Duration::from_secs(10 * 60);
const VERSION_LIMIT: Duration = Duration::from_secs(30);
/// The longest `--version` output taken as a version. Provisional: far above any real one, far below the core's limit
/// for a poll, which carries it.
const VERSION_MAX: usize = 64 * 1024;
const PROOF_LIMIT: Duration = Duration::from_secs(5 * 60);
const PROBE_LIMIT: Duration = Duration::from_secs(10);
const DRIVER: &str = "/Applications/LINA Helper.app/Contents/Helpers/cua-driver";

enum TimedErr {
    Io(io::Error),
    Timeout,
}

async fn run_timed(
    mut cmd: Command,
    limit: Duration,
    capture_stderr: bool,
) -> Result<Output, TimedErr> {
    let stderr = if capture_stderr {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .kill_on_drop(true);
    let child = cmd.spawn().map_err(TimedErr::Io)?;
    match time::timeout(limit, child.wait_with_output()).await {
        Ok(res) => res.map_err(TimedErr::Io),
        Err(_) => Err(TimedErr::Timeout),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbedGpu {
    pub gpu: Gpu,
    pub device_index: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssignedGpu {
    pub index: u32,
    pub device_index: u32,
    pub vendor: Option<GpuVendor>,
}

impl AssignedGpu {
    pub fn env_vars(self) -> Vec<(&'static str, String)> {
        let device = self.device_index.to_string();
        match self.vendor {
            Some(GpuVendor::Amd) => vec![
                ("ROCR_VISIBLE_DEVICES", device),
                // ROCR filters first and renumbers the single exposed GPU to index 0 for HIP.
                ("HIP_VISIBLE_DEVICES", "0".to_owned()),
            ],
            Some(GpuVendor::Apple) => Vec::new(),
            Some(GpuVendor::Nvidia) | None => vec![
                ("CUDA_DEVICE_ORDER", "PCI_BUS_ID".to_owned()),
                ("CUDA_VISIBLE_DEVICES", device),
            ],
        }
    }

    pub fn container_slot_gpu(self) -> Option<SlotGpu> {
        SlotGpu::from_vendor(self.vendor, self.device_index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RawGpu {
    device_index: u32,
    memory: Option<u64>,
    vendor: GpuVendor,
}

pub async fn read_gpus(offered: Option<&[u32]>, memory: u64) -> Vec<ProbedGpu> {
    let found = if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        vec![RawGpu {
            device_index: 0,
            memory: Some(memory),
            vendor: GpuVendor::Apple,
        }]
    } else if cfg!(target_os = "linux") {
        probe_linux_gpus(
            Command::new("nvidia-smi"),
            Command::new("amd-smi"),
            Command::new("rocm-smi"),
            Path::new("/sys/class/drm"),
            PROBE_LIMIT,
        )
        .await
    } else {
        Vec::new()
    };
    keep_gpus(found, offered)
}

async fn probe_linux_gpus(
    nvidia_cmd: Command,
    amd_smi_cmd: Command,
    rocm_smi_cmd: Command,
    drm_root: &Path,
    limit: Duration,
) -> Vec<RawGpu> {
    let mut found = ask_nvidia_gpus(nvidia_cmd, limit).await;
    let amd = match ask_amd_smi_gpus(amd_smi_cmd, limit).await {
        Some(gpus) => gpus,
        None => match ask_rocm_smi_gpus(rocm_smi_cmd, limit).await {
            Some(gpus) => gpus,
            None => read_drm_amd_gpus(drm_root),
        },
    };
    found.extend(amd);
    found
}

fn keep_gpus(found: Vec<RawGpu>, offered: Option<&[u32]>) -> Vec<ProbedGpu> {
    let mut devices = HashSet::new();
    let mut next_free = 0u64;
    let mut first_vendor: Option<GpuVendor> = None;
    found
        .into_iter()
        .filter(|raw| devices.insert((raw.vendor, raw.device_index)))
        .filter_map(|raw| {
            let primary = *first_vendor.get_or_insert(raw.vendor);
            let index = if raw.vendor == primary {
                raw.device_index
            } else {
                u32::try_from(next_free).ok()?
            };
            next_free = next_free.max(u64::from(index) + 1);
            if offered.is_some_and(|o| !o.contains(&index)) {
                return None;
            }
            let Some(memory) = raw.memory else {
                eprintln!("lina-node: GPU {index} is left out: its memory could not be read");
                return None;
            };
            Some(ProbedGpu {
                gpu: Gpu {
                    index,
                    memory,
                    vendor: Some(raw.vendor),
                },
                device_index: raw.device_index,
            })
        })
        .collect()
}

async fn ask_nvidia_gpus(mut cmd: Command, limit: Duration) -> Vec<RawGpu> {
    cmd.args([
        "--query-gpu=index,memory.total",
        "--format=csv,noheader,nounits",
    ]);
    match run_timed(cmd, limit, false).await {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let (i, m) = l.split_once(',')?;
                Some(RawGpu {
                    device_index: i.trim().parse().ok()?,
                    memory: m.trim().parse().ok(),
                    vendor: GpuVendor::Nvidia,
                })
            })
            .collect(),
        Err(TimedErr::Io(e)) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(TimedErr::Io(e)) => {
            eprintln!("lina-node: no NVIDIA GPU is read: nvidia-smi failed: {e}");
            Vec::new()
        }
        Err(TimedErr::Timeout) => {
            eprintln!("lina-node: no NVIDIA GPU is read: nvidia-smi did not answer in {limit:?}");
            Vec::new()
        }
    }
}

async fn ask_amd_smi_gpus(mut cmd: Command, limit: Duration) -> Option<Vec<RawGpu>> {
    cmd.args(["static", "--vram", "--json"]);
    match run_timed(cmd, limit, false).await {
        Ok(out) => parse_amd_smi_json(&out.stdout),
        Err(TimedErr::Io(e)) if e.kind() == ErrorKind::NotFound => None,
        Err(TimedErr::Io(e)) => {
            eprintln!("lina-node: no AMD GPU is read: amd-smi failed: {e}");
            None
        }
        Err(TimedErr::Timeout) => {
            eprintln!("lina-node: no AMD GPU is read: amd-smi did not answer in {limit:?}");
            None
        }
    }
}

async fn ask_rocm_smi_gpus(mut cmd: Command, limit: Duration) -> Option<Vec<RawGpu>> {
    cmd.args(["--showmeminfo", "vram", "--json"]);
    match run_timed(cmd, limit, false).await {
        Ok(out) => parse_rocm_smi_json(&out.stdout),
        Err(TimedErr::Io(e)) if e.kind() == ErrorKind::NotFound => None,
        Err(TimedErr::Io(e)) => {
            eprintln!("lina-node: no AMD GPU is read: rocm-smi failed: {e}");
            None
        }
        Err(TimedErr::Timeout) => {
            eprintln!("lina-node: no AMD GPU is read: rocm-smi did not answer in {limit:?}");
            None
        }
    }
}

fn parse_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn parse_u32(v: &Value) -> Option<u32> {
    parse_u64(v).and_then(|n| u32::try_from(n).ok())
}

fn memory_mib_from_size(size: &Value) -> Option<u64> {
    if let Some(obj) = size.as_object() {
        let val = parse_u64(obj.get("value")?)?;
        let unit = obj
            .get("unit")
            .and_then(Value::as_str)
            .unwrap_or("MB")
            .trim()
            .to_ascii_uppercase();
        return match unit.as_str() {
            "B" => Some(val / (1024 * 1024)),
            "KB" | "KIB" => Some(val / 1024),
            "MB" | "MIB" => Some(val),
            "GB" | "GIB" => Some(val.saturating_mul(1024)),
            _ => None,
        };
    }
    parse_u64(size)
}

fn parse_amd_smi_json(stdout: &[u8]) -> Option<Vec<RawGpu>> {
    let val = serde_json::from_slice::<Value>(stdout).ok()?;
    let entries = val
        .as_array()
        .or_else(|| val.get("gpu_data").and_then(Value::as_array))?;
    let mut gpus: Vec<RawGpu> = entries
        .iter()
        .filter_map(|entry| {
            let device_index = entry.get("gpu").and_then(parse_u32)?;
            let memory = entry
                .get("vram")
                .and_then(|v| v.get("size"))
                .and_then(memory_mib_from_size);
            Some(RawGpu {
                device_index,
                memory,
                vendor: GpuVendor::Amd,
            })
        })
        .collect();
    gpus.sort_by_key(|g| g.device_index);
    Some(gpus)
}

fn parse_rocm_smi_json(stdout: &[u8]) -> Option<Vec<RawGpu>> {
    let start = stdout.iter().position(|&b| b == b'{')?;
    let Value::Object(map) = serde_json::from_slice::<Value>(&stdout[start..]).ok()? else {
        return None;
    };
    let mut gpus: Vec<RawGpu> = map
        .iter()
        .filter_map(|(key, val)| {
            let device_index = key.strip_prefix("card")?.parse::<u32>().ok()?;
            let memory = val
                .get("VRAM Total Memory (B)")
                .and_then(parse_u64)
                .map(|b| b / (1024 * 1024))
                .or_else(|| {
                    val.get("VRAM Total Memory (MiB)")
                        .or_else(|| val.get("VRAM Total Memory (MB)"))
                        .and_then(parse_u64)
                });
            Some(RawGpu {
                device_index,
                memory,
                vendor: GpuVendor::Amd,
            })
        })
        .collect();
    gpus.sort_by_key(|g| g.device_index);
    Some(gpus)
}

fn read_drm_amd_gpus(drm_root: &Path) -> Vec<RawGpu> {
    let Ok(entries) = fs::read_dir(drm_root) else {
        return Vec::new();
    };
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
    cards
        .into_iter()
        .filter(|(_, path)| {
            fs::read_to_string(path.join("device/vendor"))
                .is_ok_and(|v| v.trim().eq_ignore_ascii_case("0x1002"))
        })
        .enumerate()
        .map(|(idx, (_, path))| {
            let memory = fs::read_to_string(path.join("device/mem_info_vram_total"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(|bytes| bytes / (1024 * 1024));
            RawGpu {
                device_index: u32::try_from(idx).unwrap_or(u32::MAX),
                memory,
                vendor: GpuVendor::Amd,
            }
        })
        .collect()
}

pub async fn read_grants() -> Grants {
    if !cfg!(target_os = "macos") || !Path::new(DRIVER).is_file() {
        return Grants::default();
    }
    ask_grants(Command::new(DRIVER), PROBE_LIMIT).await
}

async fn ask_grants(mut cmd: Command, limit: Duration) -> Grants {
    // Not `permissions status`: with no daemon to ask, that opens the person's own CuaDriver.app.
    cmd.args(["call", "check_permissions", r#"{"prompt":false}"#])
        .env_clear();
    for var in ["HOME", "USER"] {
        if let Some(val) = env::var_os(var) {
            cmd.env(var, val);
        }
    }
    cmd.env("PATH", "/usr/bin:/bin")
        .env(
            "TMPDIR",
            env::var_os("TMPDIR").unwrap_or_else(|| OsString::from("/tmp")),
        )
        .env("CUA_DRIVER_RS_TELEMETRY_ENABLED", "0")
        .env("CUA_DRIVER_CLI_TELEMETRY_CHILD", "1")
        .env("CUA_DRIVER_RS_UPDATE_CHECK", "false")
        .env("CUA_DRIVER_HOST_BUNDLE_ID", "app.lina-os.helper");
    let Ok(out) = run_timed(cmd, limit, false).await else {
        return Grants::default();
    };
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&out.stdout) else {
        return Grants::default();
    };
    // Any other attribution reports the grants of whichever app started that daemon.
    let attribution = obj.get("source").and_then(|s| s.get("attribution"));
    if attribution.is_some_and(|a| a != "driver-daemon") {
        return Grants::default();
    }
    let answer = |k| obj.get(k).and_then(Value::as_bool);
    Grants {
        screen_recording: answer("screen_recording"),
        accessibility: answer("accessibility"),
        browser: None,
    }
}

#[derive(Clone, Copy)]
pub struct Every {
    pub update: Duration,
    pub retry: Duration,
}

#[derive(Clone)]
pub struct Proof {
    version: String,
    at: Instant,
    failed: Option<Failure>,
    gone: bool,
    mode: Mode,
}

pub enum Note {
    Proving,
    Waiting(String),
    Checked(Option<Proof>),
}

pub struct Kept {
    pub tool: &'static Tool,
    pub binary: PathBuf,
    pub gpu: Option<AssignedGpu>,
    proof: Option<Proof>,
    /// Node start counts as updated so the first vendor update runs one period later.
    updated: Instant,
    checking: bool,
    proving: bool,
    waiting: Option<String>,
    unfit: bool,
}

impl Kept {
    pub fn new(tool: &'static Tool, binary: PathBuf) -> Self {
        Self {
            tool,
            binary,
            gpu: None,
            proof: None,
            updated: Instant::now(),
            checking: false,
            proving: false,
            waiting: None,
            unfit: false,
        }
    }

    pub fn mode(&self) -> Option<Mode> {
        (!self.proving).then(|| self.passed()).flatten()
    }

    pub(crate) fn passed(&self) -> Option<Mode> {
        let proof = self.proof.as_ref()?;
        // A pass at an older version does not count while the new version's proof waits for a GPU.
        let stale = self.waiting.as_ref().is_some_and(|v| *v != proof.version);
        (!self.unfit && !stale && proof.failed.is_none() && !proof.gone).then_some(proof.mode)
    }

    pub fn failing(&self) -> Option<Failing> {
        if self.unfit {
            return None;
        }
        Some(Failing {
            tool: self.tool.name,
            failure: self.proof.as_ref()?.failed.clone()?,
        })
    }

    pub fn apply(&mut self, note: Note) {
        if matches!(note, Note::Proving) {
            self.proving = true;
            return;
        }
        (self.checking, self.proving, self.gpu) = (false, false, None);
        match note {
            Note::Waiting(v) => self.waiting = Some(v),
            Note::Checked(proof) => {
                self.waiting = None;
                if proof.is_some() {
                    self.proof = proof;
                }
            }
            Note::Proving => unreachable!(),
        }
    }
}

pub struct Gpus<'a> {
    pub offered: &'a [ProbedGpu],
    pub free: Vec<u32>,
}

pub fn round(
    tools: &mut [Kept],
    busy: &[&str],
    mut gpus: Gpus<'_>,
    folder: &Path,
    every: Every,
    unconfined: bool,
    notes: &UnboundedSender<(usize, Note)>,
) {
    for (index, kept) in tools.iter_mut().enumerate() {
        let need_mem = kept.tool.needs.gpu_memory;
        let need_vendor = kept.tool.needs.gpu_vendor;
        let needs_gpu = need_mem.is_some() || need_vendor.is_some();
        let fits = |g: &Gpu| {
            need_mem.is_none_or(|m| g.memory >= m)
                && need_vendor.is_none_or(|v| g.vendor == Some(v))
        };
        kept.unfit = needs_gpu && gpus.offered.iter().all(|p| !fits(&p.gpu));
        if kept.unfit || kept.checking {
            continue;
        }
        let update = kept.updated.elapsed() >= every.update && !busy.contains(&kept.tool.name);
        if update {
            kept.updated = Instant::now();
            kept.proving = true;
        }
        // Updaters need no GPU; only a waiting proof claims one.
        kept.gpu = (needs_gpu && kept.waiting.is_some() && !update)
            .then(|| {
                let picked = gpus
                    .offered
                    .iter()
                    .filter(|p| fits(&p.gpu) && gpus.free.contains(&p.gpu.index))
                    .min_by_key(|p| (p.gpu.memory, p.gpu.index))?;
                gpus.free.retain(|&f| f != picked.gpu.index);
                Some(AssignedGpu {
                    index: picked.gpu.index,
                    device_index: picked.device_index,
                    vendor: picked.gpu.vendor,
                })
            })
            .flatten();
        kept.checking = true;
        // An engine can still be writing its private home after its node was killed.
        // Give both --version and the handshake a new root on every check.
        let scratch = matches!(kept.tool.proof, Some(Check::Handshake))
            .then(|| folder.join(format!("engine-check-{}", Uuid::new_v4())));
        let job = Job {
            tool: kept.tool,
            binary: kept.binary.clone(),
            proof: kept.proof.clone(),
            update,
            every,
            unconfined,
            gpu: kept.gpu,
            folder: scratch
                .as_deref()
                .unwrap_or(folder)
                .join(format!("proof-{}", kept.tool.name)),
        };
        let notes = notes.clone();
        tokio::spawn(async move {
            check(index, job, notes).await;
            if let Some(dir) = scratch
                && let Err(e) = fs::remove_dir_all(&dir)
                && e.kind() != ErrorKind::NotFound
            {
                eprintln!("lina-node: removing {}: {e}", dir.display());
            }
        });
    }
}

struct Job {
    tool: &'static Tool,
    binary: PathBuf,
    proof: Option<Proof>,
    update: bool,
    every: Every,
    unconfined: bool,
    gpu: Option<AssignedGpu>,
    folder: PathBuf,
}

/// `output` is all the tool printed: it is masked whole and then cut.
fn fail(kind: FailureKind, exit_code: Option<i32>, output: impl AsRef<str>) -> Failure {
    Failure {
        kind,
        exit_code,
        tail: tail(output.as_ref()),
    }
}

async fn check(index: usize, job: Job, notes: UnboundedSender<(usize, Note)>) {
    let name = job.tool.name;
    if job.update
        && job.tool.pin.is_none()
        && job.tool.kind != Kind::Engine
        && job.tool.name != SHELL
    {
        update(name, &job.binary).await;
    }
    let due = |ver: &str| {
        job.proof.as_ref().is_none_or(|p| {
            let age = if p.failed.is_none() && !p.gone {
                job.every.update
            } else {
                job.every.retry
            };
            p.version != ver || p.at.elapsed() >= age
        })
    };
    let found = match version(job.tool, &job.binary, private_home(&job).as_deref()).await {
        // Only a node that enabled an agent keeps it (lina#1824), so its absence is a fault to show, not silence.
        Err(None) if job.tool.pin.is_some() => {
            Err(Some(fail(FailureKind::NoStart, None, "not installed")))
        }
        found => found,
    };
    let proof = match found.and_then(|ver| at_pin(job.tool, ver)) {
        Err(f)
            if job
                .proof
                .as_ref()
                .is_some_and(|p| p.failed == f && p.gone == f.is_none()) =>
        {
            None
        }
        Err(failure) => {
            match &failure {
                None => eprintln!("lina-node: {name} is not on this machine"),
                Some(f) => eprintln!("lina-node: {name} failed: {f:?}"),
            }
            Some(Proof {
                version: String::new(),
                at: Instant::now(),
                gone: failure.is_none(),
                failed: failure,
                mode: Mode::Confined,
            })
        }
        Ok(ver) if !due(&ver) => None,
        Ok(ver)
            if (job.tool.needs.gpu_memory.is_some() || job.tool.needs.gpu_vendor.is_some())
                && job.gpu.is_none() =>
        {
            let _ = notes.send((index, Note::Waiting(ver)));
            return;
        }
        Ok(ver) => {
            let _ = notes.send((index, Note::Proving));
            let passed = prove(&job).await;
            match &passed {
                Ok(Mode::Confined) => eprintln!("lina-node: {name} {ver} proven"),
                Ok(Mode::Unconfined) => {
                    eprintln!("lina-node: {name} {ver} proven without its sandbox")
                }
                Err(f) => eprintln!("lina-node: {name} {ver} failed: {f:?}"),
            }
            Some(Proof {
                version: ver,
                at: Instant::now(),
                mode: *passed.as_ref().unwrap_or(&Mode::Confined),
                failed: passed.err(),
                gone: false,
            })
        }
    };
    let _ = notes.send((index, Note::Checked(proof)));
}

/// A pinned tool at any other version fails as a failed version check does, naming both (lina#1823).
fn at_pin(tool: &Tool, ver: String) -> Result<String, Option<Failure>> {
    match tool.off_pin(Some(&ver)) {
        Some(why) => Err(Some(fail(FailureKind::Version, None, why))),
        None => Ok(ver),
    }
}

fn private_home(job: &Job) -> Option<PathBuf> {
    // The engine and every external agent keep their state out of the machine user's home.
    (matches!(job.tool.proof, Some(Check::Handshake)) || job.tool.kind == Kind::Agent)
        .then(|| job.folder.join("home"))
}

async fn run_command(cmd: Command, limit: Duration) -> Result<Output, Failure> {
    match run_timed(cmd, limit, true).await {
        Ok(out) => Ok(out),
        Err(TimedErr::Io(e)) => Err(fail(FailureKind::NoStart, None, e.to_string())),
        Err(TimedErr::Timeout) => Err(fail(FailureKind::Timeout, None, "")),
    }
}

/// The end of `text`, which is masked whole before.
fn tail(text: &str) -> String {
    privacy::masked_end(text.trim(), false, Failure::TAIL_MAX)
}

fn combined(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

async fn update(name: &str, binary: &Path) {
    let mut cmd = Command::new(binary);
    cmd.arg(UPDATE);
    match run_command(cmd, UPDATE_LIMIT).await {
        Ok(out) if out.status.success() => {
            eprintln!("lina-node: {name} updated: {}", tail(&combined(&out)))
        }
        Ok(out) => eprintln!(
            "lina-node: {name} update ended with {}: {}",
            out.status,
            tail(&combined(&out))
        ),
        Err(f) => eprintln!("lina-node: {name} update: {f:?}"),
    }
}

/// `home` is the private home of a tool that must not see the machine user's own: the engine and every external agent.
pub(crate) async fn version(
    tool: &Tool,
    binary: &Path,
    home: Option<&Path>,
) -> Result<String, Option<Failure>> {
    if !binary.exists() {
        return Err(None);
    }
    let mut cmd = Command::new(binary);
    if tool.name == SHELL {
        cmd.args(["-c", "printf 'posix-sh\\n'"]);
        return read_version(cmd).await;
    }
    if let Some(home) = home {
        private_dir(home).map_err(|e| Some(fail(FailureKind::NoStart, None, e.to_string())))?;
        if tool.kind == Kind::Agent {
            agent_env(&mut cmd, home);
        } else {
            isolate(&mut cmd, home);
        }
    }
    cmd.arg(VERSION);
    read_version(cmd).await
}

/// Makes the home of a program that runs as this user: no one else may put files into it, whatever the node's umask.
pub(crate) fn private_dir(home: &Path) -> io::Result<()> {
    fs::create_dir_all(home)?;
    fs::set_permissions(home, fs::Permissions::from_mode(0o700))
}

/// The version line `cmd` prints.
pub(crate) async fn read_version(cmd: Command) -> Result<String, Option<Failure>> {
    let out = run_command(cmd, VERSION_LIMIT).await.map_err(Some)?;
    // 127 (Linux) or 126 (macOS bash exec) means a stale shim whose underlying binary is gone.
    if matches!(out.status.code(), Some(126 | 127)) {
        return Err(None);
    }
    if !out.status.success() {
        return Err(Some(fail(
            FailureKind::Version,
            out.status.code(),
            combined(&out),
        )));
    }
    if out.stdout.len() > VERSION_MAX {
        let why = format!("printed {} bytes as its version", out.stdout.len());
        return Err(Some(fail(FailureKind::Version, None, why)));
    }
    // Every reader of the line may report it to the core.
    let line = String::from_utf8_lossy(&out.stdout);
    Ok(privacy::masked_end(line.trim(), false, VERSION_MAX))
}

async fn prove(job: &Job) -> Result<Mode, Failure> {
    let missed = match attempt(job, Mode::Confined).await {
        Ok(()) => return Ok(Mode::Confined),
        Err(m) => m,
    };
    let Some(refused) = job
        .tool
        .unconfined
        .as_ref()
        .and_then(|u| missed.1.lines().find(|l| l.contains(u.refused)))
    else {
        return Err(missed.0);
    };
    if !job.unconfined {
        return Err(fail(
            FailureKind::Sandbox,
            missed.0.exit_code,
            refused.trim(),
        ));
    }
    attempt(job, Mode::Unconfined)
        .await
        .map(|()| Mode::Unconfined)
        .map_err(|m| m.0)
}

async fn attempt(job: &Job, mode: Mode) -> Result<(), (Failure, String)> {
    if matches!(job.tool.proof, Some(Check::Handshake)) {
        return handshake(job).await.map_err(|f| (f, String::new()));
    }
    // The version check before this is an agent's whole proof (lina#1826).
    if matches!(job.tool.proof, Some(Check::Version)) {
        return Ok(());
    }
    let token = Uuid::new_v4().to_string();
    let brief = match &job.tool.proof {
        Some(Check::Run { brief, .. }) => (*brief).to_owned(),
        _ => format!(
            "# LINA proves this tool works. Run the one shell command below in this folder, \
             exactly as written, then stop.\nprintf '%s\\n' {token} > proof.txt\n"
        ),
    };
    let ended = proof_run(job, mode, &brief).await.map_err(|e| {
        (
            fail(FailureKind::NoStart, None, e.to_string()),
            String::new(),
        )
    })?;
    let passed = match &job.tool.proof {
        Some(Check::Run { file, .. }) => {
            ended.is_some_and(|s| s.success())
                && fs::metadata(job.folder.join(file)).is_ok_and(|f| f.is_file() && f.len() > 0)
        }
        _ => fs::read_to_string(job.folder.join("proof.txt")).is_ok_and(|t| t.trim() == token),
    };
    if passed {
        let _ = fs::remove_dir_all(&job.folder);
        return Ok(());
    }
    let raw = fs::read(job.folder.join("output.log")).unwrap_or_default();
    let output = privacy::masked(&String::from_utf8_lossy(&raw));
    let kind = if ended.is_some() {
        FailureKind::NoToken
    } else {
        FailureKind::Timeout
    };
    Err((fail(kind, ended.and_then(|s| s.code()), &output), output))
}

async fn handshake(job: &Job) -> Result<(), Failure> {
    if !cfg!(target_os = "macos") && !lina_core::wire::landlock::available() {
        return Err(fail(FailureKind::Sandbox, None, "Landlock is unavailable"));
    }
    if cfg!(target_os = "macos") && !Path::new("/usr/bin/sandbox-exec").is_file() {
        return Err(fail(
            FailureKind::Sandbox,
            None,
            "sandbox-exec is unavailable",
        ));
    }
    let no_start = |e: io::Error| fail(FailureKind::NoStart, None, e.to_string());
    let (folder, home) = (&job.folder, job.folder.join("home"));
    if folder.exists() {
        fs::remove_dir_all(folder).map_err(no_start)?;
    }
    fs::create_dir_all(&home).map_err(no_start)?;
    let folder = &fs::canonicalize(folder).map_err(no_start)?;
    let log = File::create(folder.join("output.log")).map_err(no_start)?;
    let mut cmd = held_command(&job.binary, job.tool, Mode::Confined, &[folder], None, &[])
        .map_err(no_start)?;
    isolate(&mut cmd, &home);
    cmd.args(job.tool.args(Mode::Confined, "", false))
        .current_dir(folder)
        .process_group(0)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log);
    let mut child = cmd.spawn().map_err(no_start)?;
    let group = child_group(&child);
    let stdin = child.stdin.take();
    let mut frames = BufReader::new(child.stdout.take().expect("stdout is piped"));
    let outcome: Result<(), Failure> = async {
        let mut line = String::new();
        match time::timeout(HELLO_LIMIT, frames.read_line(&mut line)).await {
            Err(_) => return Err(fail(FailureKind::Timeout, None, "no hello frame")),
            Ok(Err(e)) => return Err(no_start(e)),
            Ok(Ok(_)) => {}
        }
        hello(&line)?;
        drop(stdin);
        match time::timeout(PROOF_LIMIT, child.wait()).await {
            Err(_) => Err(fail(
                FailureKind::Timeout,
                None,
                "did not end when its input closed",
            )),
            Ok(Err(e)) => Err(no_start(e)),
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => Err(fail(
                FailureKind::NoToken,
                status.code(),
                "ended with an error after hello",
            )),
        }
    }
    .await;
    kill_group(group, Signal::KILL);
    let _ = child.wait().await;
    match outcome {
        Ok(()) => {
            let _ = fs::remove_dir_all(folder);
            Ok(())
        }
        Err(mut failure) => {
            let raw = fs::read(folder.join("output.log")).unwrap_or_default();
            let log = String::from_utf8_lossy(&raw);
            failure.tail = tail(&format!("{} {}", failure.tail, log.trim()));
            Err(failure)
        }
    }
}

fn hello(line: &str) -> Result<(), Failure> {
    let said = line.trim();
    let frame: Value = serde_json::from_str(said).map_err(|_| {
        fail(
            FailureKind::NoToken,
            None,
            format!("not a hello frame: {said}"),
        )
    })?;
    match (frame["type"].as_str(), frame["version"].as_u64()) {
        (Some("hello"), Some(v)) if v == u64::from(PROTOCOL) => Ok(()),
        (Some("hello"), v) => Err(fail(
            FailureKind::NoToken,
            None,
            format!("hello at protocol version {v:?}, the core speaks {PROTOCOL}"),
        )),
        _ => Err(fail(
            FailureKind::NoToken,
            None,
            format!("not a hello frame: {said}"),
        )),
    }
}

async fn proof_run(job: &Job, mode: Mode, brief: &str) -> io::Result<Option<ExitStatus>> {
    let folder = &job.folder;
    if folder.exists() {
        fs::remove_dir_all(folder)?;
    }
    fs::create_dir_all(folder)?;
    let folder = &fs::canonicalize(folder)?;
    let stdin = match job.tool.brief {
        Brief::Stdin => {
            fs::write(folder.join("brief.md"), brief)?;
            Stdio::from(File::open(folder.join("brief.md"))?)
        }
        Brief::After(_) => Stdio::null(),
    };
    let output = File::create(folder.join("output.log"))?;
    let mut cmd = held_command(&job.binary, job.tool, mode, &[folder], None, &[])?;
    if let Some(home) = private_home(job) {
        fs::create_dir_all(&home)?;
        agent_env(&mut cmd, &home);
    }
    cmd.args(job.tool.args(mode, brief, false))
        .current_dir(folder)
        .process_group(0)
        .kill_on_drop(true)
        .stdin(stdin)
        .stdout(output.try_clone()?)
        .stderr(output);
    if let Some(gpu) = job.gpu {
        cmd.envs(gpu.env_vars());
    }
    let mut child = cmd.spawn()?;
    let group = child_group(&child);
    let ended = time::timeout(PROOF_LIMIT, child.wait()).await;
    kill_group(group, Signal::KILL);
    match ended {
        Ok(status) => Ok(Some(status?)),
        Err(_) => {
            let _ = child.wait().await;
            Ok(None)
        }
    }
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use serde_json::json;

    use lina_core::goals::contract::node_tools::ENGINE;

    use super::*;
    use crate::test_support::{TempDir, stand_in_cmd};
    use lina_core::nodes::Permissions;

    const FIRST: ProbedGpu = ProbedGpu {
        gpu: Gpu { index: 0, memory: 24564, vendor: Some(GpuVendor::Nvidia) },
        device_index: 0,
    };
    const THIRD: ProbedGpu = ProbedGpu {
        gpu: Gpu { index: 2, memory: 49140, vendor: Some(GpuVendor::Nvidia) },
        device_index: 2,
    };

    #[tokio::test]
    async fn gpus_and_permissions_probes_handle_valid_invalid_missing_and_timeouts() {
        let temp = TempDir::new("probes");
        let found = ask_nvidia_gpus(stand_in_cmd(temp.path(), "smi", "printf '0, 24564\\n1, [N/A]\\n2, 49140\\n'\n"), Duration::from_secs(2)).await;
        assert_eq!(keep_gpus(found.clone(), None), [FIRST, THIRD]);
        assert_eq!(keep_gpus(found.clone(), Some(&[1, 2, 5])), [THIRD]);
        assert_eq!(keep_gpus(found, Some(&[])), []);
        assert_eq!(ask_nvidia_gpus(stand_in_cmd(temp.path(), "smi-sleep", "exec sleep 30\n"), Duration::from_millis(200)).await, []);
        assert_eq!(ask_nvidia_gpus(Command::new(temp.path().join("missing")), Duration::from_secs(2)).await, []);

        let one = "printf '%s' '{\"accessibility\": true, \"screen_recording\": false, \"screen_recording_capturable\": true}'\n";
        let both = "printf '%s' '{\"accessibility\": true, \"screen_recording\": true}'\nexit 1\n";
        let neither = "printf '%s' '{\"accessibility\": false}'\n";
        // Answers only the command that asks a running daemon and never opens an app.
        let own = "[ \"$1 $2\" = 'call check_permissions' ] && printf '%s' '{\"accessibility\": true, \"source\": {\"attribution\": \"driver-daemon\"}}'\n";
        let other_app = "printf '%s' '{\"accessibility\": true, \"screen_recording\": true, \"source\": {\"attribution\": \"host\"}}'\n";
        for (name, body, limit, expected, grants) in [
            ("one", one, Duration::from_secs(2), json!(["accessibility"]), json!({"screen_recording": false, "accessibility": true})),
            ("both", both, Duration::from_secs(2), json!(["screen_recording", "accessibility"]), json!({"screen_recording": true, "accessibility": true})),
            ("neither", neither, Duration::from_secs(2), json!([]), json!({"accessibility": false})),
            ("own", own, Duration::from_secs(2), json!(["accessibility"]), json!({"accessibility": true})),
            ("other_app", other_app, Duration::from_secs(2), json!([]), json!({})),
            ("garbage", "printf '%s' 'nope'\n", Duration::from_secs(2), json!([]), json!({})),
            ("asleep", "exec sleep 30\n", Duration::from_millis(200), json!([]), json!({})),
        ] {
            let got = ask_grants(stand_in_cmd(temp.path(), name, body), limit).await;
            assert_eq!(serde_json::to_value(got).unwrap(), grants, "{name}");
            assert_eq!(serde_json::to_value(got.held()).unwrap(), expected, "{name}");
        }
        let missing = ask_grants(Command::new(temp.path().join("missing-driver")), Duration::from_secs(2)).await;
        assert_eq!(serde_json::to_value(missing).unwrap(), json!({}));
        assert_eq!(missing.held(), Permissions::default());
        if !cfg!(target_os = "macos") {
            assert_eq!(read_grants().await, Grants::default());
        }
    }

    #[tokio::test]
    async fn repeated_device_rows_do_not_shift_the_selected_gpu_to_another_card() {
        let temp = TempDir::new("gpu-duplicates");
        let found = probe_linux_gpus(
            stand_in_cmd(temp.path(), "nv", "printf '0, 24000\\n0, 24000\\n'"),
            stand_in_cmd(temp.path(), "amd", r#"printf '%s' '[{"gpu":0,"vram":{"size":16000}},{"gpu":0,"vram":{"size":16000}},{"gpu":1,"vram":{"size":32000}}]'"#),
            Command::new(temp.path().join("no-rocm")),
            &temp.path().join("no-drm"),
            Duration::from_secs(2),
        ).await;
        let selected = keep_gpus(found.clone(), Some(&[1]));
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].gpu.vendor, Some(GpuVendor::Amd));
        assert_eq!(selected[0].device_index, 0);
        let all = keep_gpus(found, None);
        assert_eq!(all.len(), 3);
        assert_eq!((all[2].gpu.index, all[2].device_index), (2, 1));
    }

    #[tokio::test]
    async fn linux_gpu_probe_supports_nvidia_only_amd_only_fallbacks_and_mixed_vendor() {
        let temp = TempDir::new("gpu-vendors");
        let missing = |name: &str| Command::new(temp.path().join(name));
        let empty_drm = temp.path().join("no-drm");
        let limit = Duration::from_secs(2);

        // AMD-only via amd-smi (gpu_data object with MB and GB units)
        let amd_smi_body = "printf '%s' '{\"gpu_data\":[{\"gpu\":0,\"vram\":{\"size\":{\"value\":16384,\"unit\":\"MB\"}}},{\"gpu\":1,\"vram\":{\"size\":{\"value\":24,\"unit\":\"GB\"}}},{\"gpu\":2,\"vram\":{\"size\":{\"value\":\"N/A\",\"unit\":\"MB\"}}}]}'\n";
        let amd_only = probe_linux_gpus(
            missing("no-nvidia"),
            stand_in_cmd(temp.path(), "amd-smi-1", amd_smi_body),
            missing("no-rocm"),
            &empty_drm,
            limit,
        ).await;
        assert_eq!(
            keep_gpus(amd_only, None),
            [
                ProbedGpu { gpu: Gpu { index: 0, memory: 16384, vendor: Some(GpuVendor::Amd) }, device_index: 0 },
                ProbedGpu { gpu: Gpu { index: 1, memory: 24576, vendor: Some(GpuVendor::Amd) }, device_index: 1 },
            ]
        );

        // AMD-only fallback to rocm-smi when amd-smi is absent
        let rocm_body = "printf '%s' '{\"card0\":{\"VRAM Total Memory (B)\":\"17179869184\"},\"card1\":{\"VRAM Total Memory (B)\":\"34359738368\"}}'\n";
        let rocm_only = probe_linux_gpus(
            missing("no-nvidia"),
            missing("no-amd-smi"),
            stand_in_cmd(temp.path(), "rocm-smi-1", rocm_body),
            &empty_drm,
            limit,
        ).await;
        assert_eq!(
            keep_gpus(rocm_only, None),
            [
                ProbedGpu { gpu: Gpu { index: 0, memory: 16384, vendor: Some(GpuVendor::Amd) }, device_index: 0 },
                ProbedGpu { gpu: Gpu { index: 1, memory: 32768, vendor: Some(GpuVendor::Amd) }, device_index: 1 },
            ]
        );

        // AMD-only fallback to /sys/class/drm when neither amd-smi nor rocm-smi is present
        let drm = temp.path().join("drm");
        fs::create_dir_all(drm.join("card0/device")).unwrap();
        fs::write(drm.join("card0/device/vendor"), "0x8086\n").unwrap();
        fs::create_dir_all(drm.join("card1/device")).unwrap();
        fs::write(drm.join("card1/device/vendor"), "0x1002\n").unwrap();
        fs::write(drm.join("card1/device/mem_info_vram_total"), "17179869184\n").unwrap();
        fs::create_dir_all(drm.join("card2/device")).unwrap();
        fs::write(drm.join("card2/device/vendor"), "0x1002\n").unwrap();
        fs::write(drm.join("card2/device/mem_info_vram_total"), "25769803776\n").unwrap();
        let drm_only = probe_linux_gpus(
            missing("no-nvidia"),
            missing("no-amd-smi"),
            missing("no-rocm-smi"),
            &drm,
            limit,
        ).await;
        assert_eq!(
            keep_gpus(drm_only, None),
            [
                ProbedGpu { gpu: Gpu { index: 0, memory: 16384, vendor: Some(GpuVendor::Amd) }, device_index: 0 },
                ProbedGpu { gpu: Gpu { index: 1, memory: 24576, vendor: Some(GpuVendor::Amd) }, device_index: 1 },
            ]
        );

        // Mixed-vendor host: NVIDIA index 0 + AMD index 0 and 1 get unique node indices while preserving vendor-local device_index
        let nv_cmd = stand_in_cmd(temp.path(), "nv-mixed", "printf '0, 24564\\n'\n");
        let amd_cmd = stand_in_cmd(temp.path(), "amd-mixed", "printf '%s' '[{\"gpu\":0,\"vram\":{\"size\":{\"value\":16384,\"unit\":\"MB\"}}},{\"gpu\":1,\"vram\":{\"size\":{\"value\":32768,\"unit\":\"MB\"}}}]'\n");
        let mixed = probe_linux_gpus(nv_cmd, amd_cmd, missing("no-rocm"), &empty_drm, limit).await;
        let kept = keep_gpus(mixed, None);
        assert_eq!(
            kept,
            [
                ProbedGpu { gpu: Gpu { index: 0, memory: 24564, vendor: Some(GpuVendor::Nvidia) }, device_index: 0 },
                ProbedGpu { gpu: Gpu { index: 1, memory: 16384, vendor: Some(GpuVendor::Amd) }, device_index: 0 },
                ProbedGpu { gpu: Gpu { index: 2, memory: 32768, vendor: Some(GpuVendor::Amd) }, device_index: 1 },
            ]
        );
        assert_eq!(
            AssignedGpu { index: 0, device_index: 0, vendor: Some(GpuVendor::Nvidia) }.env_vars(),
            vec![("CUDA_DEVICE_ORDER", "PCI_BUS_ID".to_owned()), ("CUDA_VISIBLE_DEVICES", "0".to_owned())]
        );
        assert_eq!(
            AssignedGpu { index: 1, device_index: 0, vendor: Some(GpuVendor::Amd) }.env_vars(),
            vec![("ROCR_VISIBLE_DEVICES", "0".to_owned()), ("HIP_VISIBLE_DEVICES", "0".to_owned())]
        );
        assert_eq!(
            AssignedGpu { index: 2, device_index: 1, vendor: Some(GpuVendor::Amd) }.env_vars(),
            vec![("ROCR_VISIBLE_DEVICES", "1".to_owned()), ("HIP_VISIBLE_DEVICES", "0".to_owned())]
        );
        assert_eq!(
            AssignedGpu { index: 0, device_index: 0, vendor: Some(GpuVendor::Apple) }.env_vars(),
            Vec::<(&'static str, String)>::new()
        );
        assert_eq!(
            AssignedGpu { index: 0, device_index: 1, vendor: Some(GpuVendor::Nvidia) }.container_slot_gpu(),
            Some(SlotGpu::nvidia(1))
        );
        let amd_slot = AssignedGpu {
            index: 2,
            device_index: 1,
            vendor: Some(GpuVendor::Amd),
        }
        .container_slot_gpu();
        match amd_slot {
            Some(SlotGpu::Amd {
                device_index,
                devices,
                ..
            }) => {
                assert_eq!(device_index, 1);
                assert_eq!(devices.first().map(String::as_str), Some("/dev/kfd"));
                assert!(
                    devices.iter().any(|d| d == "/dev/dri" || d.starts_with("/dev/dri/")),
                    "{devices:?}"
                );
            }
            other => panic!("expected AMD SlotGpu, got {other:?}"),
        }
        assert_eq!(
            AssignedGpu { index: 0, device_index: 0, vendor: Some(GpuVendor::Apple) }.container_slot_gpu(),
            None
        );
    }

    // lina#2036: the core cannot take a poll that carries more, and the run would go back to the queue again and again.
    #[tokio::test]
    async fn an_output_too_long_for_a_version_is_no_version() {
        let temp = TempDir::new("long_version");
        for (bytes, taken) in [(VERSION_MAX, true), (VERSION_MAX + 1, false)] {
            let body = format!("head -c {bytes} /dev/zero | tr '\\0' x\n");
            let read = read_version(stand_in_cmd(temp.path(), "long", &body)).await;
            match read {
                Ok(line) => assert!(taken && line.len() == bytes, "{bytes}"),
                Err(why) => assert!(
                    !taken && why.is_some_and(|f| f.kind == FailureKind::Version),
                    "{bytes}"
                ),
            }
        }
    }

    #[tokio::test]
    async fn shell_version_and_proof_run_work_in_isolated_folder() {
        let temp = TempDir::new("shell_proof");
        let tool = lina_core::goals::contract::node_tools::TOOLS
            .iter()
            .find(|t| t.name == SHELL)
            .expect("shell tool registered");
        assert_eq!(
            version(tool, Path::new("/bin/sh"), None).await,
            Ok("posix-sh".to_owned())
        );
        assert_eq!(version(tool, &temp.path().join("missing-sh"), None).await, Err(None));
        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            return;
        }
        let job = Job {
            tool,
            binary: PathBuf::from("/bin/sh"),
            proof: None,
            update: false,
            every: Every {
                update: Duration::from_secs(60),
                retry: Duration::from_secs(60),
            },
            unconfined: false,
            gpu: None,
            folder: temp.path().join("proof-shell"),
        };
        assert_eq!(prove(&job).await, Ok(Mode::Confined));
    }

    #[tokio::test]
    async fn the_version_line_sent_with_a_runs_start_is_masked() {
        let temp = TempDir::new("masked_version");
        let tool = lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == "claude").unwrap();
        let path = temp.path().join("tool");
        let token = format!("ghp_{}", "aB3d".repeat(9));
        for (said, sent) in [
            ("2.1.4 (Claude Code)".to_owned(), "2.1.4 (Claude Code)".to_owned()),
            (format!("2.1.4 {token}"), "2.1.4 «redacted:ghp_…»".to_owned()),
            ("2.1.4\n-----BEGIN PRIVATE KEY-----\nQk9sQk9s".to_owned(), "2.1.4\n[REDACTED PRIVATE KEY]\n[REDACTED PRIVATE KEY]".to_owned()),
        ] {
            fs::write(&path, format!("#!/bin/sh\necho '{said}'\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(version(tool, &path, None).await, Ok(sent));
        }
        // A pin that the mask changed would refuse its tool at every start.
        for pin in lina_core::goals::contract::node_tools::TOOLS.iter().filter_map(|t| t.pin) {
            assert_eq!(privacy::masked_end(pin, false, VERSION_MAX), pin);
        }
    }

    #[tokio::test]
    async fn a_failure_reports_the_masked_end_of_what_the_tool_printed() {
        let temp = TempDir::new("masked_failure");
        let tool = |name: &str| lina_core::goals::contract::node_tools::TOOLS.iter().find(|t| t.name == name).unwrap();
        let program = |name: &str, body: String| {
            let path = temp.path().join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let token = format!("ghp_{}", "aB3d".repeat(9));
        let rest = "z".repeat(Failure::TAIL_MAX - 20);
        let prints = format!("echo 'signing in with {token} {rest}'");
        let masked = |failure: &Failure| {
            assert!(!failure.tail.contains(&token[token.len() - 8..]), "{failure:?}");
            assert!(failure.tail.len() <= Failure::TAIL_MAX && failure.tail.contains(&rest), "{failure:?}");
        };

        let old = program("old", format!("{prints}\nexit 3"));
        let failure = version(tool("claude"), &old, None).await.unwrap_err().unwrap();
        assert_eq!((failure.kind, failure.exit_code), (FailureKind::Version, Some(3)));
        masked(&failure);
        let plain = program("plain", "echo 'error: 12 crates need rust 1.90, found 1.89'\nexit 3".into());
        let failure = version(tool("claude"), &plain, None).await.unwrap_err().unwrap();
        assert_eq!(failure.tail, "error: 12 crates need rust 1.90, found 1.89");

        if cfg!(target_os = "linux") && !lina_core::wire::landlock::available() {
            return;
        }
        for name in ["codex", ENGINE] {
            let job = Job {
                tool: tool(name),
                binary: program(&format!("fails-{name}"), prints.clone()),
                proof: None,
                update: false,
                every: Every { update: Duration::from_secs(60), retry: Duration::from_secs(60) },
                unconfined: false,
                gpu: None,
                folder: temp.path().join(format!("proof-{name}")),
            };
            let failure = prove(&job).await.unwrap_err();
            assert_eq!(failure.kind, FailureKind::NoToken, "{failure:?}");
            masked(&failure);
        }
    }
}
