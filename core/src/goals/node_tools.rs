//! Node-driven tools, their node needs, and binary lookup on PATH.

use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::goals::Needs;

pub enum Brief {
    Stdin,
    After(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Confined,
    /// Only on `--unconfined` nodes when a tool's own sandbox cannot start; the node bounds it to run folders.
    Unconfined,
}

pub struct Unconfined {
    args: &'static [&'static str],
    pub refused: &'static str,
    web: bool,
    /// Home-relative dirs the tool mutates (lina#388), measured per tool so the node can fence them.
    pub state: &'static [&'static str],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Engine,
    CodingApp,
    Machine,
    /// An external agent (lina#1822): pinned, enabled per node, named by a goal on a task and never a default.
    Agent,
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
    pub kind: Kind,
    /// The exact line `--version` must print (lina#1823). The node offers a pinned tool at that version only and never
    /// runs its vendor's updater, so nothing moves it but a change of this line.
    pub pin: Option<&'static str>,
    /// The tool reaches models only through the run's relay, which the node hands it as `OPENAI_BASE_URL`, the claim as
    /// `OPENAI_API_KEY` and the model as `LINA_MODEL`, so its calls land in the run's ledger (lina#1825).
    pub models: bool,
    /// Files the node writes into the tool's private home before it starts, with [`BASE_URL`] and [`MODEL`] put in.
    pub home_files: &'static [(&'static str, &'static str)],
}

pub enum Proof {
    /// The tool is briefed to make `file`, and its run ends with the file made.
    Run {
        brief: &'static str,
        file: &'static str,
    },
    /// The tool starts with no model, says hello on its frame pipe at the protocol version the core speaks,
    /// and ends cleanly when its input closes.
    Handshake,
    /// The pinned version is the proof: the tool asks models only through a run's relay, which a check has none of.
    Version,
}

pub const VERSION: &str = "--version";
pub const UPDATE: &str = "update";
/// The engine's tool name, which runs, settings and node reports store. It stays `lina-engine` after the program's
/// rename to `lina-agent-runtime`.
pub const ENGINE: &str = "lina-engine";
/// The engine's program from before the rename, which a node runs while its `PATH` has no `lina-agent-runtime`.
const FORMER_ENGINE_BINARY: &str = "lina-engine";
pub const SHELL: &str = "shell";
pub const OMO: &str = "omo";
/// Put in an argument or a home file: the run's model, and the base URL of the run's relay.
pub const MODEL: &str = "{model}";
pub const BASE_URL: &str = "{base_url}";

/// omo's provider for the run's relay. `baseUrl` must be literal; omo reads `$OPENAI_API_KEY` from its environment,
/// so the claim is never written to a file.
const OMO_MODELS: &str = r#"{"providers":{"lina":{"name":"LINA","api":"openai-completions","baseUrl":"{base_url}","apiKey":"$OPENAI_API_KEY","models":[{"id":"{model}","name":"{model}"}]}}}"#;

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
        kind: Kind::CodingApp,
        pin: None,
        models: false,
        home_files: &[],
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
            gpu_vendor: None,
            permissions: Vec::new(),
            steady: true,
            fast_link: false,
            preview: false,
        },
        proof: Some(Proof::Run { brief, file }),
        kind: Kind::Machine,
        pin: None,
        models: false,
        home_files: &[],
    }
}

