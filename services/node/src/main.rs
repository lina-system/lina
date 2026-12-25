//! `lina-node`: polls the core, drives runs in task folders, renews leases, and reports outcomes.

#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

mod activity;
mod answers;
mod browser;
mod build_cache;
mod capacity;
mod check;
mod device_sign_in;
mod disk;
mod drive;
mod fetch;
mod folder;
mod forge_check;
mod journals;
pub mod mac_slot;
mod machine_checks;
mod measure;
mod outbound;
mod outbox;
pub mod owner;
mod pressure;
mod preview;
mod probe;
pub mod protocol;
pub mod reclaim;
mod runtimes;
mod seal;
mod secrets;
mod sign_in;
pub mod skills;
pub mod slot;
mod state;
mod upkeep;
mod warm;

use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File, TryLockError};
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use lina_core::goals::contract::browser::Closing;
use lina_core::goals::contract::node_tools::{self, Mode};
use lina_core::nodes::{Allocation, Facts, Gpu, Grants, Os, Permissions as HostPermissions};
use rustix::io::Errno;
use rustix::process::{self, Pid};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use uuid::Uuid;

use capacity::Host;
use disk::Full;
use drive::Limits;
use fetch::FetchError;
use lina_core::goals::contract::sizing::capacity::{Live, Pressure};
use protocol::{CallError, Core, Failing, Given, Held, Noted, Probe};
use upkeep::{AssignedGpu, Every, Kept, Note, ProbedGpu};

const USAGE: &str = "\
usage: lina-node --version
       lina-node join <core url> <code> [--room <n>] [--gpu <indexes>|none] [--gpu-slots <n>]
                        [--cap <n>] [--host-memory <MiB>] [--host-cpus <n>]
                        [--role-memory <MiB>] [--extra-reserve <MiB>] [--disk-floor <MiB>]
                        [--unsteady] [--slow-link] [--unconfined] [--os-only] [--folder <path>]
                        [--container-image <image>] [--container-runtime <path>]
                        [--slot-memory <MiB>] [--slot-cpus <n>]
                        [--mac-account-slots] [--mac-account-helper <path>]
                        [--mac-account-home-root <path>] [--build-cache <path>] [--agent <name>]...
                        [--warm-root <path>] [--warm-cap <GiB>]
       lina-node run [<folder>] [--push-every <seconds>] [--wall <seconds>]
                        [--update-every <seconds>] [--retry-every <seconds>] [--disk <GiB>]
                        [--os-only] [--container-image <image>] [--container-runtime <path>]
                        [--slot-memory <MiB>] [--slot-cpus <n>]
                        [--mac-account-slots] [--mac-account-helper <path>]
                        [--mac-account-home-root <path>] [--build-cache <path>]
                        [--warm-root <path>] [--warm-cap <GiB>] [--browser-host <main.ts>]
       lina-node fetch [--disk <GiB>] <pointer path | sha256>";

const DEFAULT_LIMITS: Limits = Limits {
    push_every: Duration::from_secs(600),
    wall: Duration::from_secs(12 * 60 * 60),
    disk: 50,
};
const DEFAULT_EVERY: Every = Every {
    update: Duration::from_secs(24 * 60 * 60),
    retry: Duration::from_secs(60 * 60),
};
const DEFAULT_ROOM: u32 = 2;
pub(crate) const PAUSE: Duration = Duration::from_secs(5);
/// How long a sweep may take before the node renews its leases beside it.
const SWEEP_GRACE: Duration = Duration::from_millis(500);
const PROBE_ATTEMPTS: u32 = 3;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("could not read state.json: {0}")]
    Read(#[from] io::Error),
    #[error("state.json is not valid: {0}. Ask the owner to renew the node")]
    State(#[from] serde_json::Error),
    #[error("state.json is missing. If the code was redeemed, ask the owner to renew the node")]
    MissingState,
    #[error("could not save the new token: {0}. Ask the owner to renew the node")]
    Save(io::Error),
    #[error(
        "state.json was installed but its directory could not be synced: {0}. Use lina-node run to restart"
    )]
    Sync(io::Error),
    #[error(transparent)]
    Client(#[from] reqwest::Error),
    #[error("the join failed: {0}")]
    Join(#[from] CallError),
    #[error("there is no home directory; name the folder with --folder")]
    NoHome,
    #[error("could not write state.json: {0}")]
    Write(io::Error),
    #[error("could not move ~/.lina-runner to ~/.lina-node: {0}")]
    Moved(io::Error),
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("could not remove the secrets an earlier run left: {0}")]
    Secrets(io::Error),
    #[error("could not make the folder of the run journals ready: {0}")]
    Journals(io::Error),
}

#[derive(Deserialize, Serialize)]
struct State {
    #[serde(default)]
    warm: warm::Config,
    #[serde(default)]
    capacity: Option<capacity::Policy>,
    core: String,
    token: String,
    room: u32,
    #[serde(default = "yes")]
    steady: bool,
    #[serde(default = "yes")]
    fast_link: bool,
    #[serde(default)]
    unconfined: bool,
    #[serde(default)]
    os_only: bool,
    #[serde(default)]
    gpus: Option<Vec<u32>>,
    #[serde(default = "one")]
    gpu_slots: u32,
    #[serde(default)]
    container: Option<slot::ContainerConfig>,
    #[serde(default)]
    mac_account: Option<mac_slot::MacAccountConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    build_cache: Option<build_cache::BuildCacheConfig>,
    /// The external agents (pinned tool rows) the owner enabled on this node; no other is checked or run here
    /// (lina#1824).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    agents: Vec<String>,
}

fn yes() -> bool {
    true
}
fn one() -> u32 {
    1
}

fn read_facts(slots: u32, gpu_slots: u32, steady: bool, fast_link: bool, os_only: bool) -> Facts {
    // SAFETY: sysconf takes a name and touches no memory of ours.
    let sys = |name| u64::try_from(unsafe { libc::sysconf(name) }).unwrap_or_default();
    Facts {
        os: if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        },
        arch: env::consts::ARCH.to_owned(),
        cpus: u32::try_from(sys(libc::_SC_NPROCESSORS_ONLN)).unwrap_or_default(),
        memory: sys(libc::_SC_PHYS_PAGES) * sys(libc::_SC_PAGESIZE) / (1024 * 1024),
        gpus: Vec::new(),
        permissions: HostPermissions::default(),
        grants: Grants::default(),
        allocation: None,
        unconfined: Vec::new(),
        user_setup: Vec::new(),
        slots,
        gpu_slots,
        steady,
        fast_link,
        hostname: hostname(),
        os_only,
        beside_server: false,
        browser: false,
    }
}

fn hostname() -> String {
    let mut name = [0u8; 256];
    // SAFETY: gethostname writes at most the buffer's length into the buffer we own.
    if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
        return String::new();
    }
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..end]).into_owned()
}

/// Keeps a stopped batch drive's GPU reserved until its process group exits.
struct Batch {
    gpu: u32,
    drive: AbortHandle,
    group: Arc<OnceLock<Pid>>,
}

impl Batch {
    fn running(&self) -> bool {
        !self.drive.is_finished() || group_alive(&self.group)
    }
}

fn group_alive(group: &OnceLock<Pid>) -> bool {
    group
        .get()
        .is_some_and(|&g| process::test_kill_process_group(g) != Err(Errno::SRCH))
}

fn room(facts: &Facts, held: impl Iterator<Item = Option<u32>>) -> u32 {
    held.fold(facts.slots, |free, gpu| {
        free.saturating_sub(gpu.map_or(1, |_| facts.gpu_slots))
    })
}

fn free_gpus(
    offered: &[Gpu],
    held: impl Iterator<Item = u32>,
    batches: &mut Vec<Batch>,
) -> Vec<u32> {
    batches.retain(Batch::running);
    let taken: Vec<u32> = held.chain(batches.iter().map(|b| b.gpu)).collect();
    offered
        .iter()
        .map(|g| g.index)
        .filter(|i| !taken.contains(i))
        .collect()
}

fn resolve_assigned_gpu(probed: &[ProbedGpu], index: u32) -> AssignedGpu {
    probed
        .iter()
        .find(|p| p.gpu.index == index)
        .map(|p| AssignedGpu {
            index: p.gpu.index,
            device_index: p.device_index,
            vendor: p.gpu.vendor,
        })
        .unwrap_or(AssignedGpu {
            index,
            device_index: index,
            vendor: None,
        })
}

struct ReclaimingHold {
    _workspace: Option<Arc<disk::Lease>>,
    charge: Option<capacity::Charge>,
    gpu: Option<u32>,
    /// True for holds restored from unresolved `ledger.jsonl` entries on restart whose original
    /// CPU/memory/GPU allocation is unknown; closes admission until cleanup succeeds.
    blocks_admission: bool,
}

fn seed_reclaiming_holds(folder: &Path) -> HashMap<(Uuid, i64), ReclaimingHold> {
    let mut holds = HashMap::new();
    match owner::Ledger::in_folder(folder).read_all() {
        Ok(entries) => {
            for entry in entries {
                holds
                    .entry((entry.owner.run, entry.owner.claim_generation))
                    .or_insert(ReclaimingHold {
                        _workspace: None,
                        charge: None,
                        gpu: None,
                        blocks_admission: true,
                    });
            }
        }
        Err(err) => {
            eprintln!("lina-node: could not read ledger while restoring reclaiming holds: {err}");
        }
    }
    holds
}

fn has_blocking_reclaim_hold(
    reclaiming_holds: &Mutex<HashMap<(Uuid, i64), ReclaimingHold>>,
) -> bool {
    reclaiming_holds
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .any(|h| h.blocks_admission)
}

struct Holding {
    _workspace: Option<Arc<disk::Lease>>,
    charge: Option<capacity::Charge>,
    claim: Uuid,
    claim_generation: i64,
    stop: Option<oneshot::Sender<()>>,
    accepted: Arc<OnceLock<()>>,
    tool: Option<String>,
    gpu: Option<u32>,
    notes: mpsc::UnboundedSender<Noted>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiskFit {
    Fits,
    Full,
    Busy,
}

struct Runner {
    /// Until when the node takes no run, because a disk was full.
    no_room: Arc<Mutex<Option<std::time::Instant>>>,
    /// When the last poll was sent and the renewal interval it returned.
    last_poll: Option<(std::time::Instant, Duration)>,
    /// True when the last room check found the disk gate held by another operation.
    gate_busy: bool,
    check: Option<forge_check::Active>,
    pressure: pressure::Monitor,
    policy: Option<capacity::Policy>,
    live: Option<Live>,
    warm: Option<warm::Store>,
    building: Option<JoinHandle<()>>,
    folder: PathBuf,
    core: Arc<Core>,
    facts: Facts,
    probed_gpus: Vec<ProbedGpu>,
    offered: Option<Vec<u32>>,
    limits: Limits,
    every: Every,
    unconfined: bool,
    container: Option<slot::ContainerConfig>,
    mac_account: Option<mac_slot::MacAccountConfig>,
    build_cache: Option<build_cache::BuildCacheConfig>,
    /// `main.ts` of the browser host (`services/browser`), on a node that keeps signed-in profiles (lina#168).
    browser_host: Option<PathBuf>,
    /// The profile generations this node closed since the last answered poll.
    closed_profiles: Vec<Closing>,
    active_runs: Arc<Mutex<HashSet<Uuid>>>,
    active_assignments: Arc<Mutex<HashSet<(Uuid, i64)>>>,
    reclaiming_holds: Arc<Mutex<HashMap<(Uuid, i64), ReclaimingHold>>>,
    pending_reclaims: Arc<Mutex<Vec<reclaim::CleanupReport>>>,
    /// Serializes sweeps. Holds the failed listings of the last one, so a lasting failure is logged once.
    sweep_gate: Arc<tokio::sync::Mutex<Vec<String>>>,
    tools: Vec<Kept>,
    held: HashMap<Uuid, Holding>,
    exits: outbox::Exits,
    batches: Vec<Batch>,
    full: bool,
    drives: HashMap<Uuid, JoinHandle<()>>,
    sign_ins: HashMap<Uuid, JoinHandle<()>>,
    reported: mpsc::UnboundedSender<Held>,
    notes: mpsc::UnboundedSender<(usize, Note)>,
}

/// Removes `(run, claim_generation)` from active tracking when the drive task finishes, stops, or panics.
struct ActiveRunGuard {
    run: Uuid,
    claim_generation: i64,
    active_runs: Arc<Mutex<HashSet<Uuid>>>,
    active_assignments: Arc<Mutex<HashSet<(Uuid, i64)>>>,
}

impl Drop for ActiveRunGuard {
    fn drop(&mut self) {
        let mut assignments = self
            .active_assignments
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assignments.remove(&(self.run, self.claim_generation));
        let still_active = assignments.iter().any(|&(r, _)| r == self.run);
        drop(assignments);
        if !still_active {
            self.active_runs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.run);
        }
    }
}

