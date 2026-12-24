use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
use std::path::Path;
use std::process::Stdio;
use std::time::SystemTime;

use chrono::{DateTime, NaiveDate, Utc};
use lina_core::forge::{self, ForgeError};
use lina_core::storage_results::{self, Operation, Outcome};
use lina_core::store::{OwnerStore, StoreError};
use tokio::process::Command;
use tokio_postgres::Config;
use tokio_postgres::config::Host;

use crate::{Error, area_repos, owner_client, owner_config, parse_pairs};

/// DB dumps and brain bundles are pruned after 30 days to enforce forgetting regardless of `--keep`.
const FORGET_DAYS: i64 = 30;

/// What a backup is called in the store when the caller gives it no name.
const TARGET: &str = "main";

pub async fn run(folder: &str, flags: &[&str]) -> Result<(), Error> {
    let (mut url, mut keep, mut container, mut target) = (None, FORGET_DAYS, None, TARGET);
    parse_pairs(flags, |flag, value| {
        match flag {
            "--forge" => url = Some(value),
            "--store-container" => container = Some(value),
            "--record" => target = crate::storage_target(value)?,
            "--keep" => keep = value.parse().ok().filter(|d| *d > 0).ok_or(Error::Usage)?,
            _ => return Err(Error::Usage),
        }
        Ok(())
    })?;
    let url = url.ok_or(Error::Usage)?;
    let config = owner_config()?;
    let today = DateTime::<Utc>::from(SystemTime::now()).date_naive();
    let folder = Path::new(folder);
    let taken = take(&config, url, container, folder, today).await;
    let outcome = taken
        .as_ref()
        .map_or_else(|(outcome, _)| *outcome, |()| Outcome::Good);
    // The backup stands or falls by itself: a store that cannot keep its result changes neither.
    if let Err(error) = record(config, target, outcome).await {
        eprintln!("lina-core: the result of this backup was not stored: {error}");
    }
    taken.map_err(|(_, error)| error)?;
    Ok(prune(folder, today, keep)?)
}

/// Writes the folder of `today`, or says at which step it failed.
async fn take(
    config: &Config,
    url: &str,
    container: Option<&str>,
    folder: &Path,
    today: NaiveDate,
) -> Result<(), (Outcome, Error)> {
    let in_folder = |error: io::Error| (Outcome::FolderFailed, Error::from(error));
    let in_bundle = |error| (Outcome::BundleFailed, error);
    let partial = folder.join(format!("{today}.partial"));
    absent_is_removed(fs::remove_dir_all(&partial)).map_err(in_folder)?;
    // The dump holds the whole store without its row security, so nothing here or from pg_dump and git is ever open to
    // others. The umask is the process's own, and this command is all it runs.
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    fs::create_dir_all(folder).map_err(in_folder)?;
    // A default ACL on the folder replaces the umask, so the mode is asked for as well.
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&partial)
        .map_err(in_folder)?;

    // Dump DB before bundling repos so bundles contain every commit named by dumped rows.
    dump(config, container, &partial.join("db.dump"))
        .await
        .map_err(|error| (Outcome::DumpFailed, error))?;
    let client = owner_client().await.map_err(in_bundle)?;
    let (current, areas) = area_repos(&client).await.map_err(in_bundle)?;
    for name in &areas {
        bundle(url, name, &partial, current.iter().any(|c| c == name))
            .await
            .map_err(in_bundle)?;
    }
    for (name, required) in [(forge::INBOX, true), (forge::BRAIN, false)] {
        bundle(url, name, &partial, required)
            .await
            .map_err(in_bundle)?;
    }

    let day = folder.join(today.to_string());
    absent_is_removed(fs::remove_dir_all(&day)).map_err(in_folder)?;
    fs::rename(&partial, &day).map_err(in_folder)
}

async fn record(config: Config, target: &str, outcome: Outcome) -> Result<(), StoreError> {
    let store = OwnerStore::connect(config, 1).await?;
    let mut client = store.client().await?;
    let tx = client.transaction().await?;
    let now = SystemTime::now();
    storage_results::record(&tx, Operation::Backup, target, outcome, now).await?;
    Ok(tx.commit().await?)
}

