//! Read the evidence on the node. Only the summary and fixed error messages leave it.

use std::fs::File;
use std::io::Read as _;
use std::os::fd::OwnedFd;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_core::goals::check::{
    Condition, Observation, Reading, Request, Submission, fingerprint, parse_condition, summarize,
};
use rustix::fs::{Access, AtFlags, Mode, OFlags, accessat, open, openat};
use rustix::io::Errno;
use rustix::process::{WaitId, WaitIdOptions, waitid};
use tokio::io::AsyncReadExt as _;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::{self, Instant, timeout};

use crate::drive::{Group, child_group, confinement_command};
use crate::folder::{Folder, note};
use crate::protocol::Core;
use crate::{PAUSE, seal};

const SAFE_PATH: &str = "/usr/bin:/bin";
const READ_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

const OUTPUT_LIMIT: usize = 64 * 1024;
const FILE_LIMIT: u64 = 4 * 1024 * 1024;
const COMMAND_LIMIT: Duration = Duration::from_secs(120);
const GET_LIMIT: Duration = Duration::from_secs(10);

pub async fn finish(core: &Core, run: uuid::Uuid, folder: &Folder, request: Request) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let deadline = Duration::from_secs(request.deadline.try_into().unwrap_or_default());
    let Some(left) = deadline.checked_sub(now) else {
        return;
    };
    let until = Instant::now() + left.min(Duration::from_secs(150));
    let same_head = || {
        request
            .head
            .as_ref()
            .is_none_or(|head| seal::sha(&folder.work.join(".git"), "HEAD").as_ref() == Some(head))
    };
    let observation = match parse_condition(&request.spec) {
        Ok(Some(condition)) if fingerprint(&request.spec) == request.fingerprint && same_head() => {
            match time::timeout_at(until, observe(&folder.work, &condition)).await {
                Ok(reading) if same_head() => reading,
                Ok(_) => Reading::Unavailable {
                    reason: "the checkout changed during the check".into(),
                },
                Err(_) => return,
            }
        }
        _ => Reading::Unavailable {
            reason: "the check specification or checkout changed".into(),
        },
    };
    let result = Submission {
        check_id: request.check_id,
        fingerprint: request.fingerprint,
        head: request.head,
        observation,
    };
    while let Ok(Err(error)) = time::timeout_at(until, core.submit_check(run, &result)).await {
        note(&folder.log, &error);
        if !error.away() || Instant::now() + PAUSE >= until {
            break;
        }
        time::sleep(PAUSE).await;
    }
}

async fn observe(work: &Path, condition: &Condition) -> Reading {
    let result = match condition {
        Condition::Command {
            argv, timeout_secs, ..
        } => {
            let limit = Duration::from_secs(timeout_secs.get().into()).min(COMMAND_LIMIT);
            timeout(limit, command(work, argv))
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
        Condition::Url { url, .. } => get(url).await.map(|(status, body)| {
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
    };
    result.unwrap_or_else(|reason| Reading::Unavailable {
        reason: reason.into(),
    })
}

fn work_dir(work: &Path) -> Result<OwnedFd, &'static str> {
    open(work, READ_FLAGS | OFlags::DIRECTORY, Mode::empty())
        .map_err(|_| "the work folder could not be opened")
}

async fn command(work: &Path, argv: &[String]) -> Result<(Option<i32>, String), &'static str> {
    let (program, args) = argv.split_first().ok_or("the command has no program")?;
    let dir = work_dir(work)?;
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
        std::env::split_paths(SAFE_PATH)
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
    let mut cmd = confinement_command(&binary, &[writable])
        .map_err(|_| "the node could not confine the command to the work folder")?;
    // SAFETY: fchdir is async-signal-safe. Use the same directory even if its name is replaced.
    unsafe { cmd.pre_exec(move || rustix::process::fchdir(&dir).map_err(Into::into)) };
    let mut child = cmd
        .args(args)
        .env_clear()
        .env("PATH", SAFE_PATH)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "the command could not start")?;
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

async fn get(url: &str) -> Result<(u16, String), &'static str> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(GET_LIMIT)
        .build()
        .map_err(|_| "the HTTP client could not start")?;
    let mut response = client.get(url).send().await.map_err(|error| {
        if error.is_timeout() {
            "the GET request timed out"
        } else {
            "the GET address could not be reached"
        }
    })?;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "the response body could not be read")?
    {
        if chunk.len() > OUTPUT_LIMIT - body.len() {
            return Err("the response body exceeded 64 KiB");
        }
        body.extend_from_slice(&chunk);
    }
    Ok((
        response.status().as_u16(),
        String::from_utf8_lossy(&body).into_owned(),
    ))
}

#[cfg(test)]
mod tests;