fn merge_cleanup_reports(
    pending: &Mutex<Vec<reclaim::CleanupReport>>,
    incoming: Vec<reclaim::CleanupReport>,
) {
    if incoming.is_empty() {
        return;
    }
    let mut guard = pending.lock().unwrap_or_else(PoisonError::into_inner);
    for report in incoming {
        if let Some(existing) = guard
            .iter_mut()
            .find(|r| r.run_id == report.run_id && r.claim_generation == report.claim_generation)
        {
            *existing = report;
        } else {
            guard.push(report);
        }
    }
}

fn release_confirmed_holds(
    folder: &Path,
    active_assignments: &Mutex<HashSet<(Uuid, i64)>>,
    reclaiming_holds: &Mutex<HashMap<(Uuid, i64), ReclaimingHold>>,
    reports: &[reclaim::CleanupReport],
) {
    let mut unresolved: HashSet<(Uuid, i64)> = reports
        .iter()
        .filter(|r| !r.remaining_ids.is_empty())
        .map(|r| (r.run_id, r.claim_generation))
        .collect();
    // Retain local capacity for any ledger entry that still survives on disk until a sweep clears it.
    if let Ok(entries) = owner::Ledger::in_folder(folder).read_all() {
        for entry in entries {
            unresolved.insert((entry.owner.run, entry.owner.claim_generation));
        }
    } else {
        // If the ledger cannot be read, keep all holds conservatively until the next sweep.
        return;
    }
    let active = active_assignments
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    reclaiming_holds
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|key, _| active.contains(key) || unresolved.contains(key));
}

struct SweepState {
    active_runs: Arc<Mutex<HashSet<Uuid>>>,
    active_assignments: Arc<Mutex<HashSet<(Uuid, i64)>>>,
    reclaiming_holds: Arc<Mutex<HashMap<(Uuid, i64), ReclaimingHold>>>,
    pending_reclaims: Arc<Mutex<Vec<reclaim::CleanupReport>>>,
    sweep_gate: Arc<tokio::sync::Mutex<Vec<String>>>,
}

async fn run_sweep(
    folder: PathBuf,
    container: Option<slot::ContainerConfig>,
    mac_account: Option<mac_slot::MacAccountConfig>,
    state: SweepState,
) {
    let SweepState {
        active_runs,
        active_assignments,
        reclaiming_holds,
        pending_reclaims,
        sweep_gate,
    } = state;
    let mut known_failures = sweep_gate.lock_owned().await;
    let _ = tokio::task::spawn_blocking(move || {
        let is_active_assignment = |run: Uuid, claim_gen: i64| {
            let assignments = active_assignments
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if assignments.contains(&(run, claim_gen)) {
                return true;
            }
            // Legacy entries recorded without claim_generation (0) stay protected while any
            // generation of that run is active only when the node has no assignment entries for it.
            claim_gen == 0
                && !assignments.iter().any(|&(r, _)| r == run)
                && active_runs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(&run)
        };
        let mut all_reports = Vec::new();
        if let Some(container) = container {
            let report = slot::sweep_once_with_assignments(
                &folder,
                &slot::OciRuntimes::on_host(Some(&container)),
                &is_active_assignment,
                &reclaim::OsProcessTable,
                slot::unix_now(),
            );
            for err in report.errors_to_log(&mut known_failures) {
                eprintln!("lina-node: sweep: {err}");
            }
            all_reports.extend(report.reports);
        } else if let Some(mac_account) = mac_account {
            let node_id = owner::node_id_for_folder(&folder);
            let is_active_account = |acct: &str| {
                active_runs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .any(|&r| mac_slot::account_name(&node_id, r) == acct)
            };
            let report = mac_slot::sweep_once_with_assignments(
                &folder,
                &mac_account,
                &is_active_assignment,
                &is_active_account,
                slot::unix_now(),
            );
            for err in report.errors {
                eprintln!("lina-node: mac sweep: {err}");
            }
            all_reports.extend(report.reports);
        } else {
            let report = slot::sweep_once_with_assignments(
                &folder,
                &slot::OciRuntimes::on_host(None),
                &is_active_assignment,
                &reclaim::OsProcessTable,
                slot::unix_now(),
            );
            for err in report.errors_to_log(&mut known_failures) {
                eprintln!("lina-node: host sweep: {err}");
            }
            all_reports.extend(report.reports);
        }
        release_confirmed_holds(
            &folder,
            &active_assignments,
            &reclaiming_holds,
            &all_reports,
        );
        merge_cleanup_reports(&pending_reclaims, all_reports);
    })
    .await;
}

fn try_lock(file: &File) -> io::Result<bool> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

impl Runner {
    /// Whether an unresolved run, or a disk that was full a short time ago, keeps the node from taking another.
    fn takes_no_run(&self) -> bool {
        let no_room = *self.no_room.lock().unwrap_or_else(PoisonError::into_inner);
        no_room.is_some_and(|until| std::time::Instant::now() < until)
            || has_blocking_reclaim_hold(&self.reclaiming_holds)
    }

    fn standing(&self) -> (Vec<&'static str>, Vec<Failing>) {
        (
            self.tools
                .iter()
                .filter(|k| k.mode().is_some())
                .map(|k| k.tool.name)
                .collect(),
            self.tools.iter().filter_map(Kept::failing).collect(),
        )
    }

    fn free_gpus(&mut self) -> Vec<u32> {
        let held: Vec<u32> = self.held.values().filter_map(|h| h.gpu).collect();
        let holds = self
            .reclaiming_holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if holds.values().any(|h| h.blocks_admission) {
            return Vec::new();
        }
        let reclaiming: Vec<u32> = holds.values().filter_map(|h| h.gpu).collect();
        drop(holds);
        let proofs = self.tools.iter().filter_map(|k| k.gpu.map(|g| g.index));
        free_gpus(
            &self.facts.gpus,
            held.into_iter().chain(reclaiming).chain(proofs),
            &mut self.batches,
        )
    }

    async fn fits(&mut self) -> DiskFit {
        let (folder, gib) = (self.folder.clone(), self.limits.disk);
        let swept = tokio::task::spawn_blocking(move || {
            const BY: &str = "disk sweep";
            let Ok(_gate) = disk::Lock::Gate.try_hold(&folder, BY)? else {
                return Ok(None);
            };
            // Take after `gate` to avoid deadlocking with fetch (`downloads` then `gate`).
            let downloads = disk::Lock::Downloads.try_hold(&folder, BY)?;
            disk::sweep(&folder, disk::bytes(gib), 0, downloads.is_ok()).map(Some)
        })
        .await;
        let fit = match swept.map_err(io::Error::other).and_then(|r| r) {
            Ok(Some(true)) => DiskFit::Fits,
            Ok(Some(false)) => DiskFit::Full,
            Ok(None) => return DiskFit::Busy,
            Err(e) => {
                eprintln!("lina-node: could not measure the disk: {e}");
                DiskFit::Full
            }
        };
        if fit == DiskFit::Full && !self.full {
            eprintln!("lina-node: {}", Full(gib));
        }
        self.full = fit == DiskFit::Full;
        fit
    }

    fn sweep_grace(&self) -> Duration {
        let Some((sent, renewal)) = self.last_poll else {
            return SWEEP_GRACE;
        };
        let remaining = renewal.saturating_sub(sent.elapsed());
        SWEEP_GRACE.min(remaining).max(Duration::from_millis(20))
    }

    /// Sweeps. Only polls renew leases, so while a sweep takes long the node goes on polling, without room: what the
    /// sweep frees is not free yet.
    async fn sweep(&mut self) {
        // A task of its own: it holds the gate, and must go on while a poll below is awaited.
        let mut sweep = tokio::spawn(run_sweep(
            self.folder.clone(),
            self.container.clone(),
            self.mac_account.clone(),
            SweepState {
                active_runs: Arc::clone(&self.active_runs),
                active_assignments: Arc::clone(&self.active_assignments),
                reclaiming_holds: Arc::clone(&self.reclaiming_holds),
                pending_reclaims: Arc::clone(&self.pending_reclaims),
                sweep_gate: Arc::clone(&self.sweep_gate),
            },
        ));
        let mut wait = self.sweep_grace();
        while tokio::time::timeout(wait, &mut sweep).await.is_err() {
            if self.held.is_empty() {
                let _ = sweep.await;
                return;
            }
            self.available_room().await;
            // The core places by `live`, not by room, on a node that reports it.
            if let Some(live) = &mut self.live {
                live.avail_cpus = 0.0;
            }
            wait = match self.poll_once(0).await {
                PollStep::Claimed(wait) | PollStep::Idle(wait, _) => wait,
                PollStep::Error => PAUSE,
            };
        }
    }

