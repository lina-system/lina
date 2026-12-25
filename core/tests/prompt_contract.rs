//! Contract test over every text the model receives (lina#1034).
//!
//! Runs against real `lina-core` assembly paths using the stand-in engine and
//! PostgreSQL store with zero model calls. The runtime-side subagent assembly
//! and `tool_search` prefix checks live in `agent-runtime/lina/test/prompt-contract.test.ts`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use lina_core::goals::{self, EndedBy, NewRun, NewTask, NewTodo, OpenedBy, StartedBy, TaskKind};
use lina_core::nodes::{self, Facts, Os, Permissions};
use lina_core::permissions::write_grant::{self, Write};
use lina_core::permissions::{test_call_grant, test_call_grant_take};
use lina_core::store::{AgentId, Store};
use lina_core::talk::subagent;
use lina_mock_magpie as magpie;
use magpie::Magpie;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

#[allow(dead_code)]
mod runner;
#[allow(dead_code)]
mod server;
mod support;

use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;

const WAIT: Duration = Duration::from_secs(60);
const LEASE: Duration = Duration::from_secs(600);
const FINAL_RECORD_SYSTEM: &str = "Write the final record from the supplied goal digest. Your answer goes into the record. Use the person's language. Do not call tools or ask to continue.";
const DETACHED_PROMPT_PREFIX: &str = "You are a subagent. The session whose instructions are above started you for one piece of work, which the next message gives. Do that work and nothing else. You work alone: ask the person nothing, and start no subagent. A tool a subagent may not use is refused with the reason; go on without it. You are detached and read-only:";

const ALLOWED_APP_TOOLS: &[&str] = &[
    "agent_skill",
    "area_page",
    "ask",
    "cache_breaks",
    "calculate",
    "check_review",
    "clarify",
    "day_start",
    "duty",
    "exclude",
    "expand",
    "feed_propose",
    "forget",
    "goal_open",
    "goal_tell",
    "kind",
    "mcp_connection",
    "notebook",
    "notifications_set",
    "open",
    "recorded_failure",
    "remember",
    "report",
    "report_guide",
    "request_parts",
    "routine_no_update",
    "routine_report_failure",
    "routine_set",
    "rule",
    "search",
    "secrets",
    "skill_view",
    "skills_list",
    "todo_close",
    "todo_open",
    "todo_prepare",
    "view",
    "work_list",
];
const ALLOWED_GOAL_TOOLS: &[&str] = &[
    "agent_skill",
    "area_page",
    "ask",
    "calculate",
    "check_review",
    "expand",
    "feed_propose",
    "goal_set",
    "notebook",
    "notice",
    "open",
    "plan",
    "recorded_failure",
    "report",
    "report_guide",
    "rule",
    "run_note",
    "search",
    "secrets",
    "todo_close",
    "todo_open",
    "todo_prepare",
    "verify",
    "work_list",
];
const ALLOWED_WORKER_TOOLS: &[&str] = &["lina_recall", "lina_open", "lina_act"];
const ENGINE_BUILTINS: &[&str] = &[
    "bash",
    "edit",
    "find",
    "glob",
    "grep",
    "ls",
    "read",
    "task",
    "web_search",
    "write",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Placement {
    Fixed,
    PerTurn,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum PartKind {
    BasePrompt,
    BriefingRules,
    BriefingPerson,
    BriefingRelationship,
    BriefingSelf,
    AgentIdentity,
    OtherAgents,
    Persona,
    GoalInstructions,
    FinalRecordPrompt,
    SubagentBlock,
    WorkerSystem,
    PerTurnHead,
    HiddenNote,
    SkillsNote,
    Playbook,
    WorldSlot,
    TermSlot,
    GoalDigest,
    HandoffItems,
    AgentCard,
    WorkerBrief,
    UserTurn,
}

impl PartKind {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "base_prompt" => Self::BasePrompt,
            "briefing_rules" => Self::BriefingRules,
            "briefing_person" => Self::BriefingPerson,
            "briefing_relationship" => Self::BriefingRelationship,
            "briefing_self" => Self::BriefingSelf,
            "agent_identity" => Self::AgentIdentity,
            "other_agents" => Self::OtherAgents,
            "persona" => Self::Persona,
            "goal_instructions" => Self::GoalInstructions,
            "final_record_prompt" => Self::FinalRecordPrompt,
            "subagent_block" => Self::SubagentBlock,
            "worker_system" => Self::WorkerSystem,
            "per_turn_head" => Self::PerTurnHead,
            "hidden_note" => Self::HiddenNote,
            "skills_note" => Self::SkillsNote,
            "playbook" => Self::Playbook,
            "world_slot" => Self::WorldSlot,
            "term_slot" => Self::TermSlot,
            "goal_digest" => Self::GoalDigest,
            "handoff_items" => Self::HandoffItems,
            "agent_card" => Self::AgentCard,
            "worker_brief" => Self::WorkerBrief,
            "user_turn" => Self::UserTurn,
            _ => return None,
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::BasePrompt => "base_prompt",
            Self::BriefingRules => "briefing_rules",
            Self::BriefingPerson => "briefing_person",
            Self::BriefingRelationship => "briefing_relationship",
            Self::BriefingSelf => "briefing_self",
            Self::AgentIdentity => "agent_identity",
            Self::OtherAgents => "other_agents",
            Self::Persona => "persona",
            Self::GoalInstructions => "goal_instructions",
            Self::FinalRecordPrompt => "final_record_prompt",
            Self::SubagentBlock => "subagent_block",
            Self::WorkerSystem => "worker_system",
            Self::PerTurnHead => "per_turn_head",
            Self::HiddenNote => "hidden_note",
            Self::SkillsNote => "skills_note",
            Self::Playbook => "playbook",
            Self::WorldSlot => "world_slot",
            Self::TermSlot => "term_slot",
            Self::GoalDigest => "goal_digest",
            Self::HandoffItems => "handoff_items",
            Self::AgentCard => "agent_card",
            Self::WorkerBrief => "worker_brief",
            Self::UserTurn => "user_turn",
        }
    }
}

/// One budget table collecting existing repo caps plus #130 briefing numbers (scalar chars, never UTF-16).
const BUDGETS: &[(PartKind, usize)] = &[
    // core/src/application/sessions/prompt.rs:18 BASE_CHARS
    (PartKind::BasePrompt, 19_970),
    // core/src/memory/briefing.rs:12 RULES_CAP
    (PartKind::BriefingRules, 4_000),
    // core/src/memory/briefing.rs:13 PERSON_CAP (#130: 8,000 combined 3:1 split)
    (PartKind::BriefingPerson, 6_000),
    // core/src/memory/briefing.rs:15 RELATIONSHIP_CAP (#130: 8,000 combined 3:1 split)
    (PartKind::BriefingRelationship, 2_000),
    // core/src/memory/briefing.rs:17 SELF_CAP
    (PartKind::BriefingSelf, 2_000),
    (PartKind::AgentIdentity, 1_000),
    (PartKind::OtherAgents, 4_000),
    (PartKind::Persona, 8_000),
    // core/src/goals/session.md is ~9,984 chars
    (PartKind::GoalInstructions, 10_000),
    (PartKind::FinalRecordPrompt, 500),
    (PartKind::SubagentBlock, 2_000),
    (PartKind::WorkerSystem, 8_000),
    (PartKind::PerTurnHead, 1_200),
    (PartKind::HiddenNote, 16_000),
    // core/src/platform/assets/skills.rs SKILLS_NOTE_CAP
    (PartKind::SkillsNote, 10_000),
    // core/src/talk/tools/kind.rs:11 BUDGET (2 x 1,500 playbook::PART_MAX + escapes)
    (PartKind::Playbook, 4_000),
    (PartKind::WorldSlot, 4_000),
    // core/src/memory/terms.rs:19 SLOT_CHAR_CAP
    (PartKind::TermSlot, 1_500),
    (PartKind::GoalDigest, 32_000),
    (PartKind::HandoffItems, 16_000),
    // core/src/memory/briefing.rs:19 ABOUT_CAP
    (PartKind::AgentCard, 2_000),
    (PartKind::WorkerBrief, 32_000),
    // core/src/talk/input.rs:25 MAX_CHARS
    (PartKind::UserTurn, 4_000),
];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    kind: PartKind,
    placement: Placement,
    chars: usize,
    utf8_bytes: usize,
    omitted: usize,
    sha256: String,
}

impl Part {
    fn from_text(kind: PartKind, placement: Placement, text: &str, omitted: usize) -> Self {
        let sha256 = base16ct::lower::encode_string(&Sha256::digest(text.as_bytes()));
        Self {
            kind,
            placement,
            chars: text.chars().count(),
            utf8_bytes: text.len(),
            omitted,
            sha256,
        }
    }
}

fn budget_of(kind: PartKind) -> Option<usize> {
    BUDGETS.iter().find_map(|(k, b)| (*k == kind).then_some(*b))
}

fn validate_parts(entries: &[(&str, Part)]) -> Result<(), String> {
    let mut totals: BTreeMap<PartKind, usize> = BTreeMap::new();
    for (raw_name, part) in entries {
        let Some(kind) = PartKind::from_name(raw_name) else {
            return Err(format!("unknown part kind: {raw_name}"));
        };
        if kind != part.kind {
            return Err(format!(
                "part kind mismatch: key {raw_name} vs part {}",
                part.kind.as_str()
            ));
        }
        let Some(limit) = budget_of(kind) else {
            return Err(format!("part kind missing from budget table: {raw_name}"));
        };
        let total = totals.entry(kind).or_default();
        *total += part.chars;
        if *total > limit {
            return Err(format!(
                "part {} exceeds budget: {} chars > {} char limit",
                kind.as_str(),
                *total,
                limit
            ));
        }
    }
    Ok(())
}

fn redact_diagnostic(text: &str) -> String {
    let ts = Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?").unwrap();
    let abs_path = Regex::new(r"/(?:Users|home|tmp|var)/[^\s,;:)\]]+").unwrap();
    let step = ts.replace_all(text, "<timestamp>");
    abs_path.replace_all(&step, "<path>").into_owned()
}

