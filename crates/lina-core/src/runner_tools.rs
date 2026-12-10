//! Runner-driven tools, their machine needs, and binary lookup on PATH.

use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::work::Needs;

pub enum Brief {
    Stdin,
    After(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Confined,
    /// Only on `--unconfined` machines when a tool's own sandbox cannot start; runner bounds it to run folders.
    Unconfined,
}

pub struct Unconfined {
    args: &'static [&'static str],
    pub refused: &'static str,
    web: bool,
    /// Home-relative dirs the tool mutates (lina#388), measured per tool so the runner can fence them.
    pub state: &'static [&'static str],
}

pub struct Tool {
    pub name: &'static str,
    binary: &'static str,
    args: &'static [&'static str],
    web: bool,
    pub unconfined: Option<Unconfined>,
    /// True when no flag skips the machine user's rules/memory/settings while keeping sign-in.
    pub reads_user: bool,
    pub brief: Brief,
    continued: &'static [&'static str],
    pub skills: Option<&'static str>,
    pub notes: Option<&'static [&'static str]>,
    pub needs: Needs,
    pub proof: Option<Proof>,
}

pub struct Proof {
    pub brief: &'static str,
    pub file: &'static str,
}

pub const VERSION: &str = "--version";
pub const UPDATE: &str = "update";

const fn unc(
    args: &'static [&'static str],
    refused: &'static str,
    state: &'static [&'static str],
) -> Option<Unconfined> {
    Some(Unconfined {
        args,
        refused,
        web: true,
        state,
    })
}

const fn coding(
    name: &'static str,
    binary: &'static str,
    args: &'static [&'static str],
    web: bool,
    brief: Brief,
    skills: Option<&'static str>,
    unconfined: Option<Unconfined>,
) -> Tool {
    Tool {
        name,
        binary,
        args,
        web,
        unconfined,
        reads_user: true,
        brief,
        continued: &[],
        skills,
        notes: None,
        needs: Needs::NONE,
        proof: None,
    }
}

const fn gpu(
    name: &'static str,
    binary: &'static str,
    brief: &'static str,
    file: &'static str,
) -> Tool {
    Tool {
        name,
        binary,
        args: &[],
        web: false,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &[],
        skills: None,
        notes: None,
        needs: Needs {
            os: None,
            memory: None,
            gpu_memory: Some(8000),
            permissions: Vec::new(),
            steady: true,
            fast_link: false,
        },
        proof: Some(Proof { brief, file }),
    }
}

/// Checked on Linux (lina#1636, lina#1760) with claude 2.1.332, codex-cli 0.172.0, cursor-agent 2026.12.02, agy 1.5.23.
pub const TOOLS: &[Tool] = &[
    // --safe-mode skips user config while keeping OAuth (--bare skips OAuth); ultracode=false avoids 10m bg hangs.
    const {
        let mut t = coding(
            "claude",
            "claude",
            &[
                "-p",
                "--permission-mode",
                "acceptEdits",
                "--allowedTools",
                "WebSearch,WebFetch",
                "--safe-mode",
                "--settings",
                r#"{"ultracode":false}"#,
            ],
            true,
            Brief::Stdin,
            Some(".claude/skills"),
            None,
        );
        t.reads_user = false;
        t.continued = &["--continue"];
        // stream-json in requires stream-json out + --verbose (checked on claude 2.1.332).
        t.notes = Some(&[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ]);
        t
    },
    // --ignore-user-config is omitted because config.toml holds model_provider/endpoints (lina#1800).
    coding(
        "codex",
        "codex",
        &[
            "exec",
            "-c",
            r#"web_search="live""#,
            "--sandbox",
            "workspace-write",
            "--skip-git-repo-check",
            "--ignore-rules",
            "-",
        ],
        true,
        Brief::Stdin,
        Some(".agents/skills"),
        None,
    ),
    // Print mode needs --sandbox enabled so shell commands do not hang on the user's allowlist; --force unlocks web.
    coding(
        "cursor",
        "cursor-agent",
        &[
            "-p",
            "--trust",
            "--sandbox",
            "enabled",
            "--output-format",
            "text",
        ],
        false,
        Brief::After("-p"),
        Some(".cursor/skills"),
        unc(
            &[
                "-p",
                "--trust",
                "--force",
                "--sandbox",
                "disabled",
                "--output-format",
                "text",
            ],
            "Sandbox mode is enabled but not available on this system",
            &[".cursor", ".local/share/cursor-agent"],
        ),
    ),
    // --mode auto falls back silently to default (denying commands) if unavailable; unconfined uses session-only setting.
    coding(
        "antigravity",
        "agy",
        &[
            "-p",
            "--print-timeout",
            "150s",
            "--sandbox",
            "--mode",
            "auto",
        ],
        true,
        Brief::After("-p"),
        Some(".agent/skills"),
        unc(
            &[
                "-p",
                "--print-timeout",
                "150s",
                "--settings",
                r#"{"toolPermission":"always-proceed"}"#,
            ],
            "--mode auto is not available",
            &[".gemini"],
        ),
    ),
    // No aside install was present to inspect; proof marks reads_user until checked.
    coding(
        "aside",
        "aside",
        &["exec"],
        false,
        Brief::After("exec"),
        None,
        None,
    ),
    gpu(
        "transcribe",
        "transcribe",
        "Transcribe the sample this install ships, and write the text to transcript.txt.",
        "transcript.txt",
    ),
    #[cfg(feature = "test-tools")]
    gpu(
        "gpu-stand-in",
        "lina-gpu-stand-in",
        "printf 'made\\n' > made.txt",
        "made.txt",
    ),
];

impl Tool {
    pub fn args(&self, mode: Mode, brief: &str, continued: bool) -> Vec<String> {
        let row = match (mode, &self.unconfined) {
            (Mode::Unconfined, Some(u)) => u.args,
            _ => self.args,
        };
        let mut args = Vec::new();
        for &arg in row {
            args.push(arg.to_owned());
            if matches!(self.brief, Brief::After(flag) if flag == arg) {
                args.push(brief.to_owned());
            }
        }
        if continued {
            args.extend(self.continued.iter().map(|&a| a.to_owned()));
        }
        args
    }

    pub fn reads_web(&self, unconfined: bool) -> bool {
        self.unconfined
            .as_ref()
            .filter(|_| unconfined)
            .map_or(self.web, |u| u.web)
    }
}

fn lookup(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

pub fn takes_notes(name: &str) -> bool {
    lookup(name).is_some_and(|t| t.notes.is_some())
}

pub fn reads_web(name: &str, unconfined: bool) -> bool {
    lookup(name).is_some_and(|t| t.reads_web(unconfined))
}

pub fn needs(name: &str) -> Needs {
    lookup(name).map(|t| t.needs.clone()).unwrap_or_default()
}

/// Scans PATH only because the runner is a standalone binary without Python's resolver.
pub fn found() -> Vec<(&'static Tool, PathBuf)> {
    let dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    let ok = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    TOOLS
        .iter()
        .filter_map(|tool| {
            dirs.iter()
                .map(|d| d.join(tool.binary))
                .find(|p| ok(p))
                .map(|p| (tool, p))
        })
        .collect()
}