    fn stash_reclaiming_hold(&self, run: Uuid, holding: Holding) {
        self.reclaiming_holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                (run, holding.claim_generation),
                ReclaimingHold {
                    _workspace: holding._workspace,
                    charge: holding.charge,
                    gpu: holding.gpu,
                    blocks_admission: false,
                },
            );
    }

    async fn poll(&mut self) -> (Duration, Option<Uuid>) {
        self.sweep().await;
        self.facts.grants = upkeep::read_grants().await;
        self.facts.permissions = self.facts.grants.held();
        let names_if = |pred: fn(&Kept) -> bool| -> Vec<String> {
            self.tools
                .iter()
                .filter(|k| pred(k))
                .map(|k| k.tool.name.to_owned())
                .collect()
        };
        self.facts.unconfined = names_if(|k| k.passed() == Some(Mode::Unconfined));
        self.facts.user_setup = names_if(|k| k.passed().is_some() && k.tool.reads_user);
        drain_poll(self).await
    }

    /// Runs a probe beside the runs: it takes no slot and touches no `held`, so it never delays a run.
    fn run_probe(&self, given: Probe) {
        let pinned: Vec<probe::Pinned> = given
            .tools
            .into_iter()
            .map(|name| {
                let found = self
                    .tools
                    .iter()
                    .find(|k| k.tool.name == name)
                    .map(|k| (k.tool, k.binary.clone()));
                (name, found)
            })
            .collect();
        let (folder, core, probe) = (self.folder.clone(), Arc::clone(&self.core), given.probe);
        let host_checks = self.container.is_none();
        tokio::spawn(async move {
            let report = probe::run(&folder, probe, &pinned, host_checks).await;
            for attempt in 1..=PROBE_ATTEMPTS {
                match core.probe_end(probe, &report).await {
                    Ok(()) => return,
                    Err(e) => eprintln!("lina-node: probe {probe}: {e}"),
                }
                if attempt < PROBE_ATTEMPTS {
                    tokio::time::sleep(PAUSE).await;
                }
            }
        });
        eprintln!("lina-node: took probe {}", given.probe);
    }

    fn charges(&self) -> Vec<capacity::Charge> {
        let mut out: Vec<capacity::Charge> = self
            .held
            .values()
            .filter_map(|h| h.charge.clone())
            .collect();
        out.extend(
            self.reclaiming_holds
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .filter_map(|h| h.charge.clone()),
        );
        out
    }

    async fn start(&mut self, given: Given) -> bool {
        let (run, task) = (given.run, given.task);
        if self.held.get(&run).is_some_and(|h| h.claim == given.claim) {
            return false;
        }
        let tool = self
            .tools
            .iter()
            .filter(|k| given.tool.as_deref() == Some(k.tool.name))
            .find_map(|k| Some((k.tool, k.binary.clone(), k.mode()?)));
        let held = Held {
            run,
            claim: given.claim,
        };
        // The poll loop is the sole writer of held. Keep the disk gate until the
        // charge is visible, before allowing any preparation to write.
        let grant = if let (Some(policy), Some(size)) = (self.policy, given.reservation) {
            let folder = self.folder.clone();
            let limit = disk::bytes(self.limits.disk);
            let charges = self.charges();
            let samples = Arc::clone(&given.samples);
            let checked = tokio::task::spawn_blocking(move || -> io::Result<_> {
                let volume = capacity::WorkVolume {
                    folder: &folder,
                    limit,
                    floor: policy.floor_mib,
                };
                let (gate, free) = volume.disk(&charges)?;
                if free < size.disk_mib {
                    return Err(io::ErrorKind::StorageFull.into());
                }
                let baseline = disk::task_size(&folder, task)?;
                let workspace = disk::Workspace {
                    task,
                    baseline,
                    bytes: size.disk_mib.saturating_mul(1 << 20),
                    floor: policy.floor_mib.saturating_mul(1 << 20),
                    limit,
                };
                Ok((
                    gate,
                    Arc::new(workspace.publish(&folder)?),
                    capacity::Charge {
                        task,
                        baseline,
                        size,
                        gpu: given.gpu,
                        samples,
                    },
                ))
            })
            .await
            .map_err(io::Error::other)
            .and_then(|r| r);
            match checked {
                Ok(grant) => Some(grant),
                Err(err) => {
                    eprintln!("lina-node: disk reservation refused: {err}");
                    if let Err(e) = self.core.release(held, protocol::Release::Disk).await {
                        eprintln!("lina-node: {e}");
                    }
                    return false;
                }
            }
        } else {
            None
        };
        if let Err(error) = self.exits.launch(held) {
            drop(grant);
            eprintln!("lina-node: could not save launch for {run}: {error}");
            if let Err(error) = self
                .core
                .release(held, protocol::Release::Unavailable)
                .await
            {
                eprintln!("lina-node: {error}");
            }
            return false;
        }
        let (stop, mut stopped) = oneshot::channel();
        let (notes, noted) = mpsc::unbounded_channel();
        let accepted = Arc::new(OnceLock::new());
        let workspace = grant.as_ref().map(|(_, lease, _)| Arc::clone(lease));
        self.held.insert(
            run,
            Holding {
                _workspace: workspace.clone(),
                charge: grant.as_ref().map(|(_, _, charge)| charge.clone()),
                claim: given.claim,
                claim_generation: given.claim_generation,
                stop: Some(stop),
                accepted: Arc::clone(&accepted),
                tool: given.tool.clone(),
                gpu: given.gpu,
                notes,
            },
        );
        drop(grant);
        let (folder, limits, container, mac_account, build_cache, browser_host) = (
            self.folder.clone(),
            self.limits,
            self.container.clone(),
            self.mac_account.clone(),
            self.build_cache.clone(),
            self.browser_host.clone(),
        );
        let warm = self.warm.clone();
        let active_runs = Arc::clone(&self.active_runs);
        let active_assignments = Arc::clone(&self.active_assignments);
        let reclaiming_holds = Arc::clone(&self.reclaiming_holds);
        let pending_reclaims = Arc::clone(&self.pending_reclaims);
        let sweep_gate = Arc::clone(&self.sweep_gate);
        let no_room = Arc::clone(&self.no_room);
        let claim_generation = given.claim_generation;
        let (core, reported) = (Arc::clone(&self.core), self.reported.clone());
        let before = self.drives.remove(&task);
        self.drives.retain(|_, d| !d.is_finished());
        let (gpu, group) = (given.gpu, Arc::new(OnceLock::new()));
        let assigned_gpu = gpu.map(|index| resolve_assigned_gpu(&self.probed_gpus, index));
        let led = Arc::clone(&group);
        let drive = tokio::spawn(async move {
            {
                // Serialize run registration with any in-flight sweep so newly started runs cannot be
                // reclaimed by a concurrent after-run sweep. The poll loop must not wait for it.
                let _gate = sweep_gate.lock().await;
                active_runs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(run);
                active_assignments
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert((run, claim_generation));
            }
            let guard = ActiveRunGuard {
                run,
                claim_generation,
                active_runs: Arc::clone(&active_runs),
                active_assignments: Arc::clone(&active_assignments),
            };
            if let Some(before) = before {
                let _ = before.await;
            }
            let ties = drive::Ties {
                no_room: &no_room,
                warm: warm.as_ref(),
                accepted: &accepted,
                led: &led,
                notes: noted,
                gpu: assigned_gpu,
                container: container.as_ref(),
                mac_account: mac_account.as_ref(),
                build_cache: build_cache.as_ref(),
                browser_host: browser_host.as_deref(),
            };
            let pending =
                drive::drive(&core, &folder, given, tool, limits, ties, &mut stopped).await;
            // Waiting for the leader alone does not account for a surviving child.
            while group_alive(&led) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            drop(guard);
            run_sweep(
                folder,
                container,
                mac_account,
                SweepState {
                    active_runs,
                    active_assignments,
                    reclaiming_holds,
                    pending_reclaims,
                    sweep_gate,
                },
            )
            .await;
            // A cancelled preparation can leave `held` before its drive finishes.
            drop(workspace);
            let Some(pending) = pending else {
                let _ = reported.send(held);
                return;
            };
            // Deliver in a detached task so a slow core does not block the task's next run.
            tokio::spawn(async move {
                let mut stale = false;
                loop {
                    tokio::select! {
                        _ = &mut stopped => break,
                        res = pending.deliver(&core) => match res {
                            Ok(_) => {
                                stale = false;
                                break;
                            }
                            Err(e) => {
                                stale = matches!(e, CallError::StaleEnd);
                                eprintln!("lina-node: run {}: {e}", held.run);
                            }
                        },
                    }
                    tokio::select! {
                        _ = &mut stopped => break,
                        () = tokio::time::sleep(PAUSE) => {}
                    }
                }
                // Refused and then stopped: the run is another's or over, so its report is of no use.
                if stale && let Err(e) = outbox::clear(pending.file.as_deref()) {
                    eprintln!(
                        "lina-node: run {}: could not remove its end report: {e}",
                        held.run
                    );
                }
                let _ = reported.send(held);
            });
        });
        if let Some(gpu) = gpu {
            self.batches.push(Batch {
                gpu,
                drive: drive.abort_handle(),
                group,
            });
        }
        self.drives.insert(task, drive);
        eprintln!("lina-node: took run {run} of task {task}");
        true
    }

    async fn serve(
        mut self,
        mut reported: mpsc::UnboundedReceiver<Held>,
        mut notes: mpsc::UnboundedReceiver<(usize, Note)>,
    ) {
        loop {
            self.probed_gpus = upkeep::read_gpus(self.offered.as_deref(), self.facts.memory).await;
            self.facts.gpus = self.probed_gpus.iter().map(|p| p.gpu).collect();
            let free = self.free_gpus();
            let busy: Vec<&str> = self
                .held
                .values()
                .filter_map(|h| h.tool.as_deref())
                .collect();
            upkeep::round(
                &mut self.tools,
                &busy,
                upkeep::Gpus {
                    offered: &self.probed_gpus,
                    free,
                },
                &self.folder,
                self.every,
                self.unconfined,
                &self.notes,
            );
            let standing = self.standing();
            let (interval, epoch) = self.poll().await;
            let core = Arc::clone(&self.core);
            let sleep = tokio::time::sleep(interval);
            let wake = async {
                if let Some(epoch) = epoch
                    && matches!(core.wait(epoch, interval).await, Ok(Some(hint)) if hint == epoch)
                {
                    return;
                }
                // One subscription per empty reply. An old core, lost hint or
                // failed wait leaves the original renewal deadline in charge.
                std::future::pending().await
            };
            tokio::pin!(sleep, wake);
            loop {
                tokio::select! {
                    () = &mut sleep => break,
                    () = &mut wake => break,
                    Some(done) = reported.recv() => {
                        eprintln!("lina-node: finished run {}", done.run);
                        // A stale end response can precede the stop on the next poll.
                        self.exits.record(done);
                        // A stopped run can come back under a new claim before its old drive ends.
                        if self.held.get(&done.run).is_none_or(|h| h.claim != done.claim) {
                            continue;
                        }
                        if let Some(removed) = self.held.remove(&done.run) {
                            self.stash_reclaiming_hold(done.run, removed);
                        }
                        self.sweep().await;
                        break;
                    }
                    Some((index, note)) = notes.recv() => {
                        self.tools[index].apply(note);
                        if self.standing() != standing { break; }
                    }
                }
            }
        }
    }
}

enum PollStep {
    Claimed(Duration),
    Idle(Duration, Option<Uuid>),
    Error,
}

trait PollDriver {
    async fn available_room(&mut self) -> u32;
    fn gate_busy(&self) -> bool {
        false
    }
    async fn poll_once(&mut self, avail: u32) -> PollStep;
}

/// Claims queued runs back-to-back within one poll cycle until local slots fill, the queue
/// empties, or an error occurs.
async fn drain_poll(driver: &mut impl PollDriver) -> (Duration, Option<Uuid>) {
    let mut avail = driver.available_room().await;
    loop {
        match driver.poll_once(avail).await {
            PollStep::Claimed(wait) => {
                avail = driver.available_room().await;
                if avail == 0 {
                    let wait = if driver.gate_busy() {
                        wait.min(Duration::from_secs(1))
                    } else {
                        wait
                    };
                    return (wait, None);
                }
            }
            PollStep::Idle(wait, epoch) => return (wait, epoch.filter(|_| avail > 0)),
            PollStep::Error => return (PAUSE, None),
        }
    }
}

impl PollDriver for Runner {
    fn gate_busy(&self) -> bool {
        self.gate_busy
    }

