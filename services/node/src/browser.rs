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
use std::time::{Duration, Instant};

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
/// How long after fork a live process with an empty `/proc/<pid>/cmdline` can still be starting.
/// Empty command lines lasted 0.15-0.31 ms in local measurements; 5 s leaves room for slow starts under load.
const JUST_STARTED: Duration = Duration::from_secs(5);
/// Maximum time a scan waits for young empty-`cmdline` processes to finish `exec`, exit, or age out.
const START_WAIT: Duration = Duration::from_millis(100);
const START_POLL: Duration = Duration::from_millis(1);
const PF_EXITING: u64 = 0x0000_0004;
const PF_KTHREAD: u64 = 0x0020_0000;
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
    browsers_in(Path::new("/proc"), folder)
}

fn flag_for(folder: &Path) -> Vec<u8> {
    [b"--user-data-dir=", folder.as_os_str().as_bytes()].concat()
}

fn has_folder(cmdline: &[u8], flag: &[u8]) -> bool {
    cmdline.split(|byte| *byte == 0).any(|arg| arg == flag)
}

fn clock_ticks_per_second() -> u64 {
    // SAFETY: `sysconf(_SC_CLK_TCK)` takes no pointers and has no preconditions.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    u64::try_from(ticks).ok().filter(|&n| n > 0).unwrap_or(100)
}

fn proc_uptime(proc: &Path) -> Option<Duration> {
    let text = fs::read_to_string(proc.join("uptime")).ok()?;
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    Duration::try_from_secs_f64(secs).ok()
}

fn starting_ticks(process: &Path, uid: u32, uptime: Duration, hz: u64) -> Option<u64> {
    let meta = fs::metadata(process).ok()?;
    if meta.uid() != uid {
        return None;
    }
    let stat = fs::read_to_string(process.join("stat")).ok()?;
    let (_, rest) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let &state = fields.first()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    let flags = fields.get(6)?.parse::<u64>().ok()?;
    if flags & (PF_EXITING | PF_KTHREAD) != 0 {
        return None;
    }
    let start_ticks = fields.get(19)?.parse::<u64>().ok()?;
    let nanos = (u128::from(start_ticks % hz) * 1_000_000_000) / u128::from(hz);
    let started = Duration::new(start_ticks / hz, nanos as u32);
    (uptime.saturating_sub(started) <= JUST_STARTED).then_some(start_ticks)
}

fn browsers_in(proc: &Path, folder: &Path) -> Vec<Pid> {
    let flag = flag_for(folder);
    let on_folder = |process: fs::DirEntry| {
        let pid = process.file_name().to_str()?.parse().ok()?;
        let line = fs::read(process.path().join("cmdline")).ok()?;
        has_folder(&line, &flag).then(|| Pid::from_raw(pid))?
    };
    fs::read_dir(proc).map_or_else(
        |_| Vec::new(),
        |all| all.flatten().filter_map(on_folder).collect(),
    )
}

fn in_use(folder: &Path) -> bool {
    in_use_in(Path::new("/proc"), folder, || {})
}

fn in_use_in(proc: &Path, folder: &Path, mut on_scan: impl FnMut()) -> bool {
    let flag = flag_for(folder);
    let uid = rustix::process::geteuid().as_raw();
    let hz = clock_ticks_per_second();
    let mut uptime: Option<Option<Duration>> = None;
    let mut pending = Vec::new();
    let Ok(entries) = fs::read_dir(proc) else {
        return false;
    };
    for process in entries.flatten() {
        if process
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
            .is_none()
        {
            continue;
        }
        let path = process.path();
        let Ok(line) = fs::read(path.join("cmdline")) else {
            continue;
        };
        if line.is_empty() {
            let now = *uptime.get_or_insert_with(|| proc_uptime(proc));
            if let Some(now) = now
                && let Some(start_ticks) = starting_ticks(&path, uid, now, hz)
            {
                pending.push((path, start_ticks));
            }
        } else if has_folder(&line, &flag) {
            return true;
        }
    }
    if pending.is_empty() {
        return false;
    }
    let deadline = Instant::now() + START_WAIT;
    on_scan();
    loop {
        let Some(now) = proc_uptime(proc) else {
            return false;
        };
        let mut next = Vec::new();
        for (path, expected_start) in pending {
            let Ok(line) = fs::read(path.join("cmdline")) else {
                continue;
            };
            if !line.is_empty() {
                if has_folder(&line, &flag) {
                    return true;
                }
            } else if starting_ticks(&path, uid, now, hz) == Some(expected_start) {
                next.push((path, expected_start));
            }
        }
        if next.is_empty() {
            return false;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return true;
        };
        if remaining.is_zero() {
            return true;
        }
        pending = next;
        std::thread::sleep(START_POLL.min(remaining));
    }
}

