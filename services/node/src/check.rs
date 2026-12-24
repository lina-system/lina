//! Read the evidence on the node. Only the summary and fixed error messages leave it.

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_core::goals::contract::check::{
    Condition, Observation, Reading, Request, Submission, fingerprint, get_public, parse_condition,
    summarize,
};
use lina_core::wire::pump::WORKER_PATH;
use rustix::fs::{Access, AtFlags, Mode, OFlags, accessat, open, openat};
use rustix::io::Errno;
use rustix::process::{WaitId, WaitIdOptions, waitid};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::{self, Instant, timeout};

use crate::drive::{Group, child_group};
use crate::folder::{Folder, note};
use crate::outbox::{self, Check, Phase};
use crate::owner::Owner;
use crate::protocol::Core;
use crate::runtimes::{self, Runtimes};
use crate::slot::{self, ContainerConfig, SlotContainer, SlotError, SlotMount, SlotSpec};
use crate::{PAUSE, seal};

#[cfg(any(target_os = "macos", test))]
mod loopback;
#[cfg(target_os = "linux")]
mod network;

const READ_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

const OUTPUT_LIMIT: usize = 64 * 1024;
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
const COMMAND_LIMIT: Duration = Duration::from_secs(120);
#[cfg(target_os = "linux")]
const UNSEALED: &str = "the node could not seal the command off from the rest of the machine";

/// Where a command check may read and run programs on Linux, besides its work and temp folders.
#[cfg(target_os = "linux")]
const READABLE: [&str; 17] = [
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib32",
    "/lib64",
    "/libx32",
    "/etc",
    "/opt",
    "/nix",
    "/sys",
    "/dev/zero",
    "/dev/random",
    "/dev/urandom",
    "/proc/cpuinfo",
    "/proc/meminfo",
    "/proc/stat",
];
#[cfg(target_os = "linux")]
const DEVICES: [&str; 5] = [
    "/dev/null",
    "/dev/full",
    "/dev/tty",
    "/dev/ptmx",
    "/dev/pts",
];

#[derive(Clone)]
pub struct ContainerTarget {
    pub node_root: PathBuf,
    pub config: ContainerConfig,
    pub owner: Owner,
    pub volume: Option<String>,
    pub reservation: Option<lina_core::goals::contract::sizing::capacity::Reservation>,
}

#[derive(Clone)]
pub enum Target {
    Host,
    Container(Box<ContainerTarget>),
    ContainerUnavailable,
}

pub(crate) const CHECK_OWNER_MIN_TTL_SECS: i64 = 180;

pub async fn finish(
    core: &Core,
    run: uuid::Uuid,
    folder: &Folder,
    mut check: Check,
    file: Option<&Path>,
    target: &Target,
) -> std::io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let deadline = Duration::from_secs(check.request.deadline.try_into().unwrap_or_default());
    let Some(left) = deadline.checked_sub(now) else {
        return outbox::clear(file);
    };
    let until = Instant::now() + left.min(Duration::from_secs(150));
    if let Ok(Some(Condition::All(items))) = parse_condition(&check.request.spec)
        && fingerprint(&check.request.spec) == check.request.fingerprint
    {
        return finish_all(core, run, folder, check, file, target, (&items, until)).await;
    }
    let observation = match &check.phase {
        Phase::Observed(reading) => reading.clone(),
        Phase::ObservedAll(_) => return outbox::clear(file),
        Phase::Started => Reading::Unavailable {
            reason: "check outcome unknown after worker interruption".into(),
        },
        Phase::Ready => {
            check.advance(file, Phase::Started)?;
            let Some(reading) = collect(folder, &check.request, until, target).await else {
                return outbox::clear(file);
            };
            check.advance(file, Phase::Observed(reading.clone()))?;
            reading
        }
    };
    let request = check.request;
    let result = Submission {
        check_id: request.check_id,
        fingerprint: request.fingerprint,
        head: request.head,
        index: None,
        observation,
    };
    while let Ok(Err(error)) = time::timeout_at(until, core.submit_check(run, &result)).await {
        note(&folder.log, &error);
        if !error.away() && file.is_none() {
            break;
        }
        time::sleep_until((Instant::now() + PAUSE).min(until)).await;
    }
    outbox::clear(file)
}

