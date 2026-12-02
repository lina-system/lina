//! The one place a hook runs: its command split into words without a shell, in a process group of its own with the
//! environment the terminal gives a command, sent its payload on stdin and read to the end of its output, all within
//! its timeout. However the run ends (the hook exited, it ran out of time, or a stop dropped the turn) its whole group
//! is ended with it, so nothing a hook starts outlives the call that fired it.

use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::tools::terminal::{Running, env, group};

/// How one run of a hook ended.
pub enum Ran {
    /// It could not start, or ran past its timeout: why.
    Failed(String),
    /// Its exit code, a signal's as a shell gives it, and what it printed.
    Exited {
        code: i32,
        stdout: String,
        stderr: String,
    },
}

/// Runs `command` in `workdir`, or in the core's own folder when the agent has none, with `payload` on its stdin.
pub async fn run(
    command: &str,
    timeout: Duration,
    payload: &[u8],
    home: &Path,
    workdir: Option<&Path>,
) -> Ran {
    let words = match words(command) {
        Ok(words) => words,
        Err(why) => return Ran::Failed(why),
    };
    let mut hook = Command::new(&words[0]);
    hook.args(&words[1..])
        .env_clear()
        .envs(env::scrubbed(std::env::vars_os()))
        .env("LINA_HOME", home)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(workdir) = workdir {
        hook.current_dir(workdir);
    }
    let core = std::process::id();
    // SAFETY: it makes a few syscalls and allocates nothing, so it is safe between fork and exec.
    unsafe { hook.pre_exec(move || group::die_with(core)) };
    let mut child = match hook.spawn() {
        Ok(child) => child,
        Err(error) => {
            return Ran::Failed(match error.kind() {
                io::ErrorKind::NotFound => "command not found".to_owned(),
                io::ErrorKind::PermissionDenied => "command not executable".to_owned(),
                _ => error.to_string(),
            });
        }
    };
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let mut stderr = child.stderr.take().expect("stderr is piped");
    // Dropped when this returns or is dropped, which ends the group.
    let mut running = Running::new(child);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let ended = tokio::time::timeout(timeout, async {
        let fed = async move {
            // A hook that does not read its stdin closes it before the payload is written; that is no failure.
            let _ = stdin.write_all(payload).await;
        };
        let ((), read_out, read_err, status) = tokio::join!(
            fed,
            stdout.read_to_end(&mut out),
            stderr.read_to_end(&mut err),
            running.exited()
        );
        read_out.and(read_err).and(status)
    })
    .await;
    match ended {
        Err(_) => Ran::Failed(format!("timed out after {} s", timeout.as_secs())),
        Ok(Err(error)) => Ran::Failed(error.to_string()),
        Ok(Ok(status)) => Ran::Exited {
            code: status
                .code()
                .or_else(|| status.signal().map(|signal| 128 + signal))
                .unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
        },
    }
}

/// The command's words as a POSIX shell quotes them, with nothing expanded but a leading `~/` of the first.
fn words(command: &str) -> Result<Vec<String>, String> {
    let mut words = shlex::split(command).ok_or("the command cannot be split into words")?;
    let first = words.first_mut().ok_or("the command is empty")?;
    if let (Some(rest), Some(home)) = (first.strip_prefix("~/"), std::env::home_dir()) {
        *first = home.join(rest).to_string_lossy().into_owned();
    }
    Ok(words)
}
