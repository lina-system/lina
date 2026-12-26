//! Owner labels and write-ahead local ledger for run-created objects (docs/core/machines.md, lina#1035).
//!
//! Every object a run creates on a node carries `lina.run`, `lina.goal`, and `lina.expires`
//! (container, volume, network, built image) or sits under one per-run folder beside `owner.json`
//! (temporary folder). The node appends and syncs the local ledger entry before creating the object,
//! and refuses to create any object it cannot label.

#![allow(
    dead_code,
    reason = "shared ledger and labeling helpers used across platform slot modules and integration tests"
)]

use std::collections::HashSet;
use std::env;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::reclaim::{ProcessIdentity, ResourcePhase};

pub const RUN_LABEL: &str = "lina.run";
pub const GOAL_LABEL: &str = "lina.goal";
pub const EXPIRES_LABEL: &str = "lina.expires";
pub const NODE_LABEL: &str = "lina.node";
pub const CLAIM_GEN_LABEL: &str = "lina.claim_generation";

pub const LEDGER_FILE: &str = "ledger.jsonl";
/// Names of the container runtimes this node's runs have used, one per line. Absent until the first.
pub const USED_RUNTIMES_FILE: &str = "container-runtimes";
pub const RUNS_DIR: &str = "runs";
pub const OWNER_FILE: &str = "owner.json";
pub const TEMP_SUBDIR: &str = "tmp";
pub const BIN_SUBDIR: &str = "bin";

const RESERVED_LABELS: [&str; 5] = [
    RUN_LABEL,
    GOAL_LABEL,
    EXPIRES_LABEL,
    NODE_LABEL,
    CLAIM_GEN_LABEL,
];
/// Container runtimes a run may create objects in.
pub const OCI_RUNTIMES: [&str; 2] = ["docker", "podman"];
const OCI_BINARIES: [&str; 4] = ["docker", "podman", "docker-compose", "podman-compose"];

#[derive(Debug, thiserror::Error)]
pub enum OwnerError {
    #[error("cannot label object: {reason}")]
    Unlabelled { reason: String },
    #[error("could not record ledger entry: {0}")]
    Ledger(io::Error),
    #[error("could not create {kind} {id}: {source}")]
    Create {
        kind: ObjectKind,
        id: String,
        #[source]
        source: io::Error,
    },
    #[error("container runtime failed for {kind} {id}: {detail}")]
    Runtime {
        kind: ObjectKind,
        id: String,
        detail: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectKind {
    Container,
    Volume,
    Network,
    Image,
    TempDir,
    Account,
    Process,
}

impl ObjectKind {
    fn crash_stage(self) -> &'static str {
        match self {
            Self::Container => "ledger_container",
            Self::Volume => "ledger_volume",
            Self::Network => "ledger_network",
            Self::Image => "ledger_image",
            Self::TempDir => "ledger_temp_dir",
            Self::Account => "ledger_account",
            Self::Process => "ledger_process",
        }
    }
}

impl fmt::Display for ObjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::Container => "container",
            Self::Volume => "volume",
            Self::Network => "network",
            Self::Image => "image",
            Self::TempDir => "temp_dir",
            Self::Account => "account",
            Self::Process => "process",
        };
        f.write_str(name)
    }
}

