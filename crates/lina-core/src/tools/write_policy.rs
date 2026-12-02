//! The write rules of the core's file tools: where a path the model gave may be written, which writes always ask the
//! person, and the write itself.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use super::file_policy::{Identity, is_device, normalize, resolve};
use crate::redact;

/// Credentials and keys under the person's own home. A directory denies everything under it. `.ssh/config` alone is
/// let through here: it holds no key, so it goes through the question instead (see `asks`).
const HOME_CREDENTIALS: &[&str] = &[
    ".netrc",
    ".pgpass",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    ".ssh",
    ".aws",
    ".gnupg",
    ".kube",
    ".docker",
    ".azure",
    ".config/gh",
    ".config/gcloud",
];

/// Places a write would reach the system itself.
const SYSTEM_PATHS: &[&str] = &[
    "/etc",
    "/boot",
    "/usr/lib/systemd",
    "/var/run/docker.sock",
    "/run/docker.sock",
    "/private/etc",
    "/private/var/db",
    "/private/var/root",
];

/// What the core keeps in the LINA home and in each `profiles/<name>`, and a file tool may not rewrite: credential
/// stores, and the session records, whose rewrite would falsify history. A directory denies everything under it.
/// `auth.json` and the webhook list stay writable on purpose: the person may ask for an edit there.
const HOME_STORES: &[&str] = &[
    ".env",
    ".anthropic_oauth.json",
    "auth/google_oauth.json",
    "bws_cache.json",
    "bws_cache.enc.json",
    "op_cache.json",
    "photon-sidecar.json",
    "cache/bws_cache.json",
    "cache/bws_cache.enc.json",
    "cache/op_cache.json",
    "runtime/photon-sidecar.json",
    "state.db",
    "sessions",
    "mcp-tokens",
    "pairing",
    "vault",
    "browser-profile",
    "webapp",
];

/// Files that steer the agent's later behaviour, so a write to one is a way to plant instructions. Lower case.
const INSTRUCTION_FILES: &[&str] = &[
    "agents.md",
    "claude.md",
    "soul.md",
    "soul.overlay.md",
    ".cursorrules",
];

/// Folders whose content a person should always see change: a repository's own data and the SSH keys.
const ASKING_FOLDERS: &[&str] = &[".git", ".ssh"];

/// A write the policy allowed: the canonical path, the path as the model may see it, and the file as it was checked.
pub struct Target {
    pub resolved: PathBuf,
    pub display: String,
    /// None when the file does not exist yet.
    pub before: Option<Identity>,
    /// The permission bits the written file gets: the existing file's, or those of a file moved here. None leaves a
    /// new file the process default.
    pub mode: Option<u32>,
}

/// Decides whether `raw`, the path the model gave, may be written. A refusal is the tool result itself, before any
/// byte is written.
pub fn authorize(raw: &str, workdir: Option<&Path>, home: &Path) -> Result<Target, Value> {
    let display = redact::file_content(raw, false);
    let refuse = |message: String| Err(json!({ "error": message }));
    let Some(path) = resolve(raw, workdir) else {
        return refuse("This agent has no working directory, so a relative path cannot be resolved. Use an absolute path.".into());
    };
    let resolved = settle(&path);
    // A link settle could not follow is dangling or loops: an earlier write could make it whole and lead it into a
    // denied place, so where it lands cannot be judged now.
    if resolved
        .ancestors()
        .any(|part| fs::symlink_metadata(part).is_ok_and(|metadata| metadata.is_symlink()))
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
    let (before, mode) = match fs::symlink_metadata(&resolved) {
        Ok(metadata) if metadata.is_file() => (
            Some(Identity::of(&metadata)),
            Some(metadata.mode() & 0o7777),
        ),
        Ok(_) => {
            return refuse(format!(
                "Cannot write '{display}': not a regular file (directory, FIFO, socket, or device)."
            ));
        }
        Err(error) if error.kind() == ErrorKind::NotFound => (None, None),
        Err(error) => return refuse(format!("Cannot write '{display}': {error}")),
    };
    // Some /proc files stat as empty regular files and never end.
    if is_device(&resolved) {
        return refuse(format!(
            "Cannot write '{display}': this is a device file that would block or produce infinite output."
        ));
    }
    Ok(Target {
        resolved,
        display,
        before,
        mode,
    })
}

