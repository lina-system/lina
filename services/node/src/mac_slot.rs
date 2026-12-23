//! macOS per-run user account slot execution and one-sweep reclaim
//! (docs/core/machines.md, docs/core/nodes.md, lina#1039).
//!
//! When macOS account slot mode is enabled, each worker run (`lina-agent-runtime` or external tool),
//! its spawned tools, preview server, and any detached descendants run under an ephemeral
//! per-run macOS user account (`lina_<node8>_<run12>`) with a private home directory.
//! Before creating the account, the node records `ObjectKind::Account` in `ledger.jsonl`
//! and writes `runs/<run>/mac_account.json`. On normal exit, `stop`, or after a node kill,
//! one sweep (`sweep_once`) kills every process of the account (including double-forked or
//! `setsid` detached processes), deletes the account, and removes its home directory.

#![allow(
    dead_code,
    reason = "macOS account slot implementation also exercised by integration tests on Linux hosts"
)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::owner::{
    CLAIM_GEN_LABEL, EXPIRES_LABEL, GOAL_LABEL, Ledger, NODE_LABEL, ObjectKind, Owner, OwnerError,
    RUN_LABEL, RUNS_DIR, RunTemp, node_id_for_folder,
};
use crate::reclaim::{CleanupReport, ResourcePhase, dir_size};
use crate::slot::absolute_mount_path;

pub const DEFAULT_MAC_HOME_ROOT: &str = "/Users";
pub const MAC_ACCOUNT_FILE: &str = "mac_account.json";
pub const MAC_RWX_ACL_PERMS: &str = "list,add_file,search,add_subdirectory,delete_child,read,write,append,execute,readattr,writeattr,readextattr,writeextattr,readsecurity,file_inherit,directory_inherit";
/// Read and traverse only: no entry that adds, writes, deletes or changes the security of what it covers.
pub const MAC_READ_ACL_PERMS: &str =
    "list,search,read,readattr,readextattr,readsecurity,file_inherit,directory_inherit";

const ACCOUNT_PREFIX: &str = "lina_";
const GIT_CONFIG_COUNT_ENV: &str = "GIT_CONFIG_COUNT";
const GIT_CONFIG_KEY_PREFIX: &str = "GIT_CONFIG_KEY_";
const GIT_CONFIG_VALUE_PREFIX: &str = "GIT_CONFIG_VALUE_";
const GIT_SAFE_DIRECTORY_KEY: &str = "safe.directory";
const STAFF_GID: u32 = 20;
const UID_RANGE_START: u32 = 60_000;
const UID_RANGE_END: u32 = 65_000;
const KILL_VERIFY_ATTEMPTS: usize = 20;
const KILL_VERIFY_SLEEP: Duration = Duration::from_millis(50);

#[derive(Debug, thiserror::Error)]
pub enum MacSlotError {
    #[error("invalid macOS account slot configuration: {0}")]
    Config(String),
    #[error(
        "native macOS account slots require macOS (supply --mac-account-helper on other platforms)"
    )]
    UnsupportedPlatform,
    #[error(transparent)]
    Owner(#[from] OwnerError),
    #[error("could not prepare macOS account slot: {0}")]
    Io(#[from] io::Error),
    #[error("macOS account backend failed during {step}: {detail}")]
    Backend { step: &'static str, detail: String },
    #[error("account {account} still has surviving processes after kill: {pids}")]
    SurvivingProcesses { account: String, pids: String },
    #[error("account {account} home directory still exists after removal: {}", home.display())]
    HomeRemains { account: String, home: PathBuf },
}

/// Per-node macOS account slot configuration stored in `state.json` or passed on the CLI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct MacAccountConfig {
    /// Optional external helper binary implementing `create|exec|kill|delete|list`.
    /// When omitted on macOS, uses the native `dscl`/`pkill`/`pgrep`/`sudo` backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper: Option<PathBuf>,
    /// Parent directory for ephemeral account homes. Defaults to `/Users`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_root: Option<PathBuf>,
}

impl MacAccountConfig {
    pub fn effective_home_root(&self) -> PathBuf {
        self.home_root
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_MAC_HOME_ROOT))
    }

    pub fn validate(&self) -> Result<(), MacSlotError> {
        if let Some(root) = &self.home_root
            && root.as_os_str().is_empty()
        {
            return Err(MacSlotError::Config(
                "mac account home_root cannot be empty".to_owned(),
            ));
        }
        if let Some(helper) = &self.helper {
            if helper.as_os_str().is_empty() {
                return Err(MacSlotError::Config(
                    "mac account helper path cannot be empty".to_owned(),
                ));
            }
            if (helper.components().count() > 1 || helper.is_absolute()) && !helper.is_file() {
                return Err(MacSlotError::Config(format!(
                    "mac account helper {} does not exist",
                    helper.display()
                )));
            }
        }
        Ok(())
    }

    pub fn resolve_backend(&self) -> Result<AccountBackend, MacSlotError> {
        self.validate()?;
        if let Some(helper) = &self.helper {
            if helper.components().count() > 1 || helper.is_absolute() {
                return Ok(AccountBackend::Helper(helper.clone()));
            }
            if let Some(name) = helper.to_str()
                && let Some(found) = find_on_path(name)
            {
                return Ok(AccountBackend::Helper(found));
            }
            return Err(MacSlotError::Config(format!(
                "mac account helper {} was not found on PATH",
                helper.display()
            )));
        }
        if !cfg!(target_os = "macos") {
            return Err(MacSlotError::UnsupportedPlatform);
        }
        Ok(AccountBackend::NativeMacos)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountBackend {
    /// Native macOS Directory Service (`dscl`), `pkill`/`pgrep`, and `sudo -n -u`.
    NativeMacos,
    /// External helper executable (used by rootless tests and custom provisioning).
    Helper(PathBuf),
}

/// Persisted under `runs/<run>/mac_account.json` before account creation so a sweep after a
/// node crash knows both the account name and exact home path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecord {
    pub account: String,
    pub home: PathBuf,
    pub owner: Owner,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub granted_dirs: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub granted_read_dirs: Vec<PathBuf>,
}

/// Command specification executed inside one run's macOS account slot.
#[derive(Clone, Debug)]
pub struct AccountSpec {
    pub workdir: PathBuf,
    /// Non-secret environment variables applied to the run process.
    pub env: Vec<(String, String)>,
    /// Secret environment variables passed by environment inheritance only, never in argv.
    pub secret_env: Vec<(String, String)>,
    /// Command program followed by its arguments.
    pub command: Vec<String>,
    /// When set, native macOS launches wrap the command in `sandbox-exec` denying all outbound
    /// network connections except the node's loopback gate on this port and Unix sockets.
    pub outbound_port: Option<u16>,
}

/// Seatbelt profile denying all outbound network connections except local Unix sockets and the
/// node outbound gate's loopback TCP port.
pub fn seatbelt_outbound_profile(port: u16) -> String {
    format!(
        "(version 1)\n(allow default)\n(deny network-outbound)\n(allow network-outbound (remote unix-socket))\n(allow network-outbound (remote ip \"localhost:{port}\"))\n"
    )
}

/// Node-scoped username prefix (`lina_<node8>_`) so one node never reclaims another node's
/// accounts on a shared Mac.
pub fn node_prefix(node_id: &str) -> String {
    let prefix: String = node_id
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(8)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    format!("{ACCOUNT_PREFIX}{prefix:0<8}_")
}

/// Deterministic, POSIX-safe ephemeral macOS short username (`lina_<node8>_<run12>`, 26 chars).
pub fn account_name(node_id: &str, run: Uuid) -> String {
    let run_hex = run.simple().to_string();
    format!("{}{}", node_prefix(node_id), &run_hex[..12])
}

/// Validates that `name` strictly matches `lina_<8 hex>_<12 hex>` so it can never escape a
/// home root or inject arguments into `dscl`, `pkill`, or `sudo`.
pub fn is_valid_account_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(ACCOUNT_PREFIX) else {
        return false;
    };
    let Some((node_part, run_part)) = rest.split_once('_') else {
        return false;
    };
    node_part.len() == 8
        && run_part.len() == 12
        && node_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && run_part
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn format_owner_comment(owner: &Owner) -> String {
    let mut parts = vec![
        format!("{RUN_LABEL}={}", owner.run),
        format!("{GOAL_LABEL}={}", owner.goal),
        format!("{EXPIRES_LABEL}={}", owner.expires),
    ];
    if let Some(node) = &owner.node {
        parts.push(format!("{NODE_LABEL}={node}"));
    }
    if owner.claim_generation > 0 {
        parts.push(format!("{CLAIM_GEN_LABEL}={}", owner.claim_generation));
    }
    parts.join(" ")
}

/// Parses `lina.run`, `lina.expires`, and optional `lina.node` tokens from a `dscl` Comment value.
pub fn parse_owner_comment(comment: &str) -> Option<(Uuid, i64, Option<String>)> {
    let (run, expires, node, _) = parse_owner_comment_gen(comment)?;
    Some((run, expires, node))
}

/// Parses `lina.run`, `lina.expires`, optional `lina.node`, and optional `lina.claim_generation`.
pub fn parse_owner_comment_gen(comment: &str) -> Option<(Uuid, i64, Option<String>, i64)> {
    let mut run = None;
    let mut expires = None;
    let mut node = None;
    let mut claim_gen = 0i64;
    for token in comment.split_whitespace() {
        if let Some(val) = token.strip_prefix(&format!("{RUN_LABEL}=")) {
            run = Uuid::parse_str(val).ok();
        } else if let Some(val) = token.strip_prefix(&format!("{EXPIRES_LABEL}=")) {
            expires = val.parse::<i64>().ok();
        } else if let Some(val) = token.strip_prefix(&format!("{NODE_LABEL}="))
            && !val.is_empty()
        {
            node = Some(val.to_owned());
        } else if let Some(val) = token.strip_prefix(&format!("{CLAIM_GEN_LABEL}=")) {
            claim_gen = val.parse::<i64>().unwrap_or(0);
        }
    }
    Some((run?, expires.unwrap_or(0), node, claim_gen))
}

/// Builds the ordered `dscl` argument lists that create an isolated hidden local macOS user.
pub fn dscl_create_commands(
    account: &str,
    uid: u32,
    home: &Path,
    owner: &Owner,
) -> Vec<Vec<String>> {
    let record = format!("/Users/{account}");
    let home_str = home.to_string_lossy().into_owned();
    let comment = format_owner_comment(owner);
    vec![
        vec![".".into(), "-create".into(), record.clone()],
        vec![
            ".".into(),
            "-create".into(),
            record.clone(),
            "UserShell".into(),
            "/bin/sh".into(),
        ],
        vec![
            ".".into(),
            "-create".into(),
            record.clone(),
            "RealName".into(),
            format!("LINA Slot {}", owner.run),
        ],
        vec![
            ".".into(),
            "-create".into(),
            record.clone(),
            "UniqueID".into(),
            uid.to_string(),
        ],
        vec![
            ".".into(),
            "-create".into(),
            record.clone(),
            "PrimaryGroupID".into(),
            STAFF_GID.to_string(),
        ],
        vec![
            ".".into(),
            "-create".into(),
            record.clone(),
            "NFSHomeDirectory".into(),
            home_str,
        ],
        vec![
            ".".into(),
            "-create".into(),
            record.clone(),
            "Comment".into(),
            comment,
        ],
        vec![
            ".".into(),
            "-create".into(),
            record,
            "IsHidden".into(),
            "1".into(),
        ],
    ]
}