/// Returns a stable, filesystem-derived node identifier for `lina.node` ownership labels.
pub fn node_id_for_folder(node_folder: &Path) -> String {
    let canonical = fs::canonicalize(node_folder).unwrap_or_else(|_| node_folder.to_path_buf());
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    base16ct::lower::encode_string(&digest[..16])
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Owner {
    pub run: Uuid,
    pub goal: Uuid,
    /// Unix timestamp in seconds (UTC) after which the object is reclaimable.
    pub expires: i64,
    /// Stable node identifier restricting runtime discovery to this node's owned resources.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// Monotonic assignment number from `goals.runs.claim_generation` (lina#1036).
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub claim_generation: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

impl Owner {
    pub fn new(run: Uuid, goal: Option<Uuid>, expires: i64) -> Result<Self, OwnerError> {
        if run.is_nil() {
            return Err(OwnerError::Unlabelled {
                reason: "run id is nil".to_owned(),
            });
        }
        let goal = goal
            .filter(|id| !id.is_nil())
            .ok_or_else(|| OwnerError::Unlabelled {
                reason: "run has no goal id".to_owned(),
            })?;
        if expires <= 0 {
            return Err(OwnerError::Unlabelled {
                reason: "expiry timestamp must be positive".to_owned(),
            });
        }
        Ok(Self {
            run,
            goal,
            expires,
            node: None,
            claim_generation: 0,
        })
    }

    pub fn for_run(run: Uuid, goal: Option<Uuid>, ttl: Duration) -> Result<Self, OwnerError> {
        let secs = i64::try_from(ttl.as_secs()).unwrap_or(i64::MAX);
        if secs <= 0 {
            return Err(OwnerError::Unlabelled {
                reason: "run ttl must be positive".to_owned(),
            });
        }
        let expires = unix_now().saturating_add(secs);
        Self::new(run, goal, expires)
    }

    pub fn with_node(mut self, node: impl Into<String>) -> Self {
        let node = node.into();
        self.node = (!node.is_empty()).then_some(node);
        self
    }

    pub fn with_claim_generation(mut self, claim_generation: i64) -> Self {
        self.claim_generation = claim_generation.max(0);
        self
    }

    pub fn labels(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::with_capacity(5);
        out.push((RUN_LABEL, self.run.to_string()));
        out.push((GOAL_LABEL, self.goal.to_string()));
        out.push((EXPIRES_LABEL, self.expires.to_string()));
        if let Some(node) = &self.node
            && !node.is_empty()
        {
            out.push((NODE_LABEL, node.clone()));
        }
        if self.claim_generation > 0 {
            out.push((CLAIM_GEN_LABEL, self.claim_generation.to_string()));
        }
        out
    }

    pub fn label_args(&self) -> Vec<String> {
        let labels = self.labels();
        let mut args = Vec::with_capacity(labels.len() * 2);
        for (key, value) in labels {
            args.push("--label".to_owned());
            args.push(format!("{key}={value}"));
        }
        args
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub kind: ObjectKind,
    pub id: String,
    pub owner: Owner,
    pub recorded_at: i64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub bytes: u64,
    #[serde(default)]
    pub phase: ResourcePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub reclaimed_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<ProcessIdentity>,
    /// Path or `PATH` name of the container runtime that holds the object, or that mounted a warm
    /// layer's folder. Absent for other kinds and in entries older than lina#2344.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct Ledger {
    path: PathBuf,
}

impl Ledger {
    pub fn in_folder(node_folder: &Path) -> Self {
        Self {
            path: node_folder.join(LEDGER_FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one entry and fsyncs both the ledger file and its parent directory before returning.
    pub fn record(
        &self,
        kind: ObjectKind,
        id: impl Into<String>,
        owner: &Owner,
    ) -> Result<LedgerEntry, OwnerError> {
        self.record_full(kind, id, owner, 0, None, None)
    }

    /// Appends an entry that only `runtime` can check and remove, and fsyncs before returning.
    pub fn record_in_runtime(
        &self,
        kind: ObjectKind,
        id: impl Into<String>,
        owner: &Owner,
        runtime: &Path,
    ) -> Result<LedgerEntry, OwnerError> {
        self.record_full(kind, id, owner, 0, None, Some(runtime))
    }

    /// Appends a sized resource entry and fsyncs both the ledger file and its parent directory.
    pub fn record_with_size(
        &self,
        kind: ObjectKind,
        id: impl Into<String>,
        owner: &Owner,
        bytes: u64,
    ) -> Result<LedgerEntry, OwnerError> {
        self.record_full(kind, id, owner, bytes, None, None)
    }

    /// Appends a native child process identity entry and fsyncs before returning.
    pub fn record_process(
        &self,
        id: impl Into<String>,
        owner: &Owner,
        process: ProcessIdentity,
    ) -> Result<LedgerEntry, OwnerError> {
        self.record_full(ObjectKind::Process, id, owner, 0, Some(process), None)
    }

    fn record_full(
        &self,
        kind: ObjectKind,
        id: impl Into<String>,
        owner: &Owner,
        bytes: u64,
        process: Option<ProcessIdentity>,
        runtime: Option<&Path>,
    ) -> Result<LedgerEntry, OwnerError> {
        let entry = LedgerEntry {
            kind,
            id: id.into(),
            owner: owner.clone(),
            recorded_at: unix_now(),
            bytes,
            phase: ResourcePhase::Preparing,
            last_checked_at: None,
            remaining_ids: Vec::new(),
            reclaimed_bytes: 0,
            cleanup_error: None,
            process,
            runtime: runtime.map(Path::to_path_buf),
        };
        if let Some(runtime) = runtime {
            self.remember_runtime(runtime).map_err(OwnerError::Ledger)?;
        }
        self.append_synced(&entry)?;
        Ok(entry)
    }

    /// Keeps the name of a runtime for good. An entry goes once its object is missing, but a build that
    /// outlives its run, a second image under one tag or a renamed container can still be there.
    pub fn remember_runtime(&self, runtime: &Path) -> io::Result<()> {
        let Some(name) = runtime.file_name().and_then(|n| n.to_str()) else {
            return Ok(());
        };
        let path = self.path.with_file_name(USED_RUNTIMES_FILE);
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("ledger path has no parent"))?;
        fs::create_dir_all(parent)?;
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&path)?;
        file.lock()?;
        let mut kept = Vec::new();
        file.read_to_end(&mut kept)?;
        if kept
            .split(|b| *b == b'\n')
            .any(|line| line == name.as_bytes())
        {
            return Ok(());
        }
        // A crash can leave the last name without its line end.
        let gap = if kept.last().is_some_and(|b| *b != b'\n') {
            "\n"
        } else {
            ""
        };
        let written = file
            .write_all(format!("{gap}{name}\n").as_bytes())
            .and_then(|()| file.sync_all());
        if let Err(err) = written {
            file.set_len(kept.len() as u64)?;
            return Err(err);
        }
        sync_dir(parent)
    }

    /// Names given to [`Self::remember_runtime`].
    pub fn used_runtimes(&self) -> io::Result<Vec<String>> {
        let mut file = match File::open(self.path.with_file_name(USED_RUNTIMES_FILE)) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        file.lock_shared()?;
        let mut kept = Vec::new();
        file.read_to_end(&mut kept)?;
        let kept = String::from_utf8_lossy(&kept);
        Ok(kept.lines().map(str::to_owned).collect())
    }

    fn append_synced(&self, entry: &LedgerEntry) -> Result<(), OwnerError> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| OwnerError::Ledger(io::Error::other("ledger path has no parent")))?;
        fs::create_dir_all(parent).map_err(OwnerError::Ledger)?;

        let mut line = serde_json::to_vec(entry)
            .map_err(|e| OwnerError::Ledger(io::Error::other(e.to_string())))?;
        line.push(b'\n');

        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&self.path)
            .map_err(OwnerError::Ledger)?;
        file.lock().map_err(OwnerError::Ledger)?;
        let len = file.metadata().map_err(OwnerError::Ledger)?.len();
        // A power loss or kill can leave the last line without its newline; trim it before writing.
        let keep = complete_len(&mut file, len).map_err(OwnerError::Ledger)?;
        if keep < len {
            file.set_len(keep).map_err(OwnerError::Ledger)?;
        }
        file.seek(SeekFrom::Start(keep))
            .map_err(OwnerError::Ledger)?;
        if let Err(err) = file.write_all(&line).and_then(|()| file.sync_all()) {
            // Half a line, as a full disk leaves it, would make the whole ledger unreadable.
            return Err(OwnerError::Ledger(match file.set_len(keep) {
                Ok(()) => err,
                Err(undo) => io::Error::other(format!("{err}; ledger not restored: {undo}")),
            }));
        }
        sync_dir(parent).map_err(OwnerError::Ledger)?;
        let _ = file.unlock();
        Ok(())
    }

    /// Updates matching entries in place under the ledger file lock and fsyncs.
    pub fn mutate_entries(&self, mut f: impl FnMut(&mut LedgerEntry) -> bool) -> io::Result<()> {
        let mut file = match OpenOptions::new().read(true).write(true).open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        file.lock()?;
        let mut raw = Vec::new();
        file.read_to_end(&mut raw)?;
        let mut out = Vec::new();
        for (_, mut entry) in parse_ledger_lines(&raw)? {
            if f(&mut entry) {
                let encoded = serde_json::to_vec(&entry)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                out.extend_from_slice(&encoded);
                out.push(b'\n');
            }
        }
        rewrite_or_restore(&mut file, &raw, &out)?;
        let _ = file.unlock();
        Ok(())
    }

    /// Advances all entries of `(run, claim_generation)` to `phase` (never regressing `Reclaiming`).
    pub fn set_phase(
        &self,
        run: Uuid,
        claim_generation: i64,
        phase: ResourcePhase,
    ) -> io::Result<()> {
        self.mutate_entries(|entry| {
            if entry.owner.run == run && entry.owner.claim_generation == claim_generation {
                if phase == ResourcePhase::Active && entry.phase == ResourcePhase::Reclaiming {
                    return true;
                }
                entry.phase = phase;
            }
            true
        })
    }

    pub fn read_all(&self) -> io::Result<Vec<LedgerEntry>> {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        // Reservation readers must not see a partial append or the empty
        // interval during sweep compaction.
        file.lock_shared()?;
        let mut raw = Vec::new();
        file.read_to_end(&mut raw)?;
        file.unlock()?;
        parse_ledger_lines(&raw).map(|rows| rows.into_iter().map(|(_, entry)| entry).collect())
    }

    /// Claims `dir`, a canonical path, for removal. `None` when a live owner recorded it as its temp folder.
    ///
    /// The entry is written before the folder and `owner.json` after it, so the ledger names the live
    /// owner even while `owner.json` is still missing. A run that records `dir` after this read waits
    /// for the claim in `prepare_run_temp` and then creates the folder anew.
    pub fn claim_dead_temp_dir(
        &self,
        dir: &Path,
        is_live: impl Fn(&Owner) -> bool,
    ) -> io::Result<Option<FolderClaim>> {
        let claim = FolderClaim::take(dir);
        let live = self.read_all()?.iter().any(|entry| {
            entry.kind == ObjectKind::TempDir
                && is_live(&entry.owner)
                && fs::canonicalize(&entry.id).is_ok_and(|path| path == dir)
        });
        Ok((!live).then_some(claim))
    }

    /// Whether any entry in the ledger for `(kind, id)` belongs to a live owner.
    pub fn has_live_entry(
        &self,
        kind: ObjectKind,
        id: &str,
        is_live: impl Fn(&Owner) -> bool,
    ) -> io::Result<bool> {
        Ok(self
            .read_all()?
            .iter()
            .any(|entry| entry.kind == kind && entry.id == id && is_live(&entry.owner)))
    }

    /// Rewrites the ledger in place under its file lock, keeping only entries for which `keep` returns true.
    pub fn retain(&self, mut keep: impl FnMut(&LedgerEntry) -> bool) -> io::Result<()> {
        let mut file = match OpenOptions::new().read(true).write(true).open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        file.lock()?;
        let mut raw = Vec::new();
        file.read_to_end(&mut raw)?;
        let mut out = Vec::new();
        for (line, entry) in parse_ledger_lines(&raw)? {
            if keep(&entry) {
                out.extend_from_slice(line.as_bytes());
                out.push(b'\n');
            }
        }
        rewrite_or_restore(&mut file, &raw, &out)?;
        let _ = file.unlock();
        Ok(())
    }
}

/// Byte length up to and including the last newline, ignoring an unfinished trailing line.
fn complete_len(file: &mut File, len: u64) -> io::Result<u64> {
    const CHUNK: u64 = 4096;
    let mut end = len;
    let mut buf = [0u8; CHUNK as usize];
    while end > 0 {
        let start = end.saturating_sub(CHUNK);
        let take = (end - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut buf[..take])?;
        if let Some(pos) = buf[..take].iter().rposition(|&b| b == b'\n') {
            return Ok(start + pos as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

/// Parses every newline-terminated line in `raw`, ignoring an unfinished final line.
fn parse_ledger_lines(raw: &[u8]) -> io::Result<Vec<(&str, LedgerEntry)>> {
    let complete = match raw.iter().rposition(|&b| b == b'\n') {
        Some(end) => &raw[..=end],
        None => &[],
    };
    let text =
        std::str::from_utf8(complete).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let entry: LedgerEntry = serde_json::from_str(line)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        rows.push((line, entry));
    }
    Ok(rows)
}

/// Replaces the ledger's bytes, putting `old` back when the disk does not take `new` in full.
fn rewrite_or_restore(file: &mut File, old: &[u8], new: &[u8]) -> io::Result<()> {
    let mut put = |bytes: &[u8]| {
        file.seek(SeekFrom::Start(0))?;
        file.set_len(0)?;
        file.write_all(bytes)?;
        file.sync_all()
    };
    let Err(err) = put(new) else {
        return Ok(());
    };
    put(old).map_err(|undo| io::Error::other(format!("{err}; ledger not restored: {undo}")))?;
    Err(err)
}

/// The run folders this process is creating or removing. A second node process on the same node folder would take these
/// runs for ended ones anyway, and a lock on the run folder itself could be held by a process that outlived its run.
static CLAIMED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static RELEASED: Condvar = Condvar::new();

/// The right to create or remove one run's folder, until it is dropped.
pub struct FolderClaim(PathBuf);

impl FolderClaim {
    fn take(dir: &Path) -> Self {
        let claimed = CLAIMED.lock().unwrap_or_else(PoisonError::into_inner);
        let mut claimed = RELEASED
            .wait_while(claimed, |claimed| claimed.iter().any(|path| path == dir))
            .unwrap_or_else(PoisonError::into_inner);
        claimed.push(dir.to_owned());
        Self(dir.to_owned())
    }
}

impl Drop for FolderClaim {
    fn drop(&mut self) {
        CLAIMED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|path| *path != self.0);
        RELEASED.notify_all();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunTemp {
    pub root: PathBuf,
    pub owner_file: PathBuf,
    pub tmp: PathBuf,
    pub bin: PathBuf,
}

impl RunTemp {
    pub fn read_owner(run_root: &Path) -> io::Result<Owner> {
        let bytes = fs::read(run_root.join(OWNER_FILE))?;
        serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Installs per-run `docker`/`podman` shims under `runs/<run_id>/bin` that route creation
    /// commands through `lina-node oci-wrap` and the node process's write-ahead ledger server.
    pub fn install_oci_shims(&self, ledger_endpoint: &str, ledger_token: &str) -> io::Result<bool> {
        let exe = fs::canonicalize(env::current_exe()?)?;
        let path_var = env::var_os("PATH").unwrap_or_default();
        let mut installed = false;
        for name in OCI_BINARIES {
            let Some(real_bin) = find_on_path(&path_var, name, &self.bin) else {
                continue;
            };
            fs::create_dir_all(&self.bin)?;
            let shim = self.bin.join(name);
            let script = format!(
                "#!/bin/sh\nexec {} oci-wrap {} {} {} {} \"$@\"\n",
                shell_quote(&exe.to_string_lossy()),
                shell_quote(ledger_endpoint),
                shell_quote(ledger_token),
                shell_quote(&self.root.to_string_lossy()),
                shell_quote(&real_bin.to_string_lossy()),
            );
            fs::write(&shim, script)?;
            fs::set_permissions(&shim, fs::Permissions::from_mode(0o755))?;
            installed = true;
        }
        Ok(installed)
    }
}

pub fn prepare_run_temp(node_folder: &Path, owner: &Owner) -> Result<RunTemp, OwnerError> {
    prepare_run_temp_with_hook(node_folder, owner, |_| Ok(()))
}

pub fn prepare_run_temp_with_hook(
    node_folder: &Path,
    owner: &Owner,
    after_ledger: impl FnOnce(&LedgerEntry) -> Result<(), OwnerError>,
) -> Result<RunTemp, OwnerError> {
    fs::create_dir_all(node_folder.join(RUNS_DIR)).map_err(OwnerError::Ledger)?;
    let abs_node = fs::canonicalize(node_folder).map_err(OwnerError::Ledger)?;
    // Canonical like the path a sweep claims, also when `runs` is a link to another disk.
    let runs_dir = fs::canonicalize(abs_node.join(RUNS_DIR)).map_err(OwnerError::Ledger)?;
    let root = runs_dir.join(owner.run.to_string());
    let owner_file = root.join(OWNER_FILE);
    let tmp = root.join(TEMP_SUBDIR);
    let bin = root.join(BIN_SUBDIR);
    let id = root.to_string_lossy().into_owned();

    let ledger = Ledger::in_folder(&abs_node);
    let entry = ledger.record(ObjectKind::TempDir, id.clone(), owner)?;
    crash_seam(ObjectKind::TempDir.crash_stage());
    after_ledger(&entry)?;

    // A sweep may be removing an ended generation's folder at this path. Claim the folder until it is
    // complete; the sweep then finds the entry recorded above.
    let _claim = FolderClaim::take(&root);
    fs::create_dir_all(&root).map_err(|source| OwnerError::Create {
        kind: ObjectKind::TempDir,
        id: id.clone(),
        source,
    })?;
    let payload = serde_json::to_vec_pretty(owner).map_err(|e| OwnerError::Create {
        kind: ObjectKind::TempDir,
        id: id.clone(),
        source: io::Error::other(e.to_string()),
    })?;
    write_synced_atomic(&owner_file, &payload).map_err(|source| OwnerError::Create {
        kind: ObjectKind::TempDir,
        id: id.clone(),
        source,
    })?;
    crash_seam("owner_file");

    // The run's TMPDIR. A node's umask (0002 under a user service) would leave it group-writable, which omo refuses
    // and which lets the group hand the run files (lina#2085).
    fs::create_dir_all(&tmp)
        .and_then(|()| fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700)))
        .map_err(|source| OwnerError::Create {
            kind: ObjectKind::TempDir,
            id: id.clone(),
            source,
        })?;
    sync_dir(&root).map_err(|source| OwnerError::Create {
        kind: ObjectKind::TempDir,
        id,
        source,
    })?;

    Ok(RunTemp {
        root,
        owner_file,
        tmp,
        bin,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerOp {
    Create,
    Run,
}

impl ContainerOp {
    fn as_str(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Run => "run",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectSpec {
    Container {
        name: String,
        op: ContainerOp,
        args: Vec<String>,
    },
    Volume {
        name: String,
        args: Vec<String>,
    },
    Network {
        name: String,
        args: Vec<String>,
    },
    Image {
        tag: String,
        context: PathBuf,
        args: Vec<String>,
    },
    /// An object the node cannot attach owner labels to; refused before creation.
    Unlabellable {
        kind: String,
        reason: String,
    },
}

impl ObjectSpec {
    fn container_op(&self) -> Option<ContainerOp> {
        match self {
            Self::Container { op, .. } => Some(*op),
            _ => None,
        }
    }

    fn container_mounts(&self) -> Result<ContainerMounts, OwnerError> {
        match self {
            Self::Container { args, .. } => extract_container_mounts(container_options_slice(args)),
            _ => Ok(ContainerMounts::default()),
        }
    }

    fn container_image(&self) -> Option<&str> {
        match self {
            Self::Container { args, .. } => container_image_name(args),
            _ => None,
        }
    }

    fn container_pull_policy(&self) -> Option<&str> {
        match self {
            Self::Container { args, .. } => pull_policy(container_options_slice(args)),
            _ => None,
        }
    }

    pub fn build_args(
        &self,
        owner: &Owner,
    ) -> Result<(ObjectKind, String, Vec<String>), OwnerError> {
        let (kind, id, argv) = match self {
            Self::Unlabellable { kind, reason } => {
                return Err(OwnerError::Unlabelled {
                    reason: format!("cannot attach owner labels to {kind}: {reason}"),
                });
            }
            Self::Container { name, op, args } => {
                if name.trim().is_empty() {
                    return Err(OwnerError::Unlabelled {
                        reason: "container name is empty".to_owned(),
                    });
                }
                let options = container_options_slice(args);
                reject_reserved_labels(options)?;
                extract_container_mounts(options)?;
                let mut argv = vec![op.as_str().to_owned(), "--name".to_owned(), name.clone()];
                argv.extend(owner.label_args());
                argv.extend(args.iter().cloned());
                (ObjectKind::Container, name.clone(), argv)
            }
            Self::Volume { name, args } => {
                if name.trim().is_empty() {
                    return Err(OwnerError::Unlabelled {
                        reason: "volume name is empty".to_owned(),
                    });
                }
                reject_reserved_labels(args)?;
                let mut argv = vec!["volume".to_owned(), "create".to_owned()];
                argv.extend(owner.label_args());
                argv.extend(args.iter().cloned());
                argv.push(name.clone());
                (ObjectKind::Volume, name.clone(), argv)
            }
            Self::Network { name, args } => {
                if name.trim().is_empty() {
                    return Err(OwnerError::Unlabelled {
                        reason: "network name is empty".to_owned(),
                    });
                }
                reject_reserved_labels(args)?;
                let mut argv = vec!["network".to_owned(), "create".to_owned()];
                argv.extend(owner.label_args());
                argv.extend(args.iter().cloned());
                argv.push(name.clone());
                (ObjectKind::Network, name.clone(), argv)
            }
            Self::Image { tag, context, args } => {
                if tag.trim().is_empty() {
                    return Err(OwnerError::Unlabelled {
                        reason: "image tag is empty".to_owned(),
                    });
                }
                reject_reserved_labels(args)?;
                let mut argv = vec!["build".to_owned()];
                argv.extend(owner.label_args());
                argv.push("-t".to_owned());
                argv.push(tag.clone());
                argv.extend(args.iter().cloned());
                argv.push(context.to_string_lossy().into_owned());
                (ObjectKind::Image, tag.clone(), argv)
            }
        };
        verify_labels_present(&argv, owner)?;
        Ok((kind, id, argv))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runtime {
    pub binary: PathBuf,
}

impl Runtime {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
        }
    }

    pub fn supports_labels(
        &self,
        kind: ObjectKind,
        op: Option<ContainerOp>,
    ) -> Result<(), OwnerError> {
        let help_args: &[&str] = match kind {
            ObjectKind::Container => &[op.unwrap_or(ContainerOp::Create).as_str(), "--help"],
            ObjectKind::Volume => &["volume", "create", "--help"],
            ObjectKind::Network => &["network", "create", "--help"],
            ObjectKind::Image => &["build", "--help"],
            ObjectKind::TempDir | ObjectKind::Account | ObjectKind::Process => return Ok(()),
        };
        let output = Command::new(&self.binary)
            .args(help_args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| OwnerError::Unlabelled {
                reason: format!(
                    "runtime {} cannot be probed for --label on {kind}: {e}",
                    self.binary.display()
                ),
            })?;
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if output.status.success() && combined.contains("--label") {
            Ok(())
        } else {
            Err(OwnerError::Unlabelled {
                reason: format!(
                    "runtime {} does not support --label for {kind}",
                    self.binary.display()
                ),
            })
        }
    }

    pub fn create_object(
        &self,
        ledger: &Ledger,
        owner: &Owner,
        spec: &ObjectSpec,
    ) -> Result<LedgerEntry, OwnerError> {
        self.create_object_with_hook_and_env(ledger, owner, spec, &[], |_| Ok(()))
    }

    pub fn create_object_with_env(
        &self,
        ledger: &Ledger,
        owner: &Owner,
        spec: &ObjectSpec,
        env: &[(String, String)],
    ) -> Result<LedgerEntry, OwnerError> {
        self.create_object_with_hook_and_env(ledger, owner, spec, env, |_| Ok(()))
    }

    pub fn create_object_with_hook(
        &self,
        ledger: &Ledger,
        owner: &Owner,
        spec: &ObjectSpec,
        after_ledger: impl FnOnce(&LedgerEntry) -> Result<(), OwnerError>,
    ) -> Result<LedgerEntry, OwnerError> {
        self.create_object_with_hook_and_env(ledger, owner, spec, &[], after_ledger)
    }

    pub fn create_object_with_hook_and_env(
        &self,
        ledger: &Ledger,
        owner: &Owner,
        spec: &ObjectSpec,
        env: &[(String, String)],
        after_ledger: impl FnOnce(&LedgerEntry) -> Result<(), OwnerError>,
    ) -> Result<LedgerEntry, OwnerError> {
        let (kind, id, mut argv) = spec.build_args(owner)?;
        let mounts = spec.container_mounts()?;
        self.supports_labels(kind, spec.container_op())?;
        if kind == ObjectKind::Container {
            for vol in &mounts.named_volumes {
                verify_volume_owner(&self.binary, &[], vol, owner)?;
            }
            let image = spec
                .container_image()
                .ok_or_else(|| OwnerError::Unlabelled {
                    reason: "container command has no image name".to_owned(),
                })?;
            if spec.container_pull_policy() == Some("always") {
                pull_image(&self.binary, &[], image)?;
            }
            let image_id = verify_image_volumes(&self.binary, &[], image, &mounts.targets)?;
            argv = pin_container_argv(argv, &image_id);
        }

        let entry = ledger.record_in_runtime(kind, id.clone(), owner, &self.binary)?;
        crash_seam(kind.crash_stage());
        after_ledger(&entry)?;

        let mut cmd = Command::new(&self.binary);
        cmd.args(&argv).stdin(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let output = cmd.output().map_err(|source| OwnerError::Create {
            kind,
            id: id.clone(),
            source,
        })?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            return Err(OwnerError::Runtime {
                kind,
                id,
                detail: if detail.is_empty() {
                    format!("exit status {}", output.status)
                } else {
                    detail
                },
            });
        }
        Ok(entry)
    }
}

fn reject_reserved_labels(args: &[String]) -> Result<(), OwnerError> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let candidate = if arg == "--label" || arg == "-l" {
            iter.next().map(String::as_str)
        } else if let Some(val) = arg.strip_prefix("--label=") {
            Some(val)
        } else {
            arg.strip_prefix("-l=")
        };
        if let Some(label) = candidate {
            let key = label.split_once('=').map_or(label, |(k, _)| k);
            if RESERVED_LABELS.contains(&key) {
                return Err(OwnerError::Unlabelled {
                    reason: format!("caller arguments may not override {key}"),
                });
            }
        }
    }
    Ok(())
}

fn verify_labels_present(argv: &[String], owner: &Owner) -> Result<(), OwnerError> {
    for (key, value) in owner.labels() {
        let expected = format!("{key}={value}");
        let found = argv
            .windows(2)
            .any(|pair| pair[0] == "--label" && pair[1] == expected);
        if !found {
            return Err(OwnerError::Unlabelled {
                reason: format!("missing required owner label {key}"),
            });
        }
    }
    Ok(())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

pub(crate) fn write_synced_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("target file has no parent"))?;
    let staging = parent.join(format!(".owner-{}.tmp", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&staging)?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&staging);
        return Err(e);
    }
    drop(file);
    fs::rename(&staging, path)?;
    sync_dir(parent)
}

#[cfg(feature = "test-tools")]
fn crash_seam(stage: &str) {
    if std::env::var("LINA_NODE_KILL_AFTER").as_deref() == Ok(stage) {
        if let Ok(raw) = i32::try_from(std::process::id())
            && let Some(pid) = rustix::process::Pid::from_raw(raw)
            && rustix::process::kill_process(pid, rustix::process::Signal::KILL).is_ok()
        {
            // On multithreaded runtimes (notably macOS/XNU), kill(getpid(), SIGKILL) can
            // return to the calling thread while another thread handles process teardown.
            // Sleep until the kernel terminates the process so this thread cannot race
            // into abort() (SIGABRT) or continue past the crash seam.
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        }
        std::process::abort();
    }
}

#[cfg(not(feature = "test-tools"))]
fn crash_seam(_stage: &str) {}

const LEDGER_IPC_TIMEOUT: Duration = Duration::from_secs(5);
const LEDGER_IPC_MAX_LINE: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct LedgerRequest {
    token: String,
    kind: ObjectKind,
    id: String,
    /// One of [`OCI_RUNTIMES`]. The sweep runs what the ledger names, outside the run's confinement,
    /// so a run may name a runtime but never a path.
    #[serde(default)]
    runtime: String,
    #[serde(default)]
    required_volumes: Vec<String>,
    #[serde(default)]
    confirm_volume: bool,
}

#[derive(Serialize, Deserialize)]
struct LedgerResponse {
    ok: bool,
    #[serde(default)]
    unlabelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Per-run loopback IPC server owned by the node process. Confined child shims (`oci-wrap`)
/// send write-ahead ledger requests here so the node process writes and syncs
/// `<node_root>/ledger.jsonl` outside the child's filesystem confinement.
pub struct LedgerServer {
    addr: SocketAddr,
    token: String,
    task: tokio::task::JoinHandle<()>,
}

impl LedgerServer {
    pub async fn start(node_folder: PathBuf, owner: Owner) -> io::Result<Self> {
        let abs_node = fs::canonicalize(&node_folder).unwrap_or(node_folder);
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let expected = token.clone();
        let owned_volumes = Arc::new(Mutex::new(HashSet::<String>::new()));
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let node = abs_node.clone();
                let run_owner = owner.clone();
                let tok = expected.clone();
                let volumes = Arc::clone(&owned_volumes);
                tokio::spawn(async move {
                    let _ = handle_ledger_conn(stream, node, run_owner, tok, volumes).await;
                });
            }
        });
        Ok(Self { addr, token, task })
    }

    pub fn endpoint(&self) -> String {
        self.addr.to_string()
    }

    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for LedgerServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Validates that `dir` is a direct child directory of `<node_folder>/runs`,
/// `<node_folder>/warm/runs`, or the persisted node-bound warm root's `runs/`
/// (`warm-root.json`, verified via `<warm_root>/node == node_id_for_folder(node_folder)`).
/// Returns `Ok(Some(canon_dir))` when it exists and is safe to delete, `Ok(None)` when absent
/// under an allowed parent, or `Err(...)` when the path is outside node-owned runs/ or is a symlink.
pub(crate) fn owned_run_temp_dir(
    node_folder: &Path,
    dir: &Path,
) -> Result<Option<PathBuf>, String> {
    use std::path::Component;
    let is_normal_leaf = dir
        .components()
        .next_back()
        .is_some_and(|c| matches!(c, Component::Normal(_)));
    if !is_normal_leaf {
        return Err(format!(
            "refusing temp dir outside node runs/: {}",
            dir.display()
        ));
    }
    let canon_node = fs::canonicalize(node_folder).unwrap_or_else(|_| node_folder.to_path_buf());
    let mut raw_parents = vec![
        node_folder.join(RUNS_DIR),
        node_folder.join("warm").join(RUNS_DIR),
    ];
    let mut fallback_parents = vec![
        canon_node.join(RUNS_DIR),
        canon_node.join("warm").join(RUNS_DIR),
    ];
    if let Ok(raw) = fs::read(node_folder.join("warm-root.json"))
        && let Ok(warm_root) = serde_json::from_slice::<PathBuf>(&raw)
        && warm_root.is_absolute()
        && fs::read_to_string(warm_root.join("node")).ok().as_deref()
            == Some(node_id_for_folder(node_folder).as_str())
    {
        let warm_runs = warm_root.join(RUNS_DIR);
        let not_symlink = fs::symlink_metadata(&warm_runs)
            .map(|m| m.is_dir() && !m.file_type().is_symlink())
            .unwrap_or(true);
        if not_symlink {
            if let Ok(canon_warm) = fs::canonicalize(&warm_root) {
                fallback_parents.push(canon_warm.join(RUNS_DIR));
            }
            raw_parents.push(warm_runs);
        }
    }
    let mut canon_parents = Vec::new();
    for parent in &raw_parents {
        match fs::canonicalize(parent) {
            Ok(p) => canon_parents.push(p),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("canonicalize {}: {err}", parent.display())),
        }
    }
    let parent_matches = |parent: &Path| -> bool {
        if raw_parents.iter().any(|p| p.as_path() == parent)
            || fallback_parents.iter().any(|p| p.as_path() == parent)
            || canon_parents.iter().any(|p| p.as_path() == parent)
        {
            return true;
        }
        fs::canonicalize(parent)
            .ok()
            .is_some_and(|canon| canon_parents.contains(&canon))
    };
    let meta = match fs::symlink_metadata(dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return if dir.parent().is_some_and(parent_matches) {
                Ok(None)
            } else {
                Err(format!(
                    "refusing temp dir outside node runs/: {}",
                    dir.display()
                ))
            };
        }
        Err(err) => return Err(format!("stat {}: {err}", dir.display())),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(format!(
            "refusing non-directory or symlink temp dir: {}",
            dir.display()
        ));
    }
    let canon_dir =
        fs::canonicalize(dir).map_err(|e| format!("canonicalize {}: {e}", dir.display()))?;
    if !canon_dir
        .parent()
        .is_some_and(|p| canon_parents.iter().any(|c| c.as_path() == p))
    {
        return Err(format!(
            "refusing temp dir outside node runs/: {}",
            dir.display()
        ));
    }
    Ok(Some(canon_dir))
}

async fn handle_ledger_conn(
    stream: tokio::net::TcpStream,
    node_folder: PathBuf,
    owner: Owner,
    expected_token: String,
    owned_volumes: Arc<Mutex<HashSet<String>>>,
) -> io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as AsyncBufReader};

    let (reader, mut writer) = stream.into_split();
    let mut limited = AsyncBufReader::new(reader.take(LEDGER_IPC_MAX_LINE));
    let mut line = String::new();
    let read_res = tokio::time::timeout(LEDGER_IPC_TIMEOUT, limited.read_line(&mut line)).await;
    let resp = match read_res {
        Ok(Ok(0)) => return Ok(()),
        Ok(Ok(_)) => match serde_json::from_str::<LedgerRequest>(line.trim()) {
            Ok(req) if req.token == expected_token => {
                if req.confirm_volume {
                    owned_volumes
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(req.id);
                    LedgerResponse {
                        ok: true,
                        unlabelled: false,
                        error: None,
                    }
                } else if !matches!(
                    req.kind,
                    ObjectKind::Container
                        | ObjectKind::Volume
                        | ObjectKind::Network
                        | ObjectKind::Image
                ) {
                    LedgerResponse {
                        ok: false,
                        unlabelled: false,
                        error: Some(format!(
                            "ledger IPC accepts only OCI object kinds, got {}",
                            req.kind
                        )),
                    }
                } else if !OCI_RUNTIMES.contains(&req.runtime.as_str()) {
                    LedgerResponse {
                        ok: false,
                        unlabelled: false,
                        error: Some(format!("unknown container runtime {:?}", req.runtime)),
                    }
                } else {
                    let missing_vol = {
                        let vols = owned_volumes
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        req.required_volumes
                            .iter()
                            .find(|v| !vols.contains(v.as_str()))
                            .cloned()
                    };
                    if let Some(vol) = missing_vol {
                        LedgerResponse {
                            ok: false,
                            unlabelled: true,
                            error: Some(format!(
                                "named container volume {vol:?} has not been created with owner labels in this run; create it with `volume create` first"
                            )),
                        }
                    } else {
                        let kind = req.kind;
                        let id = req.id;
                        let recorded = tokio::task::spawn_blocking(move || {
                            Ledger::in_folder(&node_folder).record_in_runtime(
                                kind,
                                id,
                                &owner,
                                Path::new(&req.runtime),
                            )
                        })
                        .await;
                        match recorded {
                            Ok(Ok(_)) => LedgerResponse {
                                ok: true,
                                unlabelled: false,
                                error: None,
                            },
                            Ok(Err(e)) => LedgerResponse {
                                ok: false,
                                unlabelled: false,
                                error: Some(e.to_string()),
                            },
                            Err(e) => LedgerResponse {
                                ok: false,
                                unlabelled: false,
                                error: Some(format!("ledger task failed: {e}")),
                            },
                        }
                    }
                }
            }
            Ok(_) => LedgerResponse {
                ok: false,
                unlabelled: false,
                error: Some("unauthorized ledger request".to_owned()),
            },
            Err(e) => LedgerResponse {
                ok: false,
                unlabelled: false,
                error: Some(format!("invalid ledger request: {e}")),
            },
        },
        Ok(Err(e)) => LedgerResponse {
            ok: false,
            unlabelled: false,
            error: Some(format!("read failed: {e}")),
        },
        Err(_) => LedgerResponse {
            ok: false,
            unlabelled: false,
            error: Some("ledger request timed out".to_owned()),
        },
    };
    let mut encoded = serde_json::to_vec(&resp).map_err(io::Error::other)?;
    encoded.push(b'\n');
    let _ = tokio::time::timeout(LEDGER_IPC_TIMEOUT, writer.write_all(&encoded)).await;
    let _ = writer.shutdown().await;
    Ok(())
}

