//! The Rust `lina` entry.
//!
//! It decides once per invocation whether a command runs native or is handed to the Python entry,
//! the file named `hermes` beside it. A handoff replaces the process, so Python sees the same
//! arguments, environment, standard streams and process id.

#[cfg(not(unix))]
compile_error!(
    "the lina entry replaces its process with the Python entry, which needs a Unix exec"
);

pub mod argv;
pub mod dotenv;
pub mod env;
pub mod family;
pub mod handoff;
pub mod home;
pub mod install;
pub mod record;
pub mod selector;

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde::Serialize;

use crate::argv::Switch;
use crate::env::Env;
use crate::family::{Context, Invocation, REGISTRY, Route, decide};
use crate::install::Install;
use crate::record::Record;

pub const BUILD_SHA: &str = env!("LINA_CLI_BUILD_SHA");
pub const TARGET: &str = env!("LINA_CLI_TARGET");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Impl {
    Python,
    Rust,
}

/// Why the decision ended where it did. Part of the `--print-entry` contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    LauncherSwitch,
    /// Reserved for the environment switch, which waits for a decision on #1155. The entry never
    /// answers it today.
    Env,
    Default,
    Selector,
    Unported,
    Gate,
    InstallBusy,
    BuildMismatch,
    HomeUndecided,
    ConfigUnreadable,
}

/// An error that says a path is not there: it is missing, or a parent of it is a file.
pub(crate) fn absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Reads the file at `path`, following symlinks, when it is a regular file. Opening a FIFO waits
/// for a writer and a device may never end, so any other kind is an error that is not `absent`.
pub(crate) fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    if !fs::metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    fs::read(path)
}

/// A character Python's `str.strip()` drops: Unicode white space and the separators U+001C to
/// U+001F.
pub(crate) fn python_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Runs one invocation with `args`, the arguments after the program name, and returns the exit
/// status. A handoff does not return.
pub fn main(args: Vec<OsString>) -> u8 {
    let exe = match std::env::current_exe().and_then(fs::canonicalize) {
        Ok(exe) => exe,
        Err(error) => {
            let _ = writeln!(
                io::stderr(),
                "lina: cannot resolve the entry's own path: {error}"
            );
            return 2;
        }
    };
    let install = Install::of(&exe);
    let env = Env::from_process();
    let print = argv::launcher_switch(&args) == Some(Switch::PrintEntry);
    let invocation = Invocation {
        args: if print { &args[1..] } else { &args },
        env: &env,
        install: &install,
        build_sha: BUILD_SHA,
    };
    let decision = decide(&invocation, REGISTRY);
    if print {
        let record = Record::new(&decision, BUILD_SHA, TARGET, &install.python_entry);
        let line = serde_json::to_string(&record).expect("a record of strings serialises");
        // A reader that has gone, or a full disk, fails the answer without a panic.
        let mut stdout = io::stdout().lock();
        return match writeln!(stdout, "{line}").and_then(|()| stdout.flush()) {
            Ok(()) => 0,
            Err(_) => 1,
        };
    }
    match (decision.route, decision.home) {
        (Route::Rust(family), Some(home)) => {
            let args: Vec<String> = args
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            (family.run)(&Context { home }, &args)
        }
        _ => handoff::exec(&install.python_entry, &exe, &args),
    }
}
