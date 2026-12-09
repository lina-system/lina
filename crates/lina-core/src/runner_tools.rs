//! The tools a runner drives, what each needs of a machine, and where it finds their binaries.

use std::env;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::work::Needs;

/// How the brief reaches a tool.
pub enum Brief {
    Stdin,
    /// As the argument right after this one.
    After(&'static str),
}

/// Whether a tool's runs are held by its own sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Confined,
    /// Without the sandbox, which this machine cannot start; only on a machine joined with `--unconfined`, and held by
    /// the runner to the run's folders instead.
    Unconfined,
}

/// A tool's run without its sandbox.
pub struct Unconfined {
    args: &'static [&'static str],
    /// What the tool writes when this machine cannot start its sandbox.
    pub refused: &'static str,
    /// Whether this run reads the public web.
    web: bool,
    /// The folders under the home folder the tool keeps its own state in: with the run's folder and the temporary
    /// folders, the only places such a run may change (lina#388). Measured with a real run of each tool.
    pub state: &'static [&'static str],
}

pub struct Tool {
    pub name: &'static str,
    binary: &'static str,
    /// The arguments of an unattended run, held by the tool's own sandbox when it has one.
    args: &'static [&'static str],
    /// Whether a confined run reads the public web with the tool's own search and page fetch.
    web: bool,
    /// None for a tool whose run is the same on every machine.
    pub unconfined: Option<Unconfined>,
    /// The row has no switch that leaves out the machine user's own instruction files, memory and settings and still
    /// keeps the tool's sign-in. A proof that passes marks the tool in the machine's facts.
    pub reads_user: bool,
    pub brief: Brief,
    /// Added when the run continues in a folder an earlier run of the task left.
    continued: &'static [&'static str],
    /// The tool's project skills folder, relative to work/, if it has one. Like the run arguments, these are not proven
    /// on a signed-in machine yet (open point 4 of the build 3 design: proven by asking the tool to name a rendered
    /// skill).
    pub skills: Option<&'static str>,
    /// Added to a run's arguments when the tool takes messages on stdin while it runs, one JSON line each, and writes
    /// JSON lines; None for a tool that cannot take a message while it runs, which gets no note (lina#1404).
    pub notes: Option<&'static [&'static str]>,
    /// What the program always needs of a machine, joined into the needs of every task that names it. A tool whose row
    /// has needs takes only the runs that name it.
    pub needs: Needs,
    /// The tool's own proof, for a program that does not run commands from a brief; None for the coding tools' proof.
    pub proof: Option<Proof>,
}

/// The smallest real job of a program: the proof passes when it ends with code 0 within the proof's time limit and
/// leaves `file`, not empty, in its folder (docs/design/work-machines.md#proof-for-a-gpu-tool).
pub struct Proof {
    pub brief: &'static str,
    pub file: &'static str,
}

/// What every vendor's tool takes to say its version.
pub const VERSION: &str = "--version";

/// What every vendor's tool takes to update itself.
pub const UPDATE: &str = "update";