fn send_ledger_ipc(endpoint: &str, req: &LedgerRequest) -> Result<(), OwnerError> {
    let mut stream = TcpStream::connect(endpoint).map_err(|e| {
        OwnerError::Ledger(io::Error::new(
            e.kind(),
            format!("could not reach node ledger at {endpoint}: {e}"),
        ))
    })?;
    stream
        .set_read_timeout(Some(LEDGER_IPC_TIMEOUT))
        .map_err(OwnerError::Ledger)?;
    stream
        .set_write_timeout(Some(LEDGER_IPC_TIMEOUT))
        .map_err(OwnerError::Ledger)?;
    let mut payload =
        serde_json::to_vec(req).map_err(|e| OwnerError::Ledger(io::Error::other(e.to_string())))?;
    payload.push(b'\n');
    stream.write_all(&payload).map_err(OwnerError::Ledger)?;
    stream.flush().map_err(OwnerError::Ledger)?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line).map_err(OwnerError::Ledger)?;
    if n == 0 {
        return Err(OwnerError::Ledger(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "node ledger closed connection without response",
        )));
    }
    let resp: LedgerResponse = serde_json::from_str(line.trim())
        .map_err(|e| OwnerError::Ledger(io::Error::new(io::ErrorKind::InvalidData, e)))?;
    if resp.ok {
        Ok(())
    } else if resp.unlabelled {
        Err(OwnerError::Unlabelled {
            reason: resp
                .error
                .unwrap_or_else(|| "node ledger rejected unlabelled object".to_owned()),
        })
    } else {
        Err(OwnerError::Ledger(io::Error::other(
            resp.error
                .unwrap_or_else(|| "node ledger rejected request".to_owned()),
        )))
    }
}

