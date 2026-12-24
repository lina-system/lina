//! The write rules of the core's file tools: where a path the model gave may be written, which writes always ask the
//! person.

use std::fs;
use std::io::ErrorKind;
use std::iter;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use super::Roots;
use super::read::{agent_roots, is_device, led, normalize, resolve};
use crate::permissions::{keep, redact};

/// `.ssh/config` holds no key, so it is allowed here and kept first by [`gate`] instead.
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

/// Credential stores, session history and skills in LINA home and `agents/<name>`. A skill is the owner's: an agent
/// reads it and never writes it (ARCHITECTURE.md, owner custom skills).
/// `auth.json` and `webhook_subscriptions.json` are refused as well: an agent may not read them, so an edit is blind.
#[rustfmt::skip]
const HOME_STORES: &[&str] = &[
    ".env", "auth.json", "webhook_subscriptions.json", ".anthropic_oauth.json", "auth/google_oauth.json", "bws_cache.json",
    "bws_cache.enc.json", "op_cache.json", "photon-sidecar.json", "cache/bws_cache.json",
    "cache/bws_cache.enc.json", "cache/op_cache.json", "runtime/photon-sidecar.json",
    "state.db", "sessions", "mcp-tokens", "pairing", "vault", "browser-profile", "webapp", "skills",
];

/// What an agent may write in LINA home: the folders of the conversations and of each agent, and the pictures
/// of the default agent, whose folder is the home itself. A Markdown file directly in the home is a note of that agent.
const AGENT_PLACES: &[&str] = &[keep::WORK, "scratch", "agents", "assets"];