    async fn available_room(&mut self) -> u32 {
        self.gate_busy = false;
        if let Some(policy) = self.policy {
            let folder = self.folder.clone();
            let charges = self.charges();
            let facts = self.facts.clone();
            let limit = disk::bytes(self.limits.disk);
            let mut monitor = std::mem::take(&mut self.pressure);
            self.live = tokio::task::spawn_blocking(move || {
                let report = monitor.report(
                    policy,
                    &capacity::WorkVolume {
                        folder: &folder,
                        limit,
                        floor: policy.floor_mib,
                    },
                    &facts,
                    &charges,
                );
                (monitor, report)
            })
            .await
            .map(|(monitor, report)| {
                self.pressure = monitor;
                report
            })
            .unwrap_or_else(|err| {
                eprintln!("lina-node: capacity probe failed: {err}");
                Live {
                    warm: Vec::new(),
                    avail_memory_mib: 0,
                    avail_cpus: 0.0,
                    free_gpus: Vec::new(),
                    pressure: Pressure::Backpressure,
                    build_runs: 0,
                    unrealized_memory_mib: 0,
                    disk_mib: None,
                    cap: policy.cap,
                    idle_memory_mib: None,
                }
            })
            .into();
            self.facts.beside_server = self.pressure.beside_server();
            if self.takes_no_run() {
                if let Some(live) = &mut self.live {
                    // A higher level stays: at `drain` the core moves runs away.
                    if live.pressure == Pressure::Ok {
                        live.pressure = Pressure::Backpressure;
                        live.avail_memory_mib = 0;
                        live.avail_cpus = 0.0;
                    }
                    live.free_gpus.clear();
                }
                return 0;
            }
            return u32::from(self.live.as_ref().is_some_and(|l| {
                l.pressure == Pressure::Ok && (l.avail_cpus > 0.0 || !self.facts.gpus.is_empty())
            }));
        }
        if self.takes_no_run() {
            return 0;
        }
        let reclaiming_gpus: Vec<Option<u32>> = self
            .reclaiming_holds
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|h| h.gpu)
            .collect();
        let avail = room(
            &self.facts,
            self.held.values().map(|h| h.gpu).chain(reclaiming_gpus),
        );
        // Poll with room=0 when full or busy so held leases still renew.
        if avail > 0 {
            match self.fits().await {
                DiskFit::Fits => avail,
                DiskFit::Full => 0,
                DiskFit::Busy => {
                    self.gate_busy = true;
                    0
                }
            }
        } else {
            avail
        }
    }

    async fn poll_once(&mut self, avail: u32) -> PollStep {
        let build = if let Some(store) = self.warm.clone() {
            store.poll(self).await.map(|job| (store, job))
        } else {
            None
        };
        let gpus = if avail > 0 {
            self.free_gpus()
        } else {
            Vec::new()
        };
        if let Some(live) = &mut self.live {
            live.free_gpus.clone_from(&gpus);
        }
        let (names, failing) = self.standing();
        let claims: Vec<Held> = self
            .held
            .iter()
            .filter(|(_, h)| h.stop.is_some())
            .map(|(&run, h)| Held {
                run,
                claim: h.claim,
            })
            .collect();
        let reclaims = self
            .pending_reclaims
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let sent = std::time::Instant::now();
        let answer = match self
            .core
            .poll(
                &self.facts,
                avail,
                (&gpus, self.live.as_ref()),
                (&names, &failing),
                (
                    &claims,
                    &reclaims,
                    self.exits.pending(),
                    &self.closed_profiles,
                ),
            )
            .await
        {
            Ok(answer) => answer,
            Err(CallError::Status(reqwest::StatusCode::UNAUTHORIZED)) => {
                eprintln!("lina-node: token rejected. Ask the owner to renew the node");
                return PollStep::Error;
            }
            Err(error) => {
                eprintln!("lina-node: {error}");
                return PollStep::Error;
            }
        };
        if !reclaims.is_empty() {
            self.pending_reclaims
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|cur| !reclaims.contains(cur));
        }
        self.pressure.latency(sent.elapsed());
        if let Err(e) = self.exits.acknowledged() {
            eprintln!("lina-node: could not clear worker exits: {e}");
        }
        self.closed_profiles.clear();
        for closing in answer.close_profiles {
            let folder = self.folder.clone();
            let result = tokio::task::spawn_blocking(move || browser::closed(&folder, &closing))
                .await
                .map_err(std::io::Error::other)
                .and_then(|res| res);
            match result {
                Ok(true) => self.closed_profiles.push(closing),
                Ok(false) => {}
                Err(e) => eprintln!("lina-node: profile {}: {e}", closing.profile),
            }
        }
        let mut freed = false;
        for run in answer.stop {
            if let Some(h) = self.held.get_mut(&run)
                && claims.iter().any(|c| c.run == run && c.claim == h.claim)
                && let Some(stop) = h.stop.take()
            {
                let _ = stop.send(());
                // A released preparation can be reassigned while its reply is still in flight;
                // it has not accepted or spawned a tool, so freeing `held` lets the replacement
                // claim arrive while the old drive finishes releasing and runs its own sweep.
                if h.accepted.get().is_none() {
                    self.held.remove(&run);
                    freed = true;
                }
            }
        }
        for noted in answer.notes {
            if let Some(h) = self.held.get(&noted.run) {
                let _ = h.notes.send(noted);
            }
        }
        let claimed = if let Some(given) = answer.prepare {
            if let Some(check) = self.check.take() {
                check.preempt().await;
            }
            self.start(given).await
        } else {
            if let Some(legacy) = answer.run {
                let held = Held {
                    run: legacy.run,
                    claim: legacy.claim,
                };
                let mut refusal = drive::failed(protocol::Cause::Exit);
                refusal.line = Some(
                    if legacy.goal.is_none() {
                        "run has no goal id"
                    } else {
                        "core did not negotiate a runtime"
                    }
                    .to_owned(),
                );
                let body = Core::end_body(held, &refusal, false);
                if let Err(error) = self.core.send_end(held, &body, false, false).await {
                    eprintln!("lina-node: {error}");
                }
            }
            false
        };
        self.sign_ins.retain(|_, task| !task.is_finished());
        if let Some(active) = &answer.active_sign_ins {
            for (_, task) in self.sign_ins.extract_if(|ask, _| !active.contains(ask)) {
                task.abort();
                let _ = task.await;
            }
        }
        if let Some(request) = answer.sign_in {
            let binary = self
                .tools
                .iter()
                .find(|k| k.tool.name == request.tool)
                .filter(|_| self.container.is_none() && self.mac_account.is_none())
                .map(|k| k.binary.clone());
            self.sign_ins.insert(
                request.ask,
                tokio::spawn(sign_in::run(
                    Arc::clone(&self.core),
                    request,
                    binary,
                    answer.active_sign_ins.is_some(),
                )),
            );
        }
        if let Some(given) = answer.probe {
            self.run_probe(given);
        }
        let wait = Duration::try_from_secs_f64(answer.lease / 3.0).unwrap_or(PAUSE);
        self.last_poll = Some((sent, wait));
        let wait = wait.saturating_sub(sent.elapsed());
        let wait = if (self.policy.is_some() && !self.held.is_empty()) || self.gate_busy {
            wait.min(Duration::from_secs(1))
        } else {
            wait
        };
        // The account's next run waits for this word.
        let wait = if self.closed_profiles.is_empty() {
            wait
        } else {
            Duration::ZERO
        };
        if claimed {
            PollStep::Claimed(wait)
        } else {
            if self
                .check
                .as_ref()
                .is_some_and(forge_check::Active::finished)
            {
                self.check = None;
            }
            if (answer.reclaim_check
                || self
                    .live
                    .as_ref()
                    .is_some_and(|l| l.pressure != Pressure::Ok))
                && let Some(check) = self.check.take()
            {
                check.preempt().await;
                return PollStep::Idle(Duration::ZERO, None);
            }
            if avail > 0
                && self.held.is_empty()
                && self.check.is_none()
                && self.building.as_ref().is_none_or(JoinHandle::is_finished)
            {
                if let (Some(config), Some(live)) = (&self.container, &self.live) {
                    self.check = forge_check::offer(self.core.clone(), config, live).await;
                }
                if self.check.is_none()
                    && !answer.reclaim_check
                    && let Some((store, job)) = build
                {
                    store.start(self, job);
                }
            }
            if freed && avail == 0 {
                // Re-poll now instead of sleeping lease/3 after freeing an unaccepted slot mid-poll.
                PollStep::Idle(Duration::ZERO, None)
            } else {
                PollStep::Idle(wait, answer.queue_epoch)
            }
        }
    }
}

fn gib(text: &str) -> Option<u64> {
    text.parse().ok().filter(|&n| n > 0)
}
fn positive_f64(text: &str) -> Option<f64> {
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite() && *n > 0.0)
}
fn seconds(text: &str) -> Option<Duration> {
    text.parse::<f64>()
        .ok()
        .filter(|s| *s > 0.0)
        .and_then(|s| Duration::try_from_secs_f64(s).ok())
}

#[derive(Default)]
struct ContainerFlags {
    image: Option<String>,
    runtime: Option<PathBuf>,
    memory_mib: Option<u64>,
    cpus: Option<f64>,
}

impl ContainerFlags {
    fn into_config(
        self,
        base: Option<slot::ContainerConfig>,
    ) -> Option<Option<slot::ContainerConfig>> {
        let any = self.image.is_some()
            || self.runtime.is_some()
            || self.memory_mib.is_some()
            || self.cpus.is_some();
        if !any {
            return Some(base);
        }
        let image = self
            .image
            .or_else(|| base.as_ref().map(|b| b.image.clone()))?;
        let cfg = slot::ContainerConfig {
            image,
            runtime: self
                .runtime
                .or_else(|| base.as_ref().and_then(|b| b.runtime.clone())),
            memory_mib: self
                .memory_mib
                .or_else(|| base.as_ref().map(|b| b.memory_mib))
                .unwrap_or_else(slot::default_slot_memory_mib),
            cpus: self
                .cpus
                .or_else(|| base.as_ref().map(|b| b.cpus))
                .unwrap_or_else(slot::default_slot_cpus),
        };
        cfg.validate().ok()?;
        Some(Some(cfg))
    }
}

#[derive(Default)]
struct MacAccountFlags {
    enabled: bool,
    helper: Option<PathBuf>,
    home_root: Option<PathBuf>,
}

impl MacAccountFlags {
    fn into_config(
        self,
        base: Option<mac_slot::MacAccountConfig>,
    ) -> Option<Option<mac_slot::MacAccountConfig>> {
        let any = self.enabled || self.helper.is_some() || self.home_root.is_some();
        if !any {
            return Some(base);
        }
        let cfg = mac_slot::MacAccountConfig {
            helper: self
                .helper
                .or_else(|| base.as_ref().and_then(|b| b.helper.clone())),
            home_root: self
                .home_root
                .or_else(|| base.as_ref().and_then(|b| b.home_root.clone())),
        };
        cfg.validate().ok()?;
        Some(Some(cfg))
    }
}

fn parse_join(core: &str, flags: &[String]) -> Option<(State, Option<PathBuf>)> {
    let mut policy = capacity::Policy::default();
    let mut legacy = false;
    let (mut room, mut folder) = (DEFAULT_ROOM, None);
    let (mut steady, mut fast_link, mut unconfined, mut os_only) = (true, true, false, false);
    let (mut gpus, mut gpu_slots) = (None, None);
    let mut container = ContainerFlags::default();
    let mut mac_account = MacAccountFlags::default();
    let mut build_cache = None;
    let mut agents = Vec::new();
    let mut warm = warm::Config::default();
    let mut it = flags.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--room" => {
                room = it.next()?.parse().ok()?;
                legacy = true;
            }
            "--cap" => policy.cap = Some(it.next()?.parse().ok()?),
            "--host-memory" => policy.host_mib = it.next()?.parse().ok()?,
            "--extra-reserve" => policy.extra_mib = it.next()?.parse().ok()?,
            "--role-memory" => policy.role_mib = it.next()?.parse().ok()?,
            "--host-cpus" => policy.host_cpus = it.next()?.parse().ok()?,
            "--disk-floor" => policy.floor_mib = it.next()?.parse().ok()?,
            "--gpu" => {
                let v = it.next()?;
                let list = if v == "none" {
                    Vec::new()
                } else {
                    v.split(',')
                        .map(|s| s.parse().ok())
                        .collect::<Option<_>>()?
                };
                gpus = Some(list);
            }
            "--gpu-slots" => gpu_slots = Some(it.next()?.parse().ok()?),
            "--unsteady" => steady = false,
            "--slow-link" => fast_link = false,
            "--unconfined" => unconfined = true,
            "--os-only" => os_only = true,
            "--folder" => folder = Some(PathBuf::from(it.next()?)),
            "--warm-root" => warm.root = Some(it.next()?.into()),
            "--warm-cap" => warm.cap = Some(gib(it.next()?)?),
            "--container-image" => container.image = Some(it.next()?.clone()),
            "--container-runtime" => container.runtime = Some(PathBuf::from(it.next()?)),
            "--slot-memory" => container.memory_mib = Some(gib(it.next()?)?),
            "--slot-cpus" => container.cpus = Some(positive_f64(it.next()?)?),
            "--mac-account-slots" => mac_account.enabled = true,
            "--mac-account-helper" => mac_account.helper = Some(PathBuf::from(it.next()?)),
            "--mac-account-home-root" => mac_account.home_root = Some(PathBuf::from(it.next()?)),
            "--build-cache" => {
                let cfg = build_cache::BuildCacheConfig::new(PathBuf::from(it.next()?));
                cfg.validate().ok()?;
                build_cache = Some(cfg);
            }
            "--agent" => {
                let name = it.next()?;
                node_tools::TOOLS
                    .iter()
                    .any(|t| t.pin.is_some() && t.name == name)
                    .then_some(())?;
                agents.push(name.clone());
            }
            _ => return None,
        }
    }
    if gpu_slots.is_some_and(|s| !(1..=room).contains(&s)) {
        return None;
    }
    let container = container.into_config(None)?;
    let mac_account = mac_account.into_config(None)?;
    if container.is_some() && mac_account.is_some() {
        return None;
    }
    let state = State {
        warm,
        capacity: (!legacy).then_some(policy),
        core: core.to_owned(),
        token: String::new(),
        room,
        steady,
        fast_link,
        unconfined,
        os_only,
        gpus,
        gpu_slots: gpu_slots.unwrap_or_else(one),
        container,
        mac_account,
        build_cache,
        agents,
    };
    Some((state, folder))
}

struct RunOptions {
    warm: warm::Config,
    limits: Limits,
    every: Every,
    container: ContainerFlags,
    mac_account: MacAccountFlags,
    build_cache: Option<build_cache::BuildCacheConfig>,
    browser_host: Option<PathBuf>,
    os_only: bool,
}