fn record_via_ipc(
    endpoint: &str,
    token: &str,
    runtime: &Path,
    kind: ObjectKind,
    id: &str,
    required_volumes: &[String],
) -> Result<(), OwnerError> {
    let req = LedgerRequest {
        token: token.to_owned(),
        kind,
        id: id.to_owned(),
        runtime: runtime
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        required_volumes: required_volumes.to_vec(),
        confirm_volume: false,
    };
    send_ledger_ipc(endpoint, &req)
}

fn confirm_volume_via_ipc(endpoint: &str, token: &str, id: &str) -> Result<(), OwnerError> {
    let req = LedgerRequest {
        token: token.to_owned(),
        kind: ObjectKind::Volume,
        id: id.to_owned(),
        runtime: String::new(),
        required_volumes: Vec::new(),
        confirm_volume: true,
    };
    send_ledger_ipc(endpoint, &req)
}

fn verify_volume_owner(
    real_bin: &Path,
    prefix_args: &[String],
    vol_name: &str,
    owner: &Owner,
) -> Result<(), OwnerError> {
    let mut cmd = Command::new(real_bin);
    cmd.args(prefix_args)
        .args([
            "volume",
            "inspect",
            "--format",
            r#"{{index .Labels "lina.run"}}"#,
            vol_name,
        ])
        .stdin(Stdio::null());
    let output = cmd.output().map_err(|e| OwnerError::Unlabelled {
        reason: format!("could not inspect volume {vol_name:?} for ownership: {e}"),
    })?;
    if !output.status.success() {
        return Err(OwnerError::Unlabelled {
            reason: format!(
                "volume inspect failed for {vol_name:?} (status {})",
                output.status
            ),
        });
    }
    let observed = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let expected = owner.run.to_string();
    if observed != expected {
        return Err(OwnerError::Unlabelled {
            reason: format!(
                "volume {vol_name:?} does not carry {RUN_LABEL}={expected} (got {observed:?})"
            ),
        });
    }
    Ok(())
}

fn pull_image(real_bin: &Path, prefix_args: &[String], image: &str) -> Result<(), OwnerError> {
    let mut cmd = Command::new(real_bin);
    cmd.args(prefix_args)
        .args(["pull", image])
        .stdin(Stdio::null());
    let output = cmd.output().map_err(|e| OwnerError::Unlabelled {
        reason: format!("could not pull image {image:?} before inspection: {e}"),
    })?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(OwnerError::Unlabelled {
            reason: if detail.is_empty() {
                format!(
                    "could not pull image {image:?} before inspection (status {})",
                    output.status
                )
            } else {
                format!("could not pull image {image:?} before inspection: {detail}")
            },
        });
    }
    Ok(())
}

fn verify_image_volumes(
    real_bin: &Path,
    prefix_args: &[String],
    image: &str,
    covered_targets: &HashSet<String>,
) -> Result<String, OwnerError> {
    let mut cmd = Command::new(real_bin);
    cmd.args(prefix_args)
        .args([
            "image",
            "inspect",
            "--format",
            // The volumes are read from the JSON of Config, not by a template path: Docker 29 leaves out the Volumes
            // key of an image that declares none, which fails `.Config.Volumes`, and Podman's Config is a struct,
            // which fails `index` (lina#2083).
            r#"{{.Id}}{{"\n"}}{{json .Config}}"#,
            image,
        ])
        .stdin(Stdio::null());
    let output = cmd.output().map_err(|e| OwnerError::Unlabelled {
        reason: format!("could not inspect image {image:?} for declared volumes: {e}"),
    })?;
    if !output.status.success() {
        return Err(OwnerError::Unlabelled {
            reason: format!(
                "could not inspect image {image:?} for declared volumes (status {}); pull the image before running",
                output.status
            ),
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines = stdout.lines();
    let image_id = lines.next().map(str::trim).unwrap_or_default();
    if image_id.is_empty() || image_id == "<no value>" {
        return Err(OwnerError::Unlabelled {
            reason: format!("image inspect returned no immutable ID for {image:?}"),
        });
    }
    let config = lines.next().map(str::trim).unwrap_or_default();
    let config: serde_json::Value = if config.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(config).map_err(|e| OwnerError::Unlabelled {
            reason: format!("image inspect returned an unreadable config for {image:?}: {e}"),
        })?
    };
    let declared = config
        .get("Volumes")
        .and_then(serde_json::Value::as_object)
        .into_iter()
        .flat_map(|volumes| volumes.keys());
    for volume in declared {
        let target = normalize_mount_target(volume);
        if !covered_targets.contains(&target) {
            return Err(OwnerError::Unlabelled {
                reason: format!(
                    "image {image:?} declares VOLUME {target:?} without an explicit mount; mount a bind path or owned volume at {target:?}"
                ),
            });
        }
    }
    Ok(image_id.to_owned())
}

fn pull_policy(options: &[String]) -> Option<&str> {
    let mut policy = None;
    let mut i = 0;
    while i < options.len() {
        let arg = options[i].as_str();
        if arg == "--pull" && i + 1 < options.len() {
            policy = Some(options[i + 1].as_str());
            i += 2;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--pull=") {
            policy = Some(val);
            i += 1;
            continue;
        }
        if container_flag_takes_value(arg) && i + 1 < options.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    policy
}

fn pin_container_argv(argv: Vec<String>, image_id: &str) -> Vec<String> {
    if argv.is_empty() {
        return argv;
    }
    let mut out = Vec::with_capacity(argv.len() + 1);
    out.push(argv[0].clone());
    let rest = &argv[1..];
    let opt_len = container_options_slice(rest).len();
    let mut i = 0;
    while i < opt_len {
        let arg = rest[i].as_str();
        if arg == "--pull" && i + 1 < opt_len {
            i += 2;
            continue;
        }
        if arg.starts_with("--pull=") {
            i += 1;
            continue;
        }
        out.push(rest[i].clone());
        if container_flag_takes_value(arg) && i + 1 < opt_len {
            out.push(rest[i + 1].clone());
            i += 2;
        } else {
            i += 1;
        }
    }
    out.push("--pull=never".to_owned());
    let tail = &rest[opt_len..];
    if tail.first().map(String::as_str) == Some("--") {
        out.push("--".to_owned());
        if tail.len() > 1 {
            out.push(image_id.to_owned());
            out.extend_from_slice(&tail[2..]);
        }
    } else if !tail.is_empty() {
        out.push(image_id.to_owned());
        out.extend_from_slice(&tail[1..]);
    }
    out
}

#[derive(Debug)]
struct ParsedOci {
    prefix_args: Vec<String>,
    spec: ObjectSpec,
}

/// Intercepts OCI object-creation CLI invocations from a run's child process, enforcing
/// label capability checks, write-ahead ledger recording through the node process, and
/// owner label injection.
pub fn exec_oci_wrap(
    ledger_endpoint: &str,
    ledger_token: &str,
    run_root: &Path,
    real_bin: &Path,
    args: &[String],
) -> Result<u8, OwnerError> {
    let owner = RunTemp::read_owner(run_root).map_err(|e| OwnerError::Unlabelled {
        reason: format!("could not read owner file: {e}"),
    })?;
    let Some(parsed) = parse_oci_create_for_bin(real_bin, args, &owner)? else {
        let status = Command::new(real_bin)
            .args(args)
            .status()
            .map_err(|source| OwnerError::Create {
                kind: ObjectKind::Container,
                id: real_bin.to_string_lossy().into_owned(),
                source,
            })?;
        return Ok(status_code(status));
    };

    let (kind, id, mut argv) = parsed.spec.build_args(&owner)?;
    let mounts = parsed.spec.container_mounts()?;
    let runtime = Runtime::new(real_bin);
    runtime.supports_labels(kind, parsed.spec.container_op())?;
    if kind == ObjectKind::Container {
        for vol in &mounts.named_volumes {
            verify_volume_owner(real_bin, &parsed.prefix_args, vol, &owner)?;
        }
        let image = parsed
            .spec
            .container_image()
            .ok_or_else(|| OwnerError::Unlabelled {
                reason: "container command has no image name".to_owned(),
            })?;
        if parsed.spec.container_pull_policy() == Some("always") {
            pull_image(real_bin, &parsed.prefix_args, image)?;
        }
        let image_id = verify_image_volumes(real_bin, &parsed.prefix_args, image, &mounts.targets)?;
        argv = pin_container_argv(argv, &image_id);
    }

    record_via_ipc(
        ledger_endpoint,
        ledger_token,
        real_bin,
        kind,
        &id,
        &mounts.named_volumes,
    )?;
    crash_seam(kind.crash_stage());

    let mut full_argv = parsed.prefix_args.clone();
    full_argv.extend(argv);
    let status = Command::new(real_bin)
        .args(&full_argv)
        .status()
        .map_err(|source| OwnerError::Create {
            kind,
            id: id.clone(),
            source,
        })?;
    if kind == ObjectKind::Volume && status.success() {
        verify_volume_owner(real_bin, &parsed.prefix_args, &id, &owner)?;
        confirm_volume_via_ipc(ledger_endpoint, ledger_token, &id)?;
    }
    Ok(status_code(status))
}

fn is_compose_binary(bin: &Path) -> bool {
    matches!(
        bin.file_name().and_then(|n| n.to_str()),
        Some("docker-compose" | "podman-compose")
    )
}

fn parse_oci_create_for_bin(
    real_bin: &Path,
    args: &[String],
    owner: &Owner,
) -> Result<Option<ParsedOci>, OwnerError> {
    if is_compose_binary(real_bin) {
        return check_compose_args(args).map(|()| None);
    }

    let mut idx = 0;
    while idx < args.len() && args[idx].starts_with('-') {
        let flag = args[idx].as_str();
        if matches!(flag, "-h" | "--help" | "-v" | "--version") {
            return Ok(None);
        }
        idx += 1;
        if !flag.contains('=')
            && matches!(
                flag,
                "-H" | "--host"
                    | "-c"
                    | "--context"
                    | "--config"
                    | "-l"
                    | "--log-level"
                    | "--tlscacert"
                    | "--tlscert"
                    | "--tlskey"
            )
            && idx < args.len()
        {
            idx += 1;
        }
    }
    let prefix = args[..idx].to_vec();
    let rest = &args[idx..];
    let Some(first) = rest.first().map(String::as_str) else {
        return Ok(None);
    };
    let second = rest.get(1).map(String::as_str);

    if first == "compose" {
        return check_compose_args(&rest[1..]).map(|()| None);
    }

    if let Some((unsupported_name, tail)) = match (first, second) {
        ("buildx", Some("bake")) => Some(("buildx bake", &rest[2..])),
        ("builder", Some("build")) => Some(("builder build", &rest[2..])),
        ("pod", Some("create")) => Some(("pod create", &rest[2..])),
        ("service", Some("create")) => Some(("service create", &rest[2..])),
        ("stack", Some("deploy")) => Some(("stack deploy", &rest[2..])),
        ("commit", _) => Some(("commit", &rest[1..])),
        ("container", Some("commit")) => Some(("container commit", &rest[2..])),
        ("import", _) => Some(("import", &rest[1..])),
        ("image", Some("import")) => Some(("image import", &rest[2..])),
        ("load", _) => Some(("load", &rest[1..])),
        ("image", Some("load")) => Some(("image load", &rest[2..])),
        _ => None,
    } {
        if has_help_flag(tail, true) {
            return Ok(None);
        }
        return Err(OwnerError::Unlabelled {
            reason: format!(
                "{unsupported_name} creates objects without LINA owner labels; use direct create/run/build/volume/network commands"
            ),
        });
    }

    let (cmd, tail) = match (first, second) {
        ("create", _) => ("create", &rest[1..]),
        ("run", _) => ("run", &rest[1..]),
        ("container", Some("create")) => ("create", &rest[2..]),
        ("container", Some("run")) => ("run", &rest[2..]),
        ("volume", Some("create")) => ("volume_create", &rest[2..]),
        ("network", Some("create")) => ("network_create", &rest[2..]),
        ("build", _) => ("build", &rest[1..]),
        ("image", Some("build")) => ("build", &rest[2..]),
        ("buildx", Some("build")) => ("buildx_build", &rest[2..]),
        _ => return Ok(None),
    };
    match cmd {
        "create" | "run" => {
            let op = if cmd == "create" {
                ContainerOp::Create
            } else {
                ContainerOp::Run
            };
            let Some((name, cleaned)) = parse_container_args(tail) else {
                return Ok(None);
            };
            let name =
                name.unwrap_or_else(|| format!("lina-{}-{}", owner.run, Uuid::new_v4().simple()));
            Ok(Some(ParsedOci {
                prefix_args: prefix,
                spec: ObjectSpec::Container {
                    name,
                    op,
                    args: cleaned,
                },
            }))
        }
        "volume_create" => {
            let Some((name, cleaned)) = parse_volume_create_args(tail) else {
                return Ok(None);
            };
            let name = name
                .unwrap_or_else(|| format!("lina-vol-{}-{}", owner.run, Uuid::new_v4().simple()));
            Ok(Some(ParsedOci {
                prefix_args: prefix,
                spec: ObjectSpec::Volume {
                    name,
                    args: cleaned,
                },
            }))
        }
        "network_create" => {
            let Some((name, cleaned)) = parse_network_create_args(tail) else {
                return Ok(None);
            };
            let name = name
                .unwrap_or_else(|| format!("lina-net-{}-{}", owner.run, Uuid::new_v4().simple()));
            Ok(Some(ParsedOci {
                prefix_args: prefix,
                spec: ObjectSpec::Network {
                    name,
                    args: cleaned,
                },
            }))
        }
        "build" | "buildx_build" => {
            let Some((tag, context, cleaned)) = parse_build_args(tail) else {
                return Ok(None);
            };
            let tag = tag
                .unwrap_or_else(|| format!("lina-img-{}:{}", owner.run, Uuid::new_v4().simple()));
            let context = PathBuf::from(context.unwrap_or_else(|| ".".to_owned()));
            let mut prefix_args = prefix;
            if cmd == "buildx_build" {
                prefix_args.push("buildx".to_owned());
            }
            Ok(Some(ParsedOci {
                prefix_args,
                spec: ObjectSpec::Image {
                    tag,
                    context,
                    args: cleaned,
                },
            }))
        }
        _ => Ok(None),
    }
}

fn check_compose_args(args: &[String]) -> Result<(), OwnerError> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let flag = args[i].as_str();
        if matches!(flag, "-h" | "--help" | "-v" | "--version") {
            return Ok(());
        }
        i += 1;
        if !flag.contains('=')
            && matches!(
                flag,
                "-f" | "--file"
                    | "-p"
                    | "--project-name"
                    | "--project-directory"
                    | "--env-file"
                    | "--profile"
                    | "--progress"
                    | "--ansi"
                    | "--parallel"
                    | "-H"
                    | "--host"
                    | "-c"
                    | "--context"
                    | "--log-level"
            )
            && i < args.len()
        {
            i += 1;
        }
    }
    let Some(sub) = args.get(i).map(String::as_str) else {
        return Ok(());
    };
    let tail = &args[i + 1..];
    if matches!(sub, "up" | "create" | "run" | "build") {
        if has_help_flag(tail, sub != "run") {
            return Ok(());
        }
        return Err(OwnerError::Unlabelled {
            reason: format!(
                "compose {sub} creates objects without LINA owner labels; use direct create/run/build/volume/network commands"
            ),
        });
    }
    Ok(())
}

fn has_help_flag(args: &[String], allow_short_h: bool) -> bool {
    for arg in args {
        if arg == "--" {
            break;
        }
        if arg == "--help" || (allow_short_h && arg == "-h") {
            return true;
        }
    }
    false
}

fn container_options_slice(args: &[String]) -> &[String] {
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" || !arg.starts_with('-') || arg == "-" {
            return &args[..i];
        }
        if container_flag_takes_value(arg) && i + 1 < args.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    args
}

