//! The write rules of the core's file tools: where a path the model gave may be written, which writes always ask the
//! person.

use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use super::read::{agent_roots, is_device, normalize, resolve};
use crate::permissions::redact;

/// `.ssh/config` holds no key, so it is allowed here and kept first by [`kept_as`] instead.
#[rustfmt::skip]
const HOME_CREDENTIALS: &[&str] = &[
    ".netrc", ".pgpass", ".npmrc", ".pypirc", ".git-credentials", ".ssh", ".aws", ".gnupg",
    ".kube", ".docker", ".azure", ".config/gh", ".config/gcloud",
];

#[rustfmt::skip]
const SYSTEM_PATHS: &[&str] = &[
    "/etc", "/boot", "/usr/lib/systemd", "/var/run/docker.sock", "/run/docker.sock",
    "/private/etc", "/private/var/db", "/private/var/root",
];

/// Credential stores and session history in LINA home and `agents/<name>`.
/// `auth.json` and webhooks stay writable so the person may ask for edits there.
#[rustfmt::skip]
const HOME_STORES: &[&str] = &[
    ".env", ".anthropic_oauth.json", "auth/google_oauth.json", "bws_cache.json",
    "bws_cache.enc.json", "op_cache.json", "photon-sidecar.json", "cache/bws_cache.json",
    "cache/bws_cache.enc.json", "cache/op_cache.json", "runtime/photon-sidecar.json",
    "state.db", "sessions", "mcp-tokens", "pairing", "vault", "browser-profile", "webapp",
];

#[rustfmt::skip]
const INSTRUCTION_FILES: &[&str] = &["agents.md", "claude.md", "soul.md", "soul.overlay.md", ".cursorrules"];

pub fn authorize(raw: &str, workdir: Option<&Path>, home: &Path) -> Result<(), Value> {
    let display = redact::file_content(raw, false);
    let refuse = |msg: String| Err(json!({ "error": msg }));
    let Some(path) = resolve(raw, workdir) else {
        return refuse("This agent has no working directory, so a relative path cannot be resolved. Use an absolute path.".into());
    };
    let resolved = settle(&path);
    // Dangling/looping symlinks cannot be trusted because an earlier write could complete them into a denied path.
    if resolved
        .ancestors()
        .any(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink()))
    {
        return refuse(format!(
            "Cannot write '{display}': a symlink on its path leads nowhere, so where the write would land cannot be checked."
        ));
    }
    if is_system(&resolved) {
        return refuse(format!(
            "Refusing to write to sensitive system path: {display}"
        ));
    }
    if is_credential(&resolved, home) {
        return refuse(format!(
            "Write denied: '{display}' is a protected system/credential file."
        ));
    }
    // Refused before any read: a FIFO would wait for a writer and a device may never end.
    match fs::symlink_metadata(&resolved) {
        Ok(m) if m.is_file() => {}
        Ok(_) => {
            return refuse(format!(
                "Cannot write '{display}': not a regular file (directory, FIFO, socket, or device)."
            ));
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return refuse(format!("Cannot write '{display}': {e}")),
    }
    // Some /proc files stat as empty regular files and never end.
    if is_device(&resolved) {
        return refuse(format!(
            "Cannot write '{display}': this is a device file that would block or produce infinite output."
        ));
    }
    Ok(())
}

/// Why a write keeps the old file before it runs (lina#613): it is an instruction file, or it lies in a `.git` or `.ssh`
/// folder; `None` for a write that needs no copy. Both the given and the settled path count, so a symlink to or from
/// such a name is kept too.
pub fn kept_as(raw: &str, workdir: Option<&Path>) -> Option<&'static str> {
    let path = resolve(raw, workdir)?;
    [normalize(&path), settle(&path)].iter().find_map(|p| {
        let lower = |s: &std::ffi::OsStr| s.to_string_lossy().to_lowercase();
        if p.file_name()
            .is_some_and(|n| INSTRUCTION_FILES.contains(&lower(n).as_str()))
        {
            return Some("instruction_file");
        }
        p.components()
            .find_map(|c| match lower(c.as_os_str()).as_str() {
                ".git" => Some("git_folder"),
                ".ssh" => Some("ssh_folder"),
                _ => None,
            })
    })
}

