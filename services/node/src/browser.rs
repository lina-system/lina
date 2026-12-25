//! The browser host of a signed-in run (lina#168, `services/browser/src/main.ts --leased`). This node turns a lease
//! into a profile folder of its own, and nobody else learns that folder: the run gets the address of the host's API.
//!
//! A host keeps its profile's log locked for as long as it lives, also past this node's own restart, so a free lock
//! and no Chromium on the folder mean that the browser is gone and its storage is saved. The host is asked to end by
//! closing its stdin, because only a clean exit writes the last cookies.

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Write as _};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use lina_core::goals::contract::browser::{Closing, Lease};
use lina_core::wire::frame::Browser;
use rustix::process::{Pid, Signal};
use serde_json::json;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;
use tokio::time;
use url::Url;
use uuid::Uuid;

use crate::drive::kill_group;

/// Under the node's folder and outside `tasks`, so no sweep of a run or a task reaches a profile.
const PROFILES: &str = "browser-profiles";
const START_LIMIT: Duration = Duration::from_secs(60);
/// How long a host may take to save and end.
pub const SAVE_LIMIT: Duration = Duration::from_secs(60);
/// How long a Chromium may take to end once its host is killed.
const LEAVE_LIMIT: Duration = Duration::from_secs(10);
/// What the host reads of this node's own environment. No display is among them: a window goes to one of the host's own.
const PASSED: [&str; 4] = ["PATH", "HOME", "LANG", "PLAYWRIGHT_BROWSERS_PATH"];

pub struct Host {
    child: Child,
    folder: PathBuf,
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
    // The error goes to the run's log and to the core, which never learn the path.
    eprintln!(
        "lina-node: {} is not a private folder of this node",
        dir.display()
    );
    Err(io::Error::other(
        "a folder for browser profiles is not private to this node",
    ))
}

/// The Chromiums that have this folder, by their command line. Chromium's own `SingletonLock` would not do: a crash
/// leaves it behind, and its pid can then belong to another browser, such as the person's. `/proc` is there on Linux,
/// the only system where a node keeps profiles.
fn browsers(folder: &Path) -> Vec<Pid> {
    let flag = [b"--user-data-dir=", folder.as_os_str().as_bytes()].concat();
    let on_folder = |process: fs::DirEntry| {
        let pid = process.file_name().to_str()?.parse().ok()?;
        let line = fs::read(process.path().join("cmdline")).ok()?;
        line.split(|byte| *byte == 0)
            .any(|arg| arg == flag)
            .then(|| Pid::from_raw(pid))?
    };
    fs::read_dir("/proc").map_or_else(
        |_| Vec::new(),
        |all| all.flatten().filter_map(on_folder).collect(),
    )
}

async fn left(folder: &Path) {
    while !browsers(folder).is_empty() {
        time::sleep(Duration::from_millis(100)).await;
    }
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
        if !browsers(&folder).is_empty() {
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
    // A late ask for an earlier generation opens none of the later ones again.
    let generation = profile.closed_generation()?.max(closing.profile_generation);
    // Written aside: a crash halfway would leave a file that no later open or close could read.
    let part = profile.closed.with_extension("part");
    let mut file = File::create(&part)?;
    file.write_all(generation.to_string().as_bytes())?;
    file.sync_all()?;
    fs::rename(&part, &profile.closed)?;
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
            folder: profile.folder,
            stdin,
            address,
            port,
            pages: Some(pages),
        })
    }

    /// Ends the browser and waits until its storage is saved, at most `limit`.
    pub async fn close(mut self, limit: Duration) {
        drop(self.stdin);
        match time::timeout(limit, self.child.wait()).await {
            Ok(Ok(status)) if status.success() => {}
            Ok(ended) => eprintln!("lina-node: a browser host did not end cleanly: {ended:?}"),
            // A host that hangs would keep the account's next run waiting for good.
            Err(_) => {
                eprintln!("lina-node: a browser host did not end in time; it is killed");
                let _ = self.child.kill().await;
                // Chromium leads a process group of its own. Without its host it ends by itself, unless it hangs too.
                if time::timeout(LEAVE_LIMIT, left(&self.folder))
                    .await
                    .is_err()
                {
                    for pid in browsers(&self.folder) {
                        kill_group(Some(pid), Signal::KILL);
                    }
                    let _ = time::timeout(LEAVE_LIMIT, left(&self.folder)).await;
                }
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
        Close {
            profile: Uuid,
            limit: Duration,
        },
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
            Ask::Close { profile, limit } => {
                let host = hosts
                    .remove(&profile)
                    .ok_or_else(|| io::Error::other("no host has this profile"))?;
                tokio::spawn(async move {
                    host.close(limit).await;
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
        // As private as a real one, so only the link gives it away.
        fs::set_permissions(&person, fs::Permissions::from_mode(0o700)).unwrap();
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

    #[test]
    fn a_closed_generation_never_goes_back_and_is_replaced_whole() {
        let dir = TempDir::new("browser-profile-closed");
        let id = Uuid::new_v4();
        let close = |profile_generation| {
            closed(
                dir.path(),
                &Closing {
                    profile: id,
                    profile_generation,
                },
            )
            .unwrap()
        };
        assert!(close(2));
        // Another name for the file as it is now shows whether it is written over or replaced.
        let before = dir.path().join("before");
        fs::hard_link(
            dir.path().join(PROFILES).join(format!("{id}.closed")),
            &before,
        )
        .unwrap();
        assert!(close(3));
        assert_eq!(fs::read_to_string(&before).unwrap(), "2");
        assert!(close(1), "a late ask gets its answer");
        assert!(Profile::open(dir.path(), &lease(id, 3)).is_err());
        assert!(Profile::open(dir.path(), &lease(id, 4)).is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_browser_on_this_very_folder_keeps_the_profile() {
        use std::io::BufRead as _;

        let dir = TempDir::new("browser-profile-other");
        let id = Uuid::new_v4();
        let folder = dir.path().join(PROFILES).join(id.to_string());
        let browser = |on: &Path| {
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", "printf 'ready\\n'; read end", "chromium"])
                .arg(format!("--user-data-dir={}", on.display()))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            // Wait until execve finishes so /proc/<pid>/cmdline holds the arguments before closed() scans it.
            let mut line = String::new();
            std::io::BufReader::new(child.stdout.take().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line, "ready\n");
            child
        };
        let close = |profile_generation| {
            closed(
                dir.path(),
                &Closing {
                    profile: id,
                    profile_generation,
                },
            )
            .unwrap()
        };
        let mut persons = browser(&dir.path().join("person"));
        assert!(close(1), "another browser has nothing to do with it");
        let mut ours = browser(&folder);
        assert!(!close(2));
        drop(ours.stdin.take());
        ours.wait().unwrap();
        assert!(close(2));
        drop(persons.stdin.take());
        persons.wait().unwrap();
    }
}
