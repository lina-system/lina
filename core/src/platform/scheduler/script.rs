use std::ffi::CString;
use std::fs::{self, File};
use std::os::fd::AsFd;
#[cfg(not(target_os = "macos"))]
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::fs::{Mode, OFlags, open, openat};
use rustix::io::Errno;
use rustix::process::{Pid, WaitId, WaitIdOptions, waitid};
use serde::Deserialize;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{ChildStderr, ChildStdout, Command};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::time::{self, Instant};
use uuid::Uuid;

use crate::store::{Store, StoreError};

#[cfg(target_os = "macos")]
mod macos;

const FOLDER: &str = "routine-checks";
const NAME_MAX: usize = 255;
const OUTPUT_LIMIT: usize = 64 * 1024;
pub(crate) const TIMEOUT: Duration = Duration::from_secs(60);
const DRAIN: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(250);

const NOT_RUN: &str = "the check file is missing or cannot run";
const TIMED_OUT: &str = "the check ran out of time";
pub(crate) const OUTPUT_OVER: &str = "the check wrote more than 64 KiB";
pub(crate) const EXIT_FAILED: &str = "the check ended with a failure";

pub(crate) fn valid(name: &str) -> bool {
    name.len() <= NAME_MAX
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Wake,
    Skip,
}

/// What a check runs for: its supervisor's flag, and the one variable the script sees.
#[derive(Clone, Copy)]
enum For {
    Routine(Uuid),
    Duty(Uuid),
}

impl For {
    fn parts(self) -> (&'static str, &'static str, Uuid) {
        match self {
            Self::Routine(id) => ("--routine-check", "LINA_ROUTINE_ID", id),
            Self::Duty(id) => ("--duty-check", "LINA_DUTY_ID", id),
        }
    }
}

pub(super) async fn supervise(
    program: &Path,
    home: &Path,
    name: &str,
    routine: Uuid,
    remaining: Duration,
) -> Decision {
    match supervisor(program, home, name, For::Routine(routine), remaining).await {
        Some(output) if output.status.success() => Decision::Skip,
        _ => Decision::Wake,
    }
}

/// The output of a duty's check that ended cleanly, or why there is none.
pub(crate) async fn duty_output(
    program: &Path,
    home: &Path,
    name: &str,
    duty: Uuid,
) -> Result<Vec<u8>, String> {
    match supervisor(program, home, name, For::Duty(duty), TIMEOUT).await {
        Some(output) if output.status.success() => Ok(output.stdout),
        Some(output) if !output.stdout.is_empty() => {
            Err(String::from_utf8_lossy(&output.stdout).into_owned())
        }
        _ => Err(NOT_RUN.to_owned()),
    }
}

// The supervisor owns the group. Its pipe closes even if the core is killed without unwinding.
async fn supervisor(
    program: &Path,
    home: &Path,
    name: &str,
    caller: For,
    remaining: Duration,
) -> Option<Output> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    let (flag, _, id) = caller.parts();
    let mut cmd = Command::new(program);
    cmd.current_dir(home)
        .args([
            flag,
            name,
            &id.to_string(),
            &(now + remaining).as_micros().to_string(),
        ])
        .env_clear()
        .env("TOKIO_WORKER_THREADS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut supervisor = cmd.spawn().ok()?;
    // Waiting closes stdin unless the caller holds it separately.
    let _parent = supervisor.stdin.take();
    supervisor.wait_with_output().await.ok()
}

/// Runs `work` until it ends, or answers `None` once `held` finds no row for the claim `id`.
pub(crate) async fn while_held<T>(
    work: impl Future<Output = T>,
    store: &Store,
    held: &str,
    id: Uuid,
) -> Result<Option<T>, StoreError> {
    let lost = async {
        loop {
            time::sleep(POLL).await;
            let row = store.shared(async |tx| Ok(tx.query_opt(held, &[&id]).await?));
            if row.await?.is_none() {
                return Ok(None);
            }
        }
    };
    tokio::select! {
        done = work => Ok(Some(done)),
        lost = lost => lost,
    }
}

pub async fn supervised_check(name: &str, routine: Uuid, deadline_us: u64) -> Decision {
    decision(supervised(name, For::Routine(routine), deadline_us).await)
}

/// The supervisor's side of [`duty_output`].
pub async fn supervised_duty_check(
    name: &str,
    duty: Uuid,
    deadline_us: u64,
) -> Result<Vec<u8>, &'static str> {
    supervised(name, For::Duty(duty), deadline_us).await
}