async fn finish_all(
    core: &Core,
    run: uuid::Uuid,
    folder: &Folder,
    mut check: Check,
    file: Option<&Path>,
    target: &Target,
    (items, until): (&[Condition], Instant),
) -> std::io::Result<()> {
    let mut readings = match &check.phase {
        Phase::Ready => vec![None; items.len()],
        Phase::ObservedAll(saved) if saved.len() == items.len() => saved.clone(),
        Phase::ObservedAll(_) | Phase::Started | Phase::Observed(_) => return outbox::clear(file),
    };
    let expected_head = check.request.head.clone();
    let same_head = || {
        expected_head
            .as_ref()
            .is_none_or(|head| seal::sha(&folder.work.join(".git"), "HEAD").as_ref() == Some(head))
    };
    let kept = runtimes::private(folder);
    let installed = Runtimes::installed(&kept);
    for (index, item) in items.iter().enumerate() {
        let reading = match &readings[index] {
            Some(saved) => saved.clone(),
            None => {
                let observed = if !same_head() {
                    Reading::Unavailable {
                        reason: "the checkout changed during the check".into(),
                    }
                } else {
                    match time::timeout_at(
                        until,
                        observe(&folder.work, &kept, &installed, item, target),
                    )
                    .await
                    {
                        Ok((reading, failure)) if same_head() => {
                            reading.with_network_failure(failure)
                        }
                        Ok(_) => Reading::Unavailable {
                            reason: "the checkout changed during the check".into(),
                        },
                        Err(_) => return outbox::clear(file),
                    }
                };
                readings[index] = Some(observed.clone());
                check.advance(file, Phase::ObservedAll(readings.clone()))?;
                observed
            }
        };
        let result = Submission {
            check_id: check.request.check_id,
            fingerprint: check.request.fingerprint.clone(),
            head: check.request.head.clone(),
            index: Some(index),
            observation: reading,
        };
        loop {
            match time::timeout_at(until, core.submit_check(run, &result)).await {
                Ok(Ok(())) => break,
                Ok(Err(error)) => {
                    note(&folder.log, &error);
                    if !error.away() {
                        return outbox::clear(file);
                    }
                    time::sleep_until((Instant::now() + PAUSE).min(until)).await;
                }
                Err(_) => return outbox::clear(file),
            }
        }
    }
    outbox::clear(file)
}

async fn collect(
    folder: &Folder,
    request: &Request,
    until: Instant,
    target: &Target,
) -> Option<Reading> {
    let same_head = || {
        request
            .head
            .as_ref()
            .is_none_or(|head| seal::sha(&folder.work.join(".git"), "HEAD").as_ref() == Some(head))
    };
    // A command check runs code from the task. It must not read the node's state (its token) or the home's keys.
    let kept = runtimes::private(folder);
    let installed = Runtimes::installed(&kept);
    let observation = match parse_condition(&request.spec) {
        Ok(Some(condition)) if fingerprint(&request.spec) == request.fingerprint && same_head() => {
            match time::timeout_at(
                until,
                observe(&folder.work, &kept, &installed, &condition, target),
            )
            .await
            {
                Ok((reading, failure)) if same_head() => reading.with_network_failure(failure),
                Ok(_) => Reading::Unavailable {
                    reason: "the checkout changed during the check".into(),
                },
                Err(_) => return None,
            }
        }
        _ => Reading::Unavailable {
            reason: "the check specification or checkout changed".into(),
        },
    };
    Some(observation)
}