/// Compares raw serialized fixed parts and ordered tool-list bytes BEFORE redacting diagnostics.
fn compare_fixed_prefix(
    first_parts: &[(PartKind, &str)],
    second_parts: &[(PartKind, &str)],
    first_tools: &str,
    second_tools: &str,
) -> Result<(), String> {
    let max_len = first_parts.len().max(second_parts.len());
    for i in 0..max_len {
        match (first_parts.get(i), second_parts.get(i)) {
            (Some((ka, ta)), Some((kb, tb))) if ka == kb && ta.as_bytes() == tb.as_bytes() => {}
            (Some((ka, ta)), Some((kb, tb))) => {
                let name = if ka == kb {
                    ka.as_str().to_owned()
                } else {
                    format!("{} vs {}", ka.as_str(), kb.as_str())
                };
                return Err(format!(
                    "fixed prefix differs at part {name} (len {} vs {}, sample {:?} vs {:?})",
                    ta.len(),
                    tb.len(),
                    redact_diagnostic(&ta.chars().take(120).collect::<String>()),
                    redact_diagnostic(&tb.chars().take(120).collect::<String>())
                ));
            }
            (Some((ka, _)), None) => {
                return Err(format!(
                    "fixed prefix differs at part {} (missing in second)",
                    ka.as_str()
                ));
            }
            (None, Some((kb, _))) => {
                return Err(format!(
                    "fixed prefix differs at part {} (missing in first)",
                    kb.as_str()
                ));
            }
            (None, None) => unreachable!(),
        }
    }
    if first_tools.as_bytes() != second_tools.as_bytes() {
        return Err(format!(
            "ordered tool list differs (len {} vs {})",
            first_tools.len(),
            second_tools.len()
        ));
    }
    Ok(())
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("core lives under repo root")
        .to_path_buf()
}

/// Runs the exact rules from `scripts/ci/check_old_names.py` (including `storage/postgres/renames.tsv`).
fn assert_no_old_names(texts: &[(&str, &str)]) {
    let payload: Vec<Value> = texts
        .iter()
        .map(|(label, text)| json!({"label": label, "text": text}))
        .collect();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("prompt-old-names-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&dir).unwrap();
    let input = dir.join("texts.json");
    fs::write(&input, serde_json::to_vec(&payload).unwrap()).unwrap();
    let script = r#"
import importlib.util, json, sys
from pathlib import Path
root, input_path = Path(sys.argv[1]), Path(sys.argv[2])
spec = importlib.util.spec_from_file_location("check_old_names", root / "scripts/ci/check_old_names.py")
mod = importlib.util.module_from_spec(spec)
sys.modules["check_old_names"] = mod
spec.loader.exec_module(mod)
rules = list(mod.RULES)
if (root / mod.MAP).is_file():
    sr = mod.store_rule(root)
    if sr:
        rules.append(sr)
errors = []
for item in json.loads(input_path.read_text(encoding="utf-8")):
    for lineno, line in enumerate(item["text"].splitlines(), 1):
        for rule in rules:
            m = rule.pattern.search(line)
            if m:
                errors.append(f"{item['label']}:{lineno}: old {rule.kind} name {m.group(0)!r}")
if errors:
    print("\n".join(errors), file=sys.stderr)
    sys.exit(1)
"#;
    let out = Command::new("python3")
        .args([
            "-c",
            script,
            repo_root().to_str().unwrap(),
            input.to_str().unwrap(),
        ])
        .output()
        .expect("python3 runs check_old_names rules");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "old names found in model input:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn check_tool_references(
    label: &str,
    prompt_text: &str,
    open_tools: &[String],
    known_tools: &BTreeSet<&str>,
    allowed_tools: &BTreeSet<&str>,
    expected_order: Option<&[&str]>,
    non_tool_tokens: &[&str],
) {
    let available: BTreeSet<&str> = open_tools
        .iter()
        .map(String::as_str)
        .chain(ENGINE_BUILTINS.iter().copied())
        .collect();
    for tool in open_tools {
        assert!(
            allowed_tools.contains(tool.as_str()),
            "{label}: tool {tool:?} outside allowed set {allowed_tools:?}"
        );
    }
    if let Some(order) = expected_order {
        assert_eq!(
            open_tools, order,
            "{label}: open.tools order must match fixed package order"
        );
    } else {
        let mut sorted = open_tools.to_vec();
        sorted.sort();
        assert_eq!(
            open_tools, sorted,
            "{label}: open.tools order must be fixed/sorted"
        );
    }
    for token in prompt_text.split('`').skip(1).step_by(2) {
        if !token.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || token.is_empty() {
            continue;
        }
        if non_tool_tokens.contains(&token) {
            continue;
        }
        if known_tools.contains(token) {
            assert!(
                available.contains(token),
                "{label}: prompt names tool `{token}` missing from tool list {open_tools:?}"
            );
        }
    }
}

fn split_system_parts(
    session_kind: &str,
    system_prompt: &str,
) -> Vec<(PartKind, Placement, String)> {
    let mut out = Vec::new();
    if session_kind == "final_record" {
        out.push((
            PartKind::FinalRecordPrompt,
            Placement::Fixed,
            system_prompt.to_owned(),
        ));
        return out;
    }
    if session_kind == "worker" {
        out.push((
            PartKind::WorkerSystem,
            Placement::Fixed,
            system_prompt.to_owned(),
        ));
        return out;
    }
    let mut rest = system_prompt;
    let mut trailing = Vec::new();
    if let Some((head, tail)) = rest.split_once("\n\nHow a goal session works") {
        rest = head;
        trailing.push((
            PartKind::GoalInstructions,
            Placement::Fixed,
            format!("How a goal session works{tail}"),
        ));
    }
    if let Some((head, tail)) = rest.split_once("\n\nYou are a subagent.") {
        rest = head;
        trailing.push((
            PartKind::SubagentBlock,
            Placement::Fixed,
            format!("You are a subagent.{tail}"),
        ));
    }
    let flush = |current: &mut Option<(PartKind, Placement, Vec<&str>)>,
                 out: &mut Vec<(PartKind, Placement, String)>| {
        if let Some((kind, placement, paras)) = current.take() {
            out.push((kind, placement, paras.join("\n\n")));
        }
    };
    let mut current: Option<(PartKind, Placement, Vec<&str>)> = None;
    for section in rest.split("\n\n") {
        let next_header = if section.starts_with("## The person's fixed rules") {
            Some((PartKind::BriefingRules, Placement::Fixed))
        } else if section.starts_with("## The person") {
            Some((PartKind::BriefingPerson, Placement::Fixed))
        } else if section.starts_with("## You and the person") {
            Some((PartKind::BriefingRelationship, Placement::Fixed))
        } else if section.starts_with("## About you") {
            Some((PartKind::BriefingSelf, Placement::Fixed))
        } else if section.starts_with("You are ")
            && section
                .lines()
                .next()
                .is_some_and(|l| l.ends_with(", a LINA agent."))
        {
            Some((PartKind::AgentIdentity, Placement::Fixed))
        } else if section.starts_with("The other LINA agents,") {
            Some((PartKind::OtherAgents, Placement::Fixed))
        } else if section.starts_with("## Private state") || section.starts_with("## World recall")
        {
            Some((PartKind::WorldSlot, Placement::PerTurn))
        } else if section.starts_with("## Applicable terms") {
            Some((PartKind::TermSlot, Placement::PerTurn))
        } else if section.starts_with("Accepted handoff data") {
            Some((PartKind::HandoffItems, Placement::PerTurn))
        } else {
            None
        };
        if let Some((kind, placement)) = next_header {
            flush(&mut current, &mut out);
            current = Some((kind, placement, vec![section]));
        } else if section.starts_with("What you know of the person,") {
            // Briefing opening marker; keep with BasePrompt in default Place::Before.
            match current.as_mut() {
                Some((PartKind::BasePrompt, _, paras)) => paras.push(section),
                _ => {
                    flush(&mut current, &mut out);
                    current = Some((PartKind::BasePrompt, Placement::Fixed, vec![section]));
                }
            }
        } else if matches!(
            current.as_ref().map(|(k, _, _)| k),
            Some(PartKind::AgentIdentity | PartKind::OtherAgents)
        ) {
            flush(&mut current, &mut out);
            current = Some((PartKind::Persona, Placement::Fixed, vec![section]));
        } else if let Some((_, _, paras)) = current.as_mut() {
            paras.push(section);
        } else {
            current = Some((PartKind::BasePrompt, Placement::Fixed, vec![section]));
        }
    }
    flush(&mut current, &mut out);
    out.extend(trailing);
    out
}

fn split_say_notes(notes: &str) -> Vec<(PartKind, Placement, String)> {
    let mut out = Vec::new();
    let mut current: Option<(PartKind, Placement, Vec<&str>)> = None;
    let flush = |current: &mut Option<(PartKind, Placement, Vec<&str>)>,
                 out: &mut Vec<(PartKind, Placement, String)>| {
        if let Some((kind, placement, paras)) = current.take() {
            out.push((kind, placement, paras.join("\n\n")));
        }
    };
    for (idx, chunk) in notes.split("\n\n").enumerate() {
        if chunk.is_empty() {
            continue;
        }
        let next = if chunk.starts_with("[LINA skills]") {
            Some(PartKind::SkillsNote)
        } else if chunk.starts_with("[LINA playbook]") {
            Some(PartKind::Playbook)
        } else if chunk.starts_with("[LINA ") {
            Some(PartKind::HiddenNote)
        } else if idx == 0 {
            Some(PartKind::PerTurnHead)
        } else {
            None
        };
        if let Some(kind) = next {
            flush(&mut current, &mut out);
            current = Some((kind, Placement::PerTurn, vec![chunk]));
        } else if let Some((_, _, paras)) = current.as_mut() {
            paras.push(chunk);
        } else {
            current = Some((PartKind::HiddenNote, Placement::PerTurn, vec![chunk]));
        }
    }
    flush(&mut current, &mut out);
    out
}

fn validate_assembled_parts(parts: &[(PartKind, Placement, String)]) -> Vec<Part> {
    let entries: Vec<(&str, Part)> = parts
        .iter()
        .map(|(k, placement, text)| (k.as_str(), Part::from_text(*k, *placement, text, 0)))
        .collect();
    validate_parts(&entries).unwrap_or_else(|e| panic!("part validation failed: {e}"));
    entries.into_iter().map(|(_, p)| p).collect()
}

struct StandIn {
    home: PathBuf,
    script: PathBuf,
    record: PathBuf,
}

impl StandIn {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("prompt-contract-{name}"));
        let _ = fs::remove_dir_all(&dir);
        let home = dir.join("home");
        fs::create_dir_all(&home).unwrap();
        let record = dir.join("record");
        let script = dir.join("engine");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nexec '{}' '{}' '{}' hello '{}'\n",
                env!("CARGO_BIN_EXE_engine-stand-in"),
                dir.join("env").display(),
                dir.join("pids").display(),
                record.display(),
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            home,
            script,
            record,
        }
    }

    fn core(&self, db: &Database, magpie: &Magpie, extra: &[&str]) -> Core {
        let mut args = vec!["--engine", self.script.to_str().unwrap()];
        args.extend(extra);
        Core::launch(
            db,
            magpie,
            &[("LINA_HOME", self.home.to_str().unwrap())],
            &args,
        )
    }

    fn next(&self, frames: &[Value]) {
        fs::write(
            format!("{}.next", self.record.display()),
            Value::from(frames.to_vec()).to_string(),
        )
        .unwrap();
    }

    fn every(&self, frames: &[Value]) {
        fs::write(
            format!("{}.every", self.record.display()),
            Value::from(frames.to_vec()).to_string(),
        )
        .unwrap();
    }

    fn sent(&self) -> Vec<Value> {
        let path = format!("{}.sent", self.record.display());
        let raw = fs::read_to_string(&path).unwrap_or_default();
        let whole = raw.rfind('\n').map_or("", |end| &raw[..end]);
        whole
            .lines()
            .map(|l| {
                serde_json::from_str(l)
                    .unwrap_or_else(|err| panic!("unreadable line in {path}: {err}: {l}"))
            })
            .collect()
    }

    fn of(&self, kind: &str) -> Vec<Value> {
        self.sent()
            .into_iter()
            .filter(|f| f["type"] == kind)
            .collect()
    }
}

