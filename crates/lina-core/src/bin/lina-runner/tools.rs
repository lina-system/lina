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
}

/// The tools in the order a runner offers them. These are the unattended runs of the build 3 design, carried from the
/// Python tree; none is proven on a signed-in machine yet, which W8 and W12 of the design do.
pub const TOOLS: [Tool; 5] = [
    Tool {
        name: "claude",
        binary: "claude",
        args: &["-p", "--permission-mode", "acceptEdits"],
        brief: Brief::Stdin,
        continued: &["--continue"],
    },
    Tool {
        name: "codex",
        binary: "codex",
        args: &["exec", "--full-auto", "-"],
        brief: Brief::Stdin,
        continued: &[],
    },
    Tool {
        name: "cursor",
        binary: "cursor-agent",
        args: &["-p", "--trust", "--output-format", "text"],
        brief: Brief::After("-p"),
        continued: &[],
    },
    Tool {
        name: "antigravity",
        binary: "agy",
        args: &["-p", "--print-timeout", "150s"],
        brief: Brief::After("-p"),
        continued: &[],
    },
    Tool {
        name: "aside",
        binary: "aside",
        args: &["exec"],
        brief: Brief::After("exec"),
        continued: &[],
    },
];

/// The user folders that hermes_platform/resolver/known_dirs.py lists for these tools outside PATH: user_local_bin and
/// node_tool_dirs, under the home folder.
const USER_DIRS: [&str; 4] = [".local/bin", ".npm-global/bin", ".bun/bin", ".volta/bin"];

/// homebrew_dirs of known_dirs.py.
#[cfg(target_os = "macos")]
const SYSTEM_DIRS: &[&str] = &["/opt/homebrew/bin", "/usr/local/bin"];
#[cfg(not(target_os = "macos"))]
const SYSTEM_DIRS: &[&str] = &[];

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

/// The tools whose binary is on PATH or in a known folder, in table order, each with that binary.
pub fn found() -> Vec<(&'static Tool, PathBuf)> {
    let mut dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|path| env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = env::home_dir() {
        dirs.extend(USER_DIRS.iter().map(|dir| home.join(dir)));
    }
    dirs.extend(SYSTEM_DIRS.iter().map(PathBuf::from));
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