pub fn dscl_delete_args(account: &str) -> Vec<String> {
    vec![".".into(), "-delete".into(), format!("/Users/{account}")]
}

pub fn pkill_args(account: &str, signal: &str) -> Vec<String> {
    vec![format!("-{signal}"), "-u".into(), account.to_owned()]
}

pub fn pgrep_args(account: &str) -> Vec<String> {
    vec!["-u".into(), account.to_owned()]
}

pub fn chmod_grant_acl_args(account: &str, dir: &Path) -> Vec<OsString> {
    vec![
        "-R".into(),
        "+a".into(),
        format!("{account} allow {MAC_RWX_ACL_PERMS}").into(),
        dir.as_os_str().to_owned(),
    ]
}

pub fn chmod_read_acl_args(account: &str, dir: &Path) -> Vec<OsString> {
    vec![
        "-R".into(),
        "+a".into(),
        format!("{account} allow {MAC_READ_ACL_PERMS}").into(),
        dir.as_os_str().to_owned(),
    ]
}

pub fn chmod_revoke_acl_args(account: &str, dir: &Path) -> Vec<OsString> {
    vec![
        "-R".into(),
        "-a".into(),
        format!("{account} allow {MAC_RWX_ACL_PERMS}").into(),
        dir.as_os_str().to_owned(),
    ]
}

pub fn chmod_revoke_read_acl_args(account: &str, dir: &Path) -> Vec<OsString> {
    vec![
        "-R".into(),
        "-a".into(),
        format!("{account} allow {MAC_READ_ACL_PERMS}").into(),
        dir.as_os_str().to_owned(),
    ]
}

fn lexical_abs_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Some(normalized)
}

/// Appends scoped `safe.directory` entries to `env` using Git's `GIT_CONFIG_COUNT` /
/// `GIT_CONFIG_KEY_<i>` / `GIT_CONFIG_VALUE_<i>` environment protocol.
///
/// Preserves any existing `GIT_CONFIG_COUNT` entries in `env`, deduplicates against existing
/// `safe.directory` values, and never emits a wildcard (`*`).
pub fn append_git_safe_directories(env: &mut Vec<(String, String)>, dirs: &[&Path]) {
    let mut candidates = Vec::new();
    let mut seen_candidates = HashSet::new();
    let mut push_candidate = |p: PathBuf| {
        let s = p.to_string_lossy().into_owned();
        if !s.is_empty() && s != "*" && seen_candidates.insert(s.clone()) {
            candidates.push(s);
        }
    };
    for dir in dirs {
        if dir.as_os_str().is_empty() || *dir == Path::new("*") {
            continue;
        }
        push_candidate(absolute_mount_path(dir));
        if let Some(lexical) = lexical_abs_path(dir) {
            push_candidate(lexical);
        }
    }
    if candidates.is_empty() {
        return;
    }

    let start_count: usize = env
        .iter()
        .rev()
        .find(|(k, _)| k == GIT_CONFIG_COUNT_ENV)
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);

    let mut existing_keys: HashMap<usize, String> = HashMap::new();
    let mut existing_vals: HashMap<usize, String> = HashMap::new();
    for (k, v) in env.iter() {
        if let Some(rest) = k.strip_prefix(GIT_CONFIG_KEY_PREFIX)
            && let Ok(idx) = rest.parse::<usize>()
        {
            existing_keys.insert(idx, v.clone());
        } else if let Some(rest) = k.strip_prefix(GIT_CONFIG_VALUE_PREFIX)
            && let Ok(idx) = rest.parse::<usize>()
        {
            existing_vals.insert(idx, v.clone());
        }
    }

    let mut existing_safe: HashSet<String> = HashSet::new();
    for idx in 0..start_count {
        if existing_keys
            .get(&idx)
            .is_some_and(|k| k.eq_ignore_ascii_case(GIT_SAFE_DIRECTORY_KEY))
            && let Some(val) = existing_vals.get(&idx)
        {
            existing_safe.insert(val.clone());
        }
    }

    let mut next_idx = start_count;
    for path in candidates {
        if !existing_safe.insert(path.clone()) {
            continue;
        }
        env.push((
            format!("{GIT_CONFIG_KEY_PREFIX}{next_idx}"),
            GIT_SAFE_DIRECTORY_KEY.to_owned(),
        ));
        env.push((format!("{GIT_CONFIG_VALUE_PREFIX}{next_idx}"), path));
        next_idx += 1;
    }

    if next_idx > start_count {
        env.retain(|(k, _)| k != GIT_CONFIG_COUNT_ENV);
        env.push((GIT_CONFIG_COUNT_ENV.to_owned(), next_idx.to_string()));
    }
}

/// Builds `sudo` argv for running `spec` as `account`.
///
/// Secret keys are preserved via `--preserve-env=K1,K2` and supplied via process environment
/// inheritance so secret values never appear in argv.
pub fn sudo_exec_args(account: &str, home: &Path, spec: &AccountSpec) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-n".into(), "-H".into(), "-u".into(), account.into()];
    if !spec.secret_env.is_empty() {
        let keys: Vec<&str> = spec.secret_env.iter().map(|(k, _)| k.as_str()).collect();
        args.push(format!("--preserve-env={}", keys.join(",")).into());
    }
    args.push("--".into());
    args.push("/usr/bin/env".into());
    args.push(format!("HOME={}", home.to_string_lossy()).into());
    args.push(format!("USER={account}").into());
    args.push(format!("LOGNAME={account}").into());
    let mut env = spec.env.clone();
    append_git_safe_directories(&mut env, &[spec.workdir.as_path()]);
    for (k, v) in &env {
        if matches!(k.as_str(), "HOME" | "USER" | "LOGNAME") {
            continue;
        }
        args.push(format!("{k}={v}").into());
    }
    if let Some(port) = spec.outbound_port {
        args.push("/usr/bin/sandbox-exec".into());
        args.push("-p".into());
        args.push(seatbelt_outbound_profile(port).into());
        args.push("--".into());
    }
    for part in &spec.command {
        args.push(part.into());
    }
    args
}

/// Parses `dscl . -list /Users UniqueID` output into the set of allocated UIDs.
pub fn parse_dscl_uids(output: &str) -> HashSet<u32> {
    output
        .lines()
        .filter_map(|line| line.split_whitespace().last()?.parse::<u32>().ok())
        .collect()
}

pub fn pick_free_uid(used: &HashSet<u32>) -> Result<u32, MacSlotError> {
    (UID_RANGE_START..UID_RANGE_END)
        .find(|uid| !used.contains(uid))
        .ok_or_else(|| MacSlotError::Backend {
            step: "pick_uid",
            detail: format!("no free UID in {UID_RANGE_START}..{UID_RANGE_END}"),
        })
}

/// Owned handle to one run's ephemeral macOS user account slot.
///
/// Dropping it kills all processes of the account, deletes the account, and removes its home
/// if it has not already been reclaimed.
pub struct MacAccountSlot {
    account: String,
    home: PathBuf,
    owner: Owner,
    record_path: PathBuf,
    granted_dirs: Mutex<Vec<PathBuf>>,
    granted_read_dirs: Mutex<Vec<PathBuf>>,
    backend: AccountBackend,
    removed: AtomicBool,
}

impl MacAccountSlot {
    pub fn create(
        node_folder: &Path,
        config: &MacAccountConfig,
        owner: &Owner,
    ) -> Result<Self, MacSlotError> {
        let backend = config.resolve_backend()?;
        let node_id = owner
            .node
            .clone()
            .unwrap_or_else(|| node_id_for_folder(node_folder));
        let account = account_name(&node_id, owner.run);
        if !is_valid_account_name(&account) {
            return Err(MacSlotError::Config(format!(
                "generated invalid account name: {account}"
            )));
        }
        let home_root = absolute_mount_path(&config.effective_home_root());
        let home = home_root.join(&account);

        // Write-ahead ledger recording BEFORE creating the OS account or home directory.
        let mut owned = owner.clone();
        if owned.node.is_none() {
            owned = owned.with_node(node_id);
        }
        let ledger = Ledger::in_folder(node_folder);
        ledger.record(ObjectKind::Account, account.clone(), &owned)?;

        let run_dir = node_folder.join(RUNS_DIR).join(owner.run.to_string());
        fs::create_dir_all(&run_dir)?;
        let record_path = run_dir.join(MAC_ACCOUNT_FILE);
        let record = AccountRecord {
            account: account.clone(),
            home: home.clone(),
            owner: owned.clone(),
            granted_dirs: Vec::new(),
            granted_read_dirs: Vec::new(),
        };
        write_account_record(&record_path, &record)?;

        create_account(&backend, &account, &home, &owned)?;

        Ok(Self {
            account,
            home,
            owner: owned,
            record_path,
            granted_dirs: Mutex::new(Vec::new()),
            granted_read_dirs: Mutex::new(Vec::new()),
            backend,
            removed: AtomicBool::new(false),
        })
    }

    fn snapshot_granted(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let granted_dirs = self
            .granted_dirs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let granted_read_dirs = self
            .granted_read_dirs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        (granted_dirs, granted_read_dirs)
    }

    fn persist_record(&self) -> Result<(), MacSlotError> {
        let (granted_dirs, granted_read_dirs) = self.snapshot_granted();
        let record = AccountRecord {
            account: self.account.clone(),
            home: self.home.clone(),
            owner: self.owner.clone(),
            granted_dirs,
            granted_read_dirs,
        };
        write_account_record(&self.record_path, &record)
    }

    /// Grants the run account read/write/traverse access to `dirs` (such as `folder.work` and
    /// `run_tmp`) while preserving node-user ownership, and records them for cleanup on teardown
    /// or crash sweep.
    pub fn grant_dirs(&self, dirs: &[&Path]) -> Result<(), MacSlotError> {
        let normalized: Vec<PathBuf> = dirs
            .iter()
            .filter(|d| d.exists())
            .map(|d| absolute_mount_path(d))
            .collect();
        if normalized.is_empty() {
            return Ok(());
        }
        {
            let mut guard = self
                .granted_dirs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for dir in &normalized {
                if !guard.contains(dir) {
                    guard.push(dir.clone());
                }
            }
        }
        self.persist_record()?;
        for dir in &normalized {
            grant_dir_access(&self.backend, &self.account, dir)?;
        }
        Ok(())
    }

    /// Lets the run account, and no other, read `dir`: a folder of the node's user with mode 0700
    /// that the account cannot write, such as the run's answers (lina#573). The run's folder goes
    /// with the sweep, so nothing revokes it.
    pub fn grant_read(&self, dir: &Path) -> Result<(), MacSlotError> {
        let dir = absolute_mount_path(dir);
        self.apply_read_acl(&dir)
    }

    /// Lets the run account read a persistent host directory (such as a shared build cache) and
    /// records `dir` in the account record so teardown and crash sweep revoke the read ACL.
    pub fn grant_read_persistent(&self, dir: &Path) -> Result<(), MacSlotError> {
        let dir = absolute_mount_path(dir);
        if !is_valid_account_name(&self.account) {
            return Err(MacSlotError::Config(format!(
                "refusing invalid account name: {}",
                self.account
            )));
        }
        {
            let mut guard = self
                .granted_read_dirs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.contains(&dir) {
                guard.push(dir.clone());
            }
        }
        self.persist_record()?;
        self.apply_read_acl(&dir)
    }