fn parse_run(flags: &[String]) -> Option<RunOptions> {
    let mut warm = warm::Config::default();
    let (mut limits, mut every) = (DEFAULT_LIMITS, DEFAULT_EVERY);
    let mut container = ContainerFlags::default();
    let mut mac_account = MacAccountFlags::default();
    let (mut build_cache, mut browser_host) = (None, None);
    let mut os_only = false;
    let mut it = flags.iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--browser-host" => browser_host = Some(PathBuf::from(it.next()?)),
            "--disk" => limits.disk = gib(it.next()?)?,
            "--warm-root" => warm.root = Some(it.next()?.into()),
            "--warm-cap" => warm.cap = Some(gib(it.next()?)?),
            "--push-every" => limits.push_every = seconds(it.next()?)?,
            "--wall" => limits.wall = seconds(it.next()?)?,
            "--update-every" => every.update = seconds(it.next()?)?,
            "--retry-every" => every.retry = seconds(it.next()?)?,
            "--os-only" => os_only = true,
            "--container-image" => container.image = Some(it.next()?.clone()),
            "--container-runtime" => container.runtime = Some(PathBuf::from(it.next()?)),
            "--slot-memory" => container.memory_mib = Some(gib(it.next()?)?),
            "--slot-cpus" => container.cpus = Some(positive_f64(it.next()?)?),
            "--mac-account-slots" => mac_account.enabled = true,
            "--mac-account-helper" => mac_account.helper = Some(PathBuf::from(it.next()?)),
            "--mac-account-home-root" => mac_account.home_root = Some(PathBuf::from(it.next()?)),
            "--build-cache" => {
                let cfg = build_cache::BuildCacheConfig::new(PathBuf::from(it.next()?));
                cfg.validate().ok()?;
                build_cache = Some(cfg);
            }
            _ => return None,
        }
    }
    Some(RunOptions {
        warm,
        limits,
        every,
        container,
        mac_account,
        build_cache,
        browser_host,
        os_only,
    })
}

async fn dispatch(args: &[String]) -> Result<(), Error> {
    match args {
        [cmd, core, code, flags @ ..] if cmd == "join" => {
            let (state, folder) = parse_join(core, flags).ok_or(Error::Usage)?;
            join(code, state, folder).await
        }
        [cmd, rest @ ..] if cmd == "run" => {
            let (folder, flags) = match rest {
                [folder, flags @ ..] if !folder.starts_with("--") => (PathBuf::from(folder), flags),
                flags => (home_folder()?, flags),
            };
            let options = parse_run(flags).ok_or(Error::Usage)?;
            run(&folder, options).await
        }
        [cmd, flags @ .., target] if cmd == "fetch" => {
            let disk = match flags {
                [] => DEFAULT_LIMITS.disk,
                [flag, val] if flag == "--disk" => gib(val).ok_or(Error::Usage)?,
                _ => return Err(Error::Usage),
            };
            fetch::fetch(target, disk).await.map_err(Error::from)
        }
        _ => Err(Error::Usage),
    }
}

/// The folder of a node that names none: `~/.lina-node`. A machine joined while the program was `lina-runner`
/// keeps its state, task folders and file cache in `~/.lina-runner`; that folder is moved here once, whole.
fn home_folder() -> Result<PathBuf, Error> {
    let home = env::home_dir().ok_or(Error::NoHome)?;
    let (folder, former) = (home.join(".lina-node"), home.join(".lina-runner"));
    if !folder.join("state.json").exists() && former.join("state.json").is_file() {
        // Links first: a move cut short is taken up again, and a link already turned is left alone.
        for task in fs::read_dir(former.join("tasks")).into_iter().flatten() {
            let large = task.map_err(Error::Moved)?.path().join("work/large");
            if fs::symlink_metadata(&large).is_ok_and(|m| m.is_dir()) {
                relink(&large, &former, &folder).map_err(Error::Moved)?;
            }
        }
        fs::rename(&former, &folder).map_err(Error::Moved)?;
        eprintln!(
            "lina-node: moved {} to {}",
            former.display(),
            folder.display()
        );
    }
    Ok(folder)
}

/// Turns the large-file links under `dir` to the file cache's place after the move: each holds the cache's full path.
fn relink(dir: &Path, former: &Path, folder: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        let kind = fs::symlink_metadata(&path)?;
        if kind.is_dir() {
            relink(&path, former, folder)?;
        } else if kind.is_symlink()
            && let Ok(kept) = fs::read_link(&path)?.strip_prefix(former)
        {
            fs::remove_file(&path)?;
            symlink(folder.join(kept), &path)?;
        }
    }
    Ok(())
}

async fn join(code: &str, mut state: State, folder: Option<PathBuf>) -> Result<(), Error> {
    let folder = match folder {
        Some(f) => f,
        None => home_folder()?,
    };
    let pending = state::Pending::create(&folder).map_err(Error::Write)?;
    let joined = protocol::join(&state.core, code).await?;
    state.token = joined.token;
    pending.install(&state)?;
    eprintln!(
        "lina-node: joined as node {}; its folder is {}",
        joined.node,
        folder.display()
    );
    run(
        &folder,
        RunOptions {
            warm: warm::Config::default(),
            limits: DEFAULT_LIMITS,
            every: DEFAULT_EVERY,
            container: ContainerFlags::default(),
            mac_account: MacAccountFlags::default(),
            build_cache: None,
            browser_host: None,
            os_only: false,
        },
    )
    .await
}

async fn retain_snapshots(core: &Core, folder: &Path) -> bool {
    use lina_core::permissions::keep::remote::collect_unused;
    let dir = folder.to_owned();
    if tokio::task::spawn_blocking(move || collect_unused(&dir))
        .await
        .is_err()
    {
        return false;
    }
    fit_snapshots(core, folder).await
}