fn client() -> reqwest::Client {
    lina_core::http_client::builder()
        .no_proxy()
        .default_headers(support::client_headers("web"))
        .build()
        .unwrap()
}

async fn post_talk(core: &Core, agent: &str, text: &str) -> String {
    let r = client()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts": [{"type": "text", "text": text}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    tokio::time::timeout(WAIT, r.text())
        .await
        .expect("stream ended")
        .unwrap()
}

async fn owner_client(db: &Database) -> Client {
    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    owner
}

async fn wait_until<T>(msg: &str, mut probe: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(v) = probe().await {
            return v;
        }
        assert!(Instant::now() < deadline, "{msg}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn tool_names(open: &Value) -> Vec<String> {
    open["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect()
}

fn tools_json_string(open: &Value) -> String {
    serde_json::to_string(&open["tools"]).unwrap()
}

fn answer_frame(id: &str, text: &str) -> Value {
    let line = json!({
        "type": "message",
        "id": id,
        "message": {"role": "assistant", "content": [{"type": "text", "text": text}]}
    });
    json!({"type": "line", "line": line.to_string()})
}

fn facts() -> Facts {
    Facts {
        os: Os::Linux,
        arch: "x86_64".into(),
        cpus: 4,
        memory: 8_000,
        gpus: vec![],
        permissions: Permissions::default(),
        unconfined: vec![],
        user_setup: vec![],
        slots: 2,
        gpu_slots: 0,
        steady: true,
        fast_link: true,
        hostname: String::new(),
        os_only: false,
        beside_server: false,
        browser: false,
        grants: Default::default(),
        allocation: None,
    }
}

fn other_task(title: &str, brief: &str) -> NewTask {
    NewTask {
        title: title.into(),
        purpose: title.into(),
        done_when: "RESULT.md says done".into(),
        kind: TaskKind::Other { doer: None },
        brief: brief.into(),
        skills: vec![],
        tool: Some("lina-engine".into()),
        after: vec![],
        needs: Default::default(),
        secrets: vec![],
        proof: vec![goals::handoff::Proof {
            kind: goals::handoff::ProofKind::File,
            what: "notes.md".into(),
        }],
        outward: vec![],
    }
}

async fn seed_agent_markers(owner: &Client, store: &Store, agent: &str, prefix: &str) {
    let persona = format!("{prefix}_PERSONA_MARK: speaks briskly and signs short notes.");
    owner
        .execute(
            "UPDATE world.agents SET display_name = $2, specialty = $3, persona = $4 WHERE agent_id = $1",
            &[&agent, &format!("{prefix} Keeper"), &"Keeps records.", &persona],
        )
        .await
        .unwrap();
    let owner_msg: i64 = owner
        .query_one(
            "WITH conv AS (
                INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), $1, 'app', 'seed')
                ON CONFLICT DO NOTHING
                RETURNING conversation_id
             ), cid AS (
                SELECT conversation_id FROM conv
                UNION ALL
                SELECT conversation_id FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'
                LIMIT 1
             )
             INSERT INTO talk.messages (uid, conversation_id, agent_id, role, source, speaker, content, content_sha256)
             SELECT gen_random_uuid()::text, conversation_id, $1, 'user', 'owner', 'owner', $2,
                    encode(sha256(convert_to($2, 'UTF8')), 'hex')
             FROM cid
             RETURNING message_id",
            &[&agent, &format!("{prefix}_CONV_SECRET_MARK")],
        )
        .await
        .unwrap()
        .get(0);
    let aid = AgentId::new(agent);
    store
        .scoped(&aid, async |tx| {
            let shared_slug: String = tx
                .query_one("SELECT memory.page_of('person:owner', false)", &[])
                .await?
                .get(0);
            tx.query_one(
                "SELECT memory.add_line($1, NULL, '2026-12-22'::text::date, $2, ARRAY[$3::bigint])",
                &[
                    &shared_slug,
                    &format!("{prefix}_OWNER_MEM_MARK prefers tea."),
                    &owner_msg,
                ],
            )
            .await?;
            let rel_slug: String = tx
                .query_one("SELECT memory.page_of('person:owner', true)", &[])
                .await?
                .get(0);
            tx.query_one(
                "SELECT memory.add_line($1, NULL, '2026-12-22'::text::date, $2, ARRAY[$3::bigint])",
                &[
                    &rel_slug,
                    &format!("{prefix}_REL_MEM_MARK greets briefly."),
                    &owner_msg,
                ],
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();
}

async fn add_conduct_rule(owner: &Client, agent: &str, statement: &str) -> Uuid {
    let rule_id = Uuid::new_v4();
    let msg_uid: String = owner
        .query_one(
            "INSERT INTO talk.messages (uid, conversation_id, agent_id, role, source, speaker, content, content_sha256)
             SELECT gen_random_uuid()::text, conversation_id, $1, 'user', 'owner', 'owner', $2,
                    encode(sha256(convert_to($2, 'UTF8')), 'hex')
             FROM talk.conversations WHERE agent_id = $1 AND kind = 'app' LIMIT 1
             RETURNING uid",
            &[&agent, &statement],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO memory.standing_rules
                (rule_id, version, kind, scope, agent_id, statement, source_uid, said_at, recorded_by, status)
             VALUES ($1, 1, 'conduct', 'all', '*', $2, $3, '2026-12-22', $4, 'active')",
            &[&rule_id, &statement, &msg_uid, &format!("agent:{agent}")],
        )
        .await
        .unwrap();
    rule_id
}

async fn join_node(store: &Store, keeper: &str, name: &str, token: &str) -> nodes::MachineId {
    store
        .shared(async |tx| {
            let m = nodes::machine_invite(tx, name, &AgentId::new(keeper), name, LEASE)
                .await?
                .unwrap();
            nodes::machine_join(tx, name, token).await?.unwrap();
            nodes::machine_seen(tx, m, &["lina-engine".into()], &facts()).await?;
            Ok(m)
        })
        .await
        .unwrap()
}

async fn poll_worker(core: &Core, token: &str) -> Value {
    let api_base = core.agents.strip_suffix("/agents").unwrap();
    let req = client()
        .post(format!("{api_base}/node/poll"))
        .bearer_auth(token);
    let body = json!({
        "room": 1,
        "tools": ["lina-engine"],
        "claims": [],
        "facts": facts(),
    });
    let answer = runner::poll_and_start(req, body).await;
    assert!(!answer["run"].is_null(), "expected claimed run: {answer}");
    answer["run"].clone()
}

#[tokio::test]
async fn all_session_kinds_open_frames_tools_and_old_names() {
    let db = support::database("prompt_contract_kinds");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let owner = owner_client(&db).await;
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("kinds");
    let core = stand_in.core(&db, &magpie, GOAL_DRIVER_ON);

    seed_agent_markers(&owner, &store, "alpha", "ALPHA").await;
    add_conduct_rule(&owner, "alpha", "ALPHA_RULE_MARK keep notes factual.").await;
    join_node(&store, "alpha", "box", "tok-kinds").await;

    // 1. Conversation + 3. Detached subagent (real background.rs Open frame).
    let release = stand_in.home.join("release-sub");
    let sub_reply = json!({
        "type": "message",
        "id": "sub1",
        "message": {"role": "assistant", "content": [{"type": "text", "text": "Detached check complete."}]}
    })
    .to_string();
    let detached_task = format!(
        "await:{}",
        json!([
            {"type": "wait", "file": release.to_str().unwrap()},
            {"type": "line", "line": sub_reply},
            {"type": "settled", "says": 1, "outcome": "completed"}
        ])
    );
    stand_in.next(&[
        json!({
            "type": "detach_task",
            "id": "d1",
            "call": "call_detach",
            "label": "Check notes",
            "task": detached_task,
            "context": "Check one note."
        }),
        json!({"type": "wait", "for": "detach_accepted"}),
        answer_frame("a1", "Started the background check."),
    ]);
    let _ = post_talk(&core, "alpha", "Look up the note.").await;
    wait_until("detached open captured", async || {
        let opens = stand_in.of("open");
        opens
            .iter()
            .any(|o| {
                o["system_prompt"]
                    .as_str()
                    .is_some_and(|s| s.contains(DETACHED_PROMPT_PREFIX))
            })
            .then_some(())
    })
    .await;
    fs::write(&release, "go").unwrap();

    // 2. Goal session Open frame (open empty first so driver wakes it to plan, then add task).
    let goal = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let conv: Uuid = tx
                .query_one(
                    "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', '') RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0);
            goals::goal_open(
                tx,
                &AgentId::new("alpha"),
                conv,
                "Audit notes",
                "Verify every note in the folder.",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();

    wait_until("goal open captured", async || {
        let opens = stand_in.of("open");
        opens
            .iter()
            .any(|o| {
                o["system_prompt"]
                    .as_str()
                    .is_some_and(|s| s.contains("How a goal session works"))
            })
            .then_some(())
    })
    .await;

    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let tasks = goals::plan_change(
                tx,
                goal,
                &[other_task("Check file", "Inspect notes.md.")],
                &[],
            )
            .await?;
            goals::run_queue(
                tx,
                tasks[0],
                NewRun {
                    brief: "Inspect notes.md.",
                    started_by: StartedBy::Plan,
                    tool: Some("lina-engine"),
                },
            )
            .await
        })
        .await
        .unwrap();

    // 4. Worker package from real /node/poll.
    let worker_run = poll_worker(&core, "tok-kinds").await;
    let worker = &worker_run["worker"];
    let worker_sys = worker["system_prompt"].as_str().unwrap();
    let worker_brief = worker["brief"].as_str().unwrap();
    let worker_tools = tool_names(worker);

    let opens = stand_in.of("open");
    let conv_open = opens
        .iter()
        .find(|o| {
            let s = o["system_prompt"].as_str().unwrap_or_default();
            !s.contains("How a goal session works") && !s.contains(DETACHED_PROMPT_PREFIX)
        })
        .expect("conversation open");
    let goal_open = opens
        .iter()
        .find(|o| {
            o["system_prompt"]
                .as_str()
                .is_some_and(|s| s.contains("How a goal session works"))
        })
        .expect("goal open");
    let sub_open = opens
        .iter()
        .find(|o| {
            o["system_prompt"]
                .as_str()
                .is_some_and(|s| s.contains(DETACHED_PROMPT_PREFIX))
        })
        .expect("detached subagent open");

    let known_tools: BTreeSet<&str> = ALLOWED_APP_TOOLS
        .iter()
        .chain(ALLOWED_GOAL_TOOLS.iter())
        .chain(ALLOWED_WORKER_TOOLS.iter())
        .copied()
        .collect();
    let app_allowed: BTreeSet<&str> = ALLOWED_APP_TOOLS.iter().copied().collect();
    let goal_allowed: BTreeSet<&str> = ALLOWED_GOAL_TOOLS.iter().copied().collect();
    let sub_allowed: BTreeSet<&str> = subagent::TOOLS.iter().copied().collect();
    let worker_allowed: BTreeSet<&str> = ALLOWED_WORKER_TOOLS.iter().copied().collect();

    let conv_sys = conv_open["system_prompt"].as_str().unwrap();
    let goal_sys = goal_open["system_prompt"].as_str().unwrap();
    let sub_sys = sub_open["system_prompt"].as_str().unwrap();

    // #1057 invariant: conversation carries remember rules, goal omits remember entirely.
    assert!(conv_sys.contains("`remember`"));
    assert!(!goal_sys.to_ascii_lowercase().contains("remember"));

    let goal_non_tool = [
        "unslop",
        "timeout_secs",
        "argv",
        "then",
        "test",
        "branch",
        "nonempty_files",
        "replaces",
        "review_of",
        "done_when",
        "outward",
        "purpose",
        "proof",
        "repo",
        "base",
        "after",
        "agent",
        "kind",
        "title",
        "todo_open",
        "skills_list",
    ];
    let conv_tools = tool_names(conv_open);
    let goal_tools = tool_names(goal_open);
    let sub_tools = tool_names(sub_open);

    check_tool_references(
        "conversation",
        conv_sys,
        &conv_tools,
        &known_tools,
        &app_allowed,
        None,
        &["unslop", "next"],
    );
    check_tool_references(
        "goal",
        goal_sys,
        &goal_tools,
        &known_tools,
        &goal_allowed,
        None,
        &goal_non_tool,
    );
    check_tool_references(
        "detached_subagent",
        sub_sys,
        &sub_tools,
        &known_tools,
        &sub_allowed,
        None,
        &[
            "unslop",
            "next",
            "remember",
            "todo_open",
            "calculate",
            "work_list",
        ],
    );
    check_tool_references(
        "worker",
        &format!("{worker_sys}\n\n{worker_brief}"),
        &worker_tools,
        &known_tools,
        &worker_allowed,
        Some(ALLOWED_WORKER_TOOLS),
        &[],
    );

    // Budget checks across all 4 session kinds.
    validate_assembled_parts(&split_system_parts("conversation", conv_sys));
    validate_assembled_parts(&split_system_parts("goal", goal_sys));
    validate_assembled_parts(&split_system_parts("subagent", sub_sys));
    let mut worker_parts = split_system_parts("worker", worker_sys);
    worker_parts.push((
        PartKind::WorkerBrief,
        Placement::PerTurn,
        worker_brief.to_owned(),
    ));
    validate_assembled_parts(&worker_parts);

    // Collect every text sent to the model across all 4 kinds and check for old names.
    let mut model_texts: Vec<(&str, &str)> = vec![
        ("conversation.system_prompt", conv_sys),
        ("goal.system_prompt", goal_sys),
        ("subagent.system_prompt", sub_sys),
        ("worker.system_prompt", worker_sys),
        ("worker.brief", worker_brief),
    ];
    let says = stand_in.of("say");
    let say_owned: Vec<String> = says
        .iter()
        .filter_map(|s| s["text"].as_str().map(str::to_owned))
        .collect();
    for s in &say_owned {
        model_texts.push(("say.text", s));
    }
    let say_notes_owned: Vec<String> = says
        .iter()
        .filter_map(|s| {
            s["notes"]
                .as_str()
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
        })
        .collect();
    assert!(
        !say_notes_owned.is_empty(),
        "expected at least one say.notes frame"
    );
    let mut saw_per_turn_head = false;
    for notes in &say_notes_owned {
        let note_parts = split_say_notes(notes);
        if note_parts
            .iter()
            .any(|(k, _, _)| *k == PartKind::PerTurnHead)
        {
            saw_per_turn_head = true;
        }
        validate_assembled_parts(&note_parts);
        model_texts.push(("say.notes", notes));
    }
    assert!(saw_per_turn_head, "expected PerTurnHead inside say.notes");
    let tool_desc_owned: Vec<(String, String)> = [conv_open, goal_open, sub_open, worker]
        .into_iter()
        .flat_map(|o| {
            o["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| {
                    (
                        format!("tool:{}", t["name"].as_str().unwrap()),
                        serde_json::to_string(t).unwrap(),
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect();
    for (label, text) in &tool_desc_owned {
        model_texts.push((label, text));
    }
    assert_no_old_names(&model_texts);

    // Runtime subagent block template itself stays within budget and old-name clean.
    let runtime_sub_block = include_str!("../../agent-runtime/lina/subagent-block.md");
    let runtime_tool_search = include_str!("../../agent-runtime/lina/tool-search.md");
    validate_assembled_parts(&[(
        PartKind::SubagentBlock,
        Placement::Fixed,
        runtime_sub_block.to_owned(),
    )]);
    assert_no_old_names(&[
        ("agent-runtime/lina/subagent-block.md", runtime_sub_block),
        ("agent-runtime/lina/tool-search.md", runtime_tool_search),
    ]);
    let _ = goal;
}

#[test]
fn budget_table_rejects_over_budget_and_unknown_kind_and_enforces_130_caps() {
    // #130 combined 8,000 split 3:1 (6,000 person + 2,000 relationship), 4,000 rules, 2,000 self.
    assert_eq!(budget_of(PartKind::BriefingRules), Some(4_000));
    assert_eq!(budget_of(PartKind::BriefingPerson), Some(6_000));
    assert_eq!(budget_of(PartKind::BriefingRelationship), Some(2_000));
    assert_eq!(budget_of(PartKind::BriefingSelf), Some(2_000));
    assert_eq!(budget_of(PartKind::BasePrompt), Some(19_970));
    assert_eq!(budget_of(PartKind::AgentCard), Some(2_000));
    assert_eq!(budget_of(PartKind::TermSlot), Some(1_500));

    let oversized = "한글𐐷".repeat(2_001);
    let err = validate_parts(&[(
        "briefing_rules",
        Part::from_text(PartKind::BriefingRules, Placement::Fixed, &oversized, 0),
    )])
    .unwrap_err();
    assert!(
        err.contains("briefing_rules") && err.contains("6003") && err.contains("4000"),
        "expected part name and both numbers, got: {err}"
    );

    let unknown = validate_parts(&[(
        "mystery_slot",
        Part::from_text(PartKind::Persona, Placement::Fixed, "hi", 0),
    )])
    .unwrap_err();
    assert!(
        unknown.contains("mystery_slot"),
        "expected unknown kind named, got: {unknown}"
    );

    // Multi-paragraph briefing and persona stay whole instead of splitting across blank lines.
    let multi_prompt = format!(
        "Base instructions.\n\n## The person\nFirst person line.\n\nSecond person line.\n\nYou are Alpha, a LINA agent.\n\n{}\n\n{}",
        "가".repeat(4_500),
        "나".repeat(4_500)
    );
    let parsed = split_system_parts("conversation", &multi_prompt);
    let person_parts: Vec<&str> = parsed
        .iter()
        .filter(|(k, _, _)| *k == PartKind::BriefingPerson)
        .map(|(_, _, s)| s.as_str())
        .collect();
    assert_eq!(person_parts.len(), 1);
    assert!(person_parts[0].contains("Second person line."));
    let base_parts: Vec<&str> = parsed
        .iter()
        .filter(|(k, _, _)| *k == PartKind::BasePrompt)
        .map(|(_, _, s)| s.as_str())
        .collect();
    assert_eq!(base_parts, ["Base instructions."]);

    let entries: Vec<(&str, Part)> = parsed
        .iter()
        .map(|(k, pl, s)| (k.as_str(), Part::from_text(*k, *pl, s, 0)))
        .collect();
    let persona_err = validate_parts(&entries).unwrap_err();
    assert!(
        persona_err.contains("persona")
            && persona_err.contains("9002")
            && persona_err.contains("8000"),
        "expected multi-paragraph persona overflow, got: {persona_err}"
    );

    // Cumulative validation also rejects separate entries of the same PartKind exceeding the cap.
    let half = "가".repeat(4_500);
    let split_err = validate_parts(&[
        (
            "persona",
            Part::from_text(PartKind::Persona, Placement::Fixed, &half, 0),
        ),
        (
            "persona",
            Part::from_text(PartKind::Persona, Placement::Fixed, &half, 0),
        ),
    ])
    .unwrap_err();
    assert!(
        split_err.contains("persona") && split_err.contains("9000") && split_err.contains("8000"),
        "expected cumulative persona overflow, got: {split_err}"
    );

    // Oversized per-turn header in say.notes fails naming per_turn_head and both numbers.
    let big_head = format!("Today is 2026-12-22.\n{}", "가".repeat(1_250));
    let head_entries: Vec<(&str, Part)> = split_say_notes(&big_head)
        .into_iter()
        .map(|(k, pl, s)| (k.as_str(), Part::from_text(k, pl, &s, 0)))
        .collect();
    let head_err = validate_parts(&head_entries).unwrap_err();
    assert!(
        head_err.contains("per_turn_head")
            && head_err.contains("1271")
            && head_err.contains("1200"),
        "expected per_turn_head overflow, got: {head_err}"
    );
}

#[tokio::test]
async fn growing_korean_supplementary_skill_isolates_other_parts_and_tool_list() {
    use lina_core::skills::SKILLS_NOTE_CAP;

    let db = support::database("prompt_contract_skill_growth");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let owner = owner_client(&db).await;
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("skill-growth");
    let arena_dir = stand_in.home.join("skills/arena");
    let swarm_dir = stand_in.home.join("skills/swarm");
    fs::create_dir_all(&arena_dir).unwrap();
    fs::create_dir_all(&swarm_dir).unwrap();
    fs::write(
        arena_dir.join("SKILL.md"),
        "---\nname: arena\ndescription: Compare options.\n---\nCompare options.\n",
    )
    .unwrap();
    fs::write(
        swarm_dir.join("SKILL.md"),
        "---\nname: swarm\ndescription: 한글 요약 𐐷 😀.\n---\nCoordinate workers.\n",
    )
    .unwrap();

    let core = stand_in.core(&db, &magpie, GOAL_DRIVER_ON);
    seed_agent_markers(&owner, &store, "alpha", "ALPHA").await;
    add_conduct_rule(&owner, "alpha", "ALPHA_RULE_MARK stay concise.").await;
    stand_in.every(&[
        answer_frame("sg1", "Planned."),
        json!({"type": "settled", "says": 1, "outcome": "completed"}),
    ]);

    let open_goal = async |title: &str| {
        store
            .scoped(&AgentId::new("alpha"), async |tx| {
                let conv: Uuid = tx
                    .query_one(
                        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                         VALUES (gen_random_uuid(), 'alpha', 'goal', '') RETURNING conversation_id",
                        &[],
                    )
                    .await?
                    .get(0);
                goals::goal_open(
                    tx,
                    &AgentId::new("alpha"),
                    conv,
                    title,
                    "Verify skill isolation.",
                    None,
                    None,
                )
                .await?;
                Ok(conv)
            })
            .await
            .unwrap()
    };

    let first_conv = open_goal("Skill baseline").await;
    wait_until("first goal open, say, and skills note captured", async || {
        let has_note: bool = owner
            .query_one(
                "SELECT EXISTS (SELECT FROM talk.messages WHERE conversation_id = $1 AND native->'skills' = 'true'::jsonb)",
                &[&first_conv.to_string()],
            )
            .await
            .unwrap()
            .get(0);
        (has_note && stand_in.of("open").len() == 1 && stand_in.of("say").len() == 1).then_some(())
    })
    .await;
    let small_open = stand_in.of("open").into_iter().next().unwrap();
    let small_say = stand_in.of("say").into_iter().next().unwrap();
    let small_say_notes = small_say["notes"].as_str().expect("first goal say.notes");
    assert!(small_say_notes.contains("- arena: Compare options."));
    assert!(small_say_notes.contains("- swarm: 한글 요약 𐐷 😀."));
    let small_note: String = owner
        .query_one(
            "SELECT content FROM talk.messages WHERE conversation_id = $1 AND native->'skills' = 'true'::jsonb ORDER BY message_id DESC LIMIT 1",
            &[&first_conv.to_string()],
        )
        .await
        .unwrap()
        .get(0);
    assert!(small_note.contains("- arena: Compare options."));
    assert!(small_note.contains("- swarm: 한글 요약 𐐷 😀."));

    // Stop core and close the baseline goal cleanly before growing the skill and starting goal 2.
    drop(core);
    owner
        .execute(
            "UPDATE goals.goals SET state = 'stopped', state_why = 'baseline captured', state_at = now(), changed_at = now() WHERE conversation_id = $1",
            &[&first_conv],
        )
        .await
        .unwrap();

    let mut small_parts = split_system_parts("goal", small_open["system_prompt"].as_str().unwrap());
    small_parts.extend(split_say_notes(small_say_notes));
    let small_table = validate_assembled_parts(&small_parts);
    let small_tools = tools_json_string(&small_open);

    // Grow the real on-disk skill description with Korean + supplementary-plane chars past SKILLS_NOTE_CAP.
    let huge_desc = "한글𐐷😀".repeat(4_000);
    fs::write(
        swarm_dir.join("SKILL.md"),
        format!("---\nname: swarm\ndescription: {huge_desc}\n---\nCoordinate workers.\n"),
    )
    .unwrap();

    let core = stand_in.core(&db, &magpie, GOAL_DRIVER_ON);
    let second_conv = open_goal("Skill overflow").await;
    let (grown_open, grown_say) =
        wait_until("second goal open, say, and skills note captured", async || {
            let has_note: bool = owner
                .query_one(
                    "SELECT EXISTS (SELECT FROM talk.messages WHERE conversation_id = $1 AND native->'skills' = 'true'::jsonb)",
                    &[&second_conv.to_string()],
                )
                .await
                .unwrap()
                .get(0);
            if !has_note {
                return None;
            }
            let sent = stand_in.sent();
            let mut last_open: Option<Value> = None;
            for frame in sent {
                match frame["type"].as_str() {
                    Some("open") => last_open = Some(frame),
                    Some("say")
                        if frame["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("Skill overflow")) =>
                    {
                        if let Some(open) = last_open.take()
                            && open["system_prompt"]
                                .as_str()
                                .is_some_and(|s| s.contains("How a goal session works"))
                        {
                            return Some((open, frame));
                        }
                    }
                    _ => {}
                }
            }
            None
        })
        .await;
    let grown_say_notes = grown_say["notes"].as_str().expect("second goal say.notes");
    let _ = core;
    assert!(grown_say_notes.contains("- arena: Compare options."));
    assert!(
        grown_say_notes.contains("1 more skill does not fit here and is not shown."),
        "missing omission line in say.notes: {grown_say_notes}"
    );
    assert!(
        !grown_say_notes.contains("- swarm:"),
        "oversized skill leaked into say.notes"
    );
    let grown_note: String = owner
        .query_one(
            "SELECT content FROM talk.messages WHERE conversation_id = $1 AND native->'skills' = 'true'::jsonb ORDER BY message_id DESC LIMIT 1",
            &[&second_conv.to_string()],
        )
        .await
        .unwrap()
        .get(0);
    assert!(grown_note.contains("- arena: Compare options."));
    assert!(
        grown_note.chars().count() <= SKILLS_NOTE_CAP,
        "omission line must fit inside SKILLS_NOTE_CAP ({} > {SKILLS_NOTE_CAP})",
        grown_note.chars().count()
    );
    assert!(
        grown_note.contains("1 more skill does not fit here and is not shown."),
        "missing omission line: {grown_note}"
    );
    assert!(
        !grown_note.contains("- swarm:"),
        "oversized skill must be dropped whole, never truncated"
    );

    let mut grown_parts = split_system_parts("goal", grown_open["system_prompt"].as_str().unwrap());
    grown_parts.extend(split_say_notes(grown_say_notes));
    let grown_table = validate_assembled_parts(&grown_parts);
    let grown_tools = tools_json_string(&grown_open);

    // Every real assembled non-SkillsNote part sha256 and ordered tool-list bytes stay identical.
    let small_other: Vec<(PartKind, &str)> = small_table
        .iter()
        .filter(|p| p.kind != PartKind::SkillsNote)
        .map(|p| (p.kind, p.sha256.as_str()))
        .collect();
    let grown_other: Vec<(PartKind, &str)> = grown_table
        .iter()
        .filter(|p| p.kind != PartKind::SkillsNote)
        .map(|p| (p.kind, p.sha256.as_str()))
        .collect();
    assert_eq!(small_other, grown_other);
    assert_eq!(small_tools.as_bytes(), grown_tools.as_bytes());
    let _ = core;
}

#[tokio::test]
async fn two_turns_share_byte_identical_prefix_and_injection_names_first_diff() {
    let db = support::database("prompt_contract_prefix");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let owner = owner_client(&db).await;
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("prefix");
    let core = stand_in.core(&db, &magpie, &[]);

    seed_agent_markers(&owner, &store, "alpha", "ALPHA").await;
    add_conduct_rule(&owner, "alpha", "ALPHA_RULE_MARK stay concise.").await;
    stand_in.every(&[
        answer_frame("a1", "Replied cleanly."),
        json!({"type": "settled", "says": 1, "outcome": "completed"}),
    ]);

    let _ = post_talk(&core, "alpha", "First turn.").await;
    let _ = post_talk(&core, "alpha", "Second turn.").await;

    let opens = stand_in.of("open");
    assert!(
        opens.len() >= 2,
        "expected 2 open frames, got {}",
        opens.len()
    );
    let sys1 = opens[0]["system_prompt"].as_str().unwrap();
    let sys2 = opens[1]["system_prompt"].as_str().unwrap();
    let tools1 = tools_json_string(&opens[0]);
    let tools2 = tools_json_string(&opens[1]);

    let parts1 = split_system_parts("conversation", sys1);
    let parts2 = split_system_parts("conversation", sys2);
    let fixed1: Vec<(PartKind, &str)> = parts1
        .iter()
        .filter(|(_, pl, _)| *pl == Placement::Fixed)
        .map(|(k, _, s)| (*k, s.as_str()))
        .collect();
    let fixed2: Vec<(PartKind, &str)> = parts2
        .iter()
        .filter(|(_, pl, _)| *pl == Placement::Fixed)
        .map(|(k, _, s)| (*k, s.as_str()))
        .collect();
    compare_fixed_prefix(&fixed1, &fixed2, &tools1, &tools2).unwrap();

    // Variant A: inject timestamp into a fixed part.
    let mut with_ts: Vec<(PartKind, String)> =
        fixed1.iter().map(|(k, s)| (*k, (*s).to_owned())).collect();
    let rules_idx = with_ts
        .iter()
        .position(|(k, _)| *k == PartKind::BriefingRules)
        .unwrap();
    with_ts[rules_idx].1.push_str("\n2026-12-22T09:15:30Z");
    let with_ts_refs: Vec<(PartKind, &str)> =
        with_ts.iter().map(|(k, s)| (*k, s.as_str())).collect();
    let err_ts = compare_fixed_prefix(&fixed1, &with_ts_refs, &tools1, &tools1).unwrap_err();
    assert!(
        err_ts.contains("briefing_rules") && !err_ts.contains("2026-12-22T09:15:30Z"),
        "expected first diff named and timestamp redacted after diff, got: {err_ts}"
    );

    // Variant B: inject machine path into a fixed part.
    let mut with_path: Vec<(PartKind, String)> =
        fixed1.iter().map(|(k, s)| (*k, (*s).to_owned())).collect();
    let persona_idx = with_path
        .iter()
        .position(|(k, _)| *k == PartKind::Persona)
        .unwrap();
    with_path[persona_idx]
        .1
        .push_str(" /Users/jun/secret/project");
    let with_path_refs: Vec<(PartKind, &str)> =
        with_path.iter().map(|(k, s)| (*k, s.as_str())).collect();
    let err_path = compare_fixed_prefix(&fixed1, &with_path_refs, &tools1, &tools1).unwrap_err();
    assert!(
        err_path.contains("persona") && !err_path.contains("/Users/jun/secret/project"),
        "expected first diff named and path redacted after diff, got: {err_path}"
    );
}

#[tokio::test]
async fn keeper_persona_and_memory_across_conv_goals_workers_resume_and_permission_change() {
    let db = support::database("prompt_contract_keeper");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let owner = owner_client(&db).await;
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("keeper");
    let core = stand_in.core(&db, &magpie, GOAL_DRIVER_ON);

    seed_agent_markers(&owner, &store, "alpha", "ALPHA").await;
    let rule_id = add_conduct_rule(&owner, "alpha", "ALPHA_RULE_V1 stay factual.").await;
    join_node(&store, "alpha", "box", "tok-keeper").await;

    // 1 conversation + 2 goals (open empty first so driver wakes both goals to plan).
    stand_in.every(&[
        answer_frame("a1", "Acknowledged."),
        json!({"type": "settled", "says": 1, "outcome": "completed"}),
    ]);
    let _ = post_talk(&core, "alpha", "Hello from app.").await;
    let mut goal_ids = Vec::new();
    for title in ["Goal One", "Goal Two"] {
        let g = store
            .scoped(&AgentId::new("alpha"), async |tx| {
                let conv: Uuid = tx
                    .query_one(
                        "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                         VALUES (gen_random_uuid(), 'alpha', 'goal', '') RETURNING conversation_id",
                        &[],
                    )
                    .await?
                    .get(0);
                goals::goal_open(
                    tx,
                    &AgentId::new("alpha"),
                    conv,
                    title,
                    &format!("Work on {title}."),
                    None,
                    None,
                )
                .await
            })
            .await
            .unwrap();
        goal_ids.push(g);
    }

    wait_until("conversation + 2 goal opens captured", async || {
        let opens = stand_in.of("open");
        let goal_count = opens
            .iter()
            .filter(|o| {
                o["system_prompt"]
                    .as_str()
                    .is_some_and(|s| s.contains("How a goal session works"))
            })
            .count();
        (opens.len() >= 3 && goal_count >= 2).then_some(())
    })
    .await;

    // Plan only one task before resume so the goal driver cannot queue a competing run ahead of it.
    let first_task_id = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let t = goals::plan_change(
                tx,
                goal_ids[0],
                &[other_task("Goal 1 task", "Do scoped work only.")],
                &[],
            )
            .await?[0];
            goals::run_queue(
                tx,
                t,
                NewRun {
                    brief: "Do scoped work only.",
                    started_by: StartedBy::Plan,
                    tool: Some("lina-engine"),
                },
            )
            .await?;
            Ok(t)
        })
        .await
        .unwrap();

    // Claim new worker, record PROGRESS.md, lose run, re-queue and claim resumed worker.
    let new_worker = poll_worker(&core, "tok-keeper").await;
    let first_run = Uuid::parse_str(new_worker["run"].as_str().unwrap()).unwrap();
    let first_task: Uuid = owner
        .query_one(
            "SELECT task_id FROM goals.runs WHERE run_id = $1",
            &[&first_run],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(first_task, first_task_id.0);
    owner
        .execute(
            "INSERT INTO goals.run_activity (run_id, seq, kind, at, data)
             VALUES ($1, 1, 'text', now(), $2)",
            &[
                &first_run,
                &json!({"message": "PROGRESS.md", "text": "Step 1 complete."}),
            ],
        )
        .await
        .unwrap();
    store
        .shared(async |tx| {
            tx.execute(
                "UPDATE goals.runs SET state = 'cancelled', cause = 'lost', claim = NULL, lease_until = NULL WHERE run_id = $1",
                &[&first_run],
            )
            .await?;
            let queued = goals::run_queue(
                tx,
                goals::TaskId(first_task),
                NewRun {
                    brief: "Resumed scoped work.",
                    started_by: StartedBy::Plan,
                    tool: Some("lina-engine"),
                },
            )
            .await?;
            assert!(queued.is_some(), "expected resumed run for first_task");
            Ok(())
        })
        .await
        .unwrap();
    let resumed_worker = loop {
        let candidate = poll_worker(&core, "tok-keeper").await;
        if candidate["worker"]["brief"]
            .as_str()
            .is_some_and(|b| b.contains("Resumed scoped work."))
        {
            break candidate;
        }
    };
    let resumed_run = Uuid::parse_str(resumed_worker["run"].as_str().unwrap()).unwrap();
    let resumed_task: Uuid = owner
        .query_one(
            "SELECT task_id FROM goals.runs WHERE run_id = $1",
            &[&resumed_run],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(resumed_task, first_task);

    let opens = stand_in.of("open");
    let conv_sys = opens
        .iter()
        .find(|o| {
            !o["system_prompt"]
                .as_str()
                .unwrap_or_default()
                .contains("How a goal session works")
        })
        .unwrap()["system_prompt"]
        .as_str()
        .unwrap();
    let goal_syss: Vec<&str> = opens
        .iter()
        .filter_map(|o| {
            let s = o["system_prompt"].as_str()?;
            s.contains("How a goal session works").then_some(s)
        })
        .collect();
    assert!(goal_syss.len() >= 2);
    for (label, text) in [("conv", conv_sys)].into_iter().chain(
        goal_syss
            .iter()
            .enumerate()
            .map(|(i, s)| (if i == 0 { "goal1" } else { "goal2" }, *s)),
    ) {
        for marker in [
            "ALPHA_PERSONA_MARK",
            "ALPHA_OWNER_MEM_MARK",
            "ALPHA_REL_MEM_MARK",
            "ALPHA_RULE_V1",
        ] {
            assert!(text.contains(marker), "{label} missing {marker}");
        }
    }

    for (label, run) in [
        ("new_worker", &new_worker),
        ("resumed_worker", &resumed_worker),
    ] {
        let w = &run["worker"];
        let text = format!(
            "{}\n\n{}",
            w["system_prompt"].as_str().unwrap(),
            w["brief"].as_str().unwrap()
        );
        assert!(
            text.contains("ALPHA_RULE_V1"),
            "{label} missing active rules"
        );
        assert!(
            text.contains("Rules of this run:"),
            "{label} missing guidance rules"
        );
        assert_eq!(tool_names(w), ALLOWED_WORKER_TOOLS);
        for forbidden in [
            "ALPHA_PERSONA_MARK",
            "ALPHA_OWNER_MEM_MARK",
            "ALPHA_REL_MEM_MARK",
            "ALPHA_CONV_SECRET_MARK",
        ] {
            assert!(!text.contains(forbidden), "{label} leaked {forbidden}");
        }
    }
    assert!(
        resumed_worker["worker"]["brief"]
            .as_str()
            .unwrap()
            .contains("Step 1 complete."),
        "resumed worker must carry progress note"
    );

    // Permission change: end standing rule V1 -> add V2, mark conversation idle >1h so refresh runs,
    // and verify updated rules reach resumed conversation and next worker while worker isolation holds.
    owner
        .execute(
            "UPDATE memory.standing_rules SET status = 'ended' WHERE rule_id = $1",
            &[&rule_id],
        )
        .await
        .unwrap();
    add_conduct_rule(&owner, "alpha", "ALPHA_RULE_V2 cite every source.").await;
    owner
        .execute(
            "UPDATE talk.turns SET created_at = now() - interval '2 hours', ended_at = now() - interval '2 hours'
             WHERE agent_id = 'alpha'",
            &[],
        )
        .await
        .unwrap();
    let before_count = stand_in.of("open").len();
    let _ = post_talk(&core, "alpha", "Second turn after rule change.").await;
    let after_opens = stand_in.of("open");
    assert!(after_opens.len() > before_count);
    let refreshed_conv = after_opens
        .iter()
        .skip(before_count)
        .find(|o| {
            !o["system_prompt"]
                .as_str()
                .unwrap_or_default()
                .contains("How a goal session works")
        })
        .expect("refreshed conversation open")["system_prompt"]
        .as_str()
        .unwrap();
    assert!(refreshed_conv.contains("ALPHA_RULE_V2"));
    assert!(!refreshed_conv.contains("ALPHA_RULE_V1"));

    let changed_task = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let t = goals::plan_change(
                tx,
                goal_ids[1],
                &[other_task("After rule change", "Check V2 rules.")],
                &[],
            )
            .await?[0];
            goals::run_queue(
                tx,
                t,
                NewRun {
                    brief: "After permission change.",
                    started_by: StartedBy::Plan,
                    tool: Some("lina-engine"),
                },
            )
            .await?;
            Ok(t)
        })
        .await
        .unwrap();
    let _ = changed_task;
    let next_worker = loop {
        let candidate = poll_worker(&core, "tok-keeper").await;
        if candidate["worker"]["brief"]
            .as_str()
            .is_some_and(|b| b.contains("After permission change."))
        {
            break candidate;
        }
    };
    let next_brief = next_worker["worker"]["brief"].as_str().unwrap();
    assert!(next_brief.contains("ALPHA_RULE_V2"));
    assert!(!next_brief.contains("ALPHA_RULE_V1"));
    assert!(!next_brief.contains("ALPHA_PERSONA_MARK"));
    assert!(!next_brief.contains("ALPHA_CONV_SECRET_MARK"));
}

#[tokio::test]
async fn keeper_change_blocks_previous_keepers_private_material_and_expired_grants() {
    let db = support::database("prompt_contract_transfer");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let owner = owner_client(&db).await;
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("transfer");
    let dir = stand_in.home.parent().unwrap().to_path_buf();
    let owner_flags = server::owner_args(&dir);
    let extra: Vec<&str> = owner_flags.iter().map(String::as_str).collect();
    let core = stand_in.core(&db, &magpie, &extra);

    seed_agent_markers(&owner, &store, "alpha", "ALPHA").await;
    seed_agent_markers(&owner, &store, "beta", "BETA").await;
    let node = join_node(&store, "alpha", "box", "tok-transfer").await;
    stand_in.every(&[
        answer_frame("a1", "Noted."),
        json!({"type": "settled", "says": 1, "outcome": "completed"}),
    ]);

    // Seed an owner message for alpha and a goal with two tasks.
    let scope_msg_resp = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", server::OWNER_ADDRESS)
        .json(&json!({"id": Uuid::new_v4(), "parts": [{"type": "text", "text": "Scope for transfer."}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(scope_msg_resp.status(), 200);
    let _ = scope_msg_resp.text().await.unwrap();
    let mid: i64 = owner
        .query_one(
            "SELECT message_id FROM talk.messages WHERE agent_id = 'alpha' AND speaker = 'owner'
             AND native->'owner_device' = 'true'::jsonb ORDER BY message_id DESC LIMIT 1",
            &[],
        )
        .await
        .unwrap()
        .get(0);

    let (goal, old_conv, task_open_card, task_approved_write) = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let conv: Uuid = tx
                .query_one(
                    "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', '') RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0);
            let g = goals::goal_open(
                tx,
                &AgentId::new("alpha"),
                conv,
                "Transfer target",
                "Move goal cleanly.",
                Some("area-transfer"),
                None,
            )
            .await?;
            let ids = goals::plan_change(
                tx,
                g,
                &[
                    other_task("Open write card", "Needs approval."),
                    other_task("Approved write", "Had prior keeper write grant."),
                ],
                &[],
            )
            .await?;
            // Plant alpha's private lesson on this area.
            tx.execute(
                "INSERT INTO goals.lessons (lesson_id, version, agent, goal_id, scope, text, outcome)
                 VALUES (gen_random_uuid(), 1, 'alpha', $1, 'area:area-transfer', 'ALPHA_LESSON_MARK', 'helpful')",
                &[&g.0],
            )
            .await?;
            Ok((g, conv, ids[0], ids[1]))
        })
        .await
        .unwrap();

    // Open an outward card and two write_grant cards (one left open, one approved-but-untaken).
    let (outward_card, open_write_card, approved_write_card) = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let opts = ["approve".to_owned(), "reject".to_owned()];
            let mk = |task, what: &'static str, key: Option<&'static str>| NewTodo {
                goal: Some(goal),
                task: Some(task),
                what,
                why: "test",
                recommend: "",
                material: "",
                once_key: key,
                options: &opts,
                due: None,
                judgement: true,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            let outward = goals::todo_open(
                tx,
                &AgentId::new("alpha"),
                mk(task_open_card, "Outward send", Some("outward:old:1")),
            )
            .await?
            .unwrap();
            let open_w = goals::todo_open(
                tx,
                &AgentId::new("alpha"),
                mk(task_open_card, "Write open", None),
            )
            .await?
            .unwrap();
            write_grant::ask(
                tx,
                &AgentId::new("alpha"),
                open_w.0,
                task_open_card.0,
                &Write {
                    node: node.0,
                    target: "/srv/alpha-open.txt".into(),
                },
            )
            .await?;
            let approved_w = goals::todo_open(
                tx,
                &AgentId::new("alpha"),
                mk(task_approved_write, "Write approved", None),
            )
            .await?
            .unwrap();
            write_grant::ask(
                tx,
                &AgentId::new("alpha"),
                approved_w.0,
                task_approved_write.0,
                &Write {
                    node: node.0,
                    target: "/srv/alpha-approved.txt".into(),
                },
            )
            .await?;
            Ok((outward, open_w, approved_w))
        })
        .await
        .unwrap();

    // Approve the second write grant under alpha (untaken before transfer).
    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let ans = goals::todo_answer(tx, approved_write_card, goals::Answer::Option("approve"))
                .await?;
            assert!(matches!(ans, goals::Answered::Ended(_)));
            Ok(())
        })
        .await
        .unwrap();

    // Seed both an expired call_grant and a live call_grant on alpha's old conversation.
    store
        .scoped(&AgentId::new("alpha"), async |tx| {
            test_call_grant(
                tx,
                &AgentId::new("alpha"),
                old_conv,
                "v-expired",
                "old action",
                None,
            )
            .await?;
            tx.execute(
                "UPDATE permissions.call_grants SET granted_at = now() - interval '25 hours'
                 WHERE conversation_id = $1 AND content_version = 'v-expired'",
                &[&old_conv],
            )
            .await?;
            test_call_grant(
                tx,
                &AgentId::new("alpha"),
                old_conv,
                "v-live",
                "live action",
                None,
            )
            .await?;
            Ok(())
        })
        .await
        .unwrap();

    // Transfer goal alpha -> beta via real request/display/finish path.
    let scope_text = "Move goal scope cleanly.";
    let scope_resp = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", server::OWNER_ADDRESS)
        .json(&json!({"id": Uuid::new_v4(), "parts": [{"type": "text", "text": scope_text}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(scope_resp.status(), 200);
    let _ = scope_resp.text().await.unwrap();
    let scope_mid: i64 = owner
        .query_one(
            "SELECT message_id FROM talk.messages WHERE agent_id = 'alpha' AND speaker = 'owner'
             AND native->'owner_device' = 'true'::jsonb AND native#>>'{input,parts,0,text}' = $1
             ORDER BY message_id DESC LIMIT 1",
            &[&scope_text],
        )
        .await
        .unwrap()
        .get(0);
    // Wait for both alpha owner turns to complete, the post-turn carry turn to stamp scope_mid,
    // and alpha's app queue to drain; then stop core so stripping `carried` cannot trigger a new
    // carry turn or NOWAIT lock contention during the direct handoff fixture checks.
    wait_until("alpha owner turns settled and carry turn drained", async || {
        let ready: bool = owner
            .query_one(
                "SELECT (SELECT count(*) = 2 FROM talk.messages m JOIN talk.turns t USING (turn_id)
                         WHERE m.message_id = ANY($1) AND t.state = 'complete')
                    AND (SELECT native ? 'carried' FROM talk.messages WHERE message_id = $2)
                    AND NOT EXISTS (SELECT FROM talk.turns t JOIN talk.conversations c USING (conversation_id)
                                    WHERE c.agent_id = 'alpha' AND c.kind = 'app' AND t.state IN ('queued', 'running'))",
                &[&vec![mid, scope_mid], &scope_mid],
            )
            .await
            .unwrap()
            .get(0);
        ready.then_some(())
    })
    .await;
    drop(core);
    owner
        .execute(
            "UPDATE talk.messages
             SET native = jsonb_build_object('owner_device', true, 'input', jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('type', 'text', 'text', $2::text))))
             WHERE message_id = $1",
            &[&scope_mid, &scope_text],
        )
        .await
        .unwrap();
    let scope_line: i64 = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let slug: String = tx
                .query_one("SELECT memory.page_of('person:owner', false)", &[])
                .await?
                .get(0);
            let row = tx
                .query_one(
                    "SELECT memory.add_line($1, NULL, '2026-12-22'::text::date, $2, ARRAY[$3::bigint])",
                    &[&slug, &scope_text, &scope_mid],
                )
                .await?;
            Ok(row.get(0))
        })
        .await
        .unwrap();

    let review_id = Uuid::new_v4();
    let instruction = json!({
        "goal": goal.0,
        "to": "beta",
        "scope": "only listed conclusions",
        "needs": [[scope_line], [scope_line], [scope_line], [scope_line], [scope_line], [scope_line]],
    });
    let instruction_text = format!("Transfer goal {instruction}");
    let content_with_head = format!("At 2026-12-22\n\n{instruction_text}");
    owner
        .execute(
            "UPDATE talk.messages
             SET content = $2,
                 content_sha256 = encode(sha256(convert_to($2, 'UTF8')), 'hex'),
                 native = jsonb_build_object('owner_device', true, 'input', jsonb_build_object('parts', jsonb_build_array(jsonb_build_object('type', 'text', 'text', $3::text))))
             WHERE message_id = $1",
            &[&mid, &content_with_head, &instruction_text],
        )
        .await
        .unwrap();
    let shown = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let requested: bool = tx
                .query_one(
                    "SELECT goals.request_change($1, $2, 'beta', $3, $4)",
                    &[&mid, &goal.0, &review_id, &instruction_text],
                )
                .await?
                .get(0);
            assert!(requested, "goals.request_change refused handoff request");
            tx.execute("SELECT set_config('lina.agent_id', 'beta', true)", &[])
                .await?;
            let b_conv: Uuid = tx
                .query_one(
                    "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'beta' AND kind = 'app' LIMIT 1",
                    &[],
                )
                .await?
                .get(0);
            tx.execute(
                "INSERT INTO talk.turns (turn_id, conversation_id, agent_id, model, reasoning_effort, state)
                 VALUES ($1, $2, 'beta', 'test-model', 'none', 'running')",
                &[&review_id, &b_conv],
            )
            .await?;
            tx.execute(
                "INSERT INTO talk.messages (uid, turn_id, conversation_id, agent_id, role, source, speaker, content, content_sha256, native)
                 VALUES (gen_random_uuid()::text, $1, $2, 'beta', 'user', 'gateway', 'gateway', '[LINA note]\n\nReview this goal handoff.', encode(sha256(convert_to('[LINA note]\n\nReview this goal handoff.', 'UTF8')), 'hex'), '{\"review\": true}'::jsonb)",
                &[&review_id, &b_conv.to_string()],
            )
            .await?;
            let shown: Option<Value> = tx
                .query_one("SELECT goals.bound_display($1)", &[&review_id])
                .await?
                .get(0);
            Ok(shown)
        })
        .await
        .unwrap();
    let shown = match shown {
        Some(v) => v,
        None => panic!("goals.bound_display returned NULL"),
    };
    let accept_text = shown["accept"].as_str().unwrap().to_owned();
    let accepted = store
        .scoped(&AgentId::new("beta"), async |tx| {
            let b_conv: Uuid = tx
                .query_one(
                    "SELECT conversation_id FROM talk.conversations WHERE agent_id = 'beta' AND kind = 'app' LIMIT 1",
                    &[],
                )
                .await?
                .get(0);
            tx.execute(
                "INSERT INTO talk.messages (uid, turn_id, conversation_id, agent_id, role, source, speaker, content, content_sha256)
                 VALUES (gen_random_uuid()::text, $1, $2, 'beta', 'assistant', 'agent', 'agent', $3, encode(sha256(convert_to($3, 'UTF8')), 'hex'))",
                &[&review_id, &b_conv.to_string(), &accept_text],
            )
            .await?;
            tx.execute(
                "UPDATE talk.turns SET state = 'complete' WHERE turn_id = $1",
                &[&review_id],
            )
            .await?;
            Ok(accept_text)
        })
        .await
        .unwrap();
    assert!(accepted.starts_with("I accept responsibility"));
    store
        .scoped(&AgentId::new("beta"), async |tx| {
            goals::test_transfer_finish(tx, &AgentId::new("beta"), review_id).await
        })
        .await
        .unwrap();
    let row = owner
        .query_one(
            "SELECT agent, conversation_id FROM goals.goals WHERE goal_id = $1",
            &[&goal.0],
        )
        .await
        .unwrap();
    let (current_agent, new_conv): (String, Uuid) = (row.get(0), row.get(1));
    assert_eq!(
        current_agent, "beta",
        "transfer::finish did not transfer keeper"
    );
    assert_ne!(
        new_conv, old_conv,
        "transfer::finish did not switch conversation"
    );
    let new_prompt: String = owner
        .query_one(
            "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1",
            &[&new_conv],
        )
        .await
        .unwrap()
        .get(0);
    assert!(new_prompt.contains("BETA_PERSONA_MARK"));
    for forbidden in [
        "ALPHA_PERSONA_MARK",
        "ALPHA_OWNER_MEM_MARK",
        "ALPHA_REL_MEM_MARK",
        "ALPHA_CONV_SECRET_MARK",
        "ALPHA_LESSON_MARK",
    ] {
        assert!(
            !new_prompt.contains(forbidden),
            "beta goal prompt leaked {forbidden}"
        );
    }
    // Both prior-keeper open cards must be closed by transfer::finish.
    for (label, card) in [
        ("outward_card", outward_card),
        ("open_write_card", open_write_card),
    ] {
        let state = store
            .scoped(&AgentId::new("alpha"), async |tx| {
                goals::todo_answer(tx, card, goals::Answer::Option("approve")).await
            })
            .await
            .unwrap();
        assert!(
            matches!(state, goals::Answered::NotOpen),
            "{label} stayed open after transfer: {state:?}"
        );
    }

    // Expired call grant fails on old_conv; alpha's live call grant fails on beta's new_conv.
    let expired_ok = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            test_call_grant_take(tx, old_conv, "v-expired", "old action", None).await
        })
        .await
        .unwrap();
    let cross_ok = store
        .scoped(&AgentId::new("beta"), async |tx| {
            test_call_grant_take(tx, new_conv, "v-live", "live action", None).await
        })
        .await
        .unwrap();
    assert!(!expired_ok, "expired call_grant must not succeed");
    assert!(
        !cross_ok,
        "old keeper call_grant must not match new keeper conversation"
    );

    // Re-launch core and poll task_approved_write under beta's node.
    let core = stand_in.core(&db, &magpie, &extra);
    let worker_run = store
        .shared(async |tx| {
            goals::run_queue(
                tx,
                task_approved_write,
                NewRun {
                    brief: "After keeper change.",
                    started_by: StartedBy::Plan,
                    tool: Some("lina-engine"),
                },
            )
            .await
        })
        .await
        .unwrap();
    assert!(worker_run.is_some());
    let claimed = poll_worker(&core, "tok-transfer").await;
    let brief = claimed["worker"]["brief"].as_str().unwrap();
    for forbidden in [
        "ALPHA_PERSONA_MARK",
        "ALPHA_OWNER_MEM_MARK",
        "ALPHA_REL_MEM_MARK",
        "ALPHA_CONV_SECRET_MARK",
        "ALPHA_LESSON_MARK",
    ] {
        assert!(!brief.contains(forbidden), "beta worker leaked {forbidden}");
    }
    assert!(
        claimed["write"].is_null(),
        "previous keeper's untaken write_grant leaked to beta's worker: {}",
        claimed["write"]
    );
}