async fn supervised(name: &str, caller: For, deadline_us: u64) -> Result<Vec<u8>, &'static str> {
    let deadline = UNIX_EPOCH + Duration::from_micros(deadline_us);
    let left = deadline
        .duration_since(SystemTime::now())
        .map_err(|_| TIMED_OUT)?;
    let parent = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .and_then(tokio::net::unix::pipe::Receiver::from_owned_fd)
        .map_err(|_| NOT_RUN)?;
    tokio::select! {
        biased;
        _ = parent.readable() => Err(NOT_RUN),
        output = output(Path::new("."), name, caller, left) => output,
    }
}

fn decision(output: Result<Vec<u8>, &'static str>) -> Decision {
    match output {
        Ok(stdout) if skips(&stdout) => Decision::Skip,
        _ => Decision::Wake,
    }
}

/// Runs one approved file and answers what it wrote, when it ended cleanly in time and within the output limit.
async fn output(
    home: &Path,
    name: &str,
    caller: For,
    remaining: Duration,
) -> Result<Vec<u8>, &'static str> {
    if remaining.is_zero() {
        return Err(TIMED_OUT);
    }
    let deadline = Instant::now() + remaining.min(TIMEOUT);
    let mut cmd = approved(home, name, caller).ok_or(NOT_RUN)?;
    let mut exits = signal(SignalKind::child()).map_err(|_| NOT_RUN)?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| NOT_RUN)?;
    let group = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(Pid::from_raw)
        .ok_or(NOT_RUN)?;
    let tree = Tree(group);
    let mut pipes = Pipes {
        out: child.stdout.take(),
        err: child.stderr.take(),
        stdout: Vec::new(),
        left: OUTPUT_LIMIT,
    };

    let exited = time::timeout_at(deadline, watch(&mut pipes, group, &mut exits)).await;
    drop(tree);
    let status = child.wait().await;
    exited.map_err(|_| TIMED_OUT)?.map_err(|Over| OUTPUT_OVER)?;
    if !status.is_ok_and(|s| s.success()) {
        return Err(EXIT_FAILED);
    }
    let drained = time::timeout_at(deadline.min(Instant::now() + DRAIN), async {
        while pipes.chunk().await? {}
        Ok::<(), Over>(())
    })
    .await;
    drained
        .map_err(|_| TIMED_OUT)?
        .map_err(|Over| OUTPUT_OVER)?;
    Ok(pipes.stdout)
}