/// Core folders below the first level of LINA home that may be links to another disk.
const INNER_STORES: &[&str] = &[
    "large-files/files",
    "large-files/brain",
    "large-files/partial",
    "desk/inbox",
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

/// How a write the file tools may make is gated (lina#613).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// It runs once the core has kept the old file; the reason names why it is kept.
    Kept(&'static str),
    /// It asks. A file of `.git` other than a hook, such as its `config`, or a git config of the user (`.gitconfig`,
    /// `.config/git/`) can name a program a later git command runs, which a copy cannot undo.
    Asks,
}

/// The gate of a write: an instruction file, a hook of `.git` or a file of `.ssh` is kept, any other file of `.git`
/// and a git config of the user asks, and `None` for a write that needs neither. Both the given and the settled path count, the stricter winning,
/// so a symlink to or from such a name is gated too.
pub fn gate(raw: &str, workdir: Option<&Path>) -> Option<Gate> {
    let path = resolve(raw, workdir)?;
    let gates = [normalize(&path), settle(&path)].map(|p| {
        let names: Vec<String> = p
            .components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect();
        if let Some(at) = names.iter().position(|n| n == ".git") {
            return Some(match names.get(at + 1).map(String::as_str) {
                Some("hooks") if names.len() > at + 2 => Gate::Kept("git_hook"),
                _ => Gate::Asks,
            });
        }
        if names.last().is_some_and(|n| n == ".gitconfig")
            || names.windows(2).any(|w| w == [".config", "git"])
        {
            return Some(Gate::Asks);
        }
        if names
            .last()
            .is_some_and(|n| INSTRUCTION_FILES.contains(&n.as_str()))
        {
            return Some(Gate::Kept("instruction_file"));
        }
        names
            .iter()
            .any(|n| n == ".ssh")
            .then_some(Gate::Kept("ssh_folder"))
    });
    gates
        .iter()
        .find(|g| **g == Some(Gate::Asks))
        .or_else(|| gates.iter().find(|g| g.is_some()))
        .copied()
        .flatten()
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

/// The files a target may open besides the one of its whole name: `x.db:table:key`, `x.db?q=` and `x.tar:member` name a
/// part of the file before the mark. A folder is no such file, and neither is a name without a dot that is not there
/// when the whole is a Markdown note (`Meeting: june.md`).
pub fn containers(target: &str) -> impl Iterator<Item = &str> {
    target
        .match_indices([':', '?'])
        .map(|(at, _)| &target[..at])
        .filter(|file| {
            let path = Path::new(file);
            let dotted = file
                .rsplit('/')
                .next()
                .is_some_and(|name| name.contains('.'));
            let note = target.ends_with(".md") && !dotted;
            !path.is_dir() && !(note && fs::symlink_metadata(path).is_err())
        })
}

/// Whether a write to `path` lands in what the core keeps in LINA home: all of it but [`AGENT_PLACES`] and the folder
/// the owner gave the agent, so what a later version puts there is refused without being listed. A core folder that is
/// a link, such as a large-file store on another disk, is refused where it leads as well.
pub fn in_core_state(path: &Path, roots: &Roots) -> bool {
    let home = settle(roots.home);
    let of_agent = |inside: &Path| {
        AGENT_PLACES.iter().any(|place| inside.starts_with(place))
            || (inside.components().count() == 1 && inside.extension().is_some_and(|e| e == "md"))
    };
    let linked: Vec<PathBuf> = fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| !of_agent(Path::new(&e.file_name())))
        .map(|e| e.path())
        .filter(|p| p.is_symlink())
        .chain(INNER_STORES.iter().map(|store| home.join(store)))
        .filter_map(|p| fs::canonicalize(p).ok())
        // What lies in the home is judged by its place there.
        .filter(|real| !real.starts_with(&home))
        .collect();
    let given: Vec<PathBuf> = iter::once(roots.workdir)
        .chain(roots.scratch)
        .map(settle)
        .filter(|folder| *folder != home)
        .collect();
    // A tool may fold `..` before it follows links or after.
    [led(path), settle(path)].iter().any(|lands| {
        let given_in = |kept: &Path| {
            given
                .iter()
                .any(|folder| folder.starts_with(kept) && lands.starts_with(folder))
        };
        let in_home = lands
            .strip_prefix(&home)
            .is_ok_and(|inside| !of_agent(inside) && !given_in(&home));
        in_home
            || linked
                .iter()
                .any(|kept| lands.starts_with(kept) && !given_in(kept))
    })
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
        || in_agent_store(path, home)
}

/// Whether `path` lies in a store of `agents/<name>` by its place alone. The core makes no folder for a new agent, so
/// the listing of [`agent_roots`] does not show it, and a write there would make the folder with the store in it.
fn in_agent_store(path: &Path, home: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(settle(&home.join("agents"))) else {
        return false;
    };
    // On a file system that ignores case, `Skills` made here would be read as the store.
    let rest = PathBuf::from(rest.to_string_lossy().to_lowercase());
    let mut inside = rest.components();
    inside.next().is_some()
        && HOME_STORES
            .iter()
            .any(|store| inside.as_path().starts_with(store))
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
            ("link.txt", "instruction_file"), ("repo/.git/hooks/pre-commit", "git_hook"), (".ssh/config", "ssh_folder"),
        ] {
            assert_eq!(gate(raw, Some(root)), Some(Gate::Kept(why)), "{raw}");
        }
        fs::create_dir_all(root.join("repo/.git")).unwrap();
        fs::write(root.join("repo/.git/config"), "[core]\n").unwrap();
        symlink(root.join("repo/.git/config"), root.join("CLAUDE.md")).unwrap();
        for raw in [
            "repo/.git/config", "repo/.git", "repo/.git/hooks", "repo/.git/info/attributes", "CLAUDE.md",
            "home/.gitconfig", "home/.config/git/config", "home/.config/git/attributes",
        ] {
            assert_eq!(gate(raw, Some(root)), Some(Gate::Asks), "{raw}");
        }
        assert_eq!((gate("notes.txt", Some(root)), gate("notes.txt", None)), (None, None));
    }

    /// The skills of the home and of each agent are the owner's: no path that leads to one is written, also for an
    /// agent whose folder is not made yet. A folder named skills anywhere else is a folder like any other.
    #[test]
    fn the_skills_of_the_home_and_of_each_agent_are_not_written() {
        let tmp = TempDir::new();
        let (home, work) = (tmp.0.join("home"), tmp.0.join("work"));
        for d in ["home/skills/standup", "home/agents/work/skills/standup", "work/skills"] {
            fs::create_dir_all(tmp.0.join(d)).unwrap();
        }
        fs::write(home.join("skills/standup/SKILL.md"), "the owner's\n").unwrap();
        symlink(home.join("skills"), work.join("link")).unwrap();
        let refused = |raw: &str| {
            authorize(raw, Some(&work), &home).is_err_and(|e| e["error"].as_str().unwrap().starts_with("Write denied"))
        };
        for skill in [
            "skills/standup/SKILL.md", "skills/standup/scripts/run.sh", "skills/new/SKILL.md",
            "agents/work/skills/standup/SKILL.md", "agents/work/skills/new/SKILL.md", "agents/unmade/skills/new/SKILL.md",
        ] {
            assert!(refused(home.join(skill).to_str().unwrap()), "{skill}");
        }
        for led in ["link/standup/SKILL.md", "link/new/SKILL.md", "skills/../link/new/SKILL.md"] {
            assert!(refused(led), "{led}");
        }
        assert_eq!(fs::read_to_string(home.join("skills/standup/SKILL.md")).unwrap(), "the owner's\n");
        for free in ["skills/notes.md", "notes.md"] {
            assert!(authorize(free, Some(&work), &home).is_ok(), "{free}");
        }
        for free in ["agents/work/notes.md", "agents/unmade/notes.md", "skills.md"] {
            assert!(authorize(home.join(free).to_str().unwrap(), None, &home).is_ok(), "{free}");
        }
    }
}