async fn observe(
    work: &Path,
    kept: &[PathBuf],
    installed: &Runtimes,
    condition: &Condition,
    target: &Target,
) -> (Reading, Option<String>) {
    let mut failure = None;
    let result = match condition {
        Condition::Command {
            argv,
            then,
            timeout_secs,
            ..
        } => {
            let limit = Duration::from_secs(timeout_secs.get().into()).min(COMMAND_LIMIT);
            timeout(limit, async {
                let (mut code, stdout) =
                    command(work, kept, installed, argv, target, &mut failure).await?;
                for args in then {
                    if code != Some(0) {
                        break;
                    }
                    code = command(work, kept, installed, args, target, &mut failure)
                        .await?
                        .0;
                }
                Ok((code, stdout))
            })
            .await
            .unwrap_or(Err("the command timed out"))
            .map(|(exit_code, stdout)| {
                summarize(
                    condition,
                    &Observation::Command {
                        argv,
                        exit_code,
                        stdout: &stdout,
                    },
                )
            })
        }
        Condition::File { path, .. } => {
            let root = work.to_owned();
            let relative = path.clone();
            tokio::task::spawn_blocking(move || file(&root, Path::new(&relative)))
                .await
                .unwrap_or(Err("the file check stopped"))
                .map(|bytes| match bytes {
                    Some(bytes) => summarize(
                        condition,
                        &Observation::File {
                            path,
                            bytes: &bytes,
                        },
                    ),
                    None => Reading::Missing,
                })
        }
        Condition::Url { url, .. } => get_public(url).await.map(|(status, body)| {
            summarize(
                condition,
                &Observation::Get {
                    url,
                    status,
                    body: &body,
                },
            )
        }),
        Condition::NonemptyFiles(_) | Condition::ForgeChecks(_) => {
            Err("the core handles this check")
        }
        Condition::All(_) => Err("the node runs composite checks per item"),
    };
    let reading = result.unwrap_or_else(|reason| Reading::Unavailable {
        reason: reason.into(),
    });
    (reading, failure)
}

/// Opens `tasks/<task>/work` step by step. What holds the task folder is the node's and may be a link of the operator;
/// a link in the place of the task folder or of `work` may be a run's, and is not followed.
fn work_dir(work: &Path) -> Result<OwnedFd, &'static str> {
    let folders = || {
        let task = work.parent()?;
        Some((task.parent()?, task.file_name()?, work.file_name()?))
    };
    let (tasks, task, name) = folders().ok_or("the work folder has no task folder")?;
    let kept = READ_FLAGS.difference(OFlags::NOFOLLOW) | OFlags::DIRECTORY;
    open(tasks, kept, Mode::empty())
        .and_then(|tasks| openat(&tasks, task, READ_FLAGS | OFlags::DIRECTORY, Mode::empty()))
        .and_then(|task| openat(&task, name, READ_FLAGS | OFlags::DIRECTORY, Mode::empty()))
        .map_err(|_| "the work folder could not be opened")
}

/// Why a check on this machine would not get its private network, tried the way a check does it.
#[cfg(target_os = "linux")]
pub async fn network_ready() -> Result<(), String> {
    let Err(reason) = network::ready().await else {
        return Ok(());
    };
    let restricted = fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
        .is_ok_and(|on| on.trim() == "1");
    match std::env::current_exe() {
        Ok(exe) if restricted => Err(with_advice(reason, &exe)),
        _ => Err(reason),
    }
}

/// Adds what to do when AppArmor refused the step because of the path in `exe`. No path explains another step.
#[cfg(target_os = "linux")]
fn with_advice(reason: String, exe: &Path) -> String {
    const INSTALLED: &str = "/usr/local/bin/lina-node";
    let exe = exe.to_string_lossy();
    if !reason.contains(network::LO_UP) || exe == INSTALLED {
        return reason;
    }
    // The kernel marks a program whose file was replaced or removed while it runs.
    if let Some(path) = exe.strip_suffix(" (deleted)") {
        return format!("{reason}. {path} was replaced while this node ran: restart the node");
    }
    format!(
        "{reason}. This node runs from {exe}, and its AppArmor profile covers only {INSTALLED}: \
         install it there with install-node.sh"
    )
}

