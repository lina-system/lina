//! The read rules of the core's file tools: where a path the model gave leads, and what may not be read.

use std::fs::{self, FileType, Metadata};
use std::io::{self, ErrorKind};
use std::iter;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use crate::redact;

#[rustfmt::skip]
const DEVICES: &[&str] = &[
    "/dev/zero", "/dev/random", "/dev/urandom", "/dev/full", "/dev/stdin", "/dev/tty",
    "/dev/console", "/dev/stdout", "/dev/stderr", "/dev/fd/0", "/dev/fd/1", "/dev/fd/2",
];

#[rustfmt::skip]
const PROC_SUFFIXES: &[&str] = &[
    "/fd/0", "/fd/1", "/fd/2", "/environ", "/cmdline", "/maps",
    "/smaps", "/smaps_rollup", "/numa_maps", "/mem", "/auxv", "/pagemap",
];

#[rustfmt::skip]
const ENV_FILES: &[&str] = &[
    ".env", ".env.local", ".env.development", ".env.production", ".env.test", ".env.staging", ".envrc",
];

/// Credential stores relative to LINA home and `profiles/<name>`; directories deny everything under them.
#[rustfmt::skip]
const STORES: &[&str] = &[
    ".env", "auth.json", "auth.lock", ".anthropic_oauth.json", "webhook_subscriptions.json",
    "auth/google_oauth.json", "store/store.env", "mcp-tokens", "browser-profile", "vault", "webapp",
];

/// Shell startup files: readable, but their assignments carry secrets.
#[rustfmt::skip]
const SHELL_RC: &[&str] = &[
    ".bashrc", ".bash_profile", ".bash_login", ".profile", ".zshrc", ".zprofile", ".zlogin", ".zshenv",
];

type KindRule = (fn(&FileType) -> bool, &'static str);

const SPECIAL_KINDS: &[KindRule] = &[
    (FileType::is_fifo, "a FIFO (named pipe)"),
    (FileType::is_socket, "a socket"),
    (FileType::is_char_device, "a character device"),
    (FileType::is_block_device, "a block device"),
];

/// What the file was when the policy checked it; a read opens it only while it still is.
#[derive(Clone, PartialEq)]
pub struct Identity {
    dev: u64,
    ino: u64,
    pub size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Identity {
    pub fn of(m: &Metadata) -> Self {
        Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }
}

pub struct Grant {
    pub resolved: PathBuf,
    pub identity: Identity,
}

#[rustfmt::skip]
pub enum Block { Device, EnvironmentFile, CredentialStore }

impl Block {
    pub fn refusal(self, display: &str) -> Value {
        let msg = match self {
            Block::Device => format!(
                "Cannot read '{display}': this is a device file that would block or produce infinite output."
            ),
            Block::EnvironmentFile => format!(
                "Access denied: {display} is a secret-bearing environment file and cannot be read to prevent credential leakage. If you need to check the file structure, read .env.example instead."
            ),
            Block::CredentialStore => format!(
                "Access denied: {display} is a LINA credential store and cannot be read directly."
            ),
        };
        json!({ "error": msg })
    }
}

fn has_lower_name(path: &Path, names: &[&str]) -> bool {
    path.file_name()
        .is_some_and(|n| names.contains(&n.to_string_lossy().to_lowercase().as_str()))
}

pub fn blocked(path: &Path, home: &Path) -> Option<Block> {
    if is_device(path) {
        Some(Block::Device)
    } else if has_lower_name(path, ENV_FILES) {
        Some(Block::EnvironmentFile)
    } else if is_store(path, home) {
        Some(Block::CredentialStore)
    } else {
        None
    }
}

pub fn admit(raw: &str, workdir: Option<&Path>, home: &Path) -> Result<(PathBuf, String), Value> {
    let display = redact::file_content(raw, false);
    let Some(path) = resolve(raw, workdir) else {
        return Err(json!({
            "error": "This agent has no working directory, so a relative path cannot be resolved. Use an absolute path."
        }));
    };
    if is_device(&normalize(&path)) {
        return Err(Block::Device.refusal(&display));
    }
    let resolved = fs::canonicalize(&path).map_err(|e| missing(e, &display))?;
    if let Some(block) = blocked(&resolved, home) {
        return Err(block.refusal(&display));
    }
    Ok((resolved, display))
}

pub fn authorize(raw: &str, workdir: Option<&Path>, home: &Path) -> Result<Grant, Value> {
    let (resolved, display) = admit(raw, workdir, home)?;
    let metadata = fs::symlink_metadata(&resolved).map_err(|e| missing(e, &display))?;
    let kind = metadata.file_type();
    if kind.is_dir() {
        return Err(json!({
            "error": format!("Cannot read '{display}': not a regular file (directory, FIFO, socket, or device).")
        }));
    }
    if !kind.is_file() {
        let label = SPECIAL_KINDS
            .iter()
            .find(|(is, _)| is(&kind))
            .map_or("a special (non-regular) file", |(_, l)| l);
        return Err(json!({
            "error": format!("'{display}' is {label}, not a regular file, so no read was attempted.")
        }));
    }
    Ok(Grant {
        resolved,
        identity: Identity::of(&metadata),
    })
}

pub fn is_secret_file(path: &Path) -> bool {
    has_lower_name(path, SHELL_RC)
}

/// The absolute path `raw` names; the core's own cwd is never a base.
pub fn resolve(raw: &str, workdir: Option<&Path>) -> Option<PathBuf> {
    let path = match (raw.strip_prefix('~'), std::env::home_dir()) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(raw),
    };
    if path.is_absolute() {
        Some(path)
    } else {
        workdir.map(|d| d.join(path))
    }
}

/// Fold `.` and `..` syntactically without touching the file system, as `os.path.normpath`.
pub(super) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

pub(super) fn is_device(path: &Path) -> bool {
    let p = path.to_string_lossy();
    DEVICES.contains(&p.as_ref())
        || (p.starts_with("/proc/") && PROC_SUFFIXES.iter().any(|s| p.ends_with(s)))
}

pub(super) fn profile_roots(home: &Path) -> impl Iterator<Item = PathBuf> {
    let profiles = fs::read_dir(home.join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path());
    iter::once(home.to_owned()).chain(profiles)
}

#[rustfmt::skip]
fn is_store(path: &Path, home: &Path) -> bool {
    profile_roots(home).any(|root| {
        STORES.iter().filter_map(|s| fs::canonicalize(root.join(s)).ok()).any(|s| path.starts_with(s))
    })
}

fn missing(error: io::Error, display: &str) -> Value {
    match error.kind() {
        ErrorKind::NotFound | ErrorKind::NotADirectory => {
            json!({ "error": format!("File not found: {display}"), "not_found": true })
        }
        _ => json!({ "error": format!("Cannot read '{display}': {error}") }),
    }
}