/// The tools in the order a runner offers them, each an unattended run of the build 3 design. Checked on Linux
/// (lina#1636) with claude 2.1.332, codex-cli 0.172.0, cursor-agent 2026.11.30 and 2026.12.02, and agy 1.5.23. Each
/// tool's own web search and page fetch run unasked (lina#1696): reading the public web sends, buys and changes nothing.
/// What a start reads of the machine user's own files was checked (lina#1760) with claude 2.1.332, codex-cli 0.172.0,
/// cursor-agent 2026.12.02 and agy 1.5.20. No version of aside was there to check.
pub const TOOLS: &[Tool] = &[
    Tool {
        name: "claude",
        binary: "claude",
        // -p refuses every tool call that would prompt, WebSearch and WebFetch among them, unless it is allowed.
        // --safe-mode, from `claude --help` of 2.1.332: CLAUDE.md and the rest of the machine user's customizations
        // are off, auto-memory with them, and auth still works. --bare is not used: it never reads OAuth or the
        // keychain. The brief still names the skills this runner wrote into the task's folder.
        // --settings, from the same help, loads settings for this run. `ultracode` is standing workflow
        // orchestration, and --safe-mode leaves it on when the machine user's settings have it. A workflow starts
        // background agents that print mode stops after ten minutes, so the run ends with nothing written. Off, the
        // run does its work in this process.
        args: &[
            "-p",
            "--permission-mode",
            "acceptEdits",
            "--allowedTools",
            "WebSearch,WebFetch",
            "--safe-mode",
            "--settings",
            r#"{"ultracode":false}"#,
        ],
        web: true,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &["--continue"],
        skills: Some(".claude/skills"),
        needs: Needs::NONE,
        proof: None,
        // From `claude --help` of 2.1.332, checked with a run: a user message sent while a tool call runs is taken at
        // the next step, after that call ends. The tool reads until stdin closes, and stream-json in needs it out.
        notes: Some(&[
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ]),
    },
    Tool {
        name: "codex",
        binary: "codex",
        // From `codex exec --help` of codex-cli 0.172.0, which no longer takes --full-auto: exec never asks, and the
        // workspace-write sandbox lets commands write only inside the folder. Its web search defaults to a cached
        // index; live reaches the web through the tool's own search and page opening, while commands stay offline.
        // --ignore-rules, from `codex exec --help` of codex-cli 0.172.0, loads no execpolicy .rules. The tool reads
        // $CODEX_HOME/config.toml and $CODEX_HOME/AGENTS.md (lina#1800). --ignore-user-config is not used: config.toml
        // also says how the tool reaches its model (model_provider and [model_providers.*]), and without it a machine
        // set up through a provider falls back to a sign-in it does not have. No flag of this version skips
        // AGENTS.md while keeping that setup: project_doc_max_bytes = 0 skips only project files. The proof marks the
        // tool.
        args: &[
            "exec",
            "-c",
            r#"web_search="live""#,
            "--sandbox",
            "workspace-write",
            "--skip-git-repo-check",
            "--ignore-rules",
            "-",
        ],
        web: true,
        unconfined: None,
        reads_user: true,
        brief: Brief::Stdin,
        continued: &[],
        skills: Some(".agents/skills"),
        needs: Needs::NONE,
        proof: None,
        notes: None,
    },
    Tool {
        name: "cursor",
        binary: "cursor-agent",
        // Sandbox mode runs each command in the sandbox, held to the folder, so the run does not hang on the
        // allowlist of the person's own config, which in print mode refuses every shell command not on it. Print mode
        // allows the web search and fetch only with --force, which also lets commands run outside the sandbox, so
        // only the unconfined run reads the web. `cursor-agent --help` of 2026.12.02 has no flag that skips the
        // machine user's rules, memory or settings. The proof marks the tool.
        args: &[
            "-p",
            "--trust",
            "--sandbox",
            "enabled",
            "--output-format",
            "text",
        ],
        web: false,
        unconfined: Some(Unconfined {
            // --force runs every command the person's rules do not deny, and the tool's web search and fetch. The
            // runner holds what it changes to the run's folders (`state`).
            args: &[
                "-p",
                "--trust",
                "--force",
                "--sandbox",
                "disabled",
                "--output-format",
                "text",
            ],
            refused: "Sandbox mode is enabled but not available on this system",
            web: true,
            state: &[".cursor", ".local/share/cursor-agent"],
        }),
        reads_user: true,
        brief: Brief::After("-p"),
        continued: &[],
        skills: Some(".cursor/skills"),
        needs: Needs::NONE,
        proof: None,
        notes: None,
    },
    Tool {
        name: "antigravity",
        binary: "agy",
        // Auto mode approves edits inside the folder and runs commands in the terminal sandbox. Where that sandbox
        // cannot start, it says so and goes on in the default mode, which denies every command in print mode. Its web
        // search runs unasked in every mode. `agy --help` of 1.5.20, and the settings keys its documentation lists,
        // have no switch that skips ~/.gemini/GEMINI.md or the other global rules and still keeps the sign-in. The
        // proof marks the tool.
        args: &[
            "-p",
            "--print-timeout",
            "150s",
            "--sandbox",
            "--mode",
            "auto",
        ],
        web: true,
        unconfined: Some(Unconfined {
            // always-proceed for this session only, never saved: commands run unasked, held by the runner to the
            // run's folders (`state`), file writes outside the folder are refused by the tool too, and page reads run
            // unasked.
            args: &[
                "-p",
                "--print-timeout",
                "150s",
                "--settings",
                r#"{"toolPermission":"always-proceed"}"#,
            ],
            refused: "--mode auto is not available",
            web: true,
            state: &[".gemini"],
        }),
        reads_user: true,
        brief: Brief::After("-p"),
        continued: &[],
        skills: Some(".agent/skills"),
        needs: Needs::NONE,
        proof: None,
        notes: None,
    },
    Tool {
        name: "aside",
        binary: "aside",
        // No version of aside was present to read its help, so no switch is known. The proof marks the tool until a
        // checked version shows one.
        args: &["exec"],
        web: false,
        unconfined: None,
        reads_user: true,
        brief: Brief::After("exec"),
        continued: &[],
        skills: None,
        needs: Needs::NONE,
        proof: None,
        notes: None,
    },
    // Bulk transcription, the first shipped GPU program (lina#1606). No install was here to check, so the row is the
    // contract: the brief on standard input, and the proof is that sample job. 8000 MiB is the least it asks for, the
    // floor the GPU proof was built against, and steady, because a bulk run is long. The sample and the model files
    // come with the install.
    Tool {
        name: "transcribe",
        binary: "transcribe",
        args: &[],
        web: false,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &[],
        skills: None,
        needs: Needs {
            os: None,
            memory: None,
            gpu_memory: Some(8000),
            permissions: Vec::new(),
            steady: true,
            fast_link: false,
        },
        proof: Some(Proof {
            brief: "Transcribe the sample this install ships, and write the text to transcript.txt.",
            file: "transcript.txt",
        }),
        notes: None,
    },
    // A GPU program for the tests: a stand-in installed under this name runs its brief as a shell script.
    #[cfg(feature = "test-tools")]
    Tool {
        name: "gpu-stand-in",
        binary: "lina-gpu-stand-in",
        args: &[],
        web: false,
        unconfined: None,
        reads_user: false,
        brief: Brief::Stdin,
        continued: &[],
        skills: None,
        needs: Needs {
            os: None,
            memory: None,
            gpu_memory: Some(8000),
            permissions: Vec::new(),
            steady: true,
            fast_link: false,
        },
        proof: Some(Proof {
            brief: "printf 'made\\n' > made.txt",
            file: "made.txt",
        }),
        notes: None,
    },
];

