//! A tool run without its own sandbox changes only its folder, the temporary folders and the tool's own state folders
//! (lina#388). Nothing else holds such a run: its brief and the run rules are words. On Linux Landlock holds it, on
//! macOS a Seatbelt profile; where neither can, the run does not start.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use tokio::process::Command;

use lina_core::runner_tools::{Mode, Tool};

/// The command that starts `binary` for a run of `tool` in `mode`, held to `folders`, the temporary folders and the
/// tool's state when the run is unconfined. The tool's arguments go after it.
pub fn command(binary: &Path, tool: &Tool, mode: Mode, folders: &[&Path]) -> io::Result<Command> {
    let state = match (mode, &tool.unconfined) {
        (Mode::Unconfined, Some(unconfined)) => unconfined.state,
        _ => return Ok(Command::new(binary)),
    };
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("HOME is not set"))?;
    let mut writable: Vec<PathBuf> = folders.iter().map(|folder| folder.to_path_buf()).collect();
    writable.extend([env::temp_dir(), PathBuf::from("/tmp")]);
    writable.extend(state.iter().map(|folder| home.join(folder)));
    // A rule names a folder that exists, as the system walks it.
    let writable = writable
        .into_iter()
        .map(|folder| {
            fs::create_dir_all(&folder)?;
            fs::canonicalize(folder)
        })
        .collect::<io::Result<Vec<_>>>()?;
    held(binary, &writable)
}

#[cfg(target_os = "linux")]
fn held(binary: &Path, writable: &[PathBuf]) -> io::Result<Command> {
    let folders: Vec<&Path> = writable.iter().map(PathBuf::as_path).collect();
    let ruleset = lina_core::wire::landlock::ruleset(&folders)?.ok_or_else(|| {
        io::Error::other("this machine has no Landlock to hold a run without its sandbox")
    })?;
    let mut command = Command::new(binary);
    // SAFETY: `restrict` is two syscalls and no allocation, which may run between fork and exec.
    unsafe {
        command.pre_exec(move || ruleset.restrict());
    }
    Ok(command)
}

#[cfg(target_os = "macos")]
fn held(binary: &Path, writable: &[PathBuf]) -> io::Result<Command> {
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.arg("-p").arg(profile(writable)).arg(binary);
    Ok(command)
}

/// A Seatbelt profile that allows everything but a change outside `writable`, `/dev/null` and terminals.
#[cfg(target_os = "macos")]
fn profile(writable: &[PathBuf]) -> String {
    let quoted = |path: &str| format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""));
    let mut kept: Vec<String> = writable
        .iter()
        .map(|folder| {
            format!(
                "(require-not (subpath {}))",
                quoted(&folder.to_string_lossy())
            )
        })
        .collect();
    kept.extend(
        ["/dev/null", "/dev/tty", "/dev/ptmx"]
            .map(|device| format!("(require-not (literal {}))", quoted(device))),
    );
    // A terminal a tool opens for its commands.
    kept.push(r##"(require-not (regex #"^/dev/ttys[0-9]+$"))"##.to_owned());
    format!(
        "(version 1)\n(allow default)\n(deny file-write* (require-all {}))\n",
        kept.join(" ")
    )
}
