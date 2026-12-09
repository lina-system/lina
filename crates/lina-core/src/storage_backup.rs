//! `lina-core storage backup`, which the install's timer runs (docs/design/storage-by-address.md, "Backup and
//! restore"): the DB's dump and a bundle of each Desk repository, in a folder of the day.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::process::Stdio;
use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, Utc};
use lina_core::forge::{self, ForgeError};
use tokio::process::Command;
use tokio_postgres::Config;
use tokio_postgres::config::Host;

use crate::Error;

/// The DB's dump and the brain's bundle are never kept longer, whatever `--keep` says: what was forgotten out of the
/// brain is gone by then (the design's "Forgetting").
const FORGET_DAYS: i64 = 30;

const CURRENT: &str = "SELECT DISTINCT area FROM work.goals WHERE area IS NOT NULL";

/// The forge's URL and how many days a day's folder is kept.
fn parse<'a>(flags: &[&'a str]) -> Result<(&'a str, i64), Error> {
    let mut forge = None;
    let mut keep = FORGET_DAYS;
    for pair in flags.chunks(2) {
        let &[flag, value] = pair else {
            return Err(Error::Usage);
        };
        match flag {
            "--forge" => forge = Some(value),
            "--keep" => {
                keep = value
                    .parse()
                    .ok()
                    .filter(|days| *days > 0)
                    .ok_or(Error::Usage)?;
            }
            _ => return Err(Error::Usage),
        }
    }
    Ok((forge.ok_or(Error::Usage)?, keep))
}

/// With the owner's connection string: lina_app does not see every row.
pub async fn run(folder: &str, flags: &[&str]) -> Result<(), Error> {
    let (url, keep) = parse(flags)?;
    let config = crate::owner_config()?;
    let today = DateTime::<Utc>::from(SystemTime::now()).date_naive();
    let folder = Path::new(folder);
    let partial = folder.join(format!("{today}.partial"));
    absent_is_removed(fs::remove_dir_all(&partial))?;
    fs::create_dir_all(&partial)?;

    // The dump first: the bundles taken after it hold every commit its rows name.
    dump(&config, &partial.join("db.dump")).await?;
    let client = crate::owner_client().await?;
    let current: Vec<String> = client
        .query(CURRENT, &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let areas = client.query(lina_core::work::AREA_REPOS, &[]).await?;
    for area in &areas {
        let name: String = area.get(0);
        bundle(url, &name, &partial, current.iter().any(|one| one == &name)).await?;
    }
    bundle(url, forge::INBOX, &partial, true).await?;
    bundle(url, forge::BRAIN, &partial, false).await?;

    // The day's own name only for a complete folder, so an interrupted backup is never taken for one.
    let day = folder.join(today.to_string());
    absent_is_removed(fs::remove_dir_all(&day))?;
    fs::rename(&partial, &day)?;
    Ok(prune(folder, today, keep)?)
}

/// `pg_dump` in the custom format. The password goes by the environment: every user of the machine can read argv.
async fn dump(config: &Config, file: &Path) -> Result<(), Error> {
    let mut command = Command::new("pg_dump");
    command
        .args(["--format=custom", "--no-password", "--file"])
        .arg(file);
    match config.get_hosts().first() {
        Some(Host::Tcp(host)) => {
            command.args(["--host", host]);
        }
        Some(Host::Unix(socket)) => {
            command.arg("--host").arg(socket);
        }
        None => {}
    }
    if let Some(port) = config.get_ports().first() {
        command.arg("--port").arg(port.to_string());
    }
    if let Some(user) = config.get_user() {
        command.args(["--username", user]);
    }
    if let Some(dbname) = config.get_dbname() {
        command.args(["--dbname", dbname]);
    }
    if let Some(password) = config.get_password() {
        command.env("PGPASSWORD", OsStr::from_bytes(password));
    }
    finish(&mut command)
        .await
        .map_err(|stderr| failed("pg_dump", &stderr))?;
    Ok(())
}

/// Writes `<repo>.bundle` with every ref of the repository into `into`, by way of a mirror clone that then goes. A
/// repository with no ref has nothing to bundle.
async fn bundle(url: &str, repo: &str, into: &Path, required: bool) -> Result<(), Error> {
    if repo != forge::INBOX && repo != forge::BRAIN && !lina_core::work::valid_area(repo) {
        return Err(Error::Storage(format!(
            "invalid area repository name: {repo}"
        )));
    }
    let clone = into.join("clone");
    let url = url.replace("{repo}", repo);
    let cloned = finish(
        git()
            .args(["clone", "--quiet", "--mirror", "--", &url])
            .arg(&clone),
    )
    .await;
    if let Err(stderr) = cloned {
        // A forge need not have a brain, nor an area repository that was never created. One a goal names now must
        // be there.
        let error = ForgeError::Git("clone".to_owned(), stderr.clone());
        if forge::repository_absent(&error) && (repo == forge::BRAIN || !required) {
            return Ok(());
        }
        return Err(failed(&format!("git clone of {repo}"), &stderr));
    }
    let refs = finish(git().arg("--git-dir").arg(&clone).arg("for-each-ref"))
        .await
        .map_err(|stderr| failed(&format!("git for-each-ref of {repo}"), &stderr))?;
    if !refs.is_empty() {
        finish(
            git()
                .arg("--git-dir")
                .arg(&clone)
                .args(["bundle", "create"])
                .arg(into.join(format!("{repo}.bundle")))
                .arg("--all"),
        )
        .await
        .map_err(|stderr| failed(&format!("git bundle of {repo}"), &stderr))?;
    }
    Ok(fs::remove_dir_all(&clone)?)
}

/// Git that never waits for somebody to type a password.
fn git() -> Command {
    let mut command = Command::new("git");
    command.env("GIT_TERMINAL_PROMPT", "0");
    command
}

/// Runs a tool to its end, with no time limit since a big store takes long: its stdout, or what went wrong.
async fn finish(command: &mut Command) -> Result<Vec<u8>, String> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

/// One line for what failed. Git and pg_dump may follow their error with advice, so it is not always the last line.
fn failed(what: &str, stderr: &str) -> Error {
    let lines = stderr.trim().lines();
    let line = lines
        .clone()
        .find(|line| line.contains("fatal:") || line.contains("error:"))
        .or_else(|| lines.last())
        .unwrap_or("no message");
    Error::Storage(format!("{what} failed: {line}"))
}

/// Removes every partial folder, every day older than `keep`, and from a day older than [`FORGET_DAYS`] the dump and
/// the brain's bundle. What is not named as this command names its folders is left alone.
fn prune(folder: &Path, today: NaiveDate, keep: i64) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|_| entry.path().is_dir()) else {
            continue;
        };
        let (day, partial) = match name.strip_suffix(".partial") {
            Some(day) => (day, true),
            None => (name, false),
        };
        // The parse also takes `2026-1-5`, which is not a name of this command's.
        let Some(date) = day
            .parse::<NaiveDate>()
            .ok()
            .filter(|date| date.to_string() == day)
        else {
            continue;
        };
        let age = today.signed_duration_since(date).num_days();
        if partial || age > keep {
            fs::remove_dir_all(entry.path())?;
        } else if age > FORGET_DAYS {
            for file in ["db.dump", "brain.bundle"] {
                absent_is_removed(fs::remove_file(entry.path().join(file)))?;
            }
        }
    }
    Ok(())
}

/// A removal of what is not there has done its work: a rerun converges.
fn absent_is_removed(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}