impl Tool {
    /// The arguments of one run: the brief goes in after its flag, and the continue arguments go last.
    pub fn args(&self, mode: Mode, brief: &str, continued: bool) -> Vec<String> {
        let row = match (mode, &self.unconfined) {
            (Mode::Unconfined, Some(unconfined)) => unconfined.args,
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
            args.extend(self.continued.iter().map(|&arg| arg.to_owned()));
        }
        args
    }

    /// Whether a run reads the public web when the machine runs this tool unconfined. A tool with no unconfined row
    /// keeps its confined run, which is the one that machine still gets.
    pub fn reads_web(&self, unconfined: bool) -> bool {
        if unconfined {
            self.unconfined
                .as_ref()
                .map(|row| row.web)
                .unwrap_or(self.web)
        } else {
            self.web
        }
    }
}

/// Whether the tool `name` takes a note while it runs. A name that is not a row, such as a plain subagent, does not.
pub fn takes_notes(name: &str) -> bool {
    TOOLS
        .iter()
        .any(|tool| tool.name == name && tool.notes.is_some())
}

/// Whether the tool `name` reads the public web on a machine that runs it unconfined. A name that is not a row does
/// not, so a digest says nothing for it.
pub fn reads_web(name: &str, unconfined: bool) -> bool {
    TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .is_some_and(|tool| tool.reads_web(unconfined))
}

/// The needs of the row named `name`; none for a name that is not a row, such as `subagent`.
pub fn needs(name: &str) -> Needs {
    TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .map(|tool| tool.needs.clone())
        .unwrap_or_default()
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