    fn apply_read_acl(&self, dir: &Path) -> Result<(), MacSlotError> {
        if !is_valid_account_name(&self.account) {
            return Err(MacSlotError::Config(format!(
                "refusing invalid account name: {}",
                self.account
            )));
        }
        let granted = match &self.backend {
            // The node's user owns the folder, so it sets the entry without privilege.
            AccountBackend::NativeMacos => run_checked(
                Command::new("chmod").args(chmod_read_acl_args(&self.account, dir)),
                "chmod_read_acl",
            ),
            AccountBackend::Helper(helper) => run_checked(
                Command::new(helper)
                    .arg("grant-read")
                    .arg(&self.account)
                    .arg(dir),
                "helper_grant_read",
            ),
        };
        granted.map(drop)
    }

    /// Whether the run account, with the access it has now, can read and run every one of `files`.
    pub fn can_use(&self, workdir: &Path, files: &[PathBuf]) -> bool {
        const PROBE: &str = r#"for f; do [ -r "$f" ] && [ -x "$f" ] || exit 1; done"#;
        let mut command: Vec<String> = ["/bin/sh", "-c", PROBE, "sh"].map(str::to_owned).into();
        command.extend(files.iter().map(|f| f.to_string_lossy().into_owned()));
        let (program, args) = self.engine_launch(&AccountSpec {
            workdir: workdir.to_path_buf(),
            env: Vec::new(),
            secret_env: Vec::new(),
            command,
            outbound_port: None,
        });
        run_checked(Command::new(program).args(args), "can_use").is_ok()
    }

    pub fn account(&self) -> &str {
        &self.account
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn backend(&self) -> &AccountBackend {
        &self.backend
    }

    /// Returns `(program, args)` suitable for `Worker::start_contained` (`lina-agent-runtime`).
    pub fn engine_launch(&self, spec: &AccountSpec) -> (PathBuf, Vec<OsString>) {
        match &self.backend {
            AccountBackend::NativeMacos => (
                PathBuf::from("sudo"),
                sudo_exec_args(&self.account, &self.home, spec),
            ),
            AccountBackend::Helper(helper) => (
                helper.clone(),
                helper_exec_args(&self.account, &self.home, spec),
            ),
        }
    }

    /// Builds a `tokio::process::Command` for external tools, passing secrets via env inheritance.
    pub fn start_command(&self, spec: &AccountSpec) -> tokio::process::Command {
        let (program, args) = self.engine_launch(spec);
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args);
        cmd.current_dir(&spec.workdir);
        for (k, v) in &spec.secret_env {
            cmd.env(k, v);
        }
        cmd
    }

    /// Kills all processes of the account (including detached ones), revokes granted directory
    /// ACLs, deletes the account, and removes its home directory.
    pub fn remove(&self) -> Result<(), MacSlotError> {
        if self.removed.load(Ordering::SeqCst) {
            return Ok(());
        }
        let (granted, granted_read) = self.snapshot_granted();
        teardown_account(
            &self.backend,
            &self.account,
            &self.home,
            &granted,
            &granted_read,
        )?;
        self.removed.store(true, Ordering::SeqCst);
        Ok(())
    }

    pub async fn remove_async(&self) -> bool {
        if self.removed.load(Ordering::SeqCst) {
            return true;
        }
        let backend = self.backend.clone();
        let account = self.account.clone();
        let home = self.home.clone();
        let (granted, granted_read) = self.snapshot_granted();
        let res = tokio::task::spawn_blocking(move || {
            teardown_account(&backend, &account, &home, &granted, &granted_read)
        })
        .await;
        if let Ok(Ok(())) = res {
            self.removed.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }
}

impl Drop for MacAccountSlot {
    fn drop(&mut self) {
        if !self.removed.load(Ordering::SeqCst) {
            let (granted, granted_read) = self.snapshot_granted();
            let _ = teardown_account(
                &self.backend,
                &self.account,
                &self.home,
                &granted,
                &granted_read,
            );
            self.removed.store(true, Ordering::SeqCst);
        }
    }
}

fn helper_exec_args(account: &str, home: &Path, spec: &AccountSpec) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "exec".into(),
        account.into(),
        home.as_os_str().to_owned(),
        absolute_mount_path(&spec.workdir).into_os_string(),
    ];
    args.push("-e".into());
    args.push(format!("HOME={}", home.to_string_lossy()).into());
    args.push("-e".into());
    args.push(format!("USER={account}").into());
    args.push("-e".into());
    args.push(format!("LOGNAME={account}").into());
    let mut env = spec.env.clone();
    append_git_safe_directories(&mut env, &[spec.workdir.as_path()]);
    for (k, v) in &env {
        if matches!(k.as_str(), "HOME" | "USER" | "LOGNAME") {
            continue;
        }
        args.push("-e".into());
        args.push(format!("{k}={v}").into());
    }
    args.push("--".into());
    for part in &spec.command {
        args.push(part.into());
    }
    args
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacSweepReport {
    pub removed_accounts: Vec<String>,
    pub removed_homes: Vec<PathBuf>,
    pub removed_temp_dirs: Vec<PathBuf>,
    pub reclaimed_bytes: u64,
    pub remaining_ids: Vec<String>,
    pub reports: Vec<CleanupReport>,
    pub errors: Vec<String>,
}

impl MacSweepReport {
    pub fn is_empty(&self) -> bool {
        self.removed_accounts.is_empty()
            && self.removed_homes.is_empty()
            && self.removed_temp_dirs.is_empty()
    }
}

fn should_reclaim_assignment<F>(
    run: Uuid,
    claim_generation: i64,
    expires: i64,
    is_active: &F,
    now: i64,
) -> bool
where
    F: Fn(Uuid, i64) -> bool,
{
    !is_active(run, claim_generation) || (expires > 0 && expires <= now)
}

/// One sweep that kills every surviving process of ended/expired macOS run accounts (including
/// detached processes), deletes those accounts, removes their home directories, removes their
/// per-run temp folders, and compacts `ledger.jsonl`.
pub fn sweep_once(
    node_folder: &Path,
    config: &MacAccountConfig,
    active_runs: &HashSet<Uuid>,
    now: i64,
) -> MacSweepReport {
    let node_id = node_id_for_folder(node_folder);
    sweep_once_with_active(
        node_folder,
        config,
        &|run| active_runs.contains(&run),
        &|acct| {
            active_runs
                .iter()
                .any(|&r| account_name(&node_id, r) == acct)
        },
        now,
    )
}

pub fn sweep_once_with_active<F, G>(
    node_folder: &Path,
    config: &MacAccountConfig,
    is_active: &F,
    is_active_account: &G,
    now: i64,
) -> MacSweepReport
where
    F: Fn(Uuid) -> bool,
    G: Fn(&str) -> bool,
{
    sweep_once_with_assignments(
        node_folder,
        config,
        &|run, _gen| is_active(run),
        is_active_account,
        now,
    )
}