/// `pg_dump` of this machine, or with `container` the one in the store's container: an install whose store runs in
/// Docker has no PostgreSQL tools on the host (docs/operations/install.md, Upgrade).
async fn dump(config: &Config, container: Option<&str>, file: &Path) -> Result<(), Error> {
    let mut cmd = match container {
        Some(name) => {
            let mut c = Command::new("docker");
            c.args(["exec", "--env", "PGPASSWORD", name, "pg_dump"]);
            c
        }
        None => Command::new("pg_dump"),
    };
    cmd.args(["--format=custom", "--no-password"]);
    // In the container the DSN's host and port are this machine's: its pg_dump takes the container's own socket.
    if container.is_none() {
        match config.get_hosts().first() {
            Some(Host::Tcp(h)) => _ = cmd.args(["--host", h]),
            Some(Host::Unix(s)) => _ = cmd.arg("--host").arg(s),
            None => {}
        }
        if let Some(p) = config.get_ports().first() {
            cmd.arg("--port").arg(p.to_string());
        }
    }
    if let Some(u) = config.get_user() {
        cmd.args(["--username", u]);
    }
    if let Some(db) = config.get_dbname() {
        cmd.args(["--dbname", db]);
    }
    if let Some(pw) = config.get_password() {
        cmd.env("PGPASSWORD", OsStr::from_bytes(pw));
    }
    let child = cmd
        .stdin(Stdio::null())
        .stdout(
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(file)?,
        )
        .stderr(Stdio::piped())
        .spawn();
    let child = match child {
        Err(e) if e.kind() == io::ErrorKind::NotFound && container.is_none() => {
            return Err(Error::Storage(
                "pg_dump is not on this machine: pass --store-container <the store's container> to take the dump there"
                    .to_owned(),
            ));
        }
        other => other.map_err(|e| failed("pg_dump", &e.to_string()))?,
    };
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| failed("pg_dump", &e.to_string()))?;
    if !out.status.success() {
        return Err(failed("pg_dump", &String::from_utf8_lossy(&out.stderr)));
    }
    Ok(())
}

async fn bundle(url: &str, repo: &str, into: &Path, required: bool) -> Result<(), Error> {
    if repo != forge::INBOX && repo != forge::BRAIN && !lina_core::goals::valid_area(repo) {
        return Err(Error::Storage(format!(
            "invalid area repository name: {repo}"
        )));
    }
    let clone = into.join("clone");
    let url = url.replace("{repo}", repo);
    let mut c = git();
    c.args(["clone", "--quiet", "--mirror", "--", &url])
        .arg(&clone);
    if let Err(stderr) = finish(&mut c).await {
        let err = ForgeError::Git("clone".to_owned(), stderr.clone());
        if forge::repository_absent(&err) && (repo == forge::BRAIN || !required) {
            return Ok(());
        }
        return Err(failed(&format!("git clone of {repo}"), &stderr));
    }
    let refs = finish(git().arg("--git-dir").arg(&clone).arg("for-each-ref"))
        .await
        .map_err(|e| failed(&format!("git for-each-ref of {repo}"), &e))?;
    if !refs.is_empty() {
        let mut b = git();
        b.arg("--git-dir")
            .arg(&clone)
            .args(["bundle", "create"])
            .arg(into.join(format!("{repo}.bundle")))
            .arg("--all");
        finish(&mut b)
            .await
            .map_err(|e| failed(&format!("git bundle of {repo}"), &e))?;
    }
    Ok(fs::remove_dir_all(&clone)?)
}

fn git() -> Command {
    let mut c = Command::new("git");
    // The person's own setting could open the clone and the bundles to a group.
    c.args(["-c", "core.sharedRepository=umask"]);
    c.env("GIT_TERMINAL_PROMPT", "0");
    c
}

async fn finish(command: &mut Command) -> Result<Vec<u8>, String> {
    let out = command
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn failed(what: &str, stderr: &str) -> Error {
    let lines = stderr.trim().lines();
    let line = lines
        .clone()
        .find(|l| l.contains("fatal:") || l.contains("error:"))
        .or_else(|| lines.last())
        .unwrap_or("no message");
    Error::Storage(format!("{what} failed: {line}"))
}

fn prune(folder: &Path, today: NaiveDate, keep: i64) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|_| entry.path().is_dir()) else {
            continue;
        };
        let (day, partial) = name
            .strip_suffix(".partial")
            .map_or((name, false), |d| (d, true));
        let Some(date) = day
            .parse::<NaiveDate>()
            .ok()
            .filter(|d| d.to_string() == day)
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

fn absent_is_removed(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}