/// Whether a write to this path always asks the person, even where the rest would go through: an instruction file
/// in any folder and under any case, or a path through `.git` or `.ssh`. Both the path as given and the one it
/// leads to are looked at, so a link to a protected file asks and so does a protected name that is itself a link.
pub fn asks(raw: &str, workdir: Option<&Path>) -> bool {
    let Some(path) = resolve(raw, workdir) else {
        return false;
    };
    let given = normalize(&path);
    let settled = settle(&path);
    [given, settled].iter().any(|path| {
        path.components().any(|part| {
            let part = part.as_os_str().to_string_lossy().to_lowercase();
            ASKING_FOLDERS.contains(&part.as_str())
        }) || path.file_name().is_some_and(|name| {
            INSTRUCTION_FILES.contains(&name.to_string_lossy().to_lowercase().as_str())
        })
    })
}

/// Writes `content` through a temporary file in the same folder and a rename, so a reader sees the old file or the
/// new one. Missing folders are made and the file gets the target's mode. The rename happens only while the file is
/// still the one `authorize` saw; otherwise the target is left as it is.
pub fn commit(target: &Target, content: &str) -> Result<(), Value> {
    let fail = |error: &dyn std::fmt::Display| json!({ "error": format!("Cannot write '{}': {error}", target.display) });
    let parent = target.resolved.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(|e| fail(&e))?;
    let temporary = parent.join(format!(".lina-tmp.{}", uuid::Uuid::new_v4().simple()));
    let written = write_temporary(&temporary, content, target.mode).and_then(|()| {
        if still_checked(target) {
            fs::rename(&temporary, &target.resolved).map_err(|e| fail(&e))
        } else {
            Err(json!({
                "error": format!(
                    "'{}' changed since it was checked, so nothing was written. Read it again and redo the edit.",
                    target.display
                )
            }))
        }
    });
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// The temporary file holds its final mode before the first byte lands: an existing file's new content is never
/// readable through a wider one. A new file gets the process default.
fn write_temporary(path: &Path, content: &str, mode: Option<u32>) -> Result<(), Value> {
    let create = |error: io::Error| json!({ "error": format!("Cannot write '{}': {error}", path.display()) });
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(if mode.is_some() { 0o600 } else { 0o666 })
        .open(path)
        .map_err(create)?;
    if let Some(mode) = mode {
        file.set_permissions(fs::Permissions::from_mode(mode))
            .map_err(create)?;
    }
    file.write_all(content.as_bytes()).map_err(create)
}

/// Whether the file is still what `authorize` saw.
fn still_checked(target: &Target) -> bool {
    match fs::symlink_metadata(&target.resolved) {
        Ok(metadata) => target.before.as_ref() == Some(&Identity::of(&metadata)),
        Err(error) => error.kind() == ErrorKind::NotFound && target.before.is_none(),
    }
}

/// The path as the system would walk it, for a file that need not exist yet: a symlink is followed before a later
/// `..` is folded, and what does not exist is kept as named. A link into a denied place is then denied as the place
/// itself.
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

/// Each entry is settled, so a store that is a symlink denies its target too.
fn is_credential(path: &Path, home: &Path) -> bool {
    let person = std::env::home_dir();
    if let Some(person) = &person
        && path == settle(&person.join(".ssh/config"))
    {
        return false;
    }
    let profiles = fs::read_dir(home.join("profiles"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path());
    let homes = person
        .iter()
        .flat_map(|person| HOME_CREDENTIALS.iter().map(|entry| person.join(entry)));
    let stores = std::iter::once(home.to_owned())
        .chain(profiles)
        .flat_map(|root| {
            HOME_STORES
                .iter()
                .map(move |entry| root.join(entry))
                .collect::<Vec<_>>()
        });
    homes
        .chain(stores)
        .any(|denied| path.starts_with(settle(&denied)))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{FileTypeExt, symlink};
    use std::process::Command;

    use super::*;

    fn folder() -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("lina-core-write-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn refused(result: Result<Target, Value>) -> String {
        result.err().expect("the write was refused")["error"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn a_denied_path_is_refused_and_no_file_appears() {
        let root = folder();
        let home = root.join("home");
        fs::create_dir_all(home.join("profiles/work")).unwrap();
        for denied in [
            "vault/secret.txt",
            ".env",
            "profiles/work/mcp-tokens/t.json",
        ] {
            let path = home.join(denied);
            let message = refused(authorize(path.to_str().unwrap(), None, &home));
            assert!(
                message.contains("protected system/credential file"),
                "{message}"
            );
            assert!(!path.exists());
        }
        let system = Path::new("/etc/lina-write-policy-test");
        assert!(
            refused(authorize(system.to_str().unwrap(), None, &home))
                .contains("sensitive system path")
        );
        assert!(!system.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_symlink_into_a_denied_place_is_refused() {
        let root = folder();
        let home = root.join("home");
        let work = root.join("work");
        fs::create_dir_all(home.join("vault")).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::write(home.join(".env"), "K=1\n").unwrap();
        symlink(home.join("vault"), work.join("link")).unwrap();
        symlink(home.join(".env"), work.join("env-link")).unwrap();
        for raw in ["link/new.txt", "env-link"] {
            let message = refused(authorize(raw, Some(&work), &home));
            assert!(
                message.contains("protected system/credential file"),
                "{message}"
            );
        }
        assert!(!home.join("vault/new.txt").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_path_through_a_dangling_symlink_is_refused() {
        let root = folder();
        let home = root.join("home");
        let work = root.join("work");
        fs::create_dir_all(&work).unwrap();
        // Absent now; an earlier Add of the same patch could create it and make the link lead into the store.
        symlink(home.join("auth"), work.join("dangling")).unwrap();
        for raw in ["dangling/google_oauth.json", "dangling"] {
            let message = refused(authorize(raw, Some(&work), &home));
            assert!(message.contains("leads nowhere"), "{message}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn dots_after_a_symlink_lead_where_the_system_would_go() {
        let root = folder();
        let home = root.join("home");
        let work = root.join("work");
        fs::create_dir_all(home.join("vault/sub")).unwrap();
        fs::create_dir_all(work.join("a")).unwrap();
        symlink(home.join("vault/sub"), work.join("link")).unwrap();
        for raw in ["link/../secret.txt", "missing/../link/new.txt"] {
            let message = refused(authorize(raw, Some(&work), &home));
            assert!(
                message.contains("protected system/credential file"),
                "{raw}: {message}"
            );
        }
        commit(&authorize("a/../b.txt", Some(&work), &home).unwrap(), "b").unwrap();
        assert_eq!(fs::read_to_string(work.join("b.txt")).unwrap(), "b");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_target_that_is_not_a_regular_file_is_refused_before_it_is_opened() {
        let root = folder();
        let home = root.join("home");
        fs::create_dir_all(root.join("dir")).unwrap();
        let pipe = root.join("pipe");
        let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
        assert!(made.success());
        for raw in ["pipe", "/dev/zero", "dir"] {
            let message = refused(authorize(raw, Some(&root), &home));
            assert!(message.contains("not a regular file"), "{raw}: {message}");
        }
        assert!(fs::symlink_metadata(&pipe).unwrap().file_type().is_fifo());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_proc_file_that_never_ends_is_refused_though_it_stats_as_regular() {
        let root = folder();
        let message = refused(authorize(
            "/proc/self/pagemap",
            Some(&root),
            &root.join("home"),
        ));
        assert!(message.contains("device file"), "{message}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_instruction_file_or_a_git_folder_asks_and_a_plain_file_does_not() {
        let root = folder();
        fs::write(root.join("AGENTS.md"), "x").unwrap();
        fs::write(root.join("notes.txt"), "x").unwrap();
        symlink(root.join("AGENTS.md"), root.join("link.txt")).unwrap();
        for raw in [
            "AGENTS.md",
            "sub/Claude.MD",
            ".cursorrules",
            "link.txt",
            "repo/.git/hooks/pre-commit",
            ".ssh/config",
        ] {
            assert!(asks(raw, Some(&root)), "{raw}");
        }
        assert!(!asks("notes.txt", Some(&root)));
        assert!(!asks("notes.txt", None));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_write_makes_missing_folders_and_keeps_the_mode_of_an_existing_file() {
        let root = folder();
        let home = root.join("home");
        let new = authorize("a/b/new.txt", Some(&root), &home).unwrap();
        commit(&new, "new").unwrap();
        assert_eq!(fs::read_to_string(root.join("a/b/new.txt")).unwrap(), "new");

        let old = root.join("old.sh");
        fs::write(&old, "old").unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o750)).unwrap();
        commit(&authorize("old.sh", Some(&root), &home).unwrap(), "changed").unwrap();
        assert_eq!(fs::read_to_string(&old).unwrap(), "changed");
        assert_eq!(fs::metadata(&old).unwrap().mode() & 0o7777, 0o750);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_changed_between_the_check_and_the_write_is_left_as_it_is() {
        let root = folder();
        let home = root.join("home");
        let file = root.join("f.txt");
        fs::write(&file, "one").unwrap();
        let target = authorize("f.txt", Some(&root), &home).unwrap();
        fs::write(&file, "changed by someone else").unwrap();
        let error = commit(&target, "mine").unwrap_err();
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("changed since it was checked")
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "changed by someone else"
        );

        let absent = authorize("g.txt", Some(&root), &home).unwrap();
        fs::write(root.join("g.txt"), "appeared").unwrap();
        assert!(commit(&absent, "mine").is_err());
        assert_eq!(fs::read_to_string(root.join("g.txt")).unwrap(), "appeared");
        let left: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".lina-tmp"))
            .collect();
        assert!(left.is_empty());
        fs::remove_dir_all(root).unwrap();
    }
}