/// macOS checks get no private network.
#[cfg(target_os = "macos")]
pub async fn network_ready() -> Result<(), String> {
    Ok(())
}

/// A temp folder only one command check can use, removed when the check ends.
struct Temp(PathBuf);

impl Temp {
    fn new() -> Result<Self, &'static str> {
        let path = std::env::temp_dir().join(format!("lina-check-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .and_then(|()| fs::canonicalize(&path))
            .map(Self)
            .map_err(|_| "the node could not make a temp folder for the command")
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Register after network setup so Landlock does not seal off the identity maps.
#[cfg(target_os = "linux")]
fn sealed_command(
    cmd: &mut Command,
    work: &Path,
    temp: &Path,
    kept: &[PathBuf],
    runtimes: &[PathBuf],
) -> Result<(), &'static str> {
    fn existing(paths: &[&str]) -> Vec<PathBuf> {
        paths
            .iter()
            .filter_map(|p| fs::canonicalize(p).ok())
            .collect()
    }
    let readable = existing(&READABLE);
    // Landlock cannot take back a folder beneath one it allows.
    if kept
        .iter()
        .any(|k| readable.iter().any(|r| k.starts_with(r)))
    {
        return Err("the node folder or home is inside a folder the command could read");
    }
    let devices = existing(&DEVICES);
    let read: Vec<&Path> = readable
        .iter()
        .chain(runtimes)
        .map(PathBuf::as_path)
        .collect();
    let write: Vec<&Path> = [work, temp]
        .into_iter()
        .chain(devices.iter().map(PathBuf::as_path))
        .collect();
    let ruleset = lina_core::wire::landlock::sealed(&read, &write)
        .map_err(|_| UNSEALED)?
        .ok_or(UNSEALED)?;
    // SAFETY: the Landlock calls are allocation-free syscalls.
    unsafe { cmd.pre_exec(move || ruleset.restrict_with_own_proc()) };
    Ok(())
}

/// Permit only Internet stream sockets in a private network. Keep socketpair for
/// local IPC. Block namespace changes, including inherited AppArmor userns permission.
#[cfg(target_os = "linux")]
fn socket_filter(loopback: bool) -> Vec<libc::sock_filter> {
    #[cfg(target_arch = "x86_64")]
    const AUDIT_ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const AUDIT_ARCH: u32 = 0xc000_00b7;
    // x32 system calls carry this bit and the x86_64 architecture.
    const X32: u32 = 0x4000_0000;
    let op = |code: u32, k: u32, jt: u8, jf: u8| libc::sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let (load, jeq, ret) = (
        libc::BPF_LD | libc::BPF_W | libc::BPF_ABS,
        libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K,
        libc::BPF_RET | libc::BPF_K,
    );
    let reject = op(ret, libc::SECCOMP_RET_ERRNO | libc::EACCES as u32, 0, 0);
    let forbidden = op(ret, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32, 0, 0);
    let allow = op(ret, libc::SECCOMP_RET_ALLOW, 0, 0);
    let mut filter = vec![
        op(load, 4, 0, 0), // seccomp_data.arch
        op(jeq, AUDIT_ARCH, 1, 0),
        op(ret, libc::SECCOMP_RET_KILL_PROCESS, 0, 0),
        op(load, 0, 0, 0), // seccomp_data.nr
        op(libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K, X32, 0, 1),
        reject,
        op(jeq, libc::SYS_io_uring_setup as u32, 0, 1),
        reject,
        // Offline checks can share the node's UID. Deny process access in both
        // modes independently of the host's ptrace policy.
        op(jeq, libc::SYS_ptrace as u32, 0, 1),
        forbidden,
        op(jeq, libc::SYS_process_vm_readv as u32, 0, 1),
        forbidden,
        op(jeq, libc::SYS_process_vm_writev as u32, 0, 1),
        forbidden,
        op(jeq, libc::SYS_pidfd_getfd as u32, 0, 1),
        forbidden,
        op(jeq, libc::SYS_unshare as u32, 0, 1),
        reject,
        op(jeq, libc::SYS_setns as u32, 0, 1),
        reject,
        // Let libc retry thread creation with clone, whose flags are visible here.
        op(jeq, libc::SYS_clone3 as u32, 0, 1),
        op(ret, libc::SECCOMP_RET_ERRNO | libc::ENOSYS as u32, 0, 0),
        op(jeq, libc::SYS_clone as u32, 0, 4),
        op(load, 16, 0, 0),
        op(
            libc::BPF_JMP | libc::BPF_JSET | libc::BPF_K,
            libc::CLONE_NEWUSER as u32,
            0,
            1,
        ),
        reject,
        allow,
        op(jeq, libc::SYS_socket as u32, 1, 0),
        allow,
    ];
    if loopback {
        filter.extend([
            op(load, 16, 0, 0), // domain
            op(jeq, libc::AF_INET as u32, 2, 0),
            op(jeq, libc::AF_INET6 as u32, 1, 0),
            reject,
            op(load, 24, 0, 0), // type, ignoring CLOEXEC and NONBLOCK
            op(libc::BPF_ALU | libc::BPF_AND | libc::BPF_K, 0xf, 0, 0),
            op(jeq, libc::SOCK_STREAM as u32, 1, 0),
            reject,
            op(load, 32, 0, 0), // protocol
            op(jeq, 0, 1, 0),
            op(jeq, libc::IPPROTO_TCP as u32, 0, 1),
            allow,
        ]);
    }
    filter.push(reject);
    filter
}

#[cfg(target_os = "linux")]
fn deny(filter: &[libc::sock_filter]) -> std::io::Result<()> {
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_ptr().cast_mut(),
    };
    // SAFETY: program points at the filter, which outlives the call. The caller set no_new_privs.
    let set = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            libc::SECCOMP_SET_MODE_FILTER,
            0,
            &raw const program,
        )
    };
    if set < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// The command writes only its work and temp folders, reads nothing else in the node folder or home but the files of
