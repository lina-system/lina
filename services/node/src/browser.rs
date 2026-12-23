//! The browser host of a signed-in run (lina#168, `services/browser/src/main.ts --leased`). This node turns a lease
//! into a profile folder of its own, and nobody else learns that folder: the run gets the address of the host's API.
//!
//! A host keeps its profile's log locked for as long as it lives, also past this node's own restart, so a free lock
//! and no Chromium on the folder mean that the browser is gone and its storage is saved. The host is asked to end by
//! closing its stdin, because only a clean exit writes the last cookies.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use lina_core::goals::contract::browser::{Closing, Lease};
use lina_core::wire::frame::Browser;
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;
use tokio::time;
use url::Url;
use uuid::Uuid;

use crate::reclaim::capture_process_identity;

/// Under the node's folder and outside `tasks`, so no sweep of a run or a task reaches a profile.
const PROFILES: &str = "browser-profiles";
const START_LIMIT: Duration = Duration::from_secs(60);
const SAVE_LIMIT: Duration = Duration::from_secs(60);
/// What the host reads of this node's own environment. No display is among them: a window goes to one of the host's own.
const PASSED: [&str; 4] = ["PATH", "HOME", "LANG", "PLAYWRIGHT_BROWSERS_PATH"];

pub struct Host {
    child: Child,
    stdin: ChildStdin,
    pub address: Browser,
    pub port: u16,
    /// The pages the run's tabs go to. The run's session takes it.
    pub pages: Option<mpsc::UnboundedReceiver<String>>,
}

struct Profile {
    folder: PathBuf,
    /// Locked while the profile is in use.
    log: File,
    /// Holds the last generation this node said is closed.
    closed: PathBuf,
}

fn private(dir: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    // Not followed: a link here would lead to a folder that is not this node's, such as the person's own browser.
    let found = fs::symlink_metadata(dir)?;
    if found.is_dir() && found.mode() & 0o777 == 0o700 {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "{} is not a private folder of this node",
        dir.display()
    )))
}

/// Whether a Chromium still has the folder. `SingletonLock` names it as `<host name>-<pid>`. It is only read: a crash
/// leaves it behind, and Chromium itself replaces a stale one.
fn browser_on(folder: &Path) -> bool {
    fs::read_link(folder.join("SingletonLock"))
        .ok()
        .and_then(|link| link.to_str()?.rsplit_once('-')?.1.parse().ok())
        .and_then(|pid| capture_process_identity(pid).ok())
        .is_some_and(|p| p.executable.to_ascii_lowercase().contains("chrom"))
}

impl Profile {
    /// Locks the profile, or says `None` while a host or a browser still has it.
    fn take(node: &Path, profile: Uuid) -> io::Result<Option<Self>> {
        let dir = node.join(PROFILES);
        private(&dir)?;
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(dir.join(format!("{profile}.log")))?;
        let folder = dir.join(profile.to_string());
        if !crate::try_lock(&log)? {
            return Ok(None);
        }
        if browser_on(&folder) {
            log.unlock()?;
            return Ok(None);
        }
        Ok(Some(Self {
            folder,
            log,
            closed: dir.join(format!("{profile}.closed")),
        }))
    }

    fn closed_generation(&self) -> io::Result<i64> {
        match fs::read_to_string(&self.closed) {
            Ok(text) => text.trim().parse().map_err(io::Error::other),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e),
        }
    }

    /// The profile's own folder for this lease. A set-up that outlived its claim can come here after its generation was
    /// confirmed closed, and must not open the profile under the next run.
    fn open(node: &Path, lease: &Lease) -> io::Result<Self> {
        let profile = Self::take(node, lease.profile)?.ok_or_else(|| {
            io::Error::other("the browser of an earlier run still has the profile")
        })?;
        if profile.closed_generation()? >= lease.profile_generation {
            profile.log.unlock()?;
            return Err(io::Error::other("the lease of the profile is over"));
        }
        private(&profile.folder)?;
        Ok(profile)
    }
}

/// Whether this generation is closed for good: no browser is left on the profile, and none starts for it any more.
pub fn closed(node: &Path, closing: &Closing) -> io::Result<bool> {
    let Some(profile) = Profile::take(node, closing.profile)? else {
        return Ok(false);
    };
    fs::write(&profile.closed, closing.profile_generation.to_string())?;
    profile.log.unlock()?;
    Ok(true)
}

