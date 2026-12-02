//! The read rules of the core's file tools: where a path the model gave leads, and what may not be read.

use std::fs::{self, FileType, Metadata};
use std::io::{self, ErrorKind};
use std::iter;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use crate::redact;

/// Reads that never reach an end, wait on input or make no sense, refused by path before any open.
const DEVICES: &[&str] = &[
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/dev/full",
    "/dev/stdin",
    "/dev/tty",
    "/dev/console",
    "/dev/stdout",
    "/dev/stderr",
    "/dev/fd/0",
    "/dev/fd/1",
    "/dev/fd/2",
];

/// `/proc/<pid>/...` files that alias stdio or leak secrets, argv, memory layout or raw memory.
const PROC_SUFFIXES: &[&str] = &[
    "/fd/0",
    "/fd/1",
    "/fd/2",
    "/environ",
    "/cmdline",
    "/maps",
    "/smaps",
    "/smaps_rollup",
    "/numa_maps",
    "/mem",
    "/auxv",
    "/pagemap",
];

/// Project environment files hold credentials wherever they sit; `.env.example` shows their shape.
const ENV_FILES: &[&str] = &[
    ".env",
    ".env.local",
    ".env.development",
    ".env.production",
    ".env.test",
    ".env.staging",
    ".envrc",
];

/// The core's credential stores, relative to the LINA home and to each `profiles/<name>`.
/// A directory denies everything under it.
const STORES: &[&str] = &[
    ".env",
    "auth.json",
    "auth.lock",
    ".anthropic_oauth.json",
    "webhook_subscriptions.json",
    "auth/google_oauth.json",
    "store/store.env",
    "mcp-tokens",
    "browser-profile",
    "vault",
    "webapp",
];

/// Shell startup files: readable, but their assignments carry secrets.
const SHELL_RC: &[&str] = &[
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".profile",
    ".zshrc",
    ".zprofile",
    ".zlogin",
    ".zshenv",
];

type IsKind = fn(&FileType) -> bool;

/// Files a read would wait on forever.
const SPECIAL_KINDS: &[(IsKind, &str)] = &[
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
    pub fn of(metadata: &Metadata) -> Self {
        Self {
            dev: metadata.dev(),
            ino: metadata.ino(),
            size: metadata.size(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

/// A read the policy allowed: the canonical path, the path as the model may see it, and the checked file.
pub struct Grant {
    pub resolved: PathBuf,
    pub display: String,
    pub identity: Identity,
}

/// The rule that keeps a path from being read.
pub enum Block {
    Device,
    EnvironmentFile,
    CredentialStore,
}

impl Block {
    /// The refusal the model reads, naming the path as it gave it.
    pub fn refusal(self, display: &str) -> Value {
        let message = match self {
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
        json!({ "error": message })
    }
}

/// The rule that keeps the canonical `path` from being read, if any.
pub fn blocked(path: &Path, home: &Path) -> Option<Block> {
    if is_device(path) {
        Some(Block::Device)
    } else if path
        .file_name()
        .is_some_and(|name| ENV_FILES.contains(&name.to_string_lossy().to_lowercase().as_str()))
    {
        Some(Block::EnvironmentFile)
    } else if is_store(path, home) {
        Some(Block::CredentialStore)
    } else {
        None
    }
}

/// Where `raw`, the path the model gave, leads when it may be read at all: the canonical path and the path as
/// the model may see it. A refusal is the tool result itself.
pub fn admit(raw: &str, workdir: Option<&Path>, home: &Path) -> Result<(PathBuf, String), Value> {
    let display = redact::file_content(raw, false);
    let Some(path) = resolve(raw, workdir) else {
        return Err(
            json!({ "error": "This agent has no working directory, so a relative path cannot be resolved. Use an absolute path." }),
        );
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

/// Decides whether `raw`, the path the model gave, may be read. A refusal is the tool result itself.
pub fn authorize(raw: &str, workdir: Option<&Path>, home: &Path) -> Result<Grant, Value> {
    let (resolved, display) = admit(raw, workdir, home)?;
    let refuse = |message: String| Err(json!({ "error": message }));
    let metadata = fs::symlink_metadata(&resolved).map_err(|e| missing(e, &display))?;
    let kind = metadata.file_type();
    if kind.is_dir() {
        return refuse(format!(
            "Cannot read '{display}': not a regular file (directory, FIFO, socket, or device)."
        ));
    }
    if !kind.is_file() {
        let label = SPECIAL_KINDS
            .iter()
            .find(|(is, _)| is(&kind))
            .map_or("a special (non-regular) file", |(_, label)| label);
        return refuse(format!(
            "'{display}' is {label}, not a regular file, so no read was attempted."
        ));
    }
    Ok(Grant {
        resolved,
        display,
        identity: Identity::of(&metadata),
    })
}

/// A file whose assignments carry secrets, so a read masks their values.
pub fn is_secret_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| SHELL_RC.contains(&name.to_string_lossy().to_lowercase().as_str()))
}

/// The absolute path `raw` names. The core's own current directory is never a base.
pub fn resolve(raw: &str, workdir: Option<&Path>) -> Option<PathBuf> {
    let home = std::env::home_dir();
    let path = match (raw.strip_prefix('~'), home) {
        (Some(""), Some(home)) => home,
        (Some(rest), Some(home)) if rest.starts_with('/') => home.join(&rest[1..]),
        _ => PathBuf::from(raw),
    };
    if path.is_absolute() {
        return Some(path);
    }
    workdir.map(|dir| dir.join(path))
}

/// The path with `.` and `..` folded away without touching the file system, as `os.path.normpath`.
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
    let path = path.to_string_lossy();
    DEVICES.contains(&path.as_ref())
        || path.starts_with("/proc/") && PROC_SUFFIXES.iter().any(|s| path.ends_with(s))
}

/// Each store is canonicalized, so a store that is a symlink denies its target too.
/// A store that does not exist has nothing under it to deny.
fn is_store(path: &Path, home: &Path) -> bool {
    let profiles = fs::read_dir(home.join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path());
    iter::once(home.to_owned()).chain(profiles).any(|root| {
        STORES
            .iter()
            .filter_map(|store| fs::canonicalize(root.join(store)).ok())
            .any(|store| path.starts_with(store))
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
