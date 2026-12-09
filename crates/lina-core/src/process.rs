//! A child process followed in a group of its own, as a hook runs (crate::hooks): the environment it starts with,
//! its output until it exits, and the end of its whole group, also when the core shuts down.

pub(crate) mod env;
pub(crate) mod group;

pub use group::end_recorded;
pub use group::kill_trees;

use std::collections::HashSet;
use std::io;
use std::process::ExitStatus;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use rustix::process::Pid;
use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio::time::{Instant, sleep_until};

/// How long the pipes are still read once the shell exited: a child left in the background may hold one open, and
/// what it writes later is lost.
const DRAIN: Duration = Duration::from_millis(300);

/// The process group of every command that runs, or whose group the call still ends. Process-wide, as the groups are
/// this process's children whichever core state started them.
static GROUPS: LazyLock<Mutex<HashSet<Pid>>> = LazyLock::new(Mutex::default);

/// Ends the group of every command that runs, each with the grace and kill of a stop, together. It blocks; the core
/// calls it as it shuts down.
pub fn end_terminals() {
    let groups: Vec<Pid> = lock(&GROUPS).iter().copied().collect();
    thread::scope(|scope| {
        for group in groups {
            scope.spawn(move || group::end_group(group));
        }
    });
}

/// The shell while it has not exited, and its group until the call ended it. Dropped before, because its future was
/// dropped, it ends them on a thread of its own: a drop cannot wait, and the thread
/// needs no runtime.
pub(crate) struct Running {
    shell: Option<Child>,
    group: Option<Pid>,
}

impl Running {
    /// Follows `child`, the leader of its own group; from now on end_terminals ends the group too.
    pub(crate) fn new(child: Child) -> Self {
        let group = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw);
        if let Some(group) = group {
            lock(&GROUPS).insert(group);
        }
        Self {
            shell: Some(child),
            group,
        }
    }

    /// Waits for the leader to exit; from then on only what it left in its group is ended.
    pub(crate) async fn exited(&mut self) -> io::Result<ExitStatus> {
        let status = self
            .shell
            .as_mut()
            .expect("waited on only while the shell runs")
            .wait()
            .await?;
        self.shell = None;
        Ok(status)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let (shell, group) = (self.shell.take(), self.group.take());
        if shell.is_none() && group.is_none() {
            return;
        }
        // Without a thread the group is left running; nothing else here could end it.
        let _ = thread::Builder::new()
            .name("process-end".into())
            .spawn(move || {
                match shell {
                    Some(shell) => group::end(shell),
                    None => group.into_iter().for_each(group::end_group),
                }
                if let Some(group) = group {
                    lock(&GROUPS).remove(&group);
                }
            });
    }
}

/// Hands what the leader writes to stdout to `on_out` and to stderr to `on_err` until it exited and both pipes ended,
/// or DRAIN after it exited, then ends what it left in its group: how the leader ended. The leader's exit decides, so a
/// child left in the background that holds a pipe cannot hold the call. One future, with no task of its own, so
/// dropping it leaves nothing reading.
pub(crate) async fn follow(
    running: &mut Running,
    mut on_out: impl FnMut(&[u8]),
    mut on_err: impl FnMut(&[u8]),
) -> io::Result<ExitStatus> {
    let mut stdout = running
        .shell
        .as_mut()
        .expect("the shell was just spawned")
        .stdout
        .take()
        .expect("stdout is piped");
    let mut stderr = running
        .shell
        .as_mut()
        .expect("the shell was just spawned")
        .stderr
        .take()
        .expect("stderr is piped");
    let (mut out, mut err) = ([0; 8192], [0; 8192]);
    let (mut out_open, mut err_open) = (true, true);
    let mut status = None;
    let mut deadline = None;
    while status.is_none() || out_open || err_open {
        tokio::select! {
            exited = running.exited(), if status.is_none() => {
                status = Some(exited?);
                deadline = Some(Instant::now() + DRAIN);
            }
            read = stdout.read(&mut out), if out_open => match read {
                Ok(read @ 1..) => on_out(&out[..read]),
                _ => out_open = false,
            },
            read = stderr.read(&mut err), if err_open => match read {
                Ok(read @ 1..) => on_err(&err[..read]),
                _ => err_open = false,
            },
            () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => break,
        }
    }
    let status = status.expect("the loop ends only after the shell exited");
    // What the command left in its group ends with the call. Awaited, so the result comes once it ended; dropped
    // meanwhile, the blocking task still runs to its end.
    if let Some(group) = running.group.take() {
        let _ = tokio::task::spawn_blocking(move || {
            group::end_group(group);
            lock(&GROUPS).remove(&group);
        })
        .await;
    }
    Ok(status)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