/// Walk path as the OS does for a file that may not exist yet: follow symlinks before folding `..`.
fn settle(path: &Path) -> PathBuf {
    let mut settled = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                settled.pop();
            }
            other => {
                settled.push(other);
                if let Ok(real) = fs::canonicalize(&settled) {
                    settled = real;
                }
            }
        }
    }
    settled
}

fn is_system(path: &Path) -> bool {
    SYSTEM_PATHS
        .iter()
        .any(|denied| path.starts_with(settle(Path::new(denied))))
}

fn is_credential(path: &Path, home: &Path) -> bool {
    let person = std::env::home_dir();
    if person
        .as_ref()
        .is_some_and(|p| path == settle(&p.join(".ssh/config")))
    {
        return false;
    }
    let homes = person
        .iter()
        .flat_map(|p| HOME_CREDENTIALS.iter().map(|e| p.join(e)));
    let stores = agent_roots(home).flat_map(|r| {
        HOME_STORES
            .iter()
            .map(move |e| r.join(e))
            .collect::<Vec<_>>()
    });
    homes
        .chain(stores)
        .any(|denied| path.starts_with(settle(&denied)))
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::os::unix::fs::{FileTypeExt, symlink};
    use std::process::Command;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("lina-core-write-{}", uuid::Uuid::new_v4().simple()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn denied_paths_symlinks_and_special_files() {
        let tmp = TempDir::new();
        let (root, home, work) = (&tmp.0, tmp.0.join("home"), tmp.0.join("work"));
        for d in ["home/agents/work", "home/vault/sub", "work/a", "dir"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        symlink(home.join("vault"), work.join("link")).unwrap();
        symlink(home.join("vault/sub"), work.join("sub-link")).unwrap();
        symlink(home.join("auth"), work.join("dangling")).unwrap();

        let err = |raw: &str, dir: Option<&Path>| {
            authorize(raw, dir, &home).expect_err("refused")["error"].as_str().unwrap().to_owned()
        };
        for denied in ["vault/secret.txt", ".env", "agents/work/mcp-tokens/t.json"] {
            let p = home.join(denied);
            assert!(err(p.to_str().unwrap(), None).contains("protected system/credential file") && !p.exists());
        }
        fs::write(home.join(".env"), "K=1\n").unwrap();
        symlink(home.join(".env"), work.join("env-link")).unwrap();
        let sys = Path::new("/etc/lina-write-policy-test");
        assert!(err(sys.to_str().unwrap(), None).contains("sensitive system path") && !sys.exists());
        for raw in ["link/new.txt", "env-link", "sub-link/../secret.txt", "missing/../sub-link/new.txt"] {
            assert!(err(raw, Some(&work)).contains("protected system/credential file"), "{raw}");
        }
        assert!(!home.join("vault/new.txt").exists() && authorize("a/../b.txt", Some(&work), &home).is_ok());
        for raw in ["dangling/google_oauth.json", "dangling"] {
            assert!(err(raw, Some(&work)).contains("leads nowhere"), "{raw}");
        }

        let pipe = root.join("pipe");
        assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        for raw in ["pipe", "/dev/zero", "dir"] {
            assert!(err(raw, Some(root)).contains("not a regular file"), "{raw}");
        }
        assert!(fs::symlink_metadata(&pipe).unwrap().file_type().is_fifo());
        assert!(err("/proc/self/pagemap", Some(root)).contains("device file"));

        fs::write(root.join("AGENTS.md"), "x").unwrap();
        fs::write(root.join("notes.txt"), "x").unwrap();
        symlink(root.join("AGENTS.md"), root.join("link.txt")).unwrap();
        for (raw, why) in [
            ("AGENTS.md", "instruction_file"), ("sub/Claude.MD", "instruction_file"), (".cursorrules", "instruction_file"),
            ("link.txt", "instruction_file"), ("repo/.git/hooks/pre-commit", "git_folder"), (".ssh/config", "ssh_folder"),
        ] {
            assert_eq!(kept_as(raw, Some(root)), Some(why), "{raw}");
        }
        assert_eq!((kept_as("notes.txt", Some(root)), kept_as("notes.txt", None)), (None, None));
    }
}