#[derive(Default)]
struct ContainerMounts {
    named_volumes: Vec<String>,
    targets: HashSet<String>,
}

fn container_image_name(args: &[String]) -> Option<&str> {
    let opt_len = container_options_slice(args).len();
    let rest = &args[opt_len..];
    if rest.first().map(String::as_str) == Some("--") {
        rest.get(1).map(String::as_str)
    } else {
        rest.first().map(String::as_str)
    }
}

fn normalize_mount_target(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn extract_container_mounts(options: &[String]) -> Result<ContainerMounts, OwnerError> {
    let mut mounts = ContainerMounts::default();
    let mut i = 0;
    while i < options.len() {
        let arg = &options[i];
        if let Some((spec, consumed)) = volume_flag_spec(options, i) {
            let (vol, target) = check_volume_spec(spec)?;
            if let Some(vol) = vol {
                mounts.named_volumes.push(vol);
            }
            mounts.targets.insert(target);
            i += consumed;
            continue;
        }
        if let Some((spec, consumed)) = mount_flag_spec(options, i) {
            let (vol, target) = check_mount_spec(spec)?;
            if let Some(vol) = vol {
                mounts.named_volumes.push(vol);
            }
            if let Some(target) = target {
                mounts.targets.insert(target);
            }
            i += consumed;
            continue;
        }
        if container_flag_takes_value(arg) && i + 1 < options.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    Ok(mounts)
}

fn volume_flag_spec(options: &[String], i: usize) -> Option<(&str, usize)> {
    let arg = options[i].as_str();
    if matches!(arg, "-v" | "--volume") {
        return options.get(i + 1).map(|v| (v.as_str(), 2));
    }
    if let Some(val) = arg.strip_prefix("--volume=") {
        return Some((val, 1));
    }
    if let Some(val) = arg.strip_prefix("-v=") {
        return Some((val, 1));
    }
    if let Some(val) = arg.strip_prefix("-v")
        && !val.is_empty()
    {
        return Some((val, 1));
    }
    if let Some(short) = arg.strip_prefix('-')
        && !short.starts_with('-')
        && let Some(prefix) = short.strip_suffix('v')
        && !prefix.is_empty()
        && prefix
            .chars()
            .all(|c| matches!(c, 'd' | 'i' | 't' | 'P' | 'q'))
    {
        return options.get(i + 1).map(|v| (v.as_str(), 2));
    }
    None
}

fn mount_flag_spec(options: &[String], i: usize) -> Option<(&str, usize)> {
    let arg = options[i].as_str();
    if arg == "--mount" {
        return options.get(i + 1).map(|v| (v.as_str(), 2));
    }
    arg.strip_prefix("--mount=").map(|val| (val, 1))
}

fn is_host_bind_path(source: &str) -> bool {
    source == "."
        || source == ".."
        || source.starts_with('/')
        || source.starts_with("./")
        || source.starts_with("../")
        || source.starts_with('~')
        || source.contains('/')
        || source.contains('\\')
}

fn check_volume_spec(spec: &str) -> Result<(Option<String>, String), OwnerError> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() == 1 || !parts[1].starts_with('/') || parts[0].trim().is_empty() {
        return Err(OwnerError::Unlabelled {
            reason: format!(
                "anonymous container volume {spec:?} cannot be labelled; create a labelled volume first"
            ),
        });
    }
    let source = parts[0].trim();
    let target = normalize_mount_target(parts[1]);
    let named = if is_host_bind_path(source) {
        None
    } else {
        Some(source.to_owned())
    };
    Ok((named, target))
}

fn check_mount_spec(spec: &str) -> Result<(Option<String>, Option<String>), OwnerError> {
    let mut mount_type: Option<&str> = None;
    let mut source: Option<&str> = None;
    let mut target: Option<&str> = None;
    for part in spec.split(',') {
        if let Some((key, val)) = part.split_once('=') {
            match key {
                "type" => mount_type = Some(val),
                "source" | "src" => source = Some(val),
                "target" | "dst" | "destination" => target = Some(val),
                _ => {}
            }
        }
    }
    let normalized_target = target
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_mount_target);
    if matches!(mount_type, None | Some("volume")) {
        let Some(vol) = source.map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(OwnerError::Unlabelled {
                reason: format!(
                    "anonymous --mount volume {spec:?} cannot be labelled; create a labelled volume first"
                ),
            });
        };
        return Ok((Some(vol.to_owned()), normalized_target));
    }
    Ok((None, normalized_target))
}

fn parse_container_args(args: &[String]) -> Option<(Option<String>, Vec<String>)> {
    let mut name = None;
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" || !arg.starts_with('-') || arg == "-" {
            out.extend_from_slice(&args[i..]);
            break;
        }
        if arg == "--help" {
            return None;
        }
        if name.is_none() && arg == "--name" && i + 1 < args.len() {
            name = Some(args[i + 1].clone());
            i += 2;
            continue;
        }
        if name.is_none()
            && let Some(val) = arg.strip_prefix("--name=")
        {
            name = Some(val.to_owned());
            i += 1;
            continue;
        }
        out.push(arg.clone());
        if container_flag_takes_value(arg) && i + 1 < args.len() {
            out.push(args[i + 1].clone());
            i += 2;
        } else {
            i += 1;
        }
    }
    Some((name, out))
}

fn container_flag_takes_value(flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    if let Some(long) = flag.strip_prefix("--") {
        return !matches!(
            long,
            "detach"
                | "disable-content-trust"
                | "init"
                | "interactive"
                | "no-healthcheck"
                | "oom-kill-disable"
                | "privileged"
                | "publish-all"
                | "quiet"
                | "read-only"
                | "rm"
                | "sig-proxy"
                | "tty"
                | "use-api-socket"
        );
    }
    let Some(short) = flag.strip_prefix('-') else {
        return false;
    };
    let mut chars = short.chars();
    let Some(last) = chars.next_back() else {
        return false;
    };
    chars.all(|c| matches!(c, 'd' | 'i' | 't' | 'P' | 'q'))
        && matches!(
            last,
            'a' | 'c' | 'e' | 'h' | 'l' | 'm' | 'p' | 'u' | 'v' | 'w'
        )
}