pub fn sweep_once_with_assignments<F, G>(
    node_folder: &Path,
    config: &MacAccountConfig,
    is_active_assignment: &F,
    is_active_account: &G,
    now: i64,
) -> MacSweepReport
where
    F: Fn(Uuid, i64) -> bool,
    G: Fn(&str) -> bool,
{
    let mut report = MacSweepReport::default();
    let backend = match config.resolve_backend() {
        Ok(b) => b,
        Err(err) => {
            report.errors.push(format!("resolve mac backend: {err}"));
            return report;
        }
    };
    let ledger = Ledger::in_folder(node_folder);
    let node_id = node_id_for_folder(node_folder);
    let prefix = node_prefix(&node_id);
    let home_root = absolute_mount_path(&config.effective_home_root());

    #[derive(Clone)]
    struct SweepAccount {
        home: PathBuf,
        run: Uuid,
        claim_generation: i64,
        expires: i64,
        granted_dirs: Vec<PathBuf>,
        granted_read_dirs: Vec<PathBuf>,
    }

    #[derive(Default)]
    struct AssignmentOutcome {
        reclaimed_bytes: u64,
        remaining_ids: Vec<String>,
        errors: Vec<String>,
    }

    // All known node accounts (including active runs) from write-ahead ledger and per-run records,
    // used to recover real run identity when a live account is still being created before dscl
    // writes its Comment attribute.
    let mut known_accounts: HashMap<String, SweepAccount> = HashMap::new();
    // Reclaim candidates: account -> SweepAccount
    let mut accounts: BTreeMap<String, SweepAccount> = BTreeMap::new();
    let mut temp_dirs: BTreeMap<PathBuf, (Uuid, i64, i64)> = BTreeMap::new();

    match ledger.read_all() {
        Ok(entries) => {
            for entry in entries {
                if entry.kind == ObjectKind::Account
                    && is_valid_account_name(&entry.id)
                    && entry.id.starts_with(&prefix)
                {
                    let home = home_root.join(&entry.id);
                    let candidate = SweepAccount {
                        home,
                        run: entry.owner.run,
                        claim_generation: entry.owner.claim_generation,
                        expires: entry.owner.expires,
                        granted_dirs: Vec::new(),
                        granted_read_dirs: Vec::new(),
                    };
                    known_accounts.insert(entry.id.clone(), candidate.clone());
                    if should_reclaim_assignment(
                        entry.owner.run,
                        entry.owner.claim_generation,
                        entry.owner.expires,
                        is_active_assignment,
                        now,
                    ) {
                        accounts.insert(entry.id, candidate);
                    }
                    continue;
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
                if entry.kind == ObjectKind::TempDir {
                    temp_dirs.insert(
                        PathBuf::from(entry.id),
                        (
                            entry.owner.run,
                            entry.owner.claim_generation,
                            entry.owner.expires,
                        ),
                    );
                }
            }
        }
        Err(err) => {
            report.errors.push(format!("ledger read failed: {err}"));
        }
    }

    let runs_dir = node_folder.join(RUNS_DIR);
    if let Ok(entries) = fs::read_dir(&runs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            if let Ok(bytes) = fs::read(path.join(MAC_ACCOUNT_FILE))
                && let Ok(rec) = serde_json::from_slice::<AccountRecord>(&bytes)
                && is_valid_account_name(&rec.account)
                && rec.account.starts_with(&prefix)
            {
                let candidate = SweepAccount {
                    home: rec.home,
                    run: rec.owner.run,
                    claim_generation: rec.owner.claim_generation,
                    expires: rec.owner.expires,
                    granted_dirs: rec.granted_dirs,
                    granted_read_dirs: rec.granted_read_dirs,
                };
                known_accounts.insert(rec.account.clone(), candidate.clone());
                if should_reclaim_assignment(
                    candidate.run,
                    candidate.claim_generation,
                    candidate.expires,
                    is_active_assignment,
                    now,
                ) {
                    accounts.insert(rec.account, candidate);
                } else {
                    accounts.remove(&rec.account);
                }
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
                temp_dirs.entry(canon).or_insert((run, claim_gen, expires));
            }
        }
    }

    match list_node_accounts(&backend, &node_id, &prefix, &home_root) {
        Ok(live) => {
            for (account, home, mut run, mut expires, mut claim_gen) in live {
                let mut granted_dirs = Vec::new();
                let mut granted_read_dirs = Vec::new();
                if let Some(known) = known_accounts.get(&account) {
                    if run.is_nil() {
                        run = known.run;
                        expires = known.expires;
                        claim_gen = known.claim_generation;
                    } else if claim_gen == 0 && run == known.run {
                        claim_gen = known.claim_generation;
                    }
                    granted_dirs = known.granted_dirs.clone();
                    granted_read_dirs = known.granted_read_dirs.clone();
                }
                if run.is_nil() && is_active_account(&account) {
                    accounts.remove(&account);
                    continue;
                }
                if should_reclaim_assignment(run, claim_gen, expires, is_active_assignment, now) {
                    accounts.insert(
                        account,
                        SweepAccount {
                            home,
                            run,
                            claim_generation: claim_gen,
                            expires,
                            granted_dirs,
                            granted_read_dirs,
                        },
                    );
                } else {
                    accounts.remove(&account);
                }
            }
        }
        Err(err) => {
            report.errors.push(format!("list mac accounts: {err}"));
        }
    }

    let mut reclaimed_keys: HashSet<(ObjectKind, String, Uuid, i64)> = HashSet::new();
    let mut outcomes: BTreeMap<(Uuid, i64), AssignmentOutcome> = BTreeMap::new();
    let mut touched_ids: HashSet<(Uuid, i64, ObjectKind, String)> = HashSet::new();

    for (account, candidate) in accounts {
        if let Some(known) = known_accounts.get(&account)
            && !should_reclaim_assignment(
                known.run,
                known.claim_generation,
                known.expires,
                is_active_assignment,
                now,
            )
        {
            continue;
        }
        if (candidate.run.is_nil() && is_active_account(&account))
            || !should_reclaim_assignment(
                candidate.run,
                candidate.claim_generation,
                candidate.expires,
                is_active_assignment,
                now,
            )
        {
            continue;
        }
        let key = (candidate.run, candidate.claim_generation);
        touched_ids.insert((key.0, key.1, ObjectKind::Account, account.clone()));
        outcomes.entry(key).or_default();
        let home_existed = candidate.home.exists();
        let home_bytes = if home_existed {
            dir_size(&candidate.home)
        } else {
            0
        };
        match teardown_account(
            &backend,
            &account,
            &candidate.home,
            &candidate.granted_dirs,
            &candidate.granted_read_dirs,
        ) {
            Ok(()) => {
                reclaimed_keys.insert((ObjectKind::Account, account.clone(), key.0, key.1));
                outcomes.entry(key).or_default().reclaimed_bytes += home_bytes;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(home_bytes);
                report.removed_accounts.push(account);
                if home_existed {
                    report.removed_homes.push(candidate.home);
                }
            }
            Err(err) => {
                let msg = format!("reclaim mac account {account}: {err}");
                let entry = outcomes.entry(key).or_default();
                entry.remaining_ids.push(account.clone());
                entry.errors.push(msg.clone());
                report.remaining_ids.push(account);
                report.errors.push(msg);
            }
        }
    }

    for (dir, (run, claim_gen, expires)) in temp_dirs {
        if !should_reclaim_assignment(run, claim_gen, expires, is_active_assignment, now) {
            continue;
        }
        let key = (run, claim_gen);
        let id = dir.to_string_lossy().into_owned();
        touched_ids.insert((run, claim_gen, ObjectKind::TempDir, id.clone()));
        // A folder known only by its name has no expiry, and no generation to report on unless it is removed.
        if expires != 0 {
            outcomes.entry(key).or_default();
        }
        let safe_dir = match crate::owner::owned_run_temp_dir(node_folder, &dir) {
            Ok(Some(safe)) => safe,
            Ok(None) => {
                reclaimed_keys.insert((ObjectKind::TempDir, id, run, claim_gen));
                continue;
            }
            Err(err) => {
                reclaimed_keys.insert((ObjectKind::TempDir, id, run, claim_gen));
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
                reclaimed_keys.insert((ObjectKind::TempDir, id, run, claim_gen));
                continue;
            }
            Err(err) => {
                let msg = format!("check temp dir {}: {err}", safe_dir.display());
                let entry = outcomes.entry(key).or_default();
                entry.remaining_ids.push(id.clone());
                entry.errors.push(msg.clone());
                report.remaining_ids.push(id);
                report.errors.push(msg);
                continue;
            }
        };
        if let Ok(disk_owner) = RunTemp::read_owner(&safe_dir)
            && !should_reclaim_assignment(
                disk_owner.run,
                disk_owner.claim_generation,
                disk_owner.expires,
                is_active_assignment,
                now,
            )
        {
            reclaimed_keys.insert((ObjectKind::TempDir, id, run, claim_gen));
            continue;
        }
        let freed = dir_size(&safe_dir);
        match fs::remove_dir_all(&safe_dir) {
            Ok(()) => {
                reclaimed_keys.insert((ObjectKind::TempDir, id, run, claim_gen));
                outcomes.entry(key).or_default().reclaimed_bytes += freed;
                report.reclaimed_bytes = report.reclaimed_bytes.saturating_add(freed);
                report.removed_temp_dirs.push(safe_dir);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                reclaimed_keys.insert((ObjectKind::TempDir, id, run, claim_gen));
            }
            Err(err) => {
                let msg = format!("remove temp dir {}: {err}", safe_dir.display());
                let entry = outcomes.entry(key).or_default();
                entry.remaining_ids.push(id.clone());
                entry.errors.push(msg.clone());
                report.remaining_ids.push(id);
                report.errors.push(msg);
            }
        }
    }

    if (!reclaimed_keys.is_empty() || !outcomes.is_empty())
        && let Err(err) = ledger.mutate_entries(|entry| {
            let key = (entry.owner.run, entry.owner.claim_generation);
            if reclaimed_keys.contains(&(entry.kind, entry.id.clone(), key.0, key.1)) {
                return false;
            }
            if let Some(outcome) = outcomes.get(&key)
                && touched_ids.contains(&(key.0, key.1, entry.kind, entry.id.clone()))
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

fn privileged_cmd(program: &str) -> Command {
    if rustix::process::geteuid().as_raw() == 0 {
        Command::new(program)
    } else {
        let mut cmd = Command::new("sudo");
        cmd.arg("-n").arg(program);
        cmd
    }
}

fn run_checked(cmd: &mut Command, step: &'static str) -> Result<String, MacSlotError> {
    let output = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| MacSlotError::Backend {
            step,
            detail: e.to_string(),
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if stderr.is_empty() { stdout } else { stderr };
        return Err(MacSlotError::Backend {
            step,
            detail: format!("exit {}: {detail}", output.status),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn create_account(
    backend: &AccountBackend,
    account: &str,
    home: &Path,
    owner: &Owner,
) -> Result<(), MacSlotError> {
    if !is_valid_account_name(account) {
        return Err(MacSlotError::Config(format!(
            "refusing invalid account name: {account}"
        )));
    }
    match backend {
        AccountBackend::NativeMacos => {
            let uid_out = run_checked(
                Command::new("dscl").args([".", "-list", "/Users", "UniqueID"]),
                "list_uids",
            )?;
            let uid = pick_free_uid(&parse_dscl_uids(&uid_out))?;
            for args in dscl_create_commands(account, uid, home, owner) {
                run_checked(privileged_cmd("dscl").args(&args), "dscl_create")?;
            }
            if let Err(err) = fs::create_dir_all(home) {
                if err.kind() == io::ErrorKind::PermissionDenied {
                    run_checked(
                        privileged_cmd("mkdir").args(["-p", "-m", "700"]).arg(home),
                        "mkdir_home",
                    )?;
                } else {
                    return Err(MacSlotError::Io(err));
                }
            } else {
                let _ = fs::set_permissions(home, fs::Permissions::from_mode(0o700));
            }
            run_checked(
                privileged_cmd("chown")
                    .args(["-R", &format!("{uid}:{STAFF_GID}")])
                    .arg(home),
                "chown_home",
            )?;
            Ok(())
        }
        AccountBackend::Helper(helper) => {
            let node_id = owner.node.as_deref().unwrap_or("");
            run_checked(
                Command::new(helper)
                    .arg("create")
                    .arg(account)
                    .arg(home)
                    .arg(owner.run.to_string())
                    .arg(owner.goal.to_string())
                    .arg(owner.expires.to_string())
                    .arg(node_id),
                "helper_create",
            )?;
            Ok(())
        }
    }
}

fn write_account_record(path: &Path, record: &AccountRecord) -> Result<(), MacSlotError> {
    let bytes = serde_json::to_vec(record)
        .map_err(|e| MacSlotError::Io(io::Error::other(e.to_string())))?;
    fs::write(path, bytes)?;
    Ok(())
}

fn grant_dir_access(
    backend: &AccountBackend,
    account: &str,
    dir: &Path,
) -> Result<(), MacSlotError> {
    if !is_valid_account_name(account) {
        return Err(MacSlotError::Config(format!(
            "refusing invalid account name: {account}"
        )));
    }
    match backend {
        AccountBackend::NativeMacos => {
            run_checked(
                privileged_cmd("chmod").args(chmod_grant_acl_args(account, dir)),
                "chmod_grant_acl",
            )?;
            Ok(())
        }
        AccountBackend::Helper(helper) => {
            run_checked(
                Command::new(helper).arg("grant").arg(account).arg(dir),
                "helper_grant",
            )?;
            Ok(())
        }
    }
}

fn revoke_dirs_access(
    backend: &AccountBackend,
    account: &str,
    dirs: &[PathBuf],
    read_dirs: &[PathBuf],
) {
    if (dirs.is_empty() && read_dirs.is_empty()) || !is_valid_account_name(account) {
        return;
    }
    for dir in dirs {
        if !dir.exists() {
            continue;
        }
        match backend {
            AccountBackend::NativeMacos => {
                let _ = privileged_cmd("chmod")
                    .args(chmod_revoke_acl_args(account, dir))
                    .stdin(Stdio::null())
                    .output();
            }
            AccountBackend::Helper(helper) => {
                let _ = Command::new(helper)
                    .arg("revoke")
                    .arg(account)
                    .arg(dir)
                    .stdin(Stdio::null())
                    .output();
            }
        }
    }
    for dir in read_dirs {
        if !dir.exists() {
            continue;
        }
        match backend {
            AccountBackend::NativeMacos => {
                let _ = privileged_cmd("chmod")
                    .args(chmod_revoke_read_acl_args(account, dir))
                    .stdin(Stdio::null())
                    .output();
            }
            AccountBackend::Helper(helper) => {
                let _ = Command::new(helper)
                    .arg("revoke")
                    .arg(account)
                    .arg(dir)
                    .stdin(Stdio::null())
                    .output();
            }
        }
    }
}

fn teardown_account(
    backend: &AccountBackend,
    account: &str,
    home: &Path,
    granted_dirs: &[PathBuf],
    granted_read_dirs: &[PathBuf],
) -> Result<(), MacSlotError> {
    if !is_valid_account_name(account) {
        return Err(MacSlotError::Config(format!(
            "refusing invalid account name: {account}"
        )));
    }
    kill_account_processes(backend, account)?;
    revoke_dirs_access(backend, account, granted_dirs, granted_read_dirs);
    delete_account_and_home(backend, account, home)?;
    Ok(())
}

fn kill_account_processes(backend: &AccountBackend, account: &str) -> Result<(), MacSlotError> {
    match backend {
        AccountBackend::NativeMacos => {
            let _ = privileged_cmd("pkill")
                .args(pkill_args(account, "TERM"))
                .stdin(Stdio::null())
                .output();
            for attempt in 0..KILL_VERIFY_ATTEMPTS {
                let check = Command::new("pgrep")
                    .args(pgrep_args(account))
                    .stdin(Stdio::null())
                    .output()
                    .map_err(|e| MacSlotError::Backend {
                        step: "pgrep",
                        detail: e.to_string(),
                    })?;
                if check.status.code() == Some(1) {
                    return Ok(());
                }
                if !check.status.success() {
                    let stderr = String::from_utf8_lossy(&check.stderr).trim().to_owned();
                    if stderr.contains("Unknown user") || stderr.contains("unknown user") {
                        return Ok(());
                    }
                    return Err(MacSlotError::Backend {
                        step: "pgrep",
                        detail: stderr,
                    });
                }
                let _ = privileged_cmd("pkill")
                    .args(pkill_args(account, "KILL"))
                    .stdin(Stdio::null())
                    .output();
                if attempt + 1 == KILL_VERIFY_ATTEMPTS {
                    let pids = String::from_utf8_lossy(&check.stdout)
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(",");
                    return Err(MacSlotError::SurvivingProcesses {
                        account: account.to_owned(),
                        pids,
                    });
                }
                thread::sleep(KILL_VERIFY_SLEEP);
            }
            Ok(())
        }
        AccountBackend::Helper(helper) => {
            run_checked(Command::new(helper).arg("kill").arg(account), "helper_kill")?;
            Ok(())
        }
    }
}

fn delete_account_and_home(
    backend: &AccountBackend,
    account: &str,
    home: &Path,
) -> Result<(), MacSlotError> {
    match backend {
        AccountBackend::NativeMacos => {
            let output = privileged_cmd("dscl")
                .args(dscl_delete_args(account))
                .stdin(Stdio::null())
                .output()
                .map_err(|e| MacSlotError::Backend {
                    step: "dscl_delete",
                    detail: e.to_string(),
                })?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let absent = stderr.contains("eDSRecordNotFound")
                    || stderr.contains("Invalid Path")
                    || stderr.contains("does not exist");
                if !absent {
                    return Err(MacSlotError::Backend {
                        step: "dscl_delete",
                        detail: stderr.trim().to_owned(),
                    });
                }
            }
            if home.exists()
                && let Err(err) = fs::remove_dir_all(home)
                && err.kind() != io::ErrorKind::NotFound
            {
                run_checked(
                    privileged_cmd("rm").args(["-rf", "--"]).arg(home),
                    "rm_home",
                )?;
            }
            if home.exists() {
                return Err(MacSlotError::HomeRemains {
                    account: account.to_owned(),
                    home: home.to_path_buf(),
                });
            }
            Ok(())
        }
        AccountBackend::Helper(helper) => {
            run_checked(
                Command::new(helper).arg("delete").arg(account).arg(home),
                "helper_delete",
            )?;
            if home.exists() {
                return Err(MacSlotError::HomeRemains {
                    account: account.to_owned(),
                    home: home.to_path_buf(),
                });
            }
            Ok(())
        }
    }
}

type ListedAccount = (String, PathBuf, Uuid, i64, i64);

fn list_node_accounts(
    backend: &AccountBackend,
    node_id: &str,
    prefix: &str,
    home_root: &Path,
) -> Result<Vec<ListedAccount>, MacSlotError> {
    match backend {
        AccountBackend::NativeMacos => {
            let out = run_checked(
                Command::new("dscl").args([".", "-list", "/Users"]),
                "dscl_list",
            )?;
            let mut found = Vec::new();
            for name in out.lines().map(str::trim) {
                if !name.starts_with(prefix) || !is_valid_account_name(name) {
                    continue;
                }
                let record = format!("/Users/{name}");
                let comment_out = Command::new("dscl")
                    .args([".", "-read", &record, "Comment"])
                    .stdin(Stdio::null())
                    .output()
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .unwrap_or_default();
                let parsed = parse_owner_comment_gen(&comment_out);
                if let Some((run, expires, owner_node, claim_gen)) = parsed {
                    if owner_node.as_deref().is_some_and(|n| n != node_id) {
                        continue;
                    }
                    let home = Command::new("dscl")
                        .args([".", "-read", &record, "NFSHomeDirectory"])
                        .stdin(Stdio::null())
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .and_then(|o| {
                            String::from_utf8_lossy(&o.stdout)
                                .split_whitespace()
                                .last()
                                .map(PathBuf::from)
                        })
                        .unwrap_or_else(|| home_root.join(name));
                    found.push((name.to_owned(), home, run, expires, claim_gen));
                } else {
                    found.push((name.to_owned(), home_root.join(name), Uuid::nil(), 0, 0));
                }
            }
            Ok(found)
        }
        AccountBackend::Helper(helper) => {
            let out = run_checked(Command::new(helper).arg("list").arg(node_id), "helper_list")?;
            let mut found = Vec::new();
            for line in out.lines() {
                let parts: Vec<&str> = line.split('\t').collect();
                if parts.len() < 5 {
                    continue;
                }
                let account = parts[0].trim();
                let row_node = parts[3].trim();
                if !account.starts_with(prefix)
                    || !is_valid_account_name(account)
                    || (!row_node.is_empty() && row_node != node_id)
                {
                    continue;
                }
                let run = Uuid::parse_str(parts[1].trim()).unwrap_or_else(|_| Uuid::nil());
                let expires = parts[2].trim().parse::<i64>().unwrap_or(0);
                let home = PathBuf::from(parts[4].trim());
                let claim_gen = parts
                    .get(5)
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .unwrap_or(0);
                found.push((account.to_owned(), home, run, expires, claim_gen));
            }
            Ok(found)
        }
    }
}

fn find_on_path(binary: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use rustix::process::{Pid, test_kill_process};

    use super::*;
    use crate::owner::prepare_run_temp;
    use crate::slot::{unix_now, write_exec};

    struct TestDir(PathBuf);
    impl TestDir {
        fn new(tag: &str) -> Self {
            let p = env::temp_dir().join(format!(
                "lina-mac-slot-{tag}-{}-{}",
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

    /// Rootless mock macOS account backend implementing `create|exec|kill|delete|list`.
    /// Tracks account metadata, creates private homes, and kills all processes belonging to an
    /// account (via `/proc/*/environ` on Linux, `ps eww` where permitted, and tracked PIDs).
    fn fake_mac_helper(dir: &Path, state_dir: &Path, log: &Path) -> PathBuf {
        fs::create_dir_all(state_dir).unwrap();
        let bin = dir.join("fake-mac-helper");
        let script = format!(
            r#"#!/bin/sh
set -eu
STATE="{state}"
LOG="{log}"
printf '%s\n' "$*" >> "$LOG"
cmd="${{1:-}}"
shift || true
case "$cmd" in
  create)
    account="$1"; home="$2"; run="$3"; goal="$4"; expires="$5"; node="$6"
    mkdir -p "$home"
    chmod 700 "$home"
    printf '%s\t%s\t%s\t%s\t%s\n' "$account" "$run" "$expires" "$node" "$home" > "$STATE/$account.acct"
    : > "$STATE/$account.pids"
    ;;
  exec)
    account="$1"; home="$2"; workdir="$3"
    shift 3
    while [ $# -gt 0 ]; do
      case "$1" in
        -e)
          kv="$2"
          k=${{kv%%=*}}
          v=${{kv#*=}}
          export "$k=$v"
          shift 2
          ;;
        --)
          shift
          break
          ;;
        *)
          break
          ;;
      esac
    done
    export LINA_MAC_SLOT_ACCOUNT="$account"
    export LINA_MAC_SLOT_PID_FILE="$STATE/$account.pids"
    printf '%s\n' "$$" >> "$STATE/$account.pids"
    cd "$workdir"
    exec "$@"
    ;;
  kill)
    account="$1"
    pids=""
    if [ -f "$STATE/$account.pids" ]; then
      pids=$(cat "$STATE/$account.pids" 2>/dev/null || true)
    fi
    if [ -d /proc ]; then
      for envf in /proc/[0-9]*/environ; do
        [ -r "$envf" ] || continue
        if tr '\0' '\n' < "$envf" 2>/dev/null | grep -qx "LINA_MAC_SLOT_ACCOUNT=$account"; then
          p=${{envf#/proc/}}
          p=${{p%/environ}}
          pids="$pids $p"
        fi
      done
    fi
    ps_pids=$(ps eww -A -o pid=,command= 2>/dev/null | awk -v tag="LINA_MAC_SLOT_ACCOUNT=$account" 'index($0, tag) && !/awk/ {{print $1}}' || true)
    pids="$pids $ps_pids"
    for p in $pids; do
      [ -n "$p" ] || continue
      [ "$p" = "$$" ] && continue
      kill -9 -"$p" 2>/dev/null || true
      kill -9 "$p" 2>/dev/null || true
    done
    rm -f "$STATE/$account.pids"
    ;;
  delete)
    account="$1"; home="$2"
    rm -f "$STATE/$account.acct" "$STATE/$account.pids"
    rm -rf "$home"
    ;;
  grant|grant-read|revoke)
    exit 0
    ;;
  list)
    want_node="${{1:-}}"
    for f in "$STATE"/*.acct; do
      [ -f "$f" ] || continue
      node=$(cut -f4 "$f")
      if [ -z "$want_node" ] || [ "$node" = "$want_node" ]; then
        cat "$f"
      fi
    done
    ;;
  *)
    echo "unknown helper subcommand: $cmd" >&2
    exit 1
    ;;
esac
"#,
            state = state_dir.display(),
            log = log.display(),
        );
        write_exec(&bin, &script);
        bin
    }

    fn pid_alive(raw: i32) -> bool {
        Pid::from_raw(raw).is_some_and(|p| test_kill_process(p).is_ok())
    }

    #[test]
    fn account_name_format_and_validation() {
        let node_a = "abcdef0123456789abcdef0123456789";
        let node_b = "9999999923456789abcdef0123456789";
        let run = Uuid::new_v4();
        let name_a = account_name(node_a, run);
        let name_b = account_name(node_b, run);
        assert_eq!(name_a.len(), 26);
        assert!(name_a.starts_with("lina_abcdef01_"));
        assert_ne!(name_a, name_b);
        assert!(is_valid_account_name(&name_a));
        assert!(is_valid_account_name(&name_b));

        assert!(!is_valid_account_name(""));
        assert!(!is_valid_account_name("root"));
        assert!(!is_valid_account_name("lina_abcdef01_../etc"));
        assert!(!is_valid_account_name("lina_ABCDEF01_0123456789ab"));
        assert!(!is_valid_account_name("lina_abcdef01_0123456789ab;rm"));
    }

    #[test]
    fn dscl_pkill_and_sudo_command_builders() {
        let run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let owner = Owner::new(run, Some(goal), 1_900_000_000)
            .unwrap()
            .with_node("0123456789abcdef0123456789abcdef");
        let acct = account_name(owner.node.as_deref().unwrap(), run);
        let home = PathBuf::from(format!("/Users/{acct}"));

        let create_cmds = dscl_create_commands(&acct, 60_001, &home, &owner);
        assert_eq!(create_cmds.len(), 8);
        assert_eq!(
            create_cmds[0],
            vec![".", "-create", &format!("/Users/{acct}")]
        );
        assert!(create_cmds.iter().any(|c| c.ends_with(&[
            "NFSHomeDirectory".to_owned(),
            home.to_string_lossy().into_owned()
        ])));
        assert!(
            create_cmds
                .iter()
                .any(|c| c.ends_with(&["IsHidden".to_owned(), "1".to_owned()]))
        );
        let comment = create_cmds
            .iter()
            .find(|c| c.get(3).map(String::as_str) == Some("Comment"))
            .and_then(|c| c.get(4))
            .expect("Comment attribute present");
        let parsed = parse_owner_comment(comment).expect("comment parses");
        assert_eq!(parsed.0, run);
        assert_eq!(parsed.1, 1_900_000_000);
        assert_eq!(parsed.2.as_deref(), owner.node.as_deref());

        assert_eq!(
            dscl_delete_args(&acct),
            vec![".", "-delete", &format!("/Users/{acct}")]
        );
        assert_eq!(pkill_args(&acct, "KILL"), vec!["-KILL", "-u", &acct]);
        assert_eq!(pgrep_args(&acct), vec!["-u", &acct]);

        let spec = AccountSpec {
            workdir: PathBuf::from("/tmp/work"),
            env: vec![("TMPDIR".into(), "/tmp/run-tmp".into())],
            secret_env: vec![("API_KEY".into(), "super-secret-value-42".into())],
            command: vec!["/usr/local/bin/lina-agent-runtime".into(), "lina".into()],
            outbound_port: Some(43210),
        };
        let sudo_args: Vec<String> = sudo_exec_args(&acct, &home, &spec)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(sudo_args[0], "-n");
        assert!(sudo_args.contains(&"--preserve-env=API_KEY".to_owned()));
        assert!(
            !sudo_args
                .iter()
                .any(|a| a.contains("super-secret-value-42")),
            "secret value must never appear in sudo argv: {sudo_args:?}"
        );
        assert!(sudo_args.contains(&format!("HOME={}", home.display())));
        assert!(sudo_args.contains(&"TMPDIR=/tmp/run-tmp".to_owned()));
        assert!(sudo_args.contains(&"/usr/bin/sandbox-exec".to_owned()));
        assert!(
            sudo_args.iter().any(|a| {
                a.contains("(deny network-outbound)")
                    && a.contains("(allow network-outbound (remote ip \"localhost:43210\"))")
            }),
            "expected Seatbelt outbound profile in sudo argv: {sudo_args:?}"
        );
    }

    #[test]
    fn dscl_uid_parsing_and_free_uid_selection() {
        let sample = "root        0\ndaemon      1\njun       501\nlina_old  60000\n";
        let used = parse_dscl_uids(sample);
        assert!(used.contains(&501));
        assert!(used.contains(&60_000));
        assert_eq!(pick_free_uid(&used).unwrap(), 60_001);

        let full: HashSet<u32> = (UID_RANGE_START..UID_RANGE_END).collect();
        assert!(pick_free_uid(&full).is_err());
    }

    #[test]
    fn config_validation_rejects_missing_helper_and_empty_home_root() {
        let missing = MacAccountConfig {
            helper: Some(PathBuf::from("/nonexistent/path/to/helper")),
            home_root: None,
        };
        assert!(missing.validate().is_err());

        let empty_root = MacAccountConfig {
            helper: None,
            home_root: Some(PathBuf::new()),
        };
        assert!(empty_root.validate().is_err());
    }

    #[test]
    fn account_slot_kills_double_forked_detached_process_and_removes_home() {
        let dir = TestDir::new("detached");
        let node = dir.path().join("node");
        let homes = dir.path().join("homes");
        let state = dir.path().join("helper_state");
        let log = dir.path().join("helper.log");
        let work = dir.path().join("work");
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(&homes).unwrap();
        fs::create_dir_all(&work).unwrap();

        let helper = fake_mac_helper(dir.path(), &state, &log);
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes.clone()),
        };
        let run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let owner = Owner::for_run(run, Some(goal), Duration::from_secs(300))
            .unwrap()
            .with_node(node_id_for_folder(&node));
        prepare_run_temp(&node, &owner).unwrap();

        let slot = MacAccountSlot::create(&node, &config, &owner).unwrap();
        assert!(slot.home().is_dir());

        // Ledger must record ObjectKind::Account before the command even runs.
        let ledger = Ledger::in_folder(&node);
        let entries = ledger.read_all().unwrap();
        assert!(
            entries
                .iter()
                .any(|e| e.kind == ObjectKind::Account && e.id == slot.account()),
            "write-ahead ledger must contain ObjectKind::Account"
        );

        let detached_pid_file = dir.path().join("detached.pid");
        let launcher = dir.path().join("spawn-detached.sh");
        write_exec(
            &launcher,
            &format!(
                r#"#!/bin/sh
set -eu
echo "marker" > "$HOME/run-artifact.txt"
python3 -c '
import os, time
pid = os.fork()
if pid == 0:
    os.setsid()
    pid2 = os.fork()
    if pid2 == 0:
        pf = os.environ.get("LINA_MAC_SLOT_PID_FILE")
        if pf:
            with open(pf, "a") as f:
                f.write(str(os.getpid()) + "\n")
        with open("{pid_file}", "w") as f:
            f.write(str(os.getpid()))
        time.sleep(60)
        os._exit(0)
    os._exit(0)
os.waitpid(pid, 0)
'
"#,
                pid_file = detached_pid_file.display()
            ),
        );

        let spec = AccountSpec {
            workdir: work,
            env: Vec::new(),
            secret_env: Vec::new(),
            command: vec![launcher.to_string_lossy().into_owned()],
            outbound_port: None,
        };
        let (prog, args) = slot.engine_launch(&spec);
        let status = Command::new(prog)
            .args(args)
            .stdin(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "launcher exited cleanly");
        assert!(slot.home().join("run-artifact.txt").is_file());

        // Wait briefly for the double-forked child to write its PID.
        let mut detached_pid = None;
        for _ in 0..40 {
            if let Ok(text) = fs::read_to_string(&detached_pid_file)
                && let Ok(pid) = text.trim().parse::<i32>()
            {
                detached_pid = Some(pid);
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let detached_pid = detached_pid.expect("detached child wrote its PID");
        assert!(
            pid_alive(detached_pid),
            "detached process {detached_pid} must be alive before slot teardown"
        );

        let home_path = slot.home().to_path_buf();
        slot.remove().unwrap();

        // Give the kernel a brief moment to reap the SIGKILLed detached process.
        for _ in 0..20 {
            if !pid_alive(detached_pid) {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            !pid_alive(detached_pid),
            "detached process {detached_pid} must be dead after slot teardown"
        );
        assert!(
            !home_path.exists(),
            "account home {} must be removed after slot teardown",
            home_path.display()
        );
    }

    #[test]
    fn sweep_reclaims_ended_and_expired_accounts_but_protects_active_and_other_nodes() {
        let dir = TestDir::new("sweep");
        let node_a = dir.path().join("node_a");
        let node_b = dir.path().join("node_b");
        let homes = dir.path().join("homes");
        let state = dir.path().join("helper_state");
        let log = dir.path().join("helper.log");
        fs::create_dir_all(&node_a).unwrap();
        fs::create_dir_all(&node_b).unwrap();
        fs::create_dir_all(&homes).unwrap();

        let helper = fake_mac_helper(dir.path(), &state, &log);
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes.clone()),
        };
        let now = unix_now();
        let goal = Uuid::new_v4();

        let ended_run = Uuid::new_v4();
        let expired_run = Uuid::new_v4();
        let active_run = Uuid::new_v4();
        let other_node_run = Uuid::new_v4();

        let mut slots = Vec::new();
        for (node, run, exp) in [
            (&node_a, ended_run, now + 300),
            (&node_a, expired_run, now - 10),
            (&node_a, active_run, now + 300),
            (&node_b, other_node_run, now + 300),
        ] {
            let owner = Owner::new(run, Some(goal), exp)
                .unwrap()
                .with_node(node_id_for_folder(node));
            prepare_run_temp(node, &owner).unwrap();
            let slot = MacAccountSlot::create(node, &config, &owner).unwrap();
            // Prevent Drop from cleaning up before sweep runs.
            slot.removed.store(true, Ordering::SeqCst);
            slots.push((run, slot.account().to_owned(), slot.home().to_path_buf()));
        }

        let mut active_set = HashSet::new();
        active_set.insert(active_run);
        active_set.insert(expired_run);

        let report = sweep_once(&node_a, &config, &active_set, now);
        assert!(
            report.errors.is_empty(),
            "sweep errors: {:?}",
            report.errors
        );
        assert_eq!(report.removed_accounts.len(), 2);
        assert!(report.removed_accounts.contains(&slots[0].1));
        assert!(report.removed_accounts.contains(&slots[1].1));
        assert!(!report.removed_accounts.contains(&slots[2].1));
        assert!(!report.removed_accounts.contains(&slots[3].1));

        // Ended and expired homes are gone; active and other-node homes remain intact.
        assert!(!slots[0].2.exists());
        assert!(!slots[1].2.exists());
        assert!(slots[2].2.exists());
        assert!(slots[3].2.exists());

        // Second sweep on node_a is a clean no-op.
        let second = sweep_once(&node_a, &config, &active_set, now);
        assert!(second.errors.is_empty());
        assert!(second.is_empty());
    }

    #[test]
    fn sweep_reports_error_when_home_remains_and_preserves_ledger_entry() {
        let dir = TestDir::new("error");
        let node = dir.path().join("node");
        let homes = dir.path().join("homes");
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(&homes).unwrap();

        // Helper that creates the home but refuses to remove it on delete.
        let bad_helper = dir.path().join("bad-helper");
        write_exec(
            &bad_helper,
            r#"#!/bin/sh
set -eu
case "$1" in
  create) mkdir -p "$3" ;;
  kill|delete|list) exit 0 ;;
esac
"#,
        );
        let config = MacAccountConfig {
            helper: Some(bad_helper),
            home_root: Some(homes),
        };
        let run = Uuid::new_v4();
        let owner = Owner::for_run(run, Some(Uuid::new_v4()), Duration::from_secs(300))
            .unwrap()
            .with_node(node_id_for_folder(&node));
        prepare_run_temp(&node, &owner).unwrap();
        let slot = MacAccountSlot::create(&node, &config, &owner).unwrap();
        let acct = slot.account().to_owned();
        slot.removed.store(true, Ordering::SeqCst);

        let report = sweep_once(&node, &config, &HashSet::new(), unix_now());
        assert!(!report.errors.is_empty(), "must report home-remains error");
        assert!(report.removed_accounts.is_empty());
        let ledger_entries = Ledger::in_folder(&node).read_all().unwrap();
        assert!(
            ledger_entries
                .iter()
                .any(|e| e.kind == ObjectKind::Account && e.id == acct),
            "failed reclaim must keep Account entry in ledger for retry"
        );
    }

    #[test]
    fn chmod_acl_grant_and_revoke_command_builders() {
        let acct = "lina_01234567_89abcdef0123";
        let dir = Path::new("/tmp/lina-task/work");
        let grant: Vec<String> = chmod_grant_acl_args(acct, dir)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(grant[0], "-R");
        assert_eq!(grant[1], "+a");
        assert!(grant[2].starts_with(&format!("{acct} allow ")));
        assert!(grant[2].contains("add_file"));
        assert!(grant[2].contains("file_inherit"));
        assert!(grant[2].contains("directory_inherit"));
        assert_eq!(grant[3], "/tmp/lina-task/work");

        let revoke: Vec<String> = chmod_revoke_acl_args(acct, dir)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(revoke[0], "-R");
        assert_eq!(revoke[1], "-a");
        assert_eq!(revoke[2], grant[2]);

        let read: Vec<String> = chmod_read_acl_args(acct, dir)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!((read[0].as_str(), read[1].as_str()), ("-R", "+a"));
        let perms = read[2].strip_prefix(&format!("{acct} allow ")).unwrap();
        for writes in [
            "add_file",
            "add_subdirectory",
            "delete",
            "write",
            "append",
            "chown",
        ] {
            assert!(!perms.split(',').any(|p| p.starts_with(writes)), "{perms}");
        }
        assert!(perms.split(',').any(|p| p == "read"), "{perms}");
        assert_eq!(revoke[3], "/tmp/lina-task/work");

        let revoke_read: Vec<String> = chmod_revoke_read_acl_args(acct, dir)
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(revoke_read[0], "-R");
        assert_eq!(revoke_read[1], "-a");
        assert_eq!(revoke_read[2], read[2]);
        assert_eq!(revoke_read[3], "/tmp/lina-task/work");
    }

    #[test]
    fn grant_dirs_persists_paths_and_revokes_on_teardown() {
        let dir = TestDir::new("grant_dirs");
        let node = dir.path().join("node");
        let homes = dir.path().join("homes");
        let state = dir.path().join("helper_state");
        let log = dir.path().join("helper.log");
        let work = dir.path().join("work");
        let tmp = dir.path().join("run_tmp");
        for d in [&node, &homes, &work, &tmp] {
            fs::create_dir_all(d).unwrap();
        }

        let helper = fake_mac_helper(dir.path(), &state, &log);
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes),
        };
        let run = Uuid::new_v4();
        let owner = Owner::for_run(run, Some(Uuid::new_v4()), Duration::from_secs(300))
            .unwrap()
            .with_node(node_id_for_folder(&node));
        prepare_run_temp(&node, &owner).unwrap();

        let slot = MacAccountSlot::create(&node, &config, &owner).unwrap();
        let acct = slot.account().to_owned();
        slot.grant_dirs(&[work.as_path(), tmp.as_path()]).unwrap();

        let rec_bytes = fs::read(
            node.join(RUNS_DIR)
                .join(run.to_string())
                .join(MAC_ACCOUNT_FILE),
        )
        .unwrap();
        let rec: AccountRecord = serde_json::from_slice(&rec_bytes).unwrap();
        let abs_work = absolute_mount_path(&work);
        let abs_tmp = absolute_mount_path(&tmp);
        assert!(rec.granted_dirs.contains(&abs_work));
        assert!(rec.granted_dirs.contains(&abs_tmp));

        slot.remove().unwrap();

        let log_text = fs::read_to_string(&log).unwrap();
        assert!(
            log_text.contains(&format!("grant {acct} {}", abs_work.display())),
            "missing work grant in log:\n{log_text}"
        );
        assert!(
            log_text.contains(&format!("grant {acct} {}", abs_tmp.display())),
            "missing tmp grant in log:\n{log_text}"
        );
        assert!(
            log_text.contains(&format!("revoke {acct} {}", abs_work.display())),
            "missing work revoke in log:\n{log_text}"
        );
        assert!(
            log_text.contains(&format!("revoke {acct} {}", abs_tmp.display())),
            "missing tmp revoke in log:\n{log_text}"
        );
    }

    #[test]
    fn a_run_account_is_offered_only_files_it_can_already_use() {
        let dir = TestDir::new("can_use");
        let [node, homes, shared, private] =
            ["node", "homes", "shared/lib", "private/lib"].map(|d| dir.path().join(d));
        for d in [&node, &homes, &shared, &private] {
            fs::create_dir_all(d).unwrap();
        }
        let helper = fake_mac_helper(
            dir.path(),
            &dir.path().join("helper_state"),
            &dir.path().join("helper.log"),
        );
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes),
        };
        let owner = Owner::for_run(
            Uuid::new_v4(),
            Some(Uuid::new_v4()),
            Duration::from_secs(300),
        )
        .unwrap()
        .with_node(node_id_for_folder(&node));
        prepare_run_temp(&node, &owner).unwrap();
        let slot = MacAccountSlot::create(&node, &config, &owner).unwrap();
        let closed = private.parent().unwrap();
        fs::set_permissions(closed, fs::Permissions::from_mode(0o000)).unwrap();
        let shared_only = slot.can_use(dir.path(), std::slice::from_ref(&shared));
        let with_private = slot.can_use(dir.path(), &[shared, private.clone()]);
        fs::set_permissions(closed, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(shared_only);
        assert!(!with_private);
    }

    #[test]
    fn grant_read_persists_paths_and_revokes_on_teardown_and_sweep() {
        let dir = TestDir::new("grant_read");
        let node = dir.path().join("node");
        let homes = dir.path().join("homes");
        let state = dir.path().join("helper_state");
        let log = dir.path().join("helper.log");
        let work = dir.path().join("work");
        let answers = dir.path().join("answers");
        let shared_cache = dir.path().join("shared_cache");
        for d in [&node, &homes, &work, &answers, &shared_cache] {
            fs::create_dir_all(d).unwrap();
        }

        let helper = fake_mac_helper(dir.path(), &state, &log);
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes),
        };
        let abs_work = absolute_mount_path(&work);
        let abs_answers = absolute_mount_path(&answers);
        let abs_cache = absolute_mount_path(&shared_cache);

        // Normal teardown path: persistent read grants are revoked, ephemeral grants are not.
        let run1 = Uuid::new_v4();
        let owner1 = Owner::for_run(run1, Some(Uuid::new_v4()), Duration::from_secs(300))
            .unwrap()
            .with_node(node_id_for_folder(&node));
        prepare_run_temp(&node, &owner1).unwrap();
        let slot1 = MacAccountSlot::create(&node, &config, &owner1).unwrap();
        let acct1 = slot1.account().to_owned();
        slot1.grant_dirs(&[work.as_path()]).unwrap();
        slot1.grant_read(&answers).unwrap();
        slot1.grant_read_persistent(&shared_cache).unwrap();

        let rec1: AccountRecord = serde_json::from_slice(
            &fs::read(
                node.join(RUNS_DIR)
                    .join(run1.to_string())
                    .join(MAC_ACCOUNT_FILE),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(rec1.granted_dirs.contains(&abs_work));
        assert!(rec1.granted_read_dirs.contains(&abs_cache));
        assert!(!rec1.granted_read_dirs.contains(&abs_answers));

        slot1.remove().unwrap();

        let log_text = fs::read_to_string(&log).unwrap();
        assert!(
            log_text.contains(&format!("grant-read {acct1} {}", abs_answers.display())),
            "missing answers grant-read in log:\n{log_text}"
        );
        assert!(
            !log_text.contains(&format!("revoke {acct1} {}", abs_answers.display())),
            "ephemeral answers grant-read must not be revoked:\n{log_text}"
        );
        assert!(
            log_text.contains(&format!("grant-read {acct1} {}", abs_cache.display())),
            "missing cache grant-read in log:\n{log_text}"
        );
        assert!(
            log_text.contains(&format!("revoke {acct1} {}", abs_cache.display())),
            "missing cache revoke on teardown in log:\n{log_text}"
        );

        // Crash recovery sweep path (slot dropped without running Drop).
        let run2 = Uuid::new_v4();
        let owner2 = Owner::for_run(run2, Some(Uuid::new_v4()), Duration::from_secs(300))
            .unwrap()
            .with_node(node_id_for_folder(&node));
        prepare_run_temp(&node, &owner2).unwrap();
        let slot2 = MacAccountSlot::create(&node, &config, &owner2).unwrap();
        let acct2 = slot2.account().to_owned();
        slot2.grant_read_persistent(&shared_cache).unwrap();
        std::mem::forget(slot2);

        let report = sweep_once_with_active(&node, &config, &|_| false, &|_| false, i64::MAX);
        assert!(
            report.errors.is_empty(),
            "unexpected sweep errors: {:?}",
            report.errors
        );
        assert!(report.removed_accounts.contains(&acct2));

        let log_after_sweep = fs::read_to_string(&log).unwrap();
        assert!(
            log_after_sweep.contains(&format!("grant-read {acct2} {}", abs_cache.display())),
            "missing cache grant-read for crashed slot in log:\n{log_after_sweep}"
        );
        assert!(
            log_after_sweep.contains(&format!("revoke {acct2} {}", abs_cache.display())),
            "missing cache revoke on crash sweep in log:\n{log_after_sweep}"
        );
    }

    #[test]
    fn sweep_preserves_creating_account_missing_comment_when_active() {
        let dir = TestDir::new("creating_race");
        let node = dir.path().join("node");
        let homes = dir.path().join("homes");
        let state = dir.path().join("helper_state");
        let log = dir.path().join("helper.log");
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(&homes).unwrap();
        fs::create_dir_all(&state).unwrap();

        let helper = fake_mac_helper(dir.path(), &state, &log);
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes.clone()),
        };
        let node_id = node_id_for_folder(&node);
        let now = unix_now();
        let goal = Uuid::new_v4();

        // Case 1: active run recorded in write-ahead ledger, live backend returns empty run/Comment.
        let active_with_ledger = Uuid::new_v4();
        let acct1 = account_name(&node_id, active_with_ledger);
        let home1 = homes.join(&acct1);
        fs::create_dir_all(&home1).unwrap();
        let owner1 = Owner::new(active_with_ledger, Some(goal), now + 300)
            .unwrap()
            .with_node(node_id.clone());
        Ledger::in_folder(&node)
            .record(ObjectKind::Account, acct1.clone(), &owner1)
            .unwrap();
        fs::write(
            state.join(format!("{acct1}.acct")),
            format!("{acct1}\t\t0\t{node_id}\t{}\n", home1.display()),
        )
        .unwrap();

        // Case 2: active run whose live account exists with empty Comment even without ledger row.
        let active_without_ledger = Uuid::new_v4();
        let acct2 = account_name(&node_id, active_without_ledger);
        let home2 = homes.join(&acct2);
        fs::create_dir_all(&home2).unwrap();
        fs::write(
            state.join(format!("{acct2}.acct")),
            format!("{acct2}\t\t0\t{node_id}\t{}\n", home2.display()),
        )
        .unwrap();

        // Case 3: genuinely orphaned account with empty Comment and no active run must be reclaimed.
        let orphan_run = Uuid::new_v4();
        let orphan_acct = account_name(&node_id, orphan_run);
        let orphan_home = homes.join(&orphan_acct);
        fs::create_dir_all(&orphan_home).unwrap();
        fs::write(
            state.join(format!("{orphan_acct}.acct")),
            format!("{orphan_acct}\t\t0\t{node_id}\t{}\n", orphan_home.display()),
        )
        .unwrap();

        let active_set = HashSet::from([active_with_ledger, active_without_ledger]);
        let report = sweep_once(&node, &config, &active_set, now);
        assert!(
            report.errors.is_empty(),
            "sweep errors: {:?}",
            report.errors
        );
        assert_eq!(report.removed_accounts, vec![orphan_acct]);
        assert!(!orphan_home.exists());
        assert!(
            home1.exists(),
            "creating active account (with ledger) must survive"
        );
        assert!(
            home2.exists(),
            "creating active account (by name) must survive"
        );
        assert!(state.join(format!("{acct1}.acct")).exists());
        assert!(state.join(format!("{acct2}.acct")).exists());
    }

    #[test]
    fn git_safe_directory_env_scopes_paths_and_preserves_existing_git_config() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new("git_safe_env");
        let real_work = dir.path().join("real-work");
        let allowed = dir.path().join("allowed-repo");
        let link_work = dir.path().join("link-work");
        fs::create_dir_all(&real_work).unwrap();
        fs::create_dir_all(&allowed).unwrap();
        symlink(&real_work, &link_work).unwrap();

        let abs_real = absolute_mount_path(&real_work);
        let abs_allowed = absolute_mount_path(&allowed);
        let lexical_link = lexical_abs_path(&link_work).unwrap();

        let mut env = vec![
            ("GIT_CONFIG_COUNT".to_owned(), "1".to_owned()),
            ("GIT_CONFIG_KEY_0".to_owned(), "user.name".to_owned()),
            ("GIT_CONFIG_VALUE_0".to_owned(), "Existing User".to_owned()),
        ];
        append_git_safe_directories(
            &mut env,
            &[link_work.as_path(), allowed.as_path(), Path::new("*")],
        );
        // Repeated call with the canonical target and same paths must be idempotent
        // (including on macOS where /var is a symlink to /private/var).
        let snapshot = env.clone();
        append_git_safe_directories(
            &mut env,
            &[abs_real.as_path(), link_work.as_path(), allowed.as_path()],
        );
        assert_eq!(env, snapshot);

        let count: usize = env
            .iter()
            .find(|(k, _)| k == "GIT_CONFIG_COUNT")
            .expect("GIT_CONFIG_COUNT updated")
            .1
            .parse()
            .unwrap();
        assert!(count >= 3, "expected existing entry plus scoped safe dirs");
        assert!(
            env.iter()
                .any(|(k, v)| k == "GIT_CONFIG_KEY_0" && v == "user.name")
        );
        assert!(
            env.iter()
                .any(|(k, v)| k == "GIT_CONFIG_VALUE_0" && v == "Existing User")
        );

        let mut safe_dirs = Vec::new();
        for idx in 1..count {
            let key = env
                .iter()
                .find(|(k, _)| k == &format!("GIT_CONFIG_KEY_{idx}"))
                .map(|(_, v)| v.as_str())
                .unwrap();
            let val = env
                .iter()
                .find(|(k, _)| k == &format!("GIT_CONFIG_VALUE_{idx}"))
                .map(|(_, v)| v.as_str())
                .unwrap();
            assert_eq!(key, "safe.directory");
            assert_ne!(val, "*", "wildcard safe.directory is forbidden");
            safe_dirs.push(val.to_owned());
        }
        assert!(safe_dirs.contains(&abs_real.to_string_lossy().into_owned()));
        assert!(safe_dirs.contains(&lexical_link.to_string_lossy().into_owned()));
        assert!(safe_dirs.contains(&abs_allowed.to_string_lossy().into_owned()));

        let spec = AccountSpec {
            workdir: real_work.clone(),
            env: Vec::new(),
            secret_env: Vec::new(),
            command: vec!["/usr/bin/git".into(), "status".into()],
            outbound_port: None,
        };
        let home = dir.path().join("home");
        let acct = "lina_01234567_89abcdef0123";
        for args in [
            sudo_exec_args(acct, &home, &spec),
            helper_exec_args(acct, &home, &spec),
        ] {
            let rendered: Vec<String> = args
                .into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(
                rendered
                    .iter()
                    .any(|a| a == "GIT_CONFIG_KEY_0=safe.directory"),
                "missing safe.directory key in {rendered:?}"
            );
            assert!(
                rendered
                    .iter()
                    .any(|a| a == &format!("GIT_CONFIG_VALUE_0={}", abs_real.display())),
                "missing scoped workdir value in {rendered:?}"
            );
            assert!(
                !rendered.iter().any(|a| a == "GIT_CONFIG_VALUE_0=*"),
                "wildcard safe.directory must never appear: {rendered:?}"
            );
        }
    }

    #[test]
    fn account_slot_git_operations_use_scoped_safe_directory() {
        let dir = TestDir::new("git_ops");
        let node = dir.path().join("node");
        let homes = dir.path().join("homes");
        let state = dir.path().join("helper_state");
        let log = dir.path().join("helper.log");
        let work = dir.path().join("work");
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(&homes).unwrap();
        fs::create_dir_all(&work).unwrap();

        let run_git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(&work)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .stdin(Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?} failed");
        };
        run_git(&["init", "-q", "-b", "main"]);
        fs::write(work.join("README.md"), "hello\n").unwrap();
        run_git(&["add", "README.md"]);
        run_git(&[
            "-c",
            "user.name=Node",
            "-c",
            "user.email=node@example.com",
            "commit",
            "-qm",
            "init",
        ]);

        let helper = fake_mac_helper(dir.path(), &state, &log);
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes),
        };
        let run = Uuid::new_v4();
        let owner = Owner::for_run(run, Some(Uuid::new_v4()), Duration::from_secs(300))
            .unwrap()
            .with_node(node_id_for_folder(&node));
        prepare_run_temp(&node, &owner).unwrap();

        let slot = MacAccountSlot::create(&node, &config, &owner).unwrap();
        slot.grant_dirs(&[work.as_path()]).unwrap();
        let abs_work = absolute_mount_path(&work);

        let script_path = dir.path().join("check-git.sh");
        write_exec(
            &script_path,
            &format!(
                r#"#!/bin/sh
set -eu
[ "$HOME" = "{home}" ]
safe_dirs="$(git config --get-all safe.directory)"
printf '%s\n' "$safe_dirs" | grep -Fxq -- "{work}"
if printf '%s\n' "$safe_dirs" | grep -Fxq -- "*"; then
  echo "unexpected wildcard safe.directory" >&2
  exit 1
fi
[ "$(git config --get init.defaultBranch)" = "main" ]
git status --porcelain
echo "from slot" > slot.txt
git add slot.txt
git -c user.name=Slot -c user.email=slot@example.com commit -qm "slot commit"
[ "$(git log -1 --pretty=%s)" = "slot commit" ]
"#,
                home = slot.home().display(),
                work = abs_work.display(),
            ),
        );

        let mut env = vec![
            ("GIT_CONFIG_COUNT".to_owned(), "1".to_owned()),
            (
                "GIT_CONFIG_KEY_0".to_owned(),
                "init.defaultBranch".to_owned(),
            ),
            ("GIT_CONFIG_VALUE_0".to_owned(), "main".to_owned()),
        ];
        append_git_safe_directories(&mut env, &[work.as_path(), abs_work.as_path()]);
        let spec = AccountSpec {
            workdir: abs_work,
            env,
            secret_env: Vec::new(),
            command: vec![script_path.to_string_lossy().into_owned()],
            outbound_port: None,
        };
        let (prog, args) = slot.engine_launch(&spec);
        let output = Command::new(prog)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "slot git check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        slot.remove().unwrap();
    }

    #[test]
    fn sweep_preserves_active_gen2_when_ledger_has_stale_gen1_account() {
        let dir = TestDir::new("mac_slot_gen2_active");
        let node = dir.path().join("node");
        let state = dir.path().join("state");
        let homes = dir.path().join("homes");
        let log = dir.path().join("helper.log");
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(&homes).unwrap();
        let helper = fake_mac_helper(dir.path(), &state, &log);
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes),
        };
        let node_id = node_id_for_folder(&node);
        let run = Uuid::new_v4();
        let goal = Uuid::new_v4();
        let now = unix_now();
        let gen1 = Owner::new(run, Some(goal), now + 3600)
            .unwrap()
            .with_node(node_id.clone())
            .with_claim_generation(1);
        let gen2 = Owner::new(run, Some(goal), now + 3600)
            .unwrap()
            .with_node(node_id)
            .with_claim_generation(2);
        let acct = account_name(&gen1.node.clone().unwrap(), run);
        // Record stale gen1 account in ledger, then create active gen2 account.
        Ledger::in_folder(&node)
            .record(ObjectKind::Account, &acct, &gen1)
            .unwrap();
        prepare_run_temp(&node, &gen2).unwrap();
        let slot = MacAccountSlot::create(&node, &config, &gen2).unwrap();
        assert_eq!(slot.account(), acct);

        let report = sweep_once_with_assignments(
            &node,
            &config,
            &|r, g| r == run && g == 2,
            &|a| a == acct,
            now,
        );
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        assert!(
            report.removed_accounts.is_empty(),
            "stale gen1 ledger entry must not kill active gen2 account: {:?}",
            report.removed_accounts
        );
        assert!(slot.home().exists());
        assert!(state.join(format!("{acct}.acct")).exists());
        slot.remove().unwrap();
    }

    #[test]
    fn sweep_once_preserves_active_temp_dir_before_owner_file_is_written() {
        let temp = TestDir::new("mac_sweep_unowned_live");
        let node = temp.path().join("node");
        let homes = temp.path().join("homes");
        let state = temp.path().join("state");
        let log = temp.path().join("helper.log");
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(&homes).unwrap();
        let helper = fake_mac_helper(temp.path(), &state, &log);
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes),
        };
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
        ledger
            .record(ObjectKind::TempDir, run_dir.to_string_lossy(), &gen1)
            .unwrap();
        fs::create_dir_all(&run_dir).unwrap();

        let report = sweep_once_with_assignments(
            &abs_node,
            &config,
            &|r, g| r == run && g == 1,
            &|_| false,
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

        ledger
            .record(ObjectKind::TempDir, run_dir.to_string_lossy(), &gen2)
            .unwrap();
        let report = sweep_once_with_assignments(
            &abs_node,
            &config,
            &|r, g| r == run && g == 2,
            &|_| false,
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
        let temp = TestDir::new("mac_sweep_mid_create");
        let node = temp.path().join("node");
        let homes = temp.path().join("homes");
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(&homes).unwrap();
        let helper = fake_mac_helper(
            temp.path(),
            &temp.path().join("state"),
            &temp.path().join("helper.log"),
        );
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes),
        };
        let node = fs::canonicalize(&node).unwrap();
        let ledger = Ledger::in_folder(&node);
        let now = unix_now();
        let dir = |run: Uuid| node.join(RUNS_DIR).join(run.to_string());
        let record = |run| {
            let owner = Owner::new(run, Some(Uuid::new_v4()), now + 3600)
                .unwrap()
                .with_claim_generation(1);
            ledger
                .record(ObjectKind::TempDir, dir(run).to_string_lossy(), &owner)
                .unwrap();
        };
        record(Uuid::new_v4());
        let run = Uuid::new_v4();
        let created = std::cell::Cell::new(false);
        // The first check comes from an entry the sweep has read. Do there what
        // prepare_run_temp does up to the write of owner.json.
        let is_active = |r: Uuid, claim_generation: i64| {
            if !created.replace(true) {
                record(run);
                fs::create_dir_all(dir(run)).unwrap();
            }
            r == run && claim_generation == 1
        };
        let report = sweep_once_with_assignments(&node, &config, &is_active, &|_| false, now);
        assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        assert!(dir(run).exists(), "the sweep removed a live run's dir");
        let kept = ledger.read_all().unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].owner.run, run);
    }

    #[test]
    fn sweep_once_keeps_a_run_dir_reassigned_at_any_point() {
        let temp = TestDir::new("mac_sweep_reassigned");
        let homes = temp.path().join("homes");
        fs::create_dir_all(&homes).unwrap();
        let helper = fake_mac_helper(
            temp.path(),
            &temp.path().join("state"),
            &temp.path().join("helper.log"),
        );
        let config = MacAccountConfig {
            helper: Some(helper),
            home_root: Some(homes),
        };
        crate::owner::tests::reassign_at_every_check(temp.path(), |node, is_active| {
            let active = |run, claim_generation| is_active(run, claim_generation);
            let report =
                sweep_once_with_assignments(node, &config, &active, &|_| false, unix_now());
            assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
        });
    }

    #[test]
    fn sweep_once_removes_a_run_dir_that_a_process_locks() {
        let temp = TestDir::new("mac_sweep_held");
        let homes = temp.path().join("homes");
        fs::create_dir_all(&homes).unwrap();
        let config = MacAccountConfig {
            helper: Some(fake_mac_helper(
                temp.path(),
                &temp.path().join("state"),
                &temp.path().join("helper.log"),
            )),
            home_root: Some(homes),
        };
        crate::owner::tests::sweep_a_folder_a_process_locks(temp.path(), |node| {
            sweep_once_with_assignments(node, &config, &|_, _| false, &|_| false, unix_now()).errors
        });
    }
}