/// `runtimes`, and has no network but TCP on the leased loopback `ports`.
#[cfg(any(target_os = "macos", test))]
fn profile(
    work: &Path,
    temp: &Path,
    kept: &[PathBuf],
    runtimes: &[PathBuf],
    ports: &[u16],
) -> Result<String, &'static str> {
    let quoted = |p: &Path| {
        let p = p.to_str().ok_or("a folder name is not UTF-8")?;
        Ok::<_, &'static str>(format!(
            "\"{}\"",
            p.replace('\\', "\\\\").replace('"', "\\\"")
        ))
    };
    let own = format!(
        "(require-not (subpath {})) (require-not (subpath {}))",
        quoted(work)?,
        quoted(temp)?
    );
    let mut profile = format!(
        "(version 1)\n(allow default)\n(deny network*)\n(deny file-write* (require-all {own} \
         (require-not (literal \"/dev/null\")) (require-not (literal \"/dev/tty\"))))\n"
    );
    for folder in kept {
        profile.push_str(&format!(
            "(deny file-read-data (require-all (subpath {}) {own}))\n",
            quoted(folder)?
        ));
    }
    for files in runtimes {
        profile.push_str(&format!(
            "(allow file-read-data (subpath {}))\n",
            quoted(files)?
        ));
    }
    // `localhost` is every address of this machine, so the port is all that keeps the host's listeners out. The lease
    // covers TCP only.
    for port in ports {
        profile.push_str(&format!(
            "(allow network-bind (local tcp \"localhost:{port}\"))\n\
             (allow network-inbound (local tcp \"localhost:{port}\"))\n\
             (allow network-outbound (remote tcp \"localhost:{port}\"))\n"
        ));
    }
    Ok(profile)
}