fn approved(home: &Path, name: &str, caller: For) -> Option<Command> {
    if !valid(name) {
        return None;
    }
    let home = fs::canonicalize(home).ok()?;
    let root = home.join(FOLDER);
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let dir = open(&root, flags | OFlags::DIRECTORY, Mode::empty()).ok()?;
    let target = fs::canonicalize(root.join(name)).ok()?;
    let relative = target.strip_prefix(&root).ok()?;
    let mut parent = None;
    for component in relative.parent()? {
        parent = Some(
            openat(
                parent.as_ref().unwrap_or(&dir),
                component,
                flags | OFlags::DIRECTORY,
                Mode::empty(),
            )
            .ok()?,
        );
    }
    let parent = parent.as_ref().unwrap_or(&dir);
    let leaf = relative.file_name()?;
    let file = File::from(openat(parent, leaf, flags, Mode::empty()).ok()?);
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut cmd = Command::new(&target);
    cmd.env_clear();
    #[cfg(target_os = "macos")]
    let program = macos::Executable::pin(&home, parent, leaf, &file)?;
    #[cfg(not(target_os = "macos"))]
    let program = CString::new(format!("/dev/fd/{}", file.as_raw_fd())).ok()?;
    let (_, variable, id) = caller.parts();
    let metadata = CString::new(format!("{variable}={id}")).ok()?;
    // SAFETY: only async-signal-safe calls after fork. execve never retries a malformed file
    // with /bin/sh. A shebang interpreter must still be able to open the approved descriptor.
    unsafe {
        cmd.pre_exec(move || {
            rustix::process::fchdir(&dir)?;
            #[cfg(not(target_os = "macos"))]
            rustix::io::fcntl_setfd(&file, rustix::io::FdFlags::empty())?;
            let args = [program.as_ptr(), std::ptr::null()];
            let env = [metadata.as_ptr(), std::ptr::null()];
            libc::execve(program.as_ptr(), args.as_ptr(), env.as_ptr());
            Err(std::io::Error::last_os_error())
        });
    }
    Some(cmd)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verdict {
    #[serde(rename = "wakeAgent")]
    wake_agent: bool,
}

/// The last non-empty line, when it opens a JSON object: the only line of a check that is read.
pub(crate) fn last_object(stdout: &[u8]) -> Option<&str> {
    std::str::from_utf8(stdout)
        .ok()?
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .filter(|line| line.trim_start().starts_with('{'))
}

fn skips(stdout: &[u8]) -> bool {
    last_object(stdout)
        .is_some_and(|line| serde_json::from_str::<Verdict>(line).is_ok_and(|v| !v.wake_agent))
}

struct Tree(Pid);

impl Drop for Tree {
    fn drop(&mut self) {
        crate::process::kill_trees(&[self.0]);
    }
}

struct Over;

struct Pipes {
    out: Option<ChildStdout>,
    err: Option<ChildStderr>,
    stdout: Vec<u8>,
    left: usize,
}

impl Pipes {
    async fn chunk(&mut self) -> Result<bool, Over> {
        if self.out.is_none() && self.err.is_none() {
            return Ok(false);
        }
        let (mut a, mut b) = ([0u8; 8192], [0u8; 8192]);
        let (n, from_out) = tokio::select! {
            n = read_some(&mut self.out, &mut a) => (n, true),
            n = read_some(&mut self.err, &mut b) => (n, false),
        };
        let n = n.map_err(|_| Over)?;
        self.left = self.left.checked_sub(n).ok_or(Over)?;
        if from_out {
            self.stdout.extend_from_slice(&a[..n]);
        }
        Ok(true)
    }
}

async fn read_some<R: AsyncRead + Unpin>(
    pipe: &mut Option<R>,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    let Some(reader) = pipe else {
        return std::future::pending().await;
    };
    let n = reader.read(buf).await?;
    if n == 0 {
        *pipe = None;
    }
    Ok(n)
}

async fn watch(pipes: &mut Pipes, leader: Pid, exits: &mut Signal) -> Result<(), Over> {
    let exit = exited_unreaped(leader, exits);
    tokio::pin!(exit);
    loop {
        tokio::select! {
            () = &mut exit => return Ok(()),
            more = pipes.chunk() => {
                if !more? {
                    exit.await;
                    return Ok(());
                }
            }
        }
    }
}

/// Waits until `pid` exits without reaping it (`WNOWAIT`), keeping its id pinned until the group is killed.
async fn exited_unreaped(pid: Pid, exits: &mut Signal) {
    let flags = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    loop {
        match waitid(WaitId::Pid(pid), flags) {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(Errno::INTR) => continue,
            Err(_) => return,
        }
        if exits.recv().await.is_none() {
            return std::future::pending().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::time::Instant;

    use rustix::process::test_kill_process;

    use super::*;

    const SKIP: &str = r#"echo '{"wakeAgent": false}'"#;

    async fn run(home: &Path, name: &str, routine: Uuid, remaining: Duration) -> Decision {
        decision(output(home, name, For::Routine(routine), remaining).await)
    }

    struct Home(PathBuf);

    impl Home {
        fn new() -> Self {
            let home = std::env::temp_dir().join(format!("lina-routine-check-{}", Uuid::new_v4()));
            fs::create_dir_all(home.join(FOLDER)).unwrap();
            Self(home)
        }

        fn script(&self, name: &str, body: &str) {
            let path = self.0.join(FOLDER).join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        async fn run(&self, name: &str) -> bool {
            run(&self.0, name, Uuid::new_v4(), Duration::from_secs(30)).await == Decision::Skip
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    async fn gone(pid_file: &Path) -> bool {
        let pid: i32 = fs::read_to_string(pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let pid = Pid::from_raw(pid).unwrap();
        for _ in 0..100 {
            if test_kill_process(pid) == Err(Errno::SRCH) {
                return true;
            }
            time::sleep(Duration::from_millis(50)).await;
        }
        false
    }

    #[test]
    fn a_name_is_one_plain_filename() {
        for good in ["a", "check.sh", "A_b-c.1", &"a".repeat(255)] {
            assert!(valid(good), "{good}");
        }
        for bad in [
            "",
            ".hidden",
            "-x",
            "_x",
            "../x",
            "a/b",
            "a b",
            "a;b",
            "é",
            "a\n",
            &"a".repeat(256),
        ] {
            assert!(!valid(bad), "{bad:?}");
        }
    }

    #[tokio::test]
    async fn only_a_clean_exit_with_the_skip_line_last_skips() {
        let home = Home::new();
        home.script(
            "skip",
            &format!("echo chatter\n{SKIP}\necho >&2 noise\necho"),
        );
        home.script("wake", r#"echo '{"wakeAgent": true}'"#);
        home.script("extra", r#"echo '{"wakeAgent": false, "why": "x"}'"#);
        home.script("early", &format!("{SKIP}\necho later"));
        home.script("failed", &format!("{SKIP}\nexit 1"));
        home.script("array", "echo '[false]'");
        home.script("silent", "exit 0");
        home.script("text", "echo skip");
        home.script("stderr", r#"echo >&2 '{"wakeAgent": false}'"#);
        assert!(home.run("skip").await);
        for name in [
            "wake", "extra", "early", "failed", "array", "silent", "text", "stderr", "missing",
        ] {
            assert!(!home.run(name).await, "{name}");
        }
    }

    #[tokio::test]
    async fn output_over_the_shared_budget_wakes_the_agent() {
        let home = Home::new();
        let half = "head -c 40000 /dev/zero | tr '\\0' x";
        home.script("both", &format!("{half}\necho\n{half} >&2\n{SKIP}"));
        home.script("fits", &format!("{half}\necho\n{SKIP}"));
        assert!(!home.run("both").await);
        assert!(home.run("fits").await);
    }

    #[tokio::test]
    async fn the_script_sees_only_its_routine() {
        let home = Home::new();
        let id = Uuid::new_v4();
        home.script(
            "env",
            &format!(r#"[ "$LINA_ROUTINE_ID" = {id} ] && [ -z "${{HOME+x}}" ] && [ -z "${{USER+x}}" ] && {SKIP}"#),
        );
        assert_eq!(
            run(&home.0, "env", id, Duration::from_secs(30)).await,
            Decision::Skip
        );
        assert_eq!(
            run(&home.0, "env", Uuid::new_v4(), Duration::from_secs(30)).await,
            Decision::Wake
        );
    }

    #[tokio::test]
    async fn a_duty_check_answers_its_output_or_why_there_is_none() {
        let home = Home::new();
        let duty = Uuid::new_v4();
        home.script("clean", r#"echo "$LINA_DUTY_ID ${LINA_ROUTINE_ID-none}""#);
        home.script("failed", "echo half; exit 3");
        home.script("slow", "exec sleep 60");
        home.script("over", "head -c 70000 /dev/zero");
        let ran = async |name: &str, millis| {
            output(
                &home.0,
                name,
                For::Duty(duty),
                Duration::from_millis(millis),
            )
            .await
        };
        assert_eq!(
            ran("clean", 30_000).await,
            Ok(format!("{duty} none\n").into_bytes())
        );
        for (name, millis, why) in [
            ("failed", 30_000, EXIT_FAILED),
            ("slow", 500, TIMED_OUT),
            ("over", 30_000, OUTPUT_OVER),
            ("missing", 30_000, NOT_RUN),
        ] {
            assert_eq!(ran(name, millis).await, Err(why), "{name}");
        }
    }

    #[tokio::test]
    async fn a_file_the_kernel_cannot_run_is_not_handed_to_a_shell() {
        let home = Home::new();
        let path = home.0.join(FOLDER).join("bare");
        fs::write(&path, format!("{SKIP}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!home.run("bare").await);
    }

    #[tokio::test]
    async fn read_only_checks_keep_the_approved_working_directory() {
        let home = Home::new();
        let folder = home.0.join(FOLDER);
        let outside = Home::new();
        let marker = outside.0.join("ran");
        outside.script("other", &format!("touch '{}'\n{SKIP}", marker.display()));
        std::os::unix::fs::symlink(outside.0.join(FOLDER).join("other"), folder.join("escape"))
            .unwrap();
        home.script("check", &format!("test -f ./check && {SKIP}"));
        fs::set_permissions(folder.join("check"), fs::Permissions::from_mode(0o555)).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o555)).unwrap();
        let skip = home.run("check").await;
        let escape = home.run("escape").await;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!escape && !marker.exists());
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 2);
        assert!(skip);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_failed_link_wakes_without_running_either_file() {
        let home = Home::new();
        let outside = Home::new();
        let marker = outside.0.join("ran");
        let body = format!("touch '{}'\n{SKIP}", marker.display());
        home.script("check", &body);
        outside.script("other", &body);
        let folder = home.0.join(FOLDER);
        std::os::unix::fs::symlink(outside.0.join(FOLDER).join("other"), folder.join("escape"))
            .unwrap();
        fs::set_permissions(&home.0, fs::Permissions::from_mode(0o555)).unwrap();
        let skip = home.run("check").await;
        let escape = home.run("escape").await;
        fs::set_permissions(&home.0, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!skip && !escape && !marker.exists());
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
        assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_replacement_before_pinning_is_refused_and_its_link_removed() {
        let home = Home::new();
        let folder = home.0.join(FOLDER);
        let dir = File::open(&folder).unwrap().into();
        home.script("check", "exit 1");
        let opened = File::open(folder.join("check")).unwrap();
        fs::remove_file(folder.join("check")).unwrap();
        home.script("check", SKIP);
        assert!(macos::Executable::pin(&home.0, &dir, "check".as_ref(), &opened).is_none());
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
        assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn the_approved_executable_survives_a_name_change_only_for_this_launch() {
        let home = Home::new();
        let folder = home.0.join(FOLDER);
        home.script("check", "echo original");
        let mut command = approved(&home.0, "check", For::Routine(Uuid::new_v4())).unwrap();
        fs::remove_file(folder.join("check")).unwrap();
        home.script("check", SKIP);
        let output = command.output().await.unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"original\n");
        drop(command);
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
        assert!(home.run("check").await);
        fs::set_permissions(folder.join("check"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(!home.run("check").await);
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 1);
        assert_eq!(fs::read_dir(folder).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn nothing_outside_the_approved_folder_runs() {
        let home = Home::new();
        let outside = Home::new();
        outside.script("away", SKIP);
        home.script("inside", SKIP);
        let folder = home.0.join(FOLDER);
        std::os::unix::fs::symlink(outside.0.join(FOLDER).join("away"), folder.join("escape"))
            .unwrap();
        std::os::unix::fs::symlink(folder.join("inside"), folder.join("alias")).unwrap();
        assert!(home.run("inside").await);
        assert!(home.run("alias").await);
        assert!(!home.run("escape").await);

        let linked = Home::new();
        fs::remove_dir(linked.0.join(FOLDER)).unwrap();
        std::os::unix::fs::symlink(outside.0.join(FOLDER), linked.0.join(FOLDER)).unwrap();
        assert!(!linked.run("away").await);
    }

    #[tokio::test]
    async fn a_background_child_holding_the_pipe_is_killed_and_the_skip_stands() {
        let home = Home::new();
        let pid_file = home.0.join("pid");
        home.script(
            "background",
            &format!("sleep 60 &\necho $! > {}\n{SKIP}", pid_file.display()),
        );
        let started = Instant::now();
        assert!(home.run("background").await);
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 2);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(gone(&pid_file).await);
    }

    #[tokio::test]
    async fn a_script_past_the_claim_is_killed_with_its_children() {
        let home = Home::new();
        let pid_file = home.0.join("pid");
        home.script(
            "slow",
            &format!("sleep 60 &\necho $! > {}\nwait\n{SKIP}", pid_file.display()),
        );
        let started = Instant::now();
        assert_eq!(
            run(&home.0, "slow", Uuid::new_v4(), Duration::from_millis(500)).await,
            Decision::Wake
        );
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 2);
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(gone(&pid_file).await);
        assert_eq!(
            run(&home.0, "slow", Uuid::new_v4(), Duration::ZERO).await,
            Decision::Wake
        );
    }

    #[tokio::test]
    async fn dropping_the_future_kills_the_script_and_its_children() {
        let home = Home::new();
        let pid_file = home.0.join("pid");
        home.script(
            "held",
            &format!("sleep 60 &\necho $! > {}\nwait\n{SKIP}", pid_file.display()),
        );
        let ended = time::timeout(
            Duration::from_millis(500),
            run(&home.0, "held", Uuid::new_v4(), Duration::from_secs(30)),
        )
        .await;
        assert!(ended.is_err());
        assert_eq!(fs::read_dir(&home.0).unwrap().count(), 2);
        assert!(gone(&pid_file).await);
    }
}