/// Checked on Linux (lina#1636, lina#1760) with claude 2.1.332, codex-cli 0.172.0, cursor-agent 2026.12.02, agy 1.5.23.
pub const TOOLS: &[Tool] = &[
    Tool {
        name: ENGINE,
        binary: "lina-agent-runtime",
        args: &["lina"],
        web: false,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &[],
        skills: None,
        notes: None,
        needs: Needs::NONE,
        proof: Some(Proof::Handshake),
        kind: Kind::Engine,
        pin: None,
        models: false,
        home_files: &[],
    },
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
    Tool {
        name: SHELL,
        binary: "sh",
        args: &[],
        web: false,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &[],
        skills: None,
        notes: None,
        needs: Needs::NONE,
        proof: Some(Proof::Run {
            brief: "printf 'ok\\n' > proof.txt\n",
            file: "proof.txt",
        }),
        kind: Kind::Machine,
        pin: None,
        models: false,
        home_files: &[],
    },
    gpu(
        "transcribe",
        "transcribe",
        "Transcribe the sample this install ships, and write the text to transcript.txt.",
        "transcript.txt",
    ),
    // The first external agent (lina#1826). It has no sandbox of its own, so the node holds its writes to the run.
    Tool {
        name: OMO,
        binary: "omo",
        args: &[
            "-p",
            "--no-session",
            "--provider",
            "lina",
            "--model",
            MODEL,
            "-",
        ],
        web: true,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &[],
        skills: None,
        notes: None,
        needs: Needs::NONE,
        proof: Some(Proof::Version),
        kind: Kind::Agent,
        pin: Some("omo 5.1.148 (engine: senpi 2026.12.18; scheme nodef)"),
        models: true,
        home_files: &[(".omo/agent/models.json", OMO_MODELS)],
    },
    #[cfg(feature = "test-tools")]
    gpu(
        "gpu-stand-in",
        "lina-gpu-stand-in",
        "printf 'made\\n' > made.txt",
        "made.txt",
    ),
    #[cfg(feature = "test-tools")]
    Tool {
        name: "pinned-stand-in",
        binary: "lina-pinned-stand-in",
        args: &[],
        web: false,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &[],
        skills: None,
        notes: None,
        needs: Needs::NONE,
        proof: Some(Proof::Run {
            brief: "printf 'ok\\n' > proof.txt\n",
            file: "proof.txt",
        }),
        kind: Kind::Agent,
        pin: Some("pinned-stand-in 1.0.0"),
        models: false,
        home_files: &[],
    },
    #[cfg(feature = "test-tools")]
    Tool {
        name: "routed-stand-in",
        binary: "lina-routed-stand-in",
        args: &[],
        web: false,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &[],
        skills: None,
        notes: None,
        needs: Needs::NONE,
        proof: Some(Proof::Run {
            brief: "printf 'ok\\n' > proof.txt\n",
            file: "proof.txt",
        }),
        kind: Kind::Machine,
        pin: None,
        models: true,
        home_files: &[],
    },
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

    /// Why the tool may not run at the version `found` (`None` when it could not be read), or `None` when it may.
    pub fn off_pin(&self, found: Option<&str>) -> Option<String> {
        differs(self.pin?, found)
    }
}

fn differs(pin: &str, found: Option<&str>) -> Option<String> {
    if found == Some(pin) {
        return None;
    }
    Some(match found {
        Some(found) => {
            // The line is whatever the program printed: an owner reads it, and the store takes no NUL.
            let shown: String = found
                .chars()
                .take(200)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            format!("installed {shown}, pinned {pin}")
        }
        None => format!("installed version unknown, pinned {pin}"),
    })
}

/// [`Tool::off_pin`] of the tool a run names, with that name; a tool with no pin runs at any version. A run keeps the
/// version its first start recorded (`first`), so a pin that moved since applies to new runs only.
pub(super) fn off_pin(name: &str, first: Option<&str>, found: Option<&str>) -> Option<String> {
    let pin = lookup(name)?.pin?;
    let why = differs(first.unwrap_or(pin), found)?;
    Some(format!("{name}: {why}"))
}

fn lookup(name: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.name == name)
}

pub fn routes_models(name: &str) -> bool {
    lookup(name).is_some_and(|t| t.models)
}

/// The tools whose runs ask models through the run's relay: the engine and every row that routes its models.
pub fn asking() -> Vec<&'static str> {
    TOOLS
        .iter()
        .filter(|t| t.kind == Kind::Engine || t.models)
        .map(|t| t.name)
        .collect()
}

pub fn takes_notes(name: &str) -> bool {
    name == ENGINE || takes_answer_file(name)
}

pub(super) fn takes_answer_file(name: &str) -> bool {
    lookup(name).is_some_and(|t| t.notes.is_some())
}

pub fn reads_web(name: &str, unconfined: bool) -> bool {
    lookup(name).is_some_and(|t| t.reads_web(unconfined))
}

pub fn outside(name: &str) -> bool {
    lookup(name).is_some_and(|t| t.kind == Kind::CodingApp)
}

pub fn is_agent(name: &str) -> bool {
    lookup(name).is_some_and(|t| t.kind == Kind::Agent)
}

pub fn is_machine(name: &str) -> bool {
    lookup(name).is_some_and(|t| t.kind == Kind::Machine)
}

pub fn for_new_work(named: Option<&str>) -> String {
    match named {
        Some(name) if !outside(name) => name.to_owned(),
        _ => ENGINE.to_owned(),
    }
}