#[cfg(target_os = "macos")]
fn sealed_command(
    work: &Path,
    binary: &Path,
    profile: String,
    loopback: &loopback::Loopback,
) -> Command {
    use std::os::unix::ffi::OsStrExt as _;

    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    cmd.arg("-p").arg(profile);
    // macOS drops DYLD_ variables when it starts a system program such as sandbox-exec, so `env` sets them after it.
    // `env` would read a program path that holds `=` as one more variable: that program starts without the library.
    if !binary.as_os_str().as_bytes().contains(&b'=')
        && !loopback::starts_system_program(work, binary)
    {
        cmd.arg("/usr/bin/env").arg(loopback.library());
    }
    cmd.arg(binary);
    cmd
}

async fn command(
    work: &Path,
    kept: &[PathBuf],
    installed: &Runtimes,
    argv: &[String],
    target: &Target,
    failure: &mut Option<String>,
) -> Result<(Option<i32>, String), &'static str> {
    match target {
        Target::Host => host_command(work, kept, installed, argv, failure).await,
        Target::Container(target) => container_command(work, target, argv).await,
        Target::ContainerUnavailable => Err("the run's container image is unavailable"),
    }
}

struct CheckSlot {
    slot: Option<SlotContainer>,
    temp: Option<Temp>,
}

impl CheckSlot {
    async fn finish(mut self) {
        if let Some(slot) = self.slot.take() {
            slot.remove_async().await;
            drop(slot);
        }
        drop(self.temp.take());
    }
}

impl Drop for CheckSlot {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        let temp = self.temp.take();
        // Run synchronous container removal off the Tokio worker thread and keep `temp` alive until done.
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                slot.remove();
                drop(slot);
                drop(temp);
            });
        } else {
            slot.remove();
            drop(slot);
            drop(temp);
        }
    }
}

async fn container_command(
    work: &Path,
    target: &ContainerTarget,
    argv: &[String],
) -> Result<(Option<i32>, String), &'static str> {
    if argv.is_empty() {
        return Err("the command has no program");
    }
    let _dir = work_dir(work)?;
    let abs_work = slot::absolute_mount_path(work);
    let temp = Temp::new()?;
    let tmp = temp.0.join("tmp");
    let home = temp.0.join("home");
    for dir in [&tmp, &home] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .map_err(|_| "the node could not make a temp folder for the command")?;
    }
    let (workdir, warm_env) = if target.volume.is_some() {
        (PathBuf::from(crate::warm::WORK), crate::warm::env())
    } else {
        (abs_work.clone(), Vec::new())
    };
    let mounts = vec![
        SlotMount {
            source: abs_work,
            target: workdir.clone(),
            readonly: false,
        },
        SlotMount {
            source: temp.0.clone(),
            target: temp.0.clone(),
            readonly: false,
        },
    ];
    let tmp_str = tmp.to_string_lossy().into_owned();
    let mut env = vec![
        ("HOME".to_owned(), home.to_string_lossy().into_owned()),
        ("TMPDIR".to_owned(), tmp_str.clone()),
        ("TEMP".to_owned(), tmp_str.clone()),
        ("TMP".to_owned(), tmp_str),
    ];
    env.extend(warm_env);
    let mut owner = target.owner.clone();
    // Keep the container from expiring mid-check when the run finished close to its wall limit.
    owner.expires = owner
        .expires
        .max(slot::unix_now().saturating_add(CHECK_OWNER_MIN_TTL_SECS));
    let spec = SlotSpec {
        reservation: target.reservation,
        name: format!("lina-check-{}-{}", owner.run, uuid::Uuid::new_v4()),
        image: target.config.image.clone(),
        memory_mib: target.config.memory_mib,
        cpus: target.config.cpus,
        workdir,
        mounts,
        env,
        secret_env: Vec::new(),
        gpu: None,
        user: Some(slot::current_uid_gid()),
        command: argv.to_vec(),
    };
    let node_root = target.node_root.clone();
    let config = target.config.clone();
    let volume = target.volume.clone();
    let slot = tokio::task::spawn_blocking(move || {
        SlotContainer::create_check(&node_root, &config, &owner, &spec, volume.as_deref())
    })
    .await
    .map_err(|_| "the command container could not start")?
    .map_err(|err| match err {
        SlotError::NoRuntime => "the container runtime is unavailable",
        _ => "the command container could not start",
    })?;
    let check_slot = CheckSlot {
        slot: Some(slot),
        temp: Some(temp),
    };
    let slot = check_slot.slot.as_ref().expect("held check slot");
    let mut child = slot
        .start_command()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "the command could not start")?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()
        .expect("piped stdout")
        .take(OUTPUT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .await;
    if read.is_err() {
        drop(child);
        check_slot.finish().await;
        return Err("the command output could not be read");
    }
    if bytes.len() > OUTPUT_LIMIT {
        drop(child);
        check_slot.finish().await;
        return Err("the command output exceeded 64 KiB");
    }
    let status = child.wait().await;
    let exit = if status.is_ok() {
        inspect_container_exit(slot).await
    } else {
        Err("the command exit status was unavailable")
    };
    check_slot.finish().await;
    let exit_code = exit?;
    if exit_code == Some(127) && bytes.is_empty() {
        return Err("the command program is unavailable");
    }
    Ok((exit_code, String::from_utf8_lossy(&bytes).into_owned()))
}

