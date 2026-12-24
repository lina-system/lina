//! The PostgreSQL tools and git, as `storage backup` and `storage restore` run them.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Stdio;
use std::{fs, io};

use tokio::process::Command;
use tokio_postgres::Config;
use tokio_postgres::config::Host;

use crate::Error;

/// `tool` of this machine, or with `container` the one in the store's container: an install whose store runs in
/// Docker has no PostgreSQL tools on the host (docs/operations/install.md, Upgrade).
pub fn postgres(config: &Config, container: Option<&str>, tool: &str) -> Command {
    let mut cmd = match container {
        Some(name) => {
            let mut c = Command::new("docker");
            c.arg("exec");
            // Only a restore reads its input. Without the flag docker leaves it closed.
            if tool == "pg_restore" {
                c.arg("--interactive");
            }
            c.args(["--env", "PGPASSWORD", name, tool]);
            c
        }
        None => Command::new(tool),
    };
    cmd.arg("--no-password");
    // In the container the DSN's host and port are this machine's: its tools take the container's own socket.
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
    cmd
}

/// `pg_restore` 17 and later starts with this setting, which an older store does not know. It goes on after the store's
/// refusal and counts it, so one ignored error with this command is a whole restore.
const NEWER_SETTING: &str = "Command was: SET transaction_timeout = 0;";

/// Runs a command of [`postgres`]. `there` ends the advice given when this machine lacks the tool.
pub async fn run_postgres(
    mut cmd: Command,
    tool: &str,
    container: Option<&str>,
    there: &str,
) -> Result<(), Error> {
    // Its messages are read below.
    cmd.env("LC_ALL", "C").stderr(Stdio::piped());
    let child = match cmd.kill_on_drop(true).spawn() {
        Err(e) if e.kind() == io::ErrorKind::NotFound && container.is_none() => {
            return Err(Error::Storage(format!(
                "{tool} is not on this machine: pass --store-container <the store's container> to {there}"
            )));
        }
        other => other.map_err(|e| failed(tool, &e.to_string()))?,
    };
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| failed(tool, &e.to_string()))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    match said.split_once(NEWER_SETTING) {
        Some((_, rest)) if rest.trim() == "pg_restore: warning: errors ignored on restore: 1" => {
            Ok(())
        }
        Some((_, rest)) => Err(failed(tool, rest)),
        None => Err(failed(tool, &said)),
    }
}

pub fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

pub fn git() -> Command {
    let mut c = Command::new("git");
    c.env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE");
    c
}

pub async fn finish(command: &mut Command) -> Result<Vec<u8>, String> {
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

pub fn failed(what: &str, stderr: &str) -> Error {
    let lines = stderr.trim().lines();
    let line = lines
        .clone()
        .find(|l| l.contains("fatal:") || l.contains("error:"))
        .or_else(|| lines.last())
        .unwrap_or("no message");
    Error::Storage(format!("{what} failed: {line}"))
}

pub fn absent_is_removed(removed: io::Result<()>) -> io::Result<()> {
    match removed {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Returns once a power loss cannot take what `path` holds.
pub fn to_disk(path: &Path) -> io::Result<()> {
    let found = fs::symlink_metadata(path)?;
    if found.is_dir() {
        for entry in fs::read_dir(path)? {
            to_disk(&entry?.path())?;
        }
    } else if !found.is_file() {
        return Ok(());
    }
    // A folder too: it holds the names.
    lina_core::backup::sync(&fs::File::open(path)?)
}

/// Returns once a power loss cannot take the name of `path`.
pub fn name_to_disk(path: &Path) -> io::Result<()> {
    path.parent()
        .map_or(Ok(()), |folder| fs::File::open(folder)?.sync_all())
}

/// Removes what a restore made, read-only folders of the set included.
pub fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => {
            if found.permissions().mode() & 0o700 != 0o700 {
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
            for entry in fs::read_dir(path)? {
                remove(&entry?.path())?;
            }
            fs::remove_dir(path)
        }
        Ok(_) => fs::remove_file(path),
        Err(e) => absent_is_removed(Err(e)),
    }
}
