//! The coding tools a runner drives, and where it finds their binaries.

use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// How the brief reaches a tool.
pub enum Brief {
    Stdin,
    /// As the argument right after this one.
    After(&'static str),
}

pub struct Tool {
    pub name: &'static str,
    binary: &'static str,
    /// The arguments of an unattended run.
    args: &'static [&'static str],
    pub brief: Brief,
    /// Added when the run continues in a folder an earlier run of the task left.
    continued: &'static [&'static str],
    /// The tool's project skills folder, relative to work/, if it has one. Like the run arguments, these are not proven
    /// on a signed-in machine yet (open point 4 of the build 3 design: proven by asking the tool to name a rendered
    /// skill).
    pub skills: Option<&'static str>,
}

/// What every vendor's tool takes to say its version.
pub const VERSION: &str = "--version";

/// What every vendor's tool takes to update itself.
pub const UPDATE: &str = "update";

/// The tools in the order a runner offers them. These are the unattended runs of the build 3 design, carried from the
/// Python tree; none is proven on a signed-in machine yet, which W8 and W12 of the design do.
pub const TOOLS: [Tool; 5] = [
    Tool {
        name: "claude",
        binary: "claude",
        args: &["-p", "--permission-mode", "acceptEdits"],
        brief: Brief::Stdin,
        continued: &["--continue"],
        skills: Some(".claude/skills"),
    },
    Tool {
        name: "codex",
        binary: "codex",
        // From `codex exec --help` of codex-cli 0.172.0, which no longer takes --full-auto: exec never asks, and the
        // workspace-write sandbox lets commands write only inside the folder.
        args: &["exec", "--sandbox", "workspace-write", "--skip-git-repo-check", "-"],
        brief: Brief::Stdin,
        continued: &[],
        skills: Some(".agents/skills"),
    },
    Tool {
        name: "cursor",
        binary: "cursor-agent",
        args: &["-p", "--trust", "--output-format", "text"],
        brief: Brief::After("-p"),
        continued: &[],
        skills: Some(".cursor/skills"),
    },
    Tool {
        name: "antigravity",
        binary: "agy",
        args: &["-p", "--print-timeout", "150s"],
        brief: Brief::After("-p"),
        continued: &[],
        skills: Some(".agent/skills"),
    },
    Tool {
        name: "aside",
        binary: "aside",
        args: &["exec"],
        brief: Brief::After("exec"),
        continued: &[],
        skills: None,
    },
];

impl Tool {
    /// The arguments of one run: the brief goes in after its flag, and the continue arguments go last.
    pub fn args(&self, brief: &str, continued: bool) -> Vec<String> {
        let mut args = Vec::new();
        for &arg in self.args {
            args.push(arg.to_owned());
            if matches!(self.brief, Brief::After(flag) if flag == arg) {
                args.push(brief.to_owned());
            }
        }
        if continued {
            args.extend(self.continued.iter().map(|&arg| arg.to_owned()));
        }
        args
    }
}

fn executable(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// The tools whose binary is on the runner's PATH, in table order, each with that binary. PATH is the only place
/// looked in, as when the system starts a command: the runner is one binary on a machine with no Python, so it cannot
/// ask hermes_platform's resolver, and it keeps no folder table of its own beside that one. A tool installed in a
/// user folder is found when that folder is on the PATH the runner is started with.
pub fn found() -> Vec<(&'static Tool, PathBuf)> {
    let dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect())
        .unwrap_or_default();
    TOOLS
        .iter()
        .filter_map(|tool| {
            dirs.iter()
                .map(|dir| dir.join(tool.binary))
                .find(|path| executable(path))
                .map(|path| (tool, path))
        })
        .collect()
}