impl Host {
    /// Starts the host on the lease's profile, behind the outbound gate that `gate` names: without one the host starts
    /// no browser. `run_dir` holds what the run downloads and ends with the run.
    pub async fn start(
        program: &Path,
        node: &Path,
        lease: &Lease,
        run_dir: &Path,
        gate: impl IntoIterator<Item = (impl AsRef<OsStr>, impl AsRef<OsStr>)>,
    ) -> io::Result<Self> {
        let profile = Profile::open(node, lease)?;
        let mut child = Command::new("node")
            .arg(program)
            .args(["--port", "0", "--leased"])
            .env_clear()
            .envs(
                PASSED
                    .iter()
                    .filter_map(|k| Some((k, std::env::var_os(k)?))),
            )
            .envs(gate)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(profile.log)
            .process_group(0)
            .spawn()?;
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(io::Error::other("the browser host has no pipes"));
        };
        let given = json!({"lease": lease, "folder": profile.folder, "run_dir": run_dir});
        stdin.write_all(format!("{given}\n").as_bytes()).await?;
        let mut lines = BufReader::new(stdout).lines();
        let ready = async {
            let mut url = None;
            while let Some(line) = lines.next_line().await? {
                if let Some(at) = line.strip_prefix("listening on ") {
                    url = Some(at.to_owned());
                } else if let Some(run) = line.strip_prefix("run ")
                    && let Some(url) = url.take()
                {
                    return Ok(Browser {
                        url,
                        run: run.to_owned(),
                    });
                }
            }
            Err(io::Error::other(
                "the browser host ended before it was ready; the profile's log says why",
            ))
        };
        let address = time::timeout(START_LIMIT, ready).await??;
        let port = Url::parse(&address.url)
            .ok()
            .and_then(|url| url.port())
            .ok_or_else(|| io::Error::other("the browser host gave no port"))?;
        let (visited, pages) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok(Some(line)) = lines.next_line().await {
                if let Some(page) = line.strip_prefix("page ") {
                    let _ = visited.send(page.to_owned());
                }
            }
        });
        Ok(Self {
            child,
            stdin,
            address,
            port,
            pages: Some(pages),
        })
    }

    /// Ends the browser and waits until its storage is saved.
    pub async fn close(mut self) {
        drop(self.stdin);
        match time::timeout(SAVE_LIMIT, self.child.wait()).await {
            Ok(Ok(status)) if status.success() => {}
            Ok(ended) => eprintln!("lina-node: a browser host did not end cleanly: {ended:?}"),
            // A host that hangs would keep the account's next run waiting for good.
            Err(_) => {
                eprintln!("lina-node: a browser host did not end in time; it is killed");
                let _ = self.child.kill().await;
            }
        }
    }
}

/// Opens and closes profiles for the browser package's own test (`services/browser`, `npm run test:gate`): one JSON ask
/// a line on stdin, one JSON answer a line on stdout, and `{"saved": <profile>}` when a host that was told to close has
/// ended. Only test builds have it.
#[cfg(feature = "test-tools")]
pub async fn serve_for_test(node: &Path, program: &Path) -> io::Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Ask {
        Open {
            lease: Lease,
            run_dir: PathBuf,
            gate: std::collections::HashMap<String, String>,
        },
        Close(Uuid),
        Closed(Closing),
    }
    let mut hosts = std::collections::HashMap::new();
    let mut asks = BufReader::new(tokio::io::stdin()).lines();
    while let Some(ask) = asks.next_line().await? {
        let answer = match serde_json::from_str(&ask)? {
            Ask::Open {
                lease,
                run_dir,
                gate,
            } => match Host::start(program, node, &lease, &run_dir, gate).await {
                Ok(host) => {
                    let answer = json!({"url": host.address.url, "run": host.address.run, "pid": host.child.id()});
                    hosts.insert(lease.profile, host);
                    answer
                }
                Err(error) => json!({"error": error.to_string()}),
            },
            Ask::Close(profile) => {
                let host = hosts
                    .remove(&profile)
                    .ok_or_else(|| io::Error::other("no host has this profile"))?;
                tokio::spawn(async move {
                    host.close().await;
                    println!("{}", json!({"saved": profile}));
                });
                json!({"closing": profile})
            }
            Ask::Closed(closing) => json!({"closed": closed(node, &closing)?}),
        };
        println!("{answer}");
    }
    Ok(())
}

/// The lock a running host has on its profile.
#[cfg(test)]
pub fn hold_for_test(node: &Path, profile: Uuid) -> File {
    Profile::take(node, profile).unwrap().unwrap().log
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;
    use crate::test_support::TempDir;

    fn lease(profile: Uuid, profile_generation: i64) -> Lease {
        Lease {
            run: Uuid::new_v4(),
            claim_generation: 1,
            profile,
            profile_generation,
            name: "work".into(),
            sites: vec!["https://shop.example".into()],
            expires_at: i64::MAX,
            headed: false,
        }
    }

    #[test]
    fn a_profile_folder_is_private_and_never_leads_out_of_the_nodes_own_folder() {
        let dir = TempDir::new("browser-profile-folder");
        let (node, person) = (dir.path().join("node"), dir.path().join("person"));
        fs::create_dir_all(&node).unwrap();
        fs::create_dir_all(&person).unwrap();
        let ours = Uuid::new_v4();
        let folder = Profile::open(&node, &lease(ours, 1)).unwrap().folder;
        assert_eq!(folder, node.join(PROFILES).join(ours.to_string()));
        assert_eq!(fs::metadata(&folder).unwrap().mode() & 0o777, 0o700);

        let linked = Uuid::new_v4();
        symlink(&person, node.join(PROFILES).join(linked.to_string())).unwrap();
        assert!(Profile::open(&node, &lease(linked, 1)).is_err());
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Profile::open(&node, &lease(ours, 1)).is_err());

        let other = dir.path().join("other");
        fs::create_dir_all(&other).unwrap();
        symlink(&person, other.join(PROFILES)).unwrap();
        assert!(Profile::open(&other, &lease(ours, 1)).is_err());
        assert_eq!(fs::read_dir(&person).unwrap().count(), 0);
    }

    #[test]
    fn a_generation_closes_only_after_its_host_and_never_opens_again() {
        let dir = TempDir::new("browser-profile-closing");
        let id = Uuid::new_v4();
        let closing = |profile_generation| Closing {
            profile: id,
            profile_generation,
        };
        let held = Profile::open(dir.path(), &lease(id, 1)).unwrap();
        assert!(!closed(dir.path(), &closing(1)).unwrap());
        assert!(Profile::open(dir.path(), &lease(id, 2)).is_err());
        held.log.unlock().unwrap();
        assert!(closed(dir.path(), &closing(1)).unwrap());
        assert!(Profile::open(dir.path(), &lease(id, 1)).is_err());
        assert!(Profile::open(dir.path(), &lease(id, 2)).is_ok());
    }
}