async fn left(folder: &Path) {
    loop {
        let path = folder.to_owned();
        let busy = tokio::task::spawn_blocking(move || in_use(&path))
            .await
            .unwrap_or(true);
        if !busy {
            break;
        }
        time::sleep(Duration::from_millis(100)).await;
    }
}

impl Profile {
    /// Locks the profile, or says `None` while a host or a browser still has it.
    fn take(node: &Path, profile: Uuid) -> io::Result<Option<Self>> {
        Self::take_in(node, profile, Path::new("/proc"))
    }

    fn take_in(node: &Path, profile: Uuid, proc: &Path) -> io::Result<Option<Self>> {
        Self::take_in_with(node, profile, proc, || {})
    }

    fn take_in_with(
        node: &Path,
        profile: Uuid,
        proc: &Path,
        on_scan: impl FnMut(),
    ) -> io::Result<Option<Self>> {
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
        if in_use_in(proc, &folder, on_scan) {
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
        Self::open_in(node, lease, Path::new("/proc"))
    }

    fn open_in(node: &Path, lease: &Lease, proc: &Path) -> io::Result<Self> {
        Self::open_in_with(node, lease, proc, || {})
    }

    fn open_in_with(
        node: &Path,
        lease: &Lease,
        proc: &Path,
        on_scan: impl FnMut(),
    ) -> io::Result<Self> {
        let profile = Self::take_in_with(node, lease.profile, proc, on_scan)?.ok_or_else(|| {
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
    closed_in(node, closing, Path::new("/proc"))
}

fn closed_in(node: &Path, closing: &Closing, proc: &Path) -> io::Result<bool> {
    closed_in_with(node, closing, proc, || {})
}

fn closed_in_with(
    node: &Path,
    closing: &Closing,
    proc: &Path,
    on_scan: impl FnMut(),
) -> io::Result<bool> {
    let Some(profile) = Profile::take_in_with(node, closing.profile, proc, on_scan)? else {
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
        let node_dir = node.to_owned();
        let opened = lease.clone();
        let profile = tokio::task::spawn_blocking(move || Profile::open(&node_dir, &opened))
            .await
            .map_err(io::Error::other)??;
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
            Ask::Closed(closing) => {
                let node_dir = node.to_owned();
                let is_closed = tokio::task::spawn_blocking(move || closed(&node_dir, &closing))
                    .await
                    .map_err(io::Error::other)??;
                json!({"closed": is_closed})
            }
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

    #[test]
    fn a_profile_stays_busy_while_a_young_starting_process_has_no_command_line_yet() {
        let dir = TempDir::new("browser-profile-starting");
        let proc = dir.path().join("proc");
        let entry = proc.join("4242");
        fs::create_dir_all(&entry).unwrap();
        fs::write(proc.join("uptime"), "1000.00 2000.00\n").unwrap();
        let hz = clock_ticks_per_second();
        fs::write(entry.join("cmdline"), b"").unwrap();
        fs::write(
            entry.join("stat"),
            format!(
                "4242 (chromium) R 1 1 1 0 -1 4194304 5 0 0 0 0 0 0 0 20 0 1 0 {} 57344\n",
                999 * hz
            ),
        )
        .unwrap();

        let id = Uuid::new_v4();
        let folder = dir.path().join(PROFILES).join(id.to_string());
        let closing = |profile_generation| Closing {
            profile: id,
            profile_generation,
        };
        assert!(!closed_in(dir.path(), &closing(1), &proc).unwrap());
        assert!(Profile::open_in(dir.path(), &lease(id, 1), &proc).is_err());
        assert!(browsers_in(&proc, &folder).is_empty());

        fs::write(
            entry.join("cmdline"),
            format!("chromium\0--user-data-dir={}\0", folder.display()),
        )
        .unwrap();
        assert!(!closed_in(dir.path(), &closing(1), &proc).unwrap());
        assert!(Profile::open_in(dir.path(), &lease(id, 1), &proc).is_err());
        assert_eq!(
            browsers_in(&proc, &folder),
            vec![Pid::from_raw(4242).unwrap()]
        );

        fs::remove_dir_all(&entry).unwrap();
        assert!(closed_in(dir.path(), &closing(1), &proc).unwrap());
        assert!(Profile::open_in(dir.path(), &lease(id, 2), &proc).is_ok());
    }

    #[test]
    fn an_old_zombie_or_kernel_thread_with_empty_command_line_does_not_hold_a_profile() {
        let dir = TempDir::new("browser-profile-ignored-empty");
        let proc = dir.path().join("proc");
        fs::create_dir_all(&proc).unwrap();
        fs::write(proc.join("uptime"), "1000.00 2000.00\n").unwrap();
        let hz = clock_ticks_per_second();
        let write_entry = |pid: &str, cmdline: &[u8], stat: String| {
            let entry = proc.join(pid);
            fs::create_dir_all(&entry).unwrap();
            fs::write(entry.join("cmdline"), cmdline).unwrap();
            fs::write(entry.join("stat"), stat).unwrap();
        };

        write_entry(
            "4242",
            b"",
            format!(
                "4242 (cleared) R 1 1 1 0 -1 4194304 5 0 0 0 0 0 0 0 20 0 1 0 {} 0\n",
                100 * hz
            ),
        );
        write_entry(
            "4243",
            b"",
            format!(
                "4243 (gsettings) Z 1 1 1 0 -1 4227084 219 0 0 0 0 0 0 0 20 0 1 0 {} 0\n",
                999 * hz
            ),
        );
        write_entry(
            "4244",
            b"",
            format!(
                "4244 (kworker/0:1) I 2 0 0 0 -1 69238880 0 0 0 0 0 0 0 0 20 0 1 0 {} 0\n",
                999 * hz
            ),
        );
        write_entry(
            "4245",
            b"",
            format!(
                "4245 (sh (1)) R 1 1 1 0 -1 4194308 5 0 0 0 0 0 0 0 20 0 1 0 {} 0\n",
                999 * hz
            ),
        );
        let person = dir.path().join("person");
        write_entry(
            "4246",
            format!("chromium\0--user-data-dir={}\0", person.display()).as_bytes(),
            format!(
                "4246 (chromium) S 1 1 1 0 -1 4194304 5 0 0 0 0 0 0 0 20 0 1 0 {} 0\n",
                999 * hz
            ),
        );

        let id = Uuid::new_v4();
        let closing = |profile_generation| Closing {
            profile: id,
            profile_generation,
        };
        assert!(closed_in(dir.path(), &closing(1), &proc).unwrap());
        assert!(Profile::open_in(dir.path(), &lease(id, 2), &proc).is_ok());
    }

    #[test]
    fn a_starting_process_that_becomes_another_program_does_not_hold_a_profile() {
        let dir = TempDir::new("browser-profile-other-exec");
        let proc = dir.path().join("proc");
        let entry = proc.join("4242");
        fs::create_dir_all(&entry).unwrap();
        fs::write(proc.join("uptime"), "1000.00 2000.00\n").unwrap();
        let hz = clock_ticks_per_second();
        fs::write(entry.join("cmdline"), b"").unwrap();
        fs::write(
            entry.join("stat"),
            format!(
                "4242 (sh) R 1 1 1 0 -1 4194304 5 0 0 0 0 0 0 0 20 0 1 0 {} 57344\n",
                999 * hz
            ),
        )
        .unwrap();

        let id = Uuid::new_v4();
        let closing = Closing {
            profile: id,
            profile_generation: 1,
        };
        assert!(
            Profile::open_in_with(dir.path(), &lease(id, 1), &proc, || {
                fs::write(entry.join("cmdline"), b"/bin/true\0").unwrap();
            })
            .is_ok()
        );
        fs::write(entry.join("cmdline"), b"").unwrap();
        assert!(
            closed_in_with(dir.path(), &closing, &proc, || {
                fs::write(entry.join("cmdline"), b"/bin/true\0").unwrap();
            })
            .unwrap()
        );
    }

    #[test]
    fn a_starting_process_that_becomes_a_browser_on_this_folder_holds_the_profile() {
        let dir = TempDir::new("browser-profile-becomes-ours");
        let proc = dir.path().join("proc");
        let entry = proc.join("4242");
        fs::create_dir_all(&entry).unwrap();
        fs::write(proc.join("uptime"), "1000.00 2000.00\n").unwrap();
        let hz = clock_ticks_per_second();
        fs::write(entry.join("cmdline"), b"").unwrap();
        fs::write(
            entry.join("stat"),
            format!(
                "4242 (chromium) R 1 1 1 0 -1 4194304 5 0 0 0 0 0 0 0 20 0 1 0 {} 57344\n",
                999 * hz
            ),
        )
        .unwrap();

        let id = Uuid::new_v4();
        let folder = dir.path().join(PROFILES).join(id.to_string());
        let cmdline = format!("chromium\0--user-data-dir={}\0", folder.display());
        let closing = Closing {
            profile: id,
            profile_generation: 1,
        };
        assert!(
            Profile::open_in_with(dir.path(), &lease(id, 1), &proc, || {
                fs::write(entry.join("cmdline"), &cmdline).unwrap();
            })
            .is_err()
        );
        fs::write(entry.join("cmdline"), b"").unwrap();
        assert!(
            !closed_in_with(dir.path(), &closing, &proc, || {
                fs::write(entry.join("cmdline"), &cmdline).unwrap();
            })
            .unwrap()
        );
        assert_eq!(
            browsers_in(&proc, &folder),
            vec![Pid::from_raw(4242).unwrap()]
        );
    }
}