async fn fit_snapshots(core: &Core, folder: &Path) -> bool {
    use lina_core::permissions::keep::remote::{Inventory, Retention, remove};
    let mut rechecked = Vec::new();
    loop {
        let dir = folder.to_owned();
        let Ok(mut inventory) = tokio::task::spawn_blocking(move || Inventory::read(&dir)).await
        else {
            return false;
        };
        inventory.rechecked = std::mem::take(&mut rechecked);
        if inventory.snapshots.is_empty() && inventory.restored.is_empty() {
            return true;
        }
        match core.retention(&inventory).await {
            Ok(Retention::Recheck(ids)) if inventory.rechecked.is_empty() => rechecked = ids,
            Ok(Retention::Fit) => {
                let dir = folder.to_owned();
                return matches!(
                    tokio::task::spawn_blocking(move || inventory.acknowledge(&dir)).await,
                    Ok(Ok(()))
                );
            }
            Ok(Retention::Remove(id)) if inventory.snapshots.contains(&id) => {
                let dir = folder.to_owned();
                if !tokio::task::spawn_blocking(move || remove(&dir, id))
                    .await
                    .unwrap_or(false)
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

async fn snapshots(core: Arc<Core>, folder: PathBuf, now: impl Fn() -> std::time::Instant) {
    use lina_core::nodes::copies::Reply;
    use lina_core::permissions::keep::remote::{Outcome, remove};
    let mut next_check = now();
    let mut reply = None;
    loop {
        if now() >= next_check && retain_snapshots(&core, &folder).await {
            next_check = now() + Duration::from_secs(86_400);
        }
        match core.snapshot(&reply).await {
            Ok(Some(request)) => {
                let dir = folder.clone();
                let ticket = request.ticket;
                let mut outcome = tokio::task::spawn_blocking(move || request.operation.run(&dir))
                    .await
                    .unwrap_or(Outcome::Unavailable);
                if let Outcome::Kept { id, .. } = outcome
                    && !fit_snapshots(&core, &folder).await
                {
                    let dir = folder.clone();
                    let _ = tokio::task::spawn_blocking(move || remove(&dir, id)).await;
                    outcome = Outcome::Unavailable;
                }
                reply = Some(Reply { ticket, outcome });
            }
            Ok(None) => reply = None,
            Err(_) => {
                next_check = now();
                tokio::time::sleep(PAUSE).await;
            }
        }
    }
}

/// What the node does to its folder at each start, before it takes or starts a run.
fn ready(folder: &Path) -> Result<(), Error> {
    journals::bring(folder).map_err(Error::Journals)?;
    secrets::clear(folder).map_err(Error::Secrets)?;
    if let Err(error) = seal::sweep(folder) {
        eprintln!("lina-node: could not remove the git folders a crash left: {error}");
    }
    Ok(())
}

async fn run(folder: &Path, options: RunOptions) -> Result<(), Error> {
    let file = state::open(folder).map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => Error::MissingState,
        _ => Error::Read(error),
    })?;
    let state: State = serde_json::from_reader(io::BufReader::new(file))?;
    let container = options
        .container
        .into_config(state.container)
        .ok_or(Error::Usage)?;
    let mac_account = options
        .mac_account
        .into_config(state.mac_account)
        .ok_or(Error::Usage)?;
    if container.is_some() && mac_account.is_some() {
        return Err(Error::Usage);
    }
    // A run in a slot cannot reach a browser host on this machine's loopback. Only the engine's sandbox on Linux keeps a
    // run from reading a profile's folder.
    if let Some(program) = &options.browser_host
        && (container.is_some() || !cfg!(target_os = "linux") || !program.is_file())
    {
        return Err(Error::Usage);
    }
    let build_cache = options
        .build_cache
        .or(state.build_cache)
        .or_else(build_cache::BuildCacheConfig::from_env);
    if let Some(cfg) = &build_cache {
        cfg.validate().map_err(|_| Error::Usage)?;
    }
    let ((reported, reports), (notes, noted)) =
        (mpsc::unbounded_channel(), mpsc::unbounded_channel());
    let enabled = |name: &str| state.agents.iter().any(|a| a == name);
    let mut tools: Vec<Kept> = node_tools::found()
        .into_iter()
        .filter(|(t, _)| t.pin.is_none() || enabled(t.name))
        .map(|(t, b)| Kept::new(t, b))
        .collect();
    // An enabled agent that is not on PATH is kept too, so the node reports it as not installed.
    for tool in node_tools::TOOLS
        .iter()
        .filter(|t| t.pin.is_some() && enabled(t.name))
    {
        if !tools.iter().any(|k| k.tool.name == tool.name) {
            tools.push(Kept::new(tool, PathBuf::new()));
        }
    }
    // Every other tool may read what this user may read, the saved sessions of the profiles included.
    if options.browser_host.is_some() {
        tools.retain(|k| k.tool.name == node_tools::ENGINE);
    }
    let names: Vec<&str> = tools.iter().map(|k| k.tool.name).collect();
    eprintln!("lina-node: tools on PATH: {}", names.join(" "));
    // A container node runs its checks in containers, which bring their own network.
    if container.is_none()
        && let Err(why) = check::network_ready().await
    {
        eprintln!("lina-node: result checks cannot get their private network: {why}");
    }
    let folder_path = folder.canonicalize()?;
    let exits = {
        let root = folder_path.clone();
        let container = container.clone();
        let mac_account = mac_account.clone();
        tokio::task::spawn_blocking(move || {
            outbox::Exits::open(&root, container.as_ref(), mac_account.as_ref())
        })
        .await
        .map_err(io::Error::other)??
    };
    let warm = warm::Store::open(
        &folder_path,
        options.warm,
        state.warm,
        container.as_ref(),
        state.capacity,
    )?;
    let runner = Runner {
        no_room: Arc::default(),
        last_poll: None,
        gate_busy: false,
        pressure: pressure::Monitor::default(),
        folder: folder_path,
        policy: state.capacity,
        live: None,
        check: None,
        warm,
        building: None,
        core: Arc::new(Core::new(&state.core, state.token)?),
        facts: Facts {
            allocation: Some(match (&container, &mac_account) {
                (Some(_), _) => Allocation::ContainerSlots,
                (None, Some(_)) => Allocation::AccountSlots,
                (None, None) => Allocation::WholeDevice,
            }),
            browser: options.browser_host.is_some(),
            ..read_facts(
                state.room,
                state.gpu_slots,
                state.steady,
                state.fast_link,
                state.os_only || options.os_only,
            )
        },
        probed_gpus: Vec::new(),
        offered: state.gpus,
        limits: options.limits,
        every: options.every,
        unconfined: state.unconfined,
        container,
        mac_account,
        build_cache,
        browser_host: options.browser_host,
        closed_profiles: Vec::new(),
        active_runs: Arc::new(Mutex::new(HashSet::new())),
        active_assignments: Arc::new(Mutex::new(HashSet::new())),
        reclaiming_holds: Arc::new(Mutex::new(seed_reclaiming_holds(folder))),
        pending_reclaims: Arc::new(Mutex::new(Vec::new())),
        sweep_gate: Arc::new(tokio::sync::Mutex::new(Vec::new())),
        tools,
        held: HashMap::new(),
        exits,
        batches: Vec::new(),
        full: false,
        drives: HashMap::new(),
        sign_ins: HashMap::new(),
        reported,
        notes,
    };
    ready(folder)?;
    let check_target = if runner.container.is_some() {
        check::Target::ContainerUnavailable
    } else {
        check::Target::Host
    };
    outbox::restore(folder, &runner.core, check_target)?;
    let snapshots = tokio::spawn(snapshots(
        Arc::clone(&runner.core),
        folder.to_owned(),
        std::time::Instant::now,
    ));
    let machine_checks = tokio::spawn(machine_checks::run(Arc::clone(&runner.core)));
    runner.serve(reports, noted).await;
    snapshots.abort();
    machine_checks.abort();
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Option<Vec<String>> = env::args_os()
        .skip(1)
        .map(|a| a.into_string().ok())
        .collect();
    if args.as_deref() == Some(&["--version".to_owned()]) {
        println!("lina-node {}", lina_core::VERSION);
        return ExitCode::SUCCESS;
    }
    if let Some([cmd, port_str]) = args.as_deref()
        && cmd == "preview-connect"
    {
        let Ok(port) = port_str.parse::<u16>() else {
            eprintln!("lina-node: invalid preview port: {port_str}");
            return ExitCode::FAILURE;
        };
        return match preview::connect_loopback(port) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("lina-node: preview-connect: {error}");
                ExitCode::FAILURE
            }
        };
    }
    #[cfg(target_os = "macos")]
    if args.as_deref() == Some(&["audio-input".to_owned()]) {
        return pressure::audio_input();
    }
    if let Some([cmd, rest @ ..]) = args.as_deref()
        && cmd == "outbound-bridge"
    {
        return outbound::run_bridge(rest);
    }
    #[cfg(feature = "test-tools")]
    if let Some([cmd, core, folder]) = args.as_deref()
        && cmd == "outbound-gate"
    {
        return match outbound::OutboundGate::serve_for_test(core, Path::new(folder)).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("lina-node: outbound-gate: {error}");
                ExitCode::FAILURE
            }
        };
    }
    #[cfg(feature = "test-tools")]
    if let Some([cmd, folder, program]) = args.as_deref()
        && cmd == "browser-profiles"
    {
        return match browser::serve_for_test(Path::new(folder), Path::new(program)).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("lina-node: browser-profiles: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if let Some([cmd, endpoint, token, run_root, real_bin, rest @ ..]) = args.as_deref()
        && cmd == "oci-wrap"
    {
        return match owner::exec_oci_wrap(
            endpoint,
            token,
            Path::new(run_root),
            Path::new(real_bin),
            rest,
        ) {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                eprintln!("lina-node: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let result = match args.as_deref() {
        Some(args) => dispatch(args).await,
        None => Err(Error::Usage),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("lina-node: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
#[rustfmt::skip]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::{env, fs};

    use uuid::Uuid;

    use crate::protocol::{Core, Handed};

    pub struct TempDir(PathBuf);
    impl TempDir {
        pub fn new(tag: &str) -> Self {
            let p = env::temp_dir().join(format!("lina-node-{tag}-{}-{}", std::process::id(), Uuid::new_v4()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        /// Beside the test program, for a test that needs a folder outside the temporary ones every held run may write.
        pub fn outside_tmp(tag: &str) -> Self {
            let program = fs::canonicalize(env::current_exe().unwrap()).unwrap();
            let p = program.with_file_name(format!("lina-node-{tag}-{}", Uuid::new_v4()));
            for open in [env::temp_dir(), "/tmp".into()] {
                assert!(!p.starts_with(fs::canonicalize(open).unwrap()), "set-up: {} may be written anyway", p.display());
            }
            fs::create_dir(&p).unwrap();
            Self(p)
        }
        pub fn path(&self) -> &Path { &self.0 }
    }
    impl Drop for TempDir { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

    // A writable fd opened in this multi-threaded process can be inherited by another
    // test's fork, and Linux then rejects execve of this script with ETXTBSY.
    pub fn script(dir: &Path, name: &str, body: &str) {
        let path = dir.join(name);
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "cat > \"$1\" && chmod 700 \"$1\"", "sh"])
            .arg(&path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(child.stdin.as_mut().unwrap(), body.as_bytes()).unwrap();
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
    }

    /// What `wait` gives, or `None` when it still waits after 30 seconds.
    fn within<T: Send + 'static>(wait: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(wait()));
        ended.recv_timeout(std::time::Duration::from_secs(30)).ok()
    }
    /// Whether the locks of a task get free for the next run. A process that another test starts holds a copy of every
    /// open lock of this program from its fork to its exec, so one try right after a drop can still find them taken.
    pub fn opens(node: &Path, task: Uuid) -> bool {
        let node = node.to_owned();
        within(move || crate::folder::Folder::open(&node, task).unwrap()).is_some()
    }
    /// As [`opens`], for the lock on `path`, before a step that asks for it only once. The unlock takes it from every copy.
    pub fn freed(path: &Path) -> bool {
        let file = fs::File::open(path).unwrap();
        within(move || file.lock().and_then(|()| file.unlock()).unwrap()).is_some()
    }

    pub fn write(path: &Path, data: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }
    /// Whether this machine's git takes hooks from its settings.
    pub fn hooks_in_settings() -> bool {
        let said = Command::new("git").arg("--version").output().unwrap().stdout;
        let said = String::from_utf8(said).unwrap();
        let mut numbers = said.trim_start_matches("git version ").split('.').map(|n| n.parse::<u32>().unwrap_or(0));
        (numbers.next().unwrap(), numbers.next().unwrap()) >= (2, 54)
    }
    pub fn git_init(dir: &Path) { fs::create_dir_all(dir).unwrap(); git(dir, &["init", "-q"]); }
    pub fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git").current_dir(dir).args(args).envs([
            ("GIT_AUTHOR_NAME", "Stand-in"), ("GIT_AUTHOR_EMAIL", "stand-in@example.invalid"),
            ("GIT_COMMITTER_NAME", "Stand-in"), ("GIT_COMMITTER_EMAIL", "stand-in@example.invalid"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_NOSYSTEM", "1"),
        ]).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }
    /// The token of the node that [`serve`] answers.
    pub const TOKEN: &str = "made-up-node-token";
    /// A core that hands out the files of the bare repository `bare` as the one of a run, and takes no push. A request
    /// without the node's token and `claim` gets a 401, at which git looks for another sign-in.
    pub fn serve(bare: &Path, claim: Uuid) -> Core {
        use std::io::{BufRead as _, BufReader, Write as _};
        let (bare, listener) = (bare.to_owned(), std::net::TcpListener::bind("127.0.0.1:0").unwrap());
        let core = Core::new(&format!("http://{}", listener.local_addr().unwrap()), TOKEN.to_owned()).unwrap();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let head: Vec<_> = BufReader::new(&stream).lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect();
                let sent = |wanted: String| head.iter().any(|line| line.eq_ignore_ascii_case(&wanted));
                let known = sent(format!("authorization: Bearer {TOKEN}")) && sent(format!("x-lina-claim: {claim}"));
                let path = head.first().and_then(|line| line.strip_prefix("GET ")?.split([' ', '?']).next()?.split_once("/repository/"));
                let (status, body) = match path.map(|(_, name)| fs::read(bare.join(name))) {
                    // Git asks for this before it sends a push.
                    _ if known && head[0].contains("git-receive-pack") => ("502 Bad Gateway", Vec::new()),
                    _ if !known => ("401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"core\"", Vec::new()),
                    Some(Ok(body)) => ("200 OK", body),
                    _ => ("404 Not Found", Vec::new()),
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            }
        });
        core
    }

    pub fn handed(env: &str, value: &[u8]) -> Handed {
        Handed { item: "api".into(), env: env.into(), file: false, value: value.to_vec() }
    }
    pub fn stand_in_cmd(dir: &Path, name: &str, body: &str) -> tokio::process::Command {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.arg(path);
        cmd
    }
}

#[cfg(test)]
mod retention_tests;

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::iter;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    use super::*;

    #[tokio::test]
    async fn idle_node_rechecks_snapshots_each_day_without_another_take() {
        use axum::{Json, Router, routing::post};
        use lina_core::permissions::keep::{
            self,
            remote::{Inventory, Operation, Outcome, Retention},
        };
        let dir = test_support::TempDir::new("idle-retention");
        let folder = dir.path().join("node");
        let path = dir.path().join("file");
        std::fs::write(&path, "old").unwrap();
        let Outcome::Kept { id, .. } = (Operation::Take {
            user: None,
            paths: vec![path.display().to_string()],
            files: 8,
            bytes: 64,
        })
        .run(&folder) else {
            panic!("take")
        };
        std::fs::remove_file(&path).unwrap();
        assert!(matches!((Operation::Finish { id }).run(&folder), Outcome::Finished { .. }));
        let saved = keep::stored(&folder.join(keep::FOLDER), id);
        let (polls, mut polled) = tokio::sync::mpsc::unbounded_channel();
        let (resume, release) = tokio::sync::watch::channel(0);
        let server = Router::new()
            .route(
                "/api/lina/node/snapshots/next",
                post(async move || {
                    let mut release = release.clone();
                    release.borrow_and_update();
                    polls.send(()).unwrap();
                    release.changed().await.unwrap();
                    Json(serde_json::Value::Null)
                }),
            )
            .route(
                "/api/lina/node/snapshots/retention",
                post(async move |Json(report): Json<Inventory>| {
                    Json(if report.expired.contains(&id) {
                        Retention::Remove(id)
                    } else {
                        Retention::Fit
                    })
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let core = Core::new(
            &format!("http://{}", listener.local_addr().unwrap()),
            "fixture".into(),
        )
        .unwrap();
        let serving = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let start = std::time::Instant::now();
        let clock = resume.subscribe();
        let worker = tokio::spawn(snapshots(Arc::new(core), folder.clone(), move || start + Duration::from_secs(*clock.borrow())));
        tokio::time::timeout(Duration::from_secs(5), polled.recv())
            .await
            .unwrap()
            .unwrap();
        std::fs::File::open(&saved)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        assert!(saved.exists());
        assert!(matches!(
            (Operation::Undo { id }).run(&folder),
            Outcome::Unavailable
        ));
        resume.send(86_399).unwrap();
        tokio::time::timeout(Duration::from_secs(5), polled.recv()).await.unwrap().unwrap();
        assert!(saved.exists());
        resume.send(86_400).unwrap();
        tokio::time::timeout(Duration::from_secs(5), polled.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!saved.exists());
        assert!(!path.exists());
        worker.abort();
        serving.abort();
    }

    #[test]
    fn slots_and_stopped_gpu_release() {
        let facts = read_facts(4, 3, true, true, false);
        for (held, exp) in [(vec![None, None], 2), (vec![Some(0)], 1), (vec![None, Some(0)], 0), (vec![Some(0), Some(1)], 0)] {
            assert_eq!(room(&facts, held.into_iter()), exp);
        }
    }

    #[test]
    fn join_and_run_parse_os_only_and_legacy_state_defaults_false() {
        let flags = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let (default_state, _) = parse_join("http://core.local", &flags(&[])).unwrap();
        assert!(!default_state.os_only);
        let (restricted_state, _) = parse_join("http://core.local", &flags(&["--os-only"])).unwrap();
        assert!(restricted_state.os_only);

        let run_default = parse_run(&flags(&["--disk", "20"])).unwrap();
        assert!(!run_default.os_only);
        assert!(run_default.build_cache.is_none());
        let run_restricted = parse_run(&flags(&["--os-only", "--disk", "20"])).unwrap();
        assert!(run_restricted.os_only);
        assert_eq!(run_restricted.limits.disk, 20);
        assert!(parse_run(&flags(&["--disk"])).is_none());

        let (cached_join, _) = parse_join("http://core.local", &flags(&["--build-cache", "/var/cache/lina"])).unwrap();
        assert_eq!(
            cached_join.build_cache,
            Some(build_cache::BuildCacheConfig::new(PathBuf::from("/var/cache/lina")))
        );
        assert!(parse_join("http://core.local", &flags(&["--build-cache", "relative/cache"])).is_none());
        let cached_run = parse_run(&flags(&["--build-cache", "/var/cache/lina"])).unwrap();
        assert_eq!(
            cached_run.build_cache,
            Some(build_cache::BuildCacheConfig::new(PathBuf::from("/var/cache/lina")))
        );
        assert!(parse_run(&flags(&["--build-cache", "relative/cache"])).is_none());

        let legacy: State = serde_json::from_str(r#"{"core":"http://core.local","token":"t","room":2}"#).unwrap();
        assert!(!legacy.os_only);
        assert!(legacy.build_cache.is_none());
    }

    #[tokio::test]
    async fn a_stopped_runs_gpu_is_free_only_when_its_process_group_is_gone() {
        let offered = [0, 1].map(|index| Gpu { index, memory: 24564, vendor: Some(lina_core::nodes::GpuVendor::Nvidia) });
        let mut tool = Command::new("sleep").arg("30").process_group(0).spawn().unwrap();
        let group = Pid::from_raw(i32::try_from(tool.id()).unwrap()).unwrap();
        let drive = tokio::spawn(async {});
        let mut batches = vec![Batch { gpu: 0, drive: drive.abort_handle(), group: Arc::new(OnceLock::from(group)) }];
        drive.await.unwrap();
        let while_alive = free_gpus(&offered, iter::empty(), &mut batches);
        tool.kill().unwrap();
        tool.wait().unwrap();
        assert_eq!(while_alive, [1]);
        assert_eq!(free_gpus(&offered, iter::empty(), &mut batches), [0, 1]);
    }

    #[test]
    fn mixed_vendor_gpu_slots_and_device_indexes_do_not_collide() {
        use lina_core::nodes::GpuVendor;
        let probed = [
            ProbedGpu { gpu: Gpu { index: 0, memory: 24564, vendor: Some(GpuVendor::Nvidia) }, device_index: 0 },
            ProbedGpu { gpu: Gpu { index: 1, memory: 16384, vendor: Some(GpuVendor::Amd) }, device_index: 0 },
            ProbedGpu { gpu: Gpu { index: 2, memory: 32768, vendor: Some(GpuVendor::Amd) }, device_index: 1 },
        ];
        let offered: Vec<Gpu> = probed.iter().map(|p| p.gpu).collect();
        let mut batches = Vec::new();
        assert_eq!(free_gpus(&offered, iter::once(0), &mut batches), [1, 2]);
        assert_eq!(free_gpus(&offered, iter::once(1), &mut batches), [0, 2]);
        assert_eq!(free_gpus(&offered, [0, 1, 2].into_iter(), &mut batches), Vec::<u32>::new());

        let nv = resolve_assigned_gpu(&probed, 0);
        assert_eq!(nv.env_vars(), vec![("CUDA_DEVICE_ORDER", "PCI_BUS_ID".to_owned()), ("CUDA_VISIBLE_DEVICES", "0".to_owned())]);
        let amd0 = resolve_assigned_gpu(&probed, 1);
        assert_eq!(amd0.env_vars(), vec![("ROCR_VISIBLE_DEVICES", "0".to_owned()), ("HIP_VISIBLE_DEVICES", "0".to_owned())]);
        let amd1 = resolve_assigned_gpu(&probed, 2);
        assert_eq!(amd1.env_vars(), vec![("ROCR_VISIBLE_DEVICES", "1".to_owned()), ("HIP_VISIBLE_DEVICES", "0".to_owned())]);
    }

    #[derive(Clone, Copy)]
    enum FakeReply {
        Run(Option<u32>),
        Empty,
        Error,
    }

    struct FakePollDriver {
        facts: Facts,
        held: Vec<Option<u32>>,
        responses: std::collections::VecDeque<FakeReply>,
        lease_secs: f64,
        seen_avail: Vec<u32>,
        busy_after: Option<usize>,
        gate_busy: bool,
    }

    impl FakePollDriver {
        fn new(slots: u32, responses: impl IntoIterator<Item = FakeReply>) -> Self {
            Self {
                facts: read_facts(slots, 1, true, true, false),
                held: Vec::new(),
                responses: responses.into_iter().collect(),
                lease_secs: 30.0,
                seen_avail: Vec::new(),
                busy_after: None,
                gate_busy: false,
            }
        }
    }

    impl PollDriver for FakePollDriver {
        async fn available_room(&mut self) -> u32 {
            if self.busy_after == Some(self.held.len()) {
                self.gate_busy = true;
                return 0;
            }
            self.gate_busy = false;
            room(&self.facts, self.held.iter().copied())
        }

        fn gate_busy(&self) -> bool {
            self.gate_busy
        }

        async fn poll_once(&mut self, avail: u32) -> PollStep {
            self.seen_avail.push(avail);
            let wait = Duration::try_from_secs_f64(self.lease_secs / 3.0).unwrap_or(PAUSE);
            match self.responses.pop_front() {
                Some(FakeReply::Run(gpu)) => {
                    self.held.push(gpu);
                    PollStep::Claimed(wait)
                }
                Some(FakeReply::Empty) => PollStep::Idle(wait, Some(Uuid::nil())),
                Some(FakeReply::Error) => PollStep::Error,
                None => panic!("unexpected extra poll with avail={avail}"),
            }
        }
    }

    #[tokio::test]
    async fn poll_drains_all_six_slots_in_one_cycle_before_sleeping() {
        let mut driver = FakePollDriver::new(6, iter::repeat_n(FakeReply::Run(None), 6));
        let wait = drain_poll(&mut driver).await;
        assert_eq!(driver.held.len(), 6);
        assert_eq!(driver.seen_avail, vec![6, 5, 4, 3, 2, 1]);
        assert_eq!(wait, (Duration::from_secs(10), None));
    }

    #[tokio::test]
    async fn poll_stops_draining_and_sleeps_when_queue_empties() {
        let mut driver = FakePollDriver::new(
            6,
            [FakeReply::Run(None), FakeReply::Run(None), FakeReply::Empty],
        );
        let wait = drain_poll(&mut driver).await;
        assert_eq!(driver.held.len(), 2);
        assert_eq!(driver.seen_avail, vec![6, 5, 4]);
        assert_eq!(wait, (Duration::from_secs(10), Some(Uuid::nil())));
    }

    #[tokio::test]
    async fn poll_stops_draining_on_error_and_backs_off() {
        let mut driver = FakePollDriver::new(
            6,
            [FakeReply::Run(None), FakeReply::Error, FakeReply::Run(None)],
        );
        let wait = drain_poll(&mut driver).await;
        assert_eq!(driver.held.len(), 1);
        assert_eq!(driver.seen_avail, vec![6, 5]);
        assert_eq!(driver.responses.len(), 1);
        assert_eq!(wait, (PAUSE, None));
    }

    #[tokio::test]
    async fn node_logs_a_lasting_listing_failure_once_until_it_recovers() {
        const CHILD: &str = "LINA_TEST_SWEEP_CHILD";
        // The log goes to the process's own stderr, so the sweeps run in a child whose stderr is read.
        if let Some(raw) = std::env::var_os(CHILD) {
            let (dir, container): (PathBuf, Option<slot::ContainerConfig>) =
                serde_json::from_str(raw.to_str().unwrap()).unwrap();
            let sweep_gate = Arc::default();
            for down in [true, true, false, true] {
                if down {
                    // Only the ledger makes a node without slots ask a runtime.
                    if container.is_none() {
                        let owner = owner::Owner::new(Uuid::new_v4(), Some(Uuid::new_v4()), 1);
                        owner::Ledger::in_folder(&dir.join("node"))
                            .record_in_runtime(
                                owner::ObjectKind::Volume,
                                "left",
                                &owner.unwrap(),
                                Path::new("docker"),
                            )
                            .unwrap();
                    }
                    fs::write(dir.join("down"), "").unwrap();
                } else {
                    fs::remove_file(dir.join("down")).unwrap();
                }
                let state = SweepState {
                    active_runs: Arc::default(),
                    active_assignments: Arc::default(),
                    reclaiming_holds: Arc::default(),
                    pending_reclaims: Arc::default(),
                    sweep_gate: Arc::clone(&sweep_gate),
                };
                run_sweep(dir.join("node"), container.clone(), None, state).await;
            }
            return;
        }
        let dir = test_support::TempDir::new("sweep-log");
        fs::create_dir(dir.path().join("node")).unwrap();
        test_support::script(
            dir.path(),
            "docker",
            &format!(
                "#!/bin/sh\n[ -f '{}' ] || exit 0\necho stopped >&2\nexit 1\n",
                dir.path().join("down").display()
            ),
        );
        let mut path = dir.path().as_os_str().to_owned();
        path.push(":");
        path.push(std::env::var_os("PATH").unwrap());
        let container = slot::ContainerConfig {
            image: "worker".into(),
            runtime: None,
            memory_mib: 1,
            cpus: 1.0,
        };
        for (container, prefix) in [
            (Some(container), "lina-node: sweep: list "),
            (None, "lina-node: host sweep: list "),
        ] {
            let out = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "tests::node_logs_a_lasting_listing_failure_once_until_it_recovers",
                    "--nocapture",
                ])
                .env(CHILD, serde_json::to_string(&(dir.path(), container)).unwrap())
                .env("PATH", &path)
                .output()
                .unwrap();
            let log = String::from_utf8(out.stderr).unwrap();
            assert!(out.status.success(), "{log}");
            // Four listings fail in the first sweep and again in the one after the recovery.
            let logged = log.lines().filter(|l| l.starts_with(prefix)).count();
            assert_eq!(logged, 8, "{prefix:?} lines in:\n{log}");
        }
    }

    #[test]
    fn startup_unresolved_ledger_entry_holds_capacity_until_cleared() {
        let dir = std::env::temp_dir().join(format!("lina-node-seed-hold-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let run = Uuid::new_v4();
        let owner = owner::Owner::for_run(run, Some(Uuid::new_v4()), Duration::from_secs(300))
            .unwrap()
            .with_claim_generation(2);
        let ledger = owner::Ledger::in_folder(&dir);
        ledger
            .record_with_size(owner::ObjectKind::Volume, "busy-after-restart", &owner, 1024)
            .unwrap();

        let holds = Mutex::new(seed_reclaiming_holds(&dir));
        let active = Mutex::new(HashSet::new());
        assert!(has_blocking_reclaim_hold(&holds));

        // While the unresolved entry remains on disk, release_confirmed_holds keeps the hold.
        release_confirmed_holds(&dir, &active, &holds, &[]);
        assert!(has_blocking_reclaim_hold(&holds));

        // Once cleanup empties ledger.jsonl, the next sweep releases the hold.
        ledger.retain(|_| false).unwrap();
        release_confirmed_holds(&dir, &active, &holds, &[]);
        assert!(!has_blocking_reclaim_hold(&holds));

        let _ = fs::remove_dir_all(&dir);
    }

    fn runner(folder: &Path, core: Core) -> Runner {
        let (reported, _) = mpsc::unbounded_channel();
        let (tool_notes, _) = mpsc::unbounded_channel();
        Runner {
            no_room: Arc::default(),
            last_poll: None,
            gate_busy: false,
            pressure: pressure::Monitor::default(),
            folder: folder.to_owned(),
            policy: None,
            live: None,
            check: None,
            warm: None,
            building: None,
            core: Arc::new(core),
            facts: read_facts(1, 1, true, true, false),
            probed_gpus: Vec::new(),
            offered: None,
            limits: DEFAULT_LIMITS,
            every: DEFAULT_EVERY,
            unconfined: false,
            container: None,
            mac_account: None,
            build_cache: None,
            browser_host: None,
            closed_profiles: Vec::new(),
            active_runs: Arc::new(Mutex::new(HashSet::new())),
            active_assignments: Arc::new(Mutex::new(HashSet::new())),
            reclaiming_holds: Arc::new(Mutex::new(HashMap::new())),
            pending_reclaims: Arc::new(Mutex::new(Vec::new())),
            sweep_gate: Arc::new(tokio::sync::Mutex::new(Vec::new())),
            tools: Vec::new(),
            held: HashMap::new(),
            exits: outbox::Exits::open(folder, None, None).unwrap(),
            batches: Vec::new(),
            full: false,
            drives: HashMap::new(),
            sign_ins: HashMap::new(),
            reported,
            notes: tool_notes,
        }
    }

    async fn serve(router: axum::Router) -> (Core, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (Core::new(&base, "fixture".into()).unwrap(), serving)
    }

    #[tokio::test]
    async fn a_node_with_container_slots_offers_no_browser_host() {
        let dir = test_support::TempDir::new("browser-host-slots");
        let program = dir.path().join("main.ts");
        fs::write(&program, "").unwrap();
        let state = serde_json::json!({
            "core": "http://127.0.0.1:9", "token": "t", "room": 1,
            "container": {"image": "img", "memory_mib": 1024, "cpus": 1.0},
        });
        fs::write(dir.path().join("state.json"), state.to_string()).unwrap();
        let options =
            parse_run(&["--browser-host".to_owned(), program.display().to_string()]).unwrap();
        // A node that starts all the same polls without end.
        let ended = tokio::time::timeout(Duration::from_secs(10), run(dir.path(), options)).await;
        assert!(
            matches!(ended, Ok(Err(Error::Usage))),
            "a run in a slot cannot reach the host"
        );
    }

    #[tokio::test]
    async fn a_profile_is_reported_closed_once_its_host_is_gone_and_the_next_poll_does_not_wait() {
        use axum::{Json, Router, extract::State, routing::post};
        let dir = test_support::TempDir::new("close-profiles");
        let closing = Closing {
            profile: Uuid::new_v4(),
            profile_generation: 3,
        };
        let polls = Arc::new(Mutex::new(Vec::new()));
        let server = Router::new()
            .route(
                "/api/lina/node/poll",
                post(
                    move |State(polls): State<Arc<Mutex<Vec<serde_json::Value>>>>,
                          Json(poll): Json<serde_json::Value>| async move {
                        // As the core: it asks again until the node says the generation is closed.
                        let open = poll.get("closed_profiles").is_none();
                        polls.lock().unwrap().push(poll);
                        Json(serde_json::json!({
                            "prepare": null, "protected": "unknown", "run": null, "stop": [], "notes": [],
                            "lease": 90.0, "close_profiles": if open { vec![closing] } else { Vec::new() },
                        }))
                    },
                ),
            )
            .with_state(Arc::clone(&polls));
        let (core, serving) = serve(server).await;
        let mut runner = runner(dir.path(), core);
        let host = browser::hold_for_test(dir.path(), closing.profile);

        let idle = Duration::from_secs(30);
        // The wait counts from when the poll was sent.
        let idles = async |runner: &mut Runner| {
            let before = std::time::Instant::now();
            let wait = drain_poll(runner).await.0;
            wait <= idle && wait + before.elapsed() >= idle
        };
        assert!(idles(&mut runner).await, "the host still has it");
        assert!(idles(&mut runner).await);
        // An unlock frees every copy: a process that another test starts holds one from its fork to its exec.
        host.unlock().unwrap();
        assert_eq!(drain_poll(&mut runner).await.0, Duration::ZERO);
        assert!(idles(&mut runner).await);
        let said: Vec<_> = polls
            .lock()
            .unwrap()
            .iter()
            .map(|poll| poll.get("closed_profiles").cloned())
            .collect();
        assert_eq!(
            said,
            [None, None, None, Some(serde_json::json!([closing]))]
        );
        serving.abort();
    }

    /// A runner that holds one run, and the run's stop.
    fn holding(
        dir: &Path,
        core: Core,
        run: Uuid,
        claim: Uuid,
    ) -> (Runner, oneshot::Receiver<()>) {
        let (stop, stopped) = oneshot::channel();
        let (notes, _) = mpsc::unbounded_channel();
        let mut runner = runner(dir, core);
        runner.held.insert(
            run,
            Holding {
                _workspace: None,
                charge: None,
                claim,
                claim_generation: 1,
                stop: Some(stop),
                accepted: Arc::new(OnceLock::new()),
                tool: None,
                gpu: None,
                notes,
            },
        );
        (runner, stopped)
    }

    #[tokio::test]
    async fn a_node_that_takes_no_run_for_a_while_still_sends_a_report_the_core_takes() {
        use axum::{Json, Router, routing::post};
        let dir = test_support::TempDir::new("pause-report");
        let (run, claim) = (Uuid::new_v4(), Uuid::new_v4());
        let (sent, mut polls) = mpsc::unbounded_channel();
        let server = Router::new().route(
            "/api/lina/node/poll",
            post(move |Json(poll): Json<serde_json::Value>| async move {
                sent.send(poll).unwrap();
                Json(serde_json::json!({
                    "prepare": null, "protected": "unknown", "run": null, "stop": [], "notes": [], "lease": 90.0,
                }))
            }),
        );
        let (core, serving) = serve(server).await;
        let (mut runner, _stopped) = holding(dir.path(), core, run, claim);
        runner.policy = Some(capacity::Policy::default());
        let measured = |pressure, free: u32| Live {
            warm: Vec::new(),
            avail_memory_mib: free.into(),
            avail_cpus: free.into(),
            free_gpus: Vec::new(),
            pressure,
            build_runs: 0,
            unrealized_memory_mib: 0,
            disk_mib: None,
            cap: None,
            idle_memory_mib: None,
        };
        for cause in ["a full disk", "a cleanup that failed"] {
            if cause == "a full disk" {
                let until = std::time::Instant::now() + Duration::from_secs(600);
                *runner.no_room.lock().unwrap() = Some(until);
            } else {
                *runner.no_room.lock().unwrap() = None;
                let hold = ReclaimingHold { _workspace: None, charge: None, gpu: None, blocks_admission: true };
                runner.reclaiming_holds.lock().unwrap().insert((Uuid::new_v4(), 1), hold);
            }
            for (level, free, told) in [
                (Pressure::Ok, 8, Pressure::Backpressure),
                (Pressure::Drain, 0, Pressure::Drain),
            ] {
                runner.pressure.measured = Some(measured(level, free));
                let room = runner.available_room().await;
                runner.poll_once(room).await;
                let poll = polls.recv().await.unwrap();
                let live: Live = serde_json::from_value(poll["live"].clone()).unwrap();
                assert_eq!(poll["room"], 0);
                assert_eq!(poll["claims"][0]["run"], serde_json::json!(run), "set-up: no run is held");
                assert!(live.is_valid(), "the core refuses the poll after {cause}, so the held run loses its lease");
                assert_eq!(live.pressure, told, "the core is told another level after {cause}");
            }
        }
        serving.abort();
    }

    #[tokio::test]
    async fn a_long_sweep_renews_and_stops_runs_without_offering_room() {
        use axum::{Json, Router, routing::post};
        let dir = test_support::TempDir::new("long-sweep");
        let (run, claim) = (Uuid::new_v4(), Uuid::new_v4());
        let (polls, mut polled) = mpsc::unbounded_channel();
        let server = Router::new().route(
            "/api/lina/node/poll",
            post(move |Json(body): Json<serde_json::Value>| async move {
                let stop = if body["claims"][0].is_null() { vec![] } else { vec![run] };
                polls.send(body).unwrap();
                Json(serde_json::json!({
                    "prepare": null,
                    "protected": "unknown",
                    "run": null,
                    "stop": stop,
                    "notes": [],
                    "lease": 0.03,
                }))
            }),
        );
        let (core, serving) = serve(server).await;
        let (mut runner, mut stopped) = holding(dir.path(), core, run, claim);
        runner.held.get_mut(&run).unwrap().accepted.get_or_init(|| ());
        // Without a floor for free disk, which alone would report no CPUs on a small temp folder.
        runner.policy = Some(capacity::Policy {
            floor_mib: 0,
            ..Default::default()
        });
        // No such helper: the sweep ends at once when it gets the gate, and touches nothing of this machine.
        runner.mac_account = Some(mac_slot::MacAccountConfig {
            helper: Some(dir.path().join("none")),
            home_root: None,
        });
        let gate = Arc::clone(&runner.sweep_gate).lock_owned().await;
        let bodies = async {
            let bodies = [polled.recv().await.unwrap(), polled.recv().await.unwrap()];
            drop(gate);
            bodies
        };
        let ((), bodies) = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(runner.sweep(), bodies)
        })
        .await
        .expect("the node did not poll during its sweep");
        assert_eq!(bodies[0]["claims"], serde_json::json!([{"run": run, "claim": claim}]));
        assert!(stopped.try_recv().is_ok());
        for body in bodies {
            assert_eq!(body["room"], 0);
            assert_eq!(body["live"]["avail_cpus"], 0.0);
            assert_eq!(body["live"]["free_gpus"], serde_json::json!([]));
        }
        serving.abort();
    }

    #[tokio::test]
    async fn stopped_unaccepted_preparation_while_full_repolls_immediately() {
        use axum::{Json, Router, routing::post};
        let dir = test_support::TempDir::new("stop-unaccepted-repoll");
        let run = Uuid::new_v4();
        let claim = Uuid::new_v4();
        let server = Router::new().route(
            "/api/lina/node/poll",
            post(move || async move {
                Json(serde_json::json!({
                    "prepare": null,
                    "protected": "unknown",
                    "run": null,
                    "stop": [run],
                    "notes": [],
                    "lease": 90.0,
                }))
            }),
        );
        let (core, serving) = serve(server).await;
        let (mut runner, mut stopped) = holding(dir.path(), core, run, claim);
        let (wait, epoch) = drain_poll(&mut runner).await;
        assert!(runner.held.is_empty());
        assert!(stopped.try_recv().is_ok());
        assert_eq!((wait, epoch), (Duration::ZERO, None));
        serving.abort();

        assert_eq!(runner.available_room().await, 1);
        let now = std::time::Instant::now();
        *runner.no_room.lock().unwrap() = Some(now + Duration::from_secs(60));
        assert_eq!(runner.available_room().await, 0, "a node whose disk was full takes the run again");
        *runner.no_room.lock().unwrap() = Some(now);
        // The node asks once for the lock on this folder, and offers no room when it is taken.
        assert!(test_support::freed(&dir.path().join("tasks")), "the first disk check keeps its lock");
        assert_eq!(runner.available_room().await, 1, "the node never takes a run again");
    }

    #[tokio::test]
    async fn sweep_grace_accounts_for_elapsed_time_since_last_poll() {
        let dir = test_support::TempDir::new("sweep-grace");
        let (core, serving) = serve(axum::Router::new()).await;
        let mut runner = runner(dir.path(), core);
        assert_eq!(runner.sweep_grace(), SWEEP_GRACE);

        runner.last_poll = Some((std::time::Instant::now(), Duration::from_secs(60)));
        assert_eq!(runner.sweep_grace(), SWEEP_GRACE);

        runner.last_poll = Some((
            std::time::Instant::now() - Duration::from_secs(2),
            Duration::from_millis(666),
        ));
        assert_eq!(runner.sweep_grace(), Duration::from_millis(20));

        runner.last_poll = Some((std::time::Instant::now(), Duration::from_millis(120)));
        let grace = runner.sweep_grace();
        assert!(
            grace >= Duration::from_millis(20) && grace <= Duration::from_millis(120),
            "unexpected grace: {grace:?}"
        );
        serving.abort();
    }

    #[tokio::test]
    async fn a_busy_disk_gate_shortens_the_next_poll_without_marking_the_node_full() {
        use axum::{Json, Router, extract::State, routing::post};
        let dir = test_support::TempDir::new("busy-disk-gate");
        let rooms = Arc::new(Mutex::new(Vec::new()));
        let server = Router::new()
            .route(
                "/api/lina/node/poll",
                post(
                    move |State(rooms): State<Arc<Mutex<Vec<u64>>>>,
                          Json(poll): Json<serde_json::Value>| async move {
                        rooms.lock().unwrap().push(poll["room"].as_u64().unwrap());
                        Json(serde_json::json!({
                            "prepare": null, "protected": "unknown", "run": null, "stop": [],
                            "notes": [], "lease": 90.0,
                        }))
                    },
                ),
            )
            .with_state(Arc::clone(&rooms));
        let (core, serving) = serve(server).await;
        let mut runner = runner(dir.path(), core);

        let gate = disk::Lock::Gate.hold(dir.path(), "another holder").unwrap();
        let (wait, epoch) = drain_poll(&mut runner).await;
        assert!(
            wait <= Duration::from_secs(1),
            "expected wait <= 1s when gate is busy, got {wait:?}"
        );
        assert!(epoch.is_none());
        assert!(!runner.full, "busy gate must not mark the node full");
        assert_eq!(rooms.lock().unwrap().last().copied(), Some(0));

        drop(gate);
        assert_eq!(runner.available_room().await, 1);
        assert!(!runner.full);
        let (wait, _) = drain_poll(&mut runner).await;
        assert!(
            wait > Duration::from_secs(1),
            "expected normal idle wait after gate release, got {wait:?}"
        );
        assert_eq!(rooms.lock().unwrap().last().copied(), Some(1));
        serving.abort();
    }

    #[tokio::test]
    async fn drain_poll_shortens_wait_when_gate_is_busy_after_a_claim() {
        let mut driver = FakePollDriver::new(2, [FakeReply::Run(None)]);
        driver.lease_secs = 90.0;
        driver.busy_after = Some(1);
        let (wait, epoch) = drain_poll(&mut driver).await;
        assert_eq!(driver.held.len(), 1);
        assert_eq!(driver.seen_avail, vec![2]);
        assert_eq!((wait, epoch), (Duration::from_secs(1), None));
    }
}