fn parse_build_args(args: &[String]) -> Option<(Option<String>, Option<String>, Vec<String>)> {
    let mut tag = None;
    let mut context = None;
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            if context.is_none() && i + 2 == args.len() {
                context = Some(args[i + 1].clone());
            } else {
                out.extend_from_slice(&args[i..]);
            }
            break;
        }
        if arg == "--help" || arg == "-h" {
            return None;
        }
        if tag.is_none() && matches!(arg.as_str(), "-t" | "--tag") && i + 1 < args.len() {
            tag = Some(args[i + 1].clone());
            i += 2;
            continue;
        }
        if tag.is_none()
            && let Some(val) = arg
                .strip_prefix("--tag=")
                .or_else(|| arg.strip_prefix("-t="))
        {
            tag = Some(val.to_owned());
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg != "-" {
            out.push(arg.clone());
            if build_flag_takes_value(arg) && i + 1 < args.len() {
                out.push(args[i + 1].clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if context.is_none() {
            context = Some(arg.clone());
        } else {
            out.push(arg.clone());
        }
        i += 1;
    }
    Some((tag, context, out))
}

fn build_flag_takes_value(flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    if let Some(long) = flag.strip_prefix("--") {
        return !matches!(
            long,
            "check"
                | "compress"
                | "debug"
                | "force-rm"
                | "load"
                | "no-cache"
                | "pull"
                | "push"
                | "quiet"
                | "rm"
                | "squash"
        );
    }
    matches!(flag, "-c" | "-f" | "-m" | "-o" | "-t")
}

fn parse_volume_create_args(args: &[String]) -> Option<(Option<String>, Vec<String>)> {
    parse_named_object_args(args, true, volume_flag_takes_value)
}

fn parse_network_create_args(args: &[String]) -> Option<(Option<String>, Vec<String>)> {
    parse_named_object_args(args, false, network_flag_takes_value)
}

fn parse_named_object_args(
    args: &[String],
    extract_name_flag: bool,
    flag_takes_value: fn(&str) -> bool,
) -> Option<(Option<String>, Vec<String>)> {
    let mut name = None;
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--" {
            if name.is_none() && i + 2 == args.len() {
                name = Some(args[i + 1].clone());
            } else {
                out.extend_from_slice(&args[i..]);
            }
            break;
        }
        if arg == "--help" || arg == "-h" {
            return None;
        }
        if extract_name_flag && name.is_none() && arg == "--name" && i + 1 < args.len() {
            name = Some(args[i + 1].clone());
            i += 2;
            continue;
        }
        if extract_name_flag
            && name.is_none()
            && let Some(val) = arg.strip_prefix("--name=")
        {
            name = Some(val.to_owned());
            i += 1;
            continue;
        }
        if arg.starts_with('-') && arg != "-" {
            out.push(arg.clone());
            if flag_takes_value(arg) && i + 1 < args.len() {
                out.push(args[i + 1].clone());
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if name.is_none() {
            name = Some(arg.clone());
        } else {
            out.push(arg.clone());
        }
        i += 1;
    }
    Some((name, out))
}

fn volume_flag_takes_value(flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    if let Some(long) = flag.strip_prefix("--") {
        return !matches!(long, "ignore" | "quiet");
    }
    matches!(flag, "-d" | "-o" | "-l")
}

fn network_flag_takes_value(flag: &str) -> bool {
    if flag.contains('=') {
        return false;
    }
    if let Some(long) = flag.strip_prefix("--") {
        return !matches!(
            long,
            "attachable"
                | "config-only"
                | "disable-dns"
                | "ignore"
                | "ingress"
                | "internal"
                | "ipv4"
                | "ipv6"
        );
    }
    matches!(flag, "-d" | "-o" | "-l")
}

fn status_code(status: std::process::ExitStatus) -> u8 {
    status
        .code()
        .and_then(|c| u8::try_from(c).ok())
        .unwrap_or(1)
}

/// The first program called `name` on `path_var`. A link is not followed: the ledger takes a runtime's name from this path.
pub fn find_on_path(path_var: &std::ffi::OsStr, name: &str, skip_dir: &Path) -> Option<PathBuf> {
    let skip = fs::canonicalize(skip_dir).unwrap_or_else(|_| skip_dir.to_path_buf());
    for dir in env::split_paths(path_var) {
        let resolved_dir = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if resolved_dir == skip {
            continue;
        }
        let candidate = resolved_dir.join(name);
        if let Ok(meta) = fs::metadata(&candidate)
            && meta.is_file()
            && (meta.permissions().mode() & 0o111) != 0
        {
            return Some(candidate);
        }
    }
    None
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::sync::mpsc;

    use super::*;

    fn test_owner() -> Owner {
        Owner::new(Uuid::new_v4(), Some(Uuid::new_v4()), 1_900_000_000).unwrap()
    }

    /// Sweeps an ended generation's folder again and again, each time starting the run's next
    /// generation on the same path at a later one of the sweep's liveness checks. `runs` is a link to another folder.
    pub(crate) fn reassign_at_every_check(
        base: &Path,
        sweep: impl Fn(&Path, &dyn Fn(Uuid, i64) -> bool),
    ) {
        for at in 0.. {
            let (node, runs) = (base.join(at.to_string()), base.join(format!("{at}-runs")));
            fs::create_dir_all(&node).unwrap();
            fs::create_dir_all(&runs).unwrap();
            std::os::unix::fs::symlink(&runs, node.join(RUNS_DIR)).unwrap();
            let run = Uuid::new_v4();
            let owner = |claim_generation| {
                Owner::new(run, Some(run), unix_now() + 3600)
                    .unwrap()
                    .with_claim_generation(claim_generation)
            };
            let root = prepare_run_temp(&node, &owner(1)).unwrap().root;
            let checks = Cell::new(0);
            std::thread::scope(|scope| {
                let waiting = Cell::new(None);
                sweep(&node, &|r, claim_generation| {
                    if checks.replace(checks.get() + 1) == at {
                        let held = CLAIMED.lock().unwrap().contains(&root);
                        let (recorded, wait) = mpsc::channel();
                        let (node, next) = (node.clone(), owner(2));
                        let start = scope.spawn(move || {
                            prepare_run_temp_with_hook(&node, &next, |_| {
                                recorded.send(()).unwrap();
                                Ok(())
                            })
                            .unwrap();
                        });
                        wait.recv().unwrap();
                        // While the sweep holds the folder, the run can only finish after it.
                        if held {
                            waiting.set(Some(start));
                        } else {
                            start.join().unwrap();
                        }
                    }
                    r == run && claim_generation == 2
                });
                if let Some(start) = waiting.take() {
                    start.join().unwrap();
                }
            });
            if checks.get() <= at {
                assert!(at > 0, "the sweep never asked whether the run is live");
                return;
            }
            assert!(
                root.join(OWNER_FILE).is_file() && root.join(TEMP_SUBDIR).is_dir(),
                "the sweep removed a live run's dir at check {at}"
            );
            let kept = Ledger::in_folder(&node).read_all().unwrap();
            assert_eq!(kept.len(), 1, "check {at}: {kept:?}");
            assert_eq!(kept[0].owner.claim_generation, 2);
        }
    }

    /// Sweeps an ended run while a process that outlived it holds a lock on its folder. `sweep` returns the errors it
    /// reports.
    pub(crate) fn sweep_a_folder_a_process_locks(
        node: &Path,
        sweep: impl Fn(&Path) -> Vec<String> + Sync,
    ) {
        let run = Uuid::new_v4();
        let owner = Owner::new(run, Some(run), unix_now() + 3600).unwrap();
        let root = prepare_run_temp(node, &owner).unwrap().root;
        let lock = File::open(&root).unwrap();
        lock.lock().unwrap();
        let errors = std::thread::scope(|scope| {
            let (done, swept) = mpsc::channel();
            let sweep = &sweep;
            scope.spawn(move || {
                let _ = done.send(sweep(node));
            });
            let errors = swept.recv_timeout(Duration::from_secs(20));
            drop(lock);
            errors
        })
        .expect("the sweep waited for a folder that a process locks");
        assert_eq!(errors, Vec::<String>::new());
        assert!(!root.exists());
        // An entry that stays would keep the ended run's place on the node.
        assert!(Ledger::in_folder(node).read_all().unwrap().is_empty());
    }

    #[test]
    fn a_write_the_disk_refuses_leaves_the_ledger_as_it_was() {
        const FOLDER: &str = "LINA_TEST_FULL_LEDGER";
        let Some(folder) = env::var_os(FOLDER) else {
            // The file size limit stands in for a full disk. It holds for a whole process, so a child takes it.
            let folder = env::temp_dir().join(format!("lina-owner-full-{}", Uuid::new_v4()));
            let child = Command::new("/bin/sh")
                .args(["-c", r#"trap "" XFSZ; ulimit -f 8; exec "$0" "$@""#])
                .arg(env::current_exe().unwrap())
                .args(["--exact", "--nocapture"])
                .arg("owner::tests::a_write_the_disk_refuses_leaves_the_ledger_as_it_was")
                .env(FOLDER, &folder)
                .output()
                .unwrap();
            let _ = fs::remove_dir_all(&folder);
            assert!(
                child.status.success(),
                "{}{}",
                String::from_utf8_lossy(&child.stdout),
                String::from_utf8_lossy(&child.stderr)
            );
            return;
        };
        let ledger = Ledger::in_folder(Path::new(&folder));
        let owner = test_owner();
        let recorded: Vec<_> = (0..3)
            .map(|_| ledger.record(ObjectKind::Volume, "scratch", &owner))
            .collect::<Result<_, _>>()
            .expect("entries below the limit");
        // Each refused write is larger than the limit by itself: macOS measures a write from the position of the open
        // file, which is 0 after every open, so small appends never reach the limit there.
        let large = "x".repeat(16 * 1024);
        let refused = ledger.record(ObjectKind::Volume, large.as_str(), &owner);
        assert!(
            matches!(&refused, Err(OwnerError::Ledger(e)) if e.kind() == io::ErrorKind::FileTooLarge),
            "the append was not refused by the limit"
        );
        let before = ledger.read_all().expect("ledger after a refused append");
        assert_eq!(before, recorded);
        let grow = |entry: &mut LedgerEntry| {
            entry.cleanup_error = Some(large.clone());
            true
        };
        let refused = ledger.mutate_entries(grow).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::FileTooLarge);
        let after = ledger.read_all().expect("ledger after a refused rewrite");
        assert_eq!(after, before);
    }

    #[test]
    fn ledger_ignores_unfinished_last_line_and_next_write_removes_it() {
        struct Scratch(PathBuf);
        impl Scratch {
            fn new(name: &str) -> Self {
                let path = env::temp_dir().join(format!("lina-owner-{name}-{}", Uuid::new_v4()));
                fs::create_dir_all(&path).unwrap();
                Self(path)
            }
        }
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let owner = test_owner();
        let append_raw = |path: &Path, bytes: &[u8]| {
            let mut f = OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap();
            f.write_all(bytes).unwrap();
        };

        let scratch = Scratch::new("cut-tail");
        let ledger = Ledger::in_folder(&scratch.0);
        let mut entry1 = ledger.record(ObjectKind::Volume, "v1", &owner).unwrap();
        append_raw(ledger.path(), b"{\"kind\":\"volume\",\"id\":\"cut\xc3");

        let read = ledger.read_all().expect("read with unfinished tail");
        assert_eq!(read, vec![entry1.clone()]);

        let entry2 = ledger.record(ObjectKind::Volume, "v2", &owner).unwrap();
        let read = ledger.read_all().expect("read after append");
        assert_eq!(read, vec![entry1.clone(), entry2.clone()]);
        let raw = fs::read(ledger.path()).unwrap();
        assert_eq!(raw.last(), Some(&b'\n'));
        assert_eq!(raw.iter().filter(|&&b| b == b'\n').count(), 2);
        assert!(!raw.windows(3).any(|w| w == b"cut"));

        append_raw(
            ledger.path(),
            b"{\"kind\":\"volume\",\"id\":\"cut-mutate\xc3",
        );
        ledger
            .mutate_entries(|e| {
                if e.id == "v1" {
                    e.cleanup_error = Some("noted".to_owned());
                }
                true
            })
            .expect("mutate with unfinished tail");
        entry1.cleanup_error = Some("noted".to_owned());
        let raw = fs::read(ledger.path()).unwrap();
        assert_eq!(raw.last(), Some(&b'\n'));
        assert_eq!(raw.iter().filter(|&&b| b == b'\n').count(), 2);
        assert!(!raw.windows(10).any(|w| w == b"cut-mutate"));
        assert_eq!(ledger.read_all().unwrap(), vec![entry1, entry2.clone()]);

        append_raw(
            ledger.path(),
            b"{\"kind\":\"volume\",\"id\":\"cut-retain\xc3",
        );
        ledger
            .retain(|e| e.id == "v2")
            .expect("retain with unfinished tail");
        let raw = fs::read(ledger.path()).unwrap();
        assert_eq!(raw.last(), Some(&b'\n'));
        assert_eq!(raw.iter().filter(|&&b| b == b'\n').count(), 1);
        assert!(!raw.windows(10).any(|w| w == b"cut-retain"));
        assert_eq!(ledger.read_all().unwrap(), vec![entry2]);

        let only = Scratch::new("cut-only");
        let only_ledger = Ledger::in_folder(&only.0);
        append_raw(
            only_ledger.path(),
            b"{\"kind\":\"volume\",\"id\":\"only-cut\xc3",
        );
        assert!(
            only_ledger
                .read_all()
                .expect("read with only unfinished line")
                .is_empty()
        );
        let entry3 = only_ledger
            .record(ObjectKind::Volume, "v3", &owner)
            .unwrap();
        assert_eq!(only_ledger.read_all().unwrap(), vec![entry3]);
        let raw = fs::read(only_ledger.path()).unwrap();
        assert_eq!(raw.last(), Some(&b'\n'));
        assert_eq!(raw.iter().filter(|&&b| b == b'\n').count(), 1);
        assert!(!raw.windows(8).any(|w| w == b"only-cut"));
    }

    #[test]
    fn ledger_refuses_damaged_complete_line_and_keeps_file() {
        struct Scratch(PathBuf);
        impl Scratch {
            fn new(name: &str) -> Self {
                let path = env::temp_dir().join(format!("lina-owner-{name}-{}", Uuid::new_v4()));
                fs::create_dir_all(&path).unwrap();
                Self(path)
            }
        }
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let owner = test_owner();
        for (name, suffix) in [
            ("damaged-line", &b"not valid json\n"[..]),
            ("damaged-plus-cut", &b"not valid json\n{\"cut"[..]),
        ] {
            let scratch = Scratch::new(name);
            let ledger = Ledger::in_folder(&scratch.0);
            ledger.record(ObjectKind::Volume, "v1", &owner).unwrap();
            let mut f = OpenOptions::new().append(true).open(ledger.path()).unwrap();
            f.write_all(suffix).unwrap();
            drop(f);
            let before = fs::read(ledger.path()).unwrap();

            assert_eq!(
                ledger.read_all().unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{name}: read_all"
            );
            assert_eq!(
                fs::read(ledger.path()).unwrap(),
                before,
                "{name}: read_all kept file"
            );

            assert_eq!(
                ledger.mutate_entries(|_| true).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{name}: mutate_entries"
            );
            assert_eq!(
                fs::read(ledger.path()).unwrap(),
                before,
                "{name}: mutate_entries kept file"
            );

            assert_eq!(
                ledger.retain(|_| true).unwrap_err().kind(),
                io::ErrorKind::InvalidData,
                "{name}: retain"
            );
            assert_eq!(
                fs::read(ledger.path()).unwrap(),
                before,
                "{name}: retain kept file"
            );
        }
    }

    fn strs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_node_folder_keeps_its_known_id() {
        assert_eq!(
            node_id_for_folder(Path::new("/")),
            "8a5edab282632443219e051e4ade2d1d"
        );
    }

    // A child writes the script: a parallel test that forks while this process holds it open for writing would carry
    // that descriptor into its child, and Linux refuses to exec a file open for writing (ETXTBSY).
    fn write_executable(path: &Path, body: &str) {
        use std::io::Write as _;
        let mut child = Command::new("/bin/sh")
            .args(["-c", r#"cat > "$1""#, "sh"])
            .arg(path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        input.write_all(body.as_bytes()).unwrap();
        drop(input);
        assert!(child.wait().unwrap().success());
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn parse_oci_create(args: &[String], owner: &Owner) -> Option<ParsedOci> {
        parse_oci_create_for_bin(Path::new("docker"), args, owner).unwrap()
    }

    #[test]
    fn run_short_h_sets_hostname_not_help() {
        let owner = test_owner();
        let parsed = parse_oci_create(&strs(&["run", "-h", "worker", "alpine", "true"]), &owner)
            .expect("docker run -h worker must not be treated as --help");
        let (kind, _id, argv) = parsed.spec.build_args(&owner).unwrap();
        assert_eq!(kind, ObjectKind::Container);
        assert!(
            argv.ends_with(&strs(&["-h", "worker", "alpine", "true"])),
            "unexpected argv: {argv:?}"
        );

        let named = parse_oci_create(
            &strs(&["run", "-h", "worker", "--name", "box1", "alpine", "true"]),
            &owner,
        )
        .expect("named run with -h must parse");
        let (_, id, argv) = named.spec.build_args(&owner).unwrap();
        assert_eq!(id, "box1");
        assert!(
            argv.ends_with(&strs(&["-h", "worker", "alpine", "true"])),
            "unexpected argv: {argv:?}"
        );

        assert!(parse_oci_create(&strs(&["run", "--help"]), &owner).is_none());
        assert!(parse_oci_create(&strs(&["build", "-h"]), &owner).is_none());

        let app_help = parse_oci_create(&strs(&["run", "alpine", "app", "--help"]), &owner)
            .expect("--help after image belongs to the container command");
        let (_, _, argv) = app_help.spec.build_args(&owner).unwrap();
        assert!(
            argv.ends_with(&strs(&["alpine", "app", "--help"])),
            "unexpected argv: {argv:?}"
        );
    }

    #[test]
    fn run_stops_option_parsing_at_image_boundary() {
        let owner = test_owner();
        let parsed = parse_oci_create(&strs(&["run", "alpine", "app", "--name", "alice"]), &owner)
            .expect("docker run with app --name must parse");
        let (kind, id, argv) = parsed.spec.build_args(&owner).unwrap();
        assert_eq!(kind, ObjectKind::Container);
        assert_ne!(id, "alice");
        assert!(id.starts_with(&format!("lina-{}-", owner.run)));
        assert!(
            argv.ends_with(&strs(&["alpine", "app", "--name", "alice"])),
            "unexpected argv: {argv:?}"
        );
    }

    #[test]
    fn build_preserves_stdin_dash_context_without_appending_dot() {
        let owner = test_owner();
        let parsed = parse_oci_create(&strs(&["build", "-t", "demo", "-"]), &owner)
            .expect("docker build -t demo - must parse");
        match &parsed.spec {
            ObjectSpec::Image { tag, context, args } => {
                assert_eq!(tag, "demo");
                assert_eq!(context, Path::new("-"));
                assert!(args.is_empty(), "unexpected extra args: {args:?}");
            }
            other => panic!("expected image spec, got {other:?}"),
        }
        let (kind, id, argv) = parsed.spec.build_args(&owner).unwrap();
        assert_eq!((kind, id.as_str()), (ObjectKind::Image, "demo"));
        assert!(
            argv.ends_with(&strs(&["-t", "demo", "-"])),
            "unexpected argv: {argv:?}"
        );
    }

    #[test]
    fn volume_create_distinguishes_option_values_from_volume_name() {
        let owner = test_owner();

        let driver_only =
            parse_oci_create(&strs(&["volume", "create", "--driver", "local"]), &owner)
                .expect("docker volume create --driver local must parse");
        let (kind, id, argv) = driver_only.spec.build_args(&owner).unwrap();
        assert_eq!(kind, ObjectKind::Volume);
        assert_ne!(id, "local");
        assert!(id.starts_with(&format!("lina-vol-{}-", owner.run)));
        assert!(
            argv.ends_with(&strs(&["--driver", "local", &id])),
            "unexpected argv: {argv:?}"
        );

        let named = parse_oci_create(&strs(&["volume", "create", "-d", "local", "myvol"]), &owner)
            .expect("docker volume create -d local myvol must parse");
        let (kind, id, argv) = named.spec.build_args(&owner).unwrap();
        assert_eq!((kind, id.as_str()), (ObjectKind::Volume, "myvol"));
        assert!(
            argv.ends_with(&strs(&["-d", "local", "myvol"])),
            "unexpected argv: {argv:?}"
        );

        let opt_only =
            parse_oci_create(&strs(&["volume", "create", "--opt", "type=tmpfs"]), &owner)
                .expect("docker volume create --opt type=tmpfs must parse");
        let (kind, id, argv) = opt_only.spec.build_args(&owner).unwrap();
        assert_eq!(kind, ObjectKind::Volume);
        assert_ne!(id, "type=tmpfs");
        assert!(id.starts_with(&format!("lina-vol-{}-", owner.run)));
        assert!(
            argv.ends_with(&strs(&["--opt", "type=tmpfs", &id])),
            "unexpected argv: {argv:?}"
        );

        let via_flag = parse_oci_create(
            &strs(&[
                "volume",
                "create",
                "--name",
                "explicit-vol",
                "--driver",
                "local",
            ]),
            &owner,
        )
        .expect("docker volume create --name explicit-vol must parse");
        let (kind, id, argv) = via_flag.spec.build_args(&owner).unwrap();
        assert_eq!((kind, id.as_str()), (ObjectKind::Volume, "explicit-vol"));
        assert!(
            argv.ends_with(&strs(&["--driver", "local", "explicit-vol"])),
            "unexpected argv: {argv:?}"
        );

        let net_driver =
            parse_oci_create(&strs(&["network", "create", "--driver", "bridge"]), &owner)
                .expect("docker network create --driver bridge must parse");
        let (kind, id, argv) = net_driver.spec.build_args(&owner).unwrap();
        assert_eq!(kind, ObjectKind::Network);
        assert_ne!(id, "bridge");
        assert!(id.starts_with(&format!("lina-net-{}-", owner.run)));
        assert!(
            argv.ends_with(&strs(&["--driver", "bridge", &id])),
            "unexpected argv: {argv:?}"
        );
    }

    #[test]
    fn container_rejects_anonymous_volumes_and_allows_bind_mounts() {
        let owner = test_owner();

        for cmd in [
            &["run", "-v", "/data", "alpine", "true"][..],
            &["run", "-v", "/data:ro", "alpine", "true"][..],
            &[
                "run",
                "--mount",
                "type=volume,target=/data",
                "alpine",
                "true",
            ][..],
            &["run", "--mount", "dst=/data", "alpine", "true"][..],
        ] {
            let parsed = parse_oci_create(&strs(cmd), &owner).expect("command must parse");
            let err = parsed
                .spec
                .build_args(&owner)
                .expect_err("anonymous volume must be refused");
            assert!(
                matches!(err, OwnerError::Unlabelled { .. }),
                "expected OwnerError::Unlabelled for {cmd:?}, got {err:?}"
            );
        }

        let bind = parse_oci_create(
            &strs(&["run", "-v", "/host/dir:/data", "alpine", "true"]),
            &owner,
        )
        .expect("bind mount must parse");
        let (kind, _, argv) = bind.spec.build_args(&owner).unwrap();
        assert_eq!(kind, ObjectKind::Container);
        assert!(
            argv.ends_with(&strs(&["-v", "/host/dir:/data", "alpine", "true"])),
            "unexpected argv: {argv:?}"
        );

        let bind_mount = parse_oci_create(
            &strs(&[
                "run",
                "--mount",
                "type=bind,source=/host/dir,target=/data",
                "alpine",
                "true",
            ]),
            &owner,
        )
        .expect("--mount type=bind must parse");
        assert!(bind_mount.spec.build_args(&owner).is_ok());
    }

    #[test]
    fn build_parses_context_regardless_of_option_order() {
        let owner = test_owner();

        let buildx = parse_oci_create(&strs(&["buildx", "build", ".", "--no-cache"]), &owner)
            .expect("docker buildx build . --no-cache must parse");
        assert_eq!(buildx.prefix_args, strs(&["buildx"]));
        let (kind, _, argv) = buildx.spec.build_args(&owner).unwrap();
        assert_eq!(kind, ObjectKind::Image);
        assert!(
            argv.ends_with(&strs(&["--no-cache", "."])),
            "unexpected argv: {argv:?}"
        );
        assert_eq!(
            argv.iter().filter(|a| a.as_str() == ".").count(),
            1,
            "context must not be duplicated: {argv:?}"
        );

        let trailing_tag = parse_oci_create(&strs(&["build", ".", "-t", "demo"]), &owner)
            .expect("docker build . -t demo must parse");
        let (kind, id, argv) = trailing_tag.spec.build_args(&owner).unwrap();
        assert_eq!((kind, id.as_str()), (ObjectKind::Image, "demo"));
        assert!(
            argv.ends_with(&strs(&["-t", "demo", "."])),
            "unexpected argv: {argv:?}"
        );
    }

    #[test]
    fn reserved_label_check_applies_only_to_container_options() {
        let owner = test_owner();

        let app_arg = parse_oci_create(
            &strs(&["run", "alpine", "echo", "--label", "lina.goal=example"]),
            &owner,
        )
        .expect("app argument --label after image must parse");
        let (kind, _, argv) = app_arg.spec.build_args(&owner).unwrap();
        assert_eq!(kind, ObjectKind::Container);
        assert!(
            argv.ends_with(&strs(&["alpine", "echo", "--label", "lina.goal=example"])),
            "unexpected argv: {argv:?}"
        );

        let container_opt = parse_oci_create(
            &strs(&["run", "--label", "lina.goal=example", "alpine", "true"]),
            &owner,
        )
        .expect("container option --label must parse");
        let err = container_opt
            .spec
            .build_args(&owner)
            .expect_err("reserved container label must be refused");
        assert!(
            matches!(err, OwnerError::Unlabelled { .. }),
            "expected OwnerError::Unlabelled, got {err:?}"
        );
    }

    #[test]
    fn unsupported_creation_commands_are_refused_while_reads_and_help_pass() {
        let owner = test_owner();

        for (bin, cmd) in [
            ("docker", &["compose", "up"][..]),
            ("docker", &["compose", "-f", "compose.yml", "create"][..]),
            ("docker", &["compose", "run", "app"][..]),
            ("docker", &["compose", "build"][..]),
            ("/usr/bin/docker-compose", &["up"][..]),
            ("/usr/bin/podman-compose", &["-f", "compose.yml", "up"][..]),
            ("docker", &["buildx", "bake"][..]),
            ("docker", &["commit", "c1", "img"][..]),
            ("docker", &["builder", "build", "."][..]),
            ("docker", &["pod", "create"][..]),
            ("docker", &["service", "create", "alpine"][..]),
            (
                "docker",
                &["stack", "deploy", "-c", "stack.yml", "demo"][..],
            ),
            ("docker", &["import", "rootfs.tar", "img"][..]),
            ("docker", &["load", "-i", "img.tar"][..]),
        ] {
            let err = parse_oci_create_for_bin(Path::new(bin), &strs(cmd), &owner)
                .expect_err("unsupported creation command must be refused");
            assert!(
                matches!(err, OwnerError::Unlabelled { .. }),
                "expected OwnerError::Unlabelled for {bin} {cmd:?}, got {err:?}"
            );
        }

        for (bin, cmd) in [
            ("docker", &["compose", "ps"][..]),
            ("docker", &["compose", "down"][..]),
            ("docker", &["compose", "up", "--help"][..]),
            ("/usr/bin/docker-compose", &["ps"][..]),
            ("/usr/bin/docker-compose", &["down"][..]),
            ("/usr/bin/docker-compose", &["up", "--help"][..]),
            ("docker", &["buildx", "bake", "--help"][..]),
            ("docker", &["commit", "--help"][..]),
        ] {
            let res = parse_oci_create_for_bin(Path::new(bin), &strs(cmd), &owner)
                .expect("non-creation or help command must not fail");
            assert!(
                res.is_none(),
                "expected pass-through None for {bin} {cmd:?}, got {res:?}"
            );
        }
    }

    #[test]
    fn container_extracts_named_volumes_and_excludes_bind_mounts() {
        let owner = test_owner();

        for (cmd, expected) in [
            (
                &["run", "-v", "scratch:/data", "alpine", "true"][..],
                &["scratch"][..],
            ),
            (
                &[
                    "run",
                    "--mount",
                    "type=volume,source=scratch,target=/data",
                    "alpine",
                    "true",
                ][..],
                &["scratch"][..],
            ),
            (
                &["run", "--mount", "src=scratch,dst=/data", "alpine", "true"][..],
                &["scratch"][..],
            ),
            (
                &["run", "-v", "/host/dir:/data", "alpine", "true"][..],
                &[][..],
            ),
            (&["run", "-v", "./rel:/data", "alpine", "true"][..], &[][..]),
            (
                &["run", "-v", "../rel:/data", "alpine", "true"][..],
                &[][..],
            ),
            (
                &[
                    "run",
                    "--mount",
                    "type=bind,src=/host,dst=/data",
                    "alpine",
                    "true",
                ][..],
                &[][..],
            ),
            (
                &["run", "--mount", "type=tmpfs,dst=/tmpfs", "alpine", "true"][..],
                &[][..],
            ),
            (
                &["run", "alpine", "echo", "-v", "scratch:/data"][..],
                &[][..],
            ),
        ] {
            let parsed = parse_oci_create(&strs(cmd), &owner).expect("command must parse");
            let mounts = parsed
                .spec
                .container_mounts()
                .expect("volume extraction must succeed");
            assert_eq!(
                mounts.named_volumes,
                strs(expected),
                "unexpected named volumes for {cmd:?}"
            );
        }
    }

    #[tokio::test]
    async fn ledger_server_rejects_unowned_named_volume_and_allows_owned_volume() {
        let owner = test_owner();
        let dir = env::temp_dir().join(format!("lina-owner-vol-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let server = LedgerServer::start(dir.clone(), owner.clone())
            .await
            .unwrap();
        let endpoint = server.endpoint();
        let token = server.token().to_owned();

        let ep = endpoint.clone();
        let tok = token.clone();
        let refused = tokio::task::spawn_blocking(move || {
            record_via_ipc(
                &ep,
                &tok,
                Path::new("docker"),
                ObjectKind::Container,
                "c-unowned",
                &["scratch".to_owned()],
            )
        })
        .await
        .unwrap();
        assert!(
            matches!(refused, Err(OwnerError::Unlabelled { .. })),
            "unowned named volume must fail with OwnerError::Unlabelled, got {refused:?}"
        );
        assert!(
            Ledger::in_folder(&dir).read_all().unwrap().is_empty(),
            "refused container must not write a ledger entry"
        );

        let ep = endpoint.clone();
        let tok = token.clone();
        tokio::task::spawn_blocking(move || {
            record_via_ipc(
                &ep,
                &tok,
                Path::new("docker"),
                ObjectKind::Volume,
                "scratch",
                &[],
            )
        })
        .await
        .unwrap()
        .expect("volume create intent must record in ledger");

        // Write-ahead intent alone does not grant ownership until volume creation is confirmed.
        let ep = endpoint.clone();
        let tok = token.clone();
        let unconfirmed = tokio::task::spawn_blocking(move || {
            record_via_ipc(
                &ep,
                &tok,
                Path::new("docker"),
                ObjectKind::Container,
                "c-unconfirmed",
                &["scratch".to_owned()],
            )
        })
        .await
        .unwrap();
        assert!(
            matches!(unconfirmed, Err(OwnerError::Unlabelled { .. })),
            "unconfirmed named volume must still be rejected, got {unconfirmed:?}"
        );

        let ep = endpoint.clone();
        let tok = token.clone();
        tokio::task::spawn_blocking(move || confirm_volume_via_ipc(&ep, &tok, "scratch"))
            .await
            .unwrap()
            .expect("confirm_volume must succeed");

        let ep = endpoint.clone();
        let tok = token.clone();
        tokio::task::spawn_blocking(move || {
            record_via_ipc(
                &ep,
                &tok,
                Path::new("docker"),
                ObjectKind::Container,
                "c-owned",
                &["scratch".to_owned()],
            )
        })
        .await
        .unwrap()
        .expect("container mounting confirmed owned volume must succeed");

        let entries = Ledger::in_folder(&dir).read_all().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(
            (entries[0].kind, entries[0].id.as_str()),
            (ObjectKind::Volume, "scratch")
        );
        assert_eq!(
            (entries[1].kind, entries[1].id.as_str()),
            (ObjectKind::Container, "c-owned")
        );

        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn oci_wrap_confirms_volume_ownership_and_checks_image_volumes() {
        let owner = test_owner();
        let dir = env::temp_dir().join(format!("lina-owner-wrap-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let run_temp = prepare_run_temp(&dir, &owner).unwrap();
        let server = LedgerServer::start(dir.clone(), owner.clone())
            .await
            .unwrap();
        let endpoint = server.endpoint();
        let token = server.token().to_owned();

        let state_dir = dir.join("fake-vols");
        fs::create_dir_all(&state_dir).unwrap();
        let log_file = dir.join("fake-docker.log");
        let fake_docker = dir.join("docker");
        let script = format!(
            r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: docker [OPTIONS]"
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  last=""
  for a in "$@"; do last="$a"; done
  case "$last" in
    vol-img) printf 'sha256:vol-img-id\n{{"Volumes":{{"/data":{{}}}}}}\n'; exit 0 ;;
    missing-img) echo "No such image: $last" >&2; exit 1 ;;
    *) printf 'sha256:test-image\n'; exit 0 ;;
  esac
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "inspect" ]; then
  last=""
  for a in "$@"; do last="$a"; done
  if [ -f "{state}/$last" ]; then
    cat "{state}/$last"
  fi
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "create" ]; then
  run_label=""
  prev=""
  last=""
  for a in "$@"; do
    if [ "$prev" = "--label" ]; then
      case "$a" in
        lina.run=*) run_label="${{a#lina.run=}}" ;;
      esac
    fi
    prev="$a"
    last="$a"
  done
  case "$last" in
    fail-vol) exit 1 ;;
    preexisting-vol) printf '' > "{state}/$last"; exit 0 ;;
    *) printf '%s\n' "$run_label" > "{state}/$last" ;;
  esac
fi
printf '%s\n' "$*" >> "{log}"
"#,
            state = state_dir.display(),
            log = log_file.display(),
        );
        write_executable(&fake_docker, &script);

        let run_wrap = |cmd: &[&str]| {
            let ep = endpoint.clone();
            let tok = token.clone();
            let root = run_temp.root.clone();
            let bin = fake_docker.clone();
            let args = strs(cmd);
            tokio::task::spawn_blocking(move || exec_oci_wrap(&ep, &tok, &root, &bin, &args))
        };

        // 1) Failed volume create (exit 1) must not confirm ownership.
        let rc = run_wrap(&["volume", "create", "fail-vol"])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rc, 1);
        let err = run_wrap(&["run", "-v", "fail-vol:/data", "alpine", "true"])
            .await
            .unwrap()
            .expect_err("failed volume create must not authorize mount");
        assert!(matches!(err, OwnerError::Unlabelled { .. }), "{err:?}");

        // 2) Preexisting unlabelled volume (create exits 0, inspect has no lina.run) must fail.
        let err = run_wrap(&["volume", "create", "preexisting-vol"])
            .await
            .unwrap()
            .expect_err("preexisting unlabelled volume must be refused");
        assert!(matches!(err, OwnerError::Unlabelled { .. }), "{err:?}");
        let err = run_wrap(&["run", "-v", "preexisting-vol:/data", "alpine", "true"])
            .await
            .unwrap()
            .expect_err("preexisting unlabelled volume must not authorize mount");
        assert!(matches!(err, OwnerError::Unlabelled { .. }), "{err:?}");

        // 3) Successful volume create with matching lina.run confirms ownership.
        let rc = run_wrap(&["volume", "create", "owned-vol"])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rc, 0);
        let rc = run_wrap(&[
            "run",
            "--name",
            "c-with-owned",
            "-v",
            "owned-vol:/data",
            "alpine",
            "true",
        ])
        .await
        .unwrap()
        .unwrap();
        assert_eq!(rc, 0);

        // 4) Image declaring VOLUME /data: uncovered rejected, bind or owned volume allowed,
        //    and uninspectable image rejected.
        let err = run_wrap(&["run", "--name", "c-uncovered", "vol-img", "true"])
            .await
            .unwrap()
            .expect_err("uncovered image VOLUME /data must be refused");
        assert!(
            matches!(&err, OwnerError::Unlabelled { reason } if reason.contains(r#"declares VOLUME "/data""#)),
            "{err:?}"
        );

        let rc = run_wrap(&[
            "run",
            "--name",
            "c-bind-cover",
            "-v",
            "/host/dir:/data/",
            "vol-img",
            "true",
        ])
        .await
        .unwrap()
        .unwrap();
        assert_eq!(rc, 0);

        let rc = run_wrap(&[
            "run",
            "--name",
            "c-vol-cover",
            "-v",
            "owned-vol:/data",
            "vol-img",
            "true",
        ])
        .await
        .unwrap()
        .unwrap();
        assert_eq!(rc, 0);

        let err = run_wrap(&["run", "--name", "c-missing-img", "missing-img", "true"])
            .await
            .unwrap()
            .expect_err("uninspectable image must be refused");
        assert!(matches!(err, OwnerError::Unlabelled { .. }), "{err:?}");

        let entries = Ledger::in_folder(&dir).read_all().unwrap();
        assert!(
            entries
                .iter()
                .all(|e| e.id != "c-uncovered" && e.id != "c-missing-img"),
            "refused containers must not write ledger entries: {entries:?}"
        );

        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn oci_wrap_revalidates_removed_volume_before_container_mount() {
        let owner = test_owner();
        let dir = env::temp_dir().join(format!("lina-owner-rmvol-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let run_temp = prepare_run_temp(&dir, &owner).unwrap();
        let server = LedgerServer::start(dir.clone(), owner.clone())
            .await
            .unwrap();
        let endpoint = server.endpoint();
        let token = server.token().to_owned();

        let state_dir = dir.join("fake-vols");
        fs::create_dir_all(&state_dir).unwrap();
        let log_file = dir.join("fake-docker.log");
        let fake_docker = dir.join("docker");
        let script = format!(
            r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: docker [OPTIONS]"
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  printf 'sha256:alpine-id\n'
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "inspect" ]; then
  last=""
  for a in "$@"; do last="$a"; done
  if [ ! -f "{state}/$last" ]; then
    echo "No such volume: $last" >&2
    exit 1
  fi
  cat "{state}/$last"
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "rm" ]; then
  last=""
  for a in "$@"; do last="$a"; done
  rm -f "{state}/$last"
  exit 0
fi
if [ "${{1:-}}" = "volume" ] && [ "${{2:-}}" = "create" ]; then
  run_label=""
  prev=""
  last=""
  for a in "$@"; do
    if [ "$prev" = "--label" ]; then
      case "$a" in
        lina.run=*) run_label="${{a#lina.run=}}" ;;
      esac
    fi
    prev="$a"
    last="$a"
  done
  printf '%s\n' "$run_label" > "{state}/$last"
fi
printf '%s\n' "$*" >> "{log}"
"#,
            state = state_dir.display(),
            log = log_file.display(),
        );
        write_executable(&fake_docker, &script);

        let run_wrap = |cmd: &[&str]| {
            let ep = endpoint.clone();
            let tok = token.clone();
            let root = run_temp.root.clone();
            let bin = fake_docker.clone();
            let args = strs(cmd);
            tokio::task::spawn_blocking(move || exec_oci_wrap(&ep, &tok, &root, &bin, &args))
        };

        let rc = run_wrap(&["volume", "create", "scratch"])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rc, 0);

        let rc = run_wrap(&["volume", "rm", "scratch"])
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rc, 0);

        let err = run_wrap(&[
            "run",
            "--name",
            "c-after-rm",
            "-v",
            "scratch:/data",
            "alpine",
            "true",
        ])
        .await
        .unwrap()
        .expect_err("mounting a removed volume must be refused");
        assert!(
            matches!(&err, OwnerError::Unlabelled { reason } if reason.contains(r#"volume inspect failed for "scratch""#)),
            "{err:?}"
        );

        let log = fs::read_to_string(&log_file).unwrap();
        assert!(
            !log.contains("c-after-rm"),
            "refused container must not invoke docker:\n{log}"
        );
        let entries = Ledger::in_folder(&dir).read_all().unwrap();
        assert!(
            entries.iter().all(|e| e.id != "c-after-rm"),
            "refused container must not write ledger entry: {entries:?}"
        );

        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn oci_wrap_pulls_and_pins_immutable_image_id_with_pull_never() {
        let owner = test_owner();
        let dir = env::temp_dir().join(format!("lina-owner-pull-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let run_temp = prepare_run_temp(&dir, &owner).unwrap();
        let server = LedgerServer::start(dir.clone(), owner.clone())
            .await
            .unwrap();
        let endpoint = server.endpoint();
        let token = server.token().to_owned();

        let state_dir = dir.join("fake-imgs");
        fs::create_dir_all(&state_dir).unwrap();
        // Seed stale cached image without VOLUME; pulling upgrades it.
        fs::write(state_dir.join("upgraded-vol:latest"), "sha256:old-cached\n").unwrap();
        fs::write(state_dir.join("example:latest"), "sha256:old-example\n").unwrap();

        let log_file = dir.join("fake-docker.log");
        let fake_docker = dir.join("docker");
        let script = format!(
            r#"#!/bin/sh
set -eu
for arg in "$@"; do
  if [ "$arg" = "--help" ]; then
    echo "Usage: docker [OPTIONS]"
    echo "  --label list   Set metadata labels"
    exit 0
  fi
done
if [ "${{1:-}}" = "pull" ]; then
  img="${{2:-}}"
  printf 'pull %s\n' "$img" >> "{log}"
  case "$img" in
    upgraded-vol:latest) printf 'sha256:pulled-with-vol\n{{"Volumes":{{"/data":{{}}}}}}\n' > "{state}/$img"; exit 0 ;;
    example:latest) printf 'sha256:pulled-clean\n' > "{state}/$img"; exit 0 ;;
    *) exit 1 ;;
  esac
fi
if [ "${{1:-}}" = "image" ] && [ "${{2:-}}" = "inspect" ]; then
  last=""
  for a in "$@"; do last="$a"; done
  if [ ! -f "{state}/$last" ]; then
    echo "No such image: $last" >&2
    exit 1
  fi
  cat "{state}/$last"
  exit 0
fi
printf '%s\n' "$*" >> "{log}"
"#,
            state = state_dir.display(),
            log = log_file.display(),
        );
        write_executable(&fake_docker, &script);

        let run_wrap = |cmd: &[&str]| {
            let ep = endpoint.clone();
            let tok = token.clone();
            let root = run_temp.root.clone();
            let bin = fake_docker.clone();
            let args = strs(cmd);
            tokio::task::spawn_blocking(move || exec_oci_wrap(&ep, &tok, &root, &bin, &args))
        };

        // (a) --pull=always pulls a new version that declares VOLUME /data -> refused.
        let err = run_wrap(&[
            "run",
            "--name",
            "c-pulled-vol",
            "--pull=always",
            "upgraded-vol:latest",
            "true",
        ])
        .await
        .unwrap()
        .expect_err("newly pulled image with uncovered VOLUME /data must be refused");
        assert!(
            matches!(&err, OwnerError::Unlabelled { reason } if reason.contains(r#"declares VOLUME "/data""#)),
            "{err:?}"
        );

        // (b) --pull=always pulls clean image -> executes with --pull=never and immutable ID.
        let rc = run_wrap(&[
            "run",
            "--name",
            "c-pulled-clean",
            "--pull=always",
            "example:latest",
            "true",
        ])
        .await
        .unwrap()
        .unwrap();
        assert_eq!(rc, 0);

        let log = fs::read_to_string(&log_file).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(
            lines.len(),
            3,
            "expected pull(upgraded-vol), pull(example), and pinned run, got:\n{log}"
        );
        assert_eq!(lines[0], "pull upgraded-vol:latest");
        assert_eq!(lines[1], "pull example:latest");
        let run_line = lines[2];
        assert!(
            run_line.contains("--pull=never"),
            "missing --pull=never in: {run_line}"
        );
        assert!(
            !run_line.contains("--pull=always"),
            "stale --pull=always remained in: {run_line}"
        );
        assert!(
            run_line.contains("sha256:pulled-clean"),
            "missing pinned immutable image ID in: {run_line}"
        );
        assert!(
            !run_line.contains("example:latest"),
            "mutable tag remained in: {run_line}"
        );
        assert!(
            !log.contains("c-pulled-vol"),
            "refused container must not invoke docker run:\n{log}"
        );

        let entries = Ledger::in_folder(&dir).read_all().unwrap();
        assert!(
            entries.iter().all(|e| e.id != "c-pulled-vol"),
            "refused container must not write ledger entry: {entries:?}"
        );
        assert!(
            entries
                .iter()
                .any(|e| e.kind == ObjectKind::Container && e.id == "c-pulled-clean"),
            "allowed container missing from ledger: {entries:?}"
        );

        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }
}