/// The tool a run that names none takes on a node offering `tools`: the engine when offered, else (runs queued
/// before the engine existed) the first non-machine tool that needs nothing.
pub fn default_of(tools: &[String]) -> Option<&str> {
    let plain = |t: &&str| needs(t).is_empty() && !is_machine(t) && !is_agent(t);
    tools
        .iter()
        .map(String::as_str)
        .find(|&t| t == ENGINE)
        .or_else(|| tools.iter().map(String::as_str).find(plain))
}

pub fn needs(name: &str) -> Needs {
    lookup(name).map(|t| t.needs.clone()).unwrap_or_default()
}

pub fn found() -> Vec<(&'static Tool, PathBuf)> {
    let dirs: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    found_in(&dirs)
}

/// The tools whose program one of `dirs` holds. The engine's current program anywhere on the path wins over the former.
fn found_in(dirs: &[PathBuf]) -> Vec<(&'static Tool, PathBuf)> {
    let ok = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    TOOLS
        .iter()
        .filter_map(|tool| {
            let former = (tool.name == ENGINE).then_some(FORMER_ENGINE_BINARY);
            std::iter::once(tool.binary)
                .chain(former)
                .find_map(|binary| dirs.iter().map(|d| d.join(binary)).find(|p| ok(p)))
                .map(|p| (tool, p))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        Brief, ENGINE, Kind, Mode, OMO, SHELL, TOOLS, default_of, for_new_work, found_in,
        is_machine, outside,
    };

    #[test]
    fn a_node_runs_the_renamed_engine_and_else_the_one_from_before_the_rename() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = std::env::temp_dir().join(format!("node-tools-{}", std::process::id()));
        let (first, second) = (root.join("first"), root.join("second"));
        for dir in [&first, &second] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let install = |dir: &std::path::Path, name: &str| {
            let path = dir.join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let engine = |dirs: &[std::path::PathBuf]| {
            found_in(dirs)
                .into_iter()
                .find(|(t, _)| t.name == ENGINE)
                .map(|(_, p)| p)
        };
        let dirs = [first.clone(), second.clone()];
        assert_eq!(engine(&dirs), None);
        let former = install(&first, "lina-engine");
        assert_eq!(engine(&dirs), Some(former));
        let renamed = install(&second, "lina-agent-runtime");
        assert_eq!(engine(&dirs), Some(renamed));
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A run claimed again after its usage limit counts the answers its claim gives as read (crate::goals::answers),
    // which holds only while a continued session gets the brief, and with it the answers file, as a new one does.
    #[test]
    fn a_continued_run_is_given_its_brief_as_a_new_one_is() {
        for tool in TOOLS.iter().filter(|t| matches!(t.brief, Brief::After(_))) {
            for mode in [Mode::Confined, Mode::Unconfined] {
                for continued in [false, true] {
                    let args = tool.args(mode, "the brief", continued);
                    assert!(
                        args.iter().any(|a| a == "the brief"),
                        "{} {continued}",
                        tool.name
                    );
                }
            }
        }
    }

    #[test]
    fn shell_is_registered_as_explicit_machine_tool_and_keeps_engine_default() {
        let shell = TOOLS
            .iter()
            .find(|t| t.name == SHELL)
            .expect("shell tool registered");
        assert!(shell.kind == Kind::Machine);
        assert!(shell.needs.is_empty());
        assert!(is_machine(SHELL));
        assert!(!outside(SHELL));
        assert_eq!(for_new_work(None), ENGINE);
        assert_eq!(for_new_work(Some("claude")), ENGINE);
        assert_eq!(for_new_work(Some(SHELL)), SHELL);
        assert_eq!(default_of(&[SHELL.to_owned()]), None);
        assert_eq!(
            default_of(&[SHELL.to_owned(), ENGINE.to_owned()]),
            Some(ENGINE)
        );
    }

    // lina#1826: omo runs only on a task a goal names it for. A run that names no tool never falls to it, even on a node
    // that offers nothing else, and every other outside app named on a task still runs on the engine.
    #[test]
    fn omo_is_taken_only_when_named_and_never_as_a_default() {
        assert_eq!(for_new_work(Some(OMO)), OMO);
        assert_eq!(for_new_work(None), ENGINE);
        for outside in ["claude", "codex", "cursor", "antigravity"] {
            assert_eq!(for_new_work(Some(outside)), ENGINE, "{outside}");
        }
        assert_eq!(default_of(&[OMO.to_owned()]), None);
        assert_eq!(
            default_of(&[OMO.to_owned(), ENGINE.to_owned()]),
            Some(ENGINE)
        );
    }
}