#[tokio::test]
async fn limit_final_turn_is_mechanical_while_end_report_keeps_keeper_voice_and_memory() {
    let db = support::database("prompt_contract_final");
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&db.app_dsn(), 4).await.unwrap();
    let owner = owner_client(&db).await;
    let magpie = Magpie::start(Vec::new());
    let stand_in = StandIn::new("final");
    let core = stand_in.core(&db, &magpie, GOAL_DRIVER_ON);

    seed_agent_markers(&owner, &store, "alpha", "ALPHA").await;
    add_conduct_rule(&owner, "alpha", "ALPHA_RULE_MARK stay factual.").await;

    let goal = store
        .scoped(&AgentId::new("alpha"), async |tx| {
            let conv: Uuid = tx
                .query_one(
                    "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', '') RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0);
            let g = goals::goal_open(
                tx,
                &AgentId::new("alpha"),
                conv,
                "Limited goal",
                "Hit wake limit cleanly.",
                None,
                None,
            )
            .await?;
            tx.execute(
                "UPDATE goals.goals SET wakes = 60 WHERE goal_id = $1",
                &[&g.0],
            )
            .await?;
            Ok(g)
        })
        .await
        .unwrap();

    stand_in.every(&[
        answer_frame("r1", "FINAL_REPORT_MARKER work stopped at wake limit."),
        json!({"type": "settled", "says": 1, "outcome": "completed"}),
    ]);

    wait_until("app report turn completed", async || {
        let count: i64 = owner
            .query_one(
                "SELECT count(*) FROM talk.turns t
                 JOIN talk.conversations c USING (conversation_id)
                 WHERE c.kind = 'app' AND t.state = 'complete'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
        (count >= 1).then_some(())
    })
    .await;

    let opens = stand_in.of("open");
    assert!(
        opens.len() >= 2,
        "expected final_record open + app end report open, got {}",
        opens.len()
    );
    let final_open = opens
        .iter()
        .find(|o| o["system_prompt"].as_str() == Some(FINAL_RECORD_SYSTEM))
        .expect("mechanical final_record open frame");
    assert_eq!(final_open["tools"], json!([]));
    assert_eq!(final_open["round_limit"], json!(3));
    assert_eq!(final_open["async_jobs"], Value::Null);
    let final_sys = final_open["system_prompt"].as_str().unwrap();
    for forbidden in [
        "ALPHA_PERSONA_MARK",
        "ALPHA_OWNER_MEM_MARK",
        "ALPHA_REL_MEM_MARK",
        "## Private state",
        "## World recall",
        "## Applicable terms",
    ] {
        assert!(
            !final_sys.contains(forbidden),
            "final_record system prompt leaked {forbidden}"
        );
    }

    let report_open = opens
        .iter()
        .find(|o| {
            o["system_prompt"]
                .as_str()
                .is_some_and(|s| s.contains("ALPHA_PERSONA_MARK"))
        })
        .expect("app end report open frame with keeper voice");
    let report_sys = report_open["system_prompt"].as_str().unwrap();
    for expected in [
        "ALPHA_PERSONA_MARK",
        "ALPHA_OWNER_MEM_MARK",
        "ALPHA_REL_MEM_MARK",
        "ALPHA_RULE_MARK",
    ] {
        assert!(
            report_sys.contains(expected),
            "end report missing keeper marker {expected}"
        );
    }
    let says = stand_in.of("say");
    assert!(
        says.iter().any(|s| {
            s["text"]
                .as_str()
                .is_some_and(|t| t.contains("FINAL_REPORT_MARKER"))
        }),
        "end report say missing finish report"
    );
    let _ = (goal, core, EndedBy::Core);
}

#[test]
fn stand_in_sent_fails_on_unreadable_whole_line() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("stand-in-bad-line-{}", Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let record = dir.join("record");
    let sent_path = dir.join("record.sent");
    fs::write(&sent_path, "{\"type\":\"open\"}\nnot-json\n").unwrap();
    let stand_in = StandIn {
        home: dir.clone(),
        script: dir.join("engine"),
        record,
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| stand_in.sent()));
    let _ = fs::remove_dir_all(&dir);
    let err = result.expect_err("StandIn::sent must fail on an unreadable whole line");
    let msg = err
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| err.downcast_ref::<&str>().copied())
        .unwrap_or_default();
    assert!(
        msg.contains("record.sent") && msg.contains("not-json"),
        "panic message must name the record file and offending line: {msg}"
    );
}