async fn inspect_container_exit(slot: &SlotContainer) -> Result<Option<i32>, &'static str> {
    // Distinguish real container completion from runtime startup/attach failures.
    let output = Command::new(&slot.runtime().binary)
        .args([
            "inspect",
            "--format",
            "{{.State.Status}}\t{{.State.ExitCode}}\t{{.State.Error}}",
            slot.name(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .await
        .map_err(|_| "the command container status was unavailable")?;
    if !output.status.success() {
        return Err("the command container status was unavailable");
    }
    let line = String::from_utf8_lossy(&output.stdout);
    let mut parts = line.trim_end_matches(['\r', '\n']).splitn(3, '\t');
    let state = parts.next().unwrap_or_default().trim();
    let code = parts.next().unwrap_or_default().trim();
    let error = parts.next().unwrap_or_default().trim();
    if !error.is_empty() || !matches!(state, "exited" | "stopped" | "dead") {
        return Err("the command container could not start");
    }
    let exit_code = code
        .parse::<i32>()
        .map_err(|_| "the command exit status was unavailable")?;
    Ok(Some(exit_code))
}

async fn host_command(
    work: &Path,
    kept: &[PathBuf],
    installed: &Runtimes,
    argv: &[String],
    failure: &mut Option<String>,
) -> Result<(Option<i32>, String), &'static str> {
    let (program, args) = argv.split_first().ok_or("the command has no program")?;
    let dir = work_dir(work)?;
    let mut search = OsString::from(WORKER_PATH);
    let mut readable = installed.readable();
    // Apart from the command's own temp folder, so the command cannot change the links.
    let links = if installed.is_empty() {
        None
    } else {
        Some(Temp::new()?)
    };
    if let Some(links) = &links {
        search = installed
            .link(&links.0)
            .and_then(|()| runtimes::path_with(&links.0))
            .map_err(|_| "the node could not link the installed runtimes")?;
        readable.push(links.0.clone());
    }
    // On macOS the sandbox launcher starts even if the requested program is missing.
    let executable = |p: &PathBuf| accessat(&dir, p, Access::EXEC_OK, AtFlags::empty()).is_ok();
    let binary = if program.contains('/') {
        let path = if program.starts_with('-') {
            Path::new(".").join(program)
        } else {
            PathBuf::from(program)
        };
        Some(path).filter(executable)
    } else {
        std::env::split_paths(&search)
            .map(|p| p.join(program))
            .find(executable)
    }
    .ok_or("the command program is unavailable")?;
    #[cfg(target_os = "linux")]
    let writable = {
        use std::os::fd::AsRawFd;
        PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
    };
    #[cfg(target_os = "macos")]
    let writable = {
        let path =
            rustix::fs::getpath(&dir).map_err(|_| "the work folder could not be resolved")?;
        PathBuf::from(
            path.to_str()
                .map_err(|_| "the work folder name is not UTF-8")?,
        )
    };
    let temp = Temp::new()?;
    #[cfg(target_os = "macos")]
    let loopback = loopback::Loopback::new()?;
    let spawn = |mut cmd: Command| {
        let dir = dir.try_clone()?;
        // SAFETY: fchdir is async-signal-safe. Pin the same directory across both attempts.
        unsafe { cmd.pre_exec(move || rustix::process::fchdir(&dir).map_err(Into::into)) };
        cmd.args(args).env_clear();
        #[cfg(target_os = "macos")]
        cmd.env("LINA_LOOPBACK_PORTS", loopback.list());
        cmd.env("PATH", &search)
            .env("TMPDIR", &temp.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
    };
    #[cfg(target_os = "linux")]
    let child = {
        let launch = |mode| {
            let mut cmd = Command::new(&binary);
            let report = network::prepare(&mut cmd, mode).map_err(|_| UNSEALED)?;
            sealed_command(&mut cmd, &writable, &temp.0, kept, &readable)?;
            Ok::<_, &'static str>((spawn(cmd), report))
        };
        let (child, report) = launch(network::Mode::Private)?;
        // Only a reported pre-exec failure can start a fresh offline child.
        if child.is_err()
            && let Some(report) = report
            && let Some(reason) = network::failure(report).map_err(|_| UNSEALED)?
        {
            failure.get_or_insert(reason);
            launch(network::Mode::Offline)?.0
        } else {
            child
        }
    };
    #[cfg(target_os = "macos")]
    let child = {
        let _ = failure;
        readable.push(loopback.folder().to_owned());
        let profile = profile(&writable, &temp.0, kept, &readable, &loopback.ports())?;
        spawn(sealed_command(&writable, &binary, profile, &loopback))
    };
    let mut child = child.map_err(|_| "the command could not start")?;
    let group = Group::of(&child);
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .expect("piped stdout")
        .take(OUTPUT_LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "the command output could not be read")?;
    if bytes.len() > OUTPUT_LIMIT {
        return Err("the command output exceeded 64 KiB");
    }

    // Keep the group ID reserved until cleanup, even if a child inherited the pipe.
    let wait_error = "the command exit status was unavailable";
    let pid = child_group(&child).ok_or(wait_error)?;
    let mut exits = signal(SignalKind::child()).map_err(|_| wait_error)?;
    let flags = WaitIdOptions::EXITED | WaitIdOptions::NOHANG | WaitIdOptions::NOWAIT;
    loop {
        match waitid(WaitId::Pid(pid), flags) {
            Ok(Some(_)) => break,
            Ok(None) => exits.recv().await.ok_or(wait_error)?,
            Err(Errno::INTR) => continue,
            Err(_) => return Err(wait_error),
        }
    }
    drop(group);
    let status = child.wait().await.map_err(|_| wait_error)?;
    Ok((status.code(), String::from_utf8_lossy(&bytes).into_owned()))
}

fn file(work: &Path, path: &Path) -> Result<Option<Vec<u8>>, &'static str> {
    let mut dir = work_dir(work)?;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err("the file path must stay inside the work folder");
        };
        let nested = parts.peek().is_some();
        let mode = if nested {
            READ_FLAGS | OFlags::DIRECTORY
        } else {
            READ_FLAGS
        };
        let fd = match openat(&dir, name, mode, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(None),
            Err(_) => return Err("the file path could not be opened safely"),
        };
        if nested {
            dir = fd;
            continue;
        }
        let file = File::from(fd);
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err("the path does not identify a regular file");
        }
        let mut bytes = Vec::new();
        file.take(FILE_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "the file could not be read")?;
        if bytes.len() as u64 > FILE_LIMIT {
            return Err("the file exceeded 4 MiB");
        }
        return Ok(Some(bytes));
    }
    Err("the file path is empty")
}

#[cfg(test)]
pub(crate) mod tests;
