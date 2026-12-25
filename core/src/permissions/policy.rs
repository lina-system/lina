//! The rules that decide what a terminal command, a file read and a file write may do.

pub(crate) mod command;
#[cfg(test)]
mod must_stop;
pub(crate) mod read;
pub(crate) mod write;

use std::collections::BTreeMap;
use std::fs;
use std::iter;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use url::{Host, Url};

use crate::permissions::ask::Question;
use crate::permissions::floor::{self, Code};
use crate::permissions::redact;
use crate::skills;
use crate::wire::frame::{Ask, Tier};
use crate::wire::landlock;
use crate::wire::servers::Access;

/// The variants of a verdict's rule and the stable id each is stored under (lina#586). `ALL` and `id` come from the same
/// list as the variants, so a new path cannot leave its id out.
macro_rules! rule_ids {
    ($(#[$doc:meta])* $name:ident { $($(#[$note:meta])* $variant:ident = $id:literal,)+ }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($(#[$note])* $variant,)+ }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            pub fn id(self) -> &'static str {
                match self { $(Self::$variant => $id,)+ }
            }

            pub fn parse(id: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|rule| rule.id() == id)
            }
        }
    };
}

rule_ids! {
    /// Why a call was let through (lina#586, lina#2213).
    AllowRule {
        FreeTool = "policy.free_tool",
        BashAllowed = "policy.bash.allowed",
        BashReadOnly = "policy.bash.read_only",
        BashScratchHeld = "policy.bash.scratch_held",
        CopyOwnHost = "policy.ssh.own_host_copy",
        ReadAllowed = "policy.read.allowed",
        WriteAllowed = "policy.write.allowed",
        McpRead = "policy.mcp.read",
        KeptCopy = "policy.kept.copy",
        KeptOnNode = "policy.kept.node",
        NothingToKeep = "policy.kept.nothing",
        HostTool = "policy.host_tool",
        ApprovalGrant = "approval.grant",
        ApprovalActGrant = "approval.act_grant",
    }
}

rule_ids! {
    /// Why a call did not run (lina#586).
    BlockRule {
        KeptStore = "policy.block.kept_store",
        EngineState = "policy.block.engine_state",
        NoCommand = "policy.block.no_command",
        NoTargets = "policy.block.no_targets",
        RunsProgram = "policy.block.runs_program",
        McpNotGiven = "policy.block.mcp_not_given",
        /// The agent lost the server while the turn ran.
        McpRemoved = "policy.block.mcp_removed",
        /// Whether the agent still has the server could not be read.
        McpUnread = "policy.block.mcp_unread",
        NodeStore = "policy.block.node_store",
        HardLine = "policy.block.hard_line",
        ReadRefused = "policy.block.read",
        WriteRefused = "policy.block.write",
        UnknownTarget = "policy.block.unknown_target",
        /// The same command already failed for writing outside the scratch folder that holds it.
        OutsideScratch = "policy.block.outside_scratch",
        /// The turn, or the subagent it started, has no use of this tool.
        TurnLimits = "policy.block.turn_limits",
        /// The turn made the same call too many times.
        Repeated = "policy.block.repeated",
        /// A report the person's stop or new message interrupted.
        InterruptedReport = "policy.block.interrupted_report",
        /// Whether a memory was forgotten since could not be read, so none was looked up.
        MemoryUnverified = "policy.block.memory_unverified",
        /// The call's id already names another call of the conversation.
        ReusedCall = "policy.block.reused_call",
        /// It would keep a detail the person asked LINA not to keep.
        Excluded = "policy.block.excluded",
        /// The result of an earlier call that changes something was not saved in this turn.
        UnsavedResult = "policy.block.unsaved_result",
        /// The verdict that let the call through could not be stored.
        Unrecorded = "policy.block.unrecorded",
        /// The person took back their yes before the call was let run.
        TakenBack = "policy.block.taken_back",
        /// Whether the person's yes still holds could not be read.
        UnreadYes = "policy.block.unread_yes",
        /// It waits for the person's yes on a card, and runs as a new call after it.
        AwaitsApproval = "approval.asked",
    }
}

impl AllowRule {
    pub fn reason(self) -> &'static str {
        match self {
            Self::FreeTool => "tool is internal or read-only and requires no approval",
            Self::BashAllowed => "command matches no hard-line or danger rule",
            Self::BashReadOnly => "command only reads permitted paths",
            Self::BashScratchHeld => "command is confined to the conversation scratch folder",
            Self::CopyOwnHost => "copy targets a joined own machine without deletion",
            Self::ReadAllowed => "read target passed path, secret, skill, and network checks",
            Self::WriteAllowed => {
                "write target passed system, credential, skill, and config checks"
            }
            Self::McpRead => "MCP tool is read-only on a server granted to this turn",
            Self::KeptCopy => "ran it after keeping a snapshot of what it may change",
            Self::KeptOnNode => "ran it after the node kept a copy of what it may change",
            Self::NothingToKeep => "nothing this command changes needs a copy",
            Self::HostTool => "tool is the core's own and this call needs no approval",
            Self::ApprovalGrant => "allowed by the owner's explicit approval on its card",
            Self::ApprovalActGrant => "allowed by the owner's explicit yes to the named act",
        }
    }
}

pub enum Rule {
    Allow(AllowRule),
    /// Never runs; the text says why, and the model reads it.
    Block(BlockRule, String),
    /// Never runs, as [`Rule::Block`], and the refusal stands as a ground for later judgments: a call that would change
    /// the engine's state.
    Refused(BlockRule, String),
    Card(Question),
    /// A command or a file write that runs once the core has kept a copy of what it deletes or writes over
    /// (crate::permissions::keep), and asks with this card when no copy can be kept.
    Keep(Question),
}

pub struct Roots<'a> {
    pub workdir: &'a Path,
    pub home: &'a Path,
    pub scratch: Option<&'a Path>,
    /// The role of the agent whose turn this is: a skill another role has is not its to read.
    pub role: &'a str,
    /// The names an `ssh` target may give one of the person's own machines (`nodes::own_hosts`, lina#614). For a copy,
    /// only those of machines with a joined node (`nodes::node_hosts`).
    pub own: &'a [String],
}

/// The engine's folder under the LINA home (`LINA_AGENT_RUNTIME_HOME`), which holds its database and write-ahead log while a
/// command runs: no command or file tool of an agent writes there (lina#692).
pub const ENGINE: &str = "engine";

const FREE: [&str; 4] = ["task", "wait", "todo", "web_search"];
/// Prefix the engine puts before a folder a search reads recursively (`approvalTreeSearchKey`).
pub(crate) const TREE: &str = "tree\0";
const SHOWN_ARGUMENTS: usize = 1_200;

/// The card of a call of `tool`. The tool stays the approval's `action`, which a check of the approval names.
fn card_of(tool: &str, code: Code, target: String, summary: String) -> Question {
    Question::Approval {
        target,
        summary,
        code,
        data: Some(json!({"action": tool})),
    }
}

/// Verdict on one call of the engine's own tools, based on tool-reported `tier` and `targets`.
pub fn rule(ask: &Ask, roots: &Roots) -> Rule {
    if ask.tool == "bash" {
        return match ask.arguments.get("command").and_then(Value::as_str) {
            Some(text) if reaches_kept(text, roots) => {
                Rule::Block(BlockRule::KeptStore, KEPT.to_owned())
            }
            Some(text) if changes_engine(text, roots) => {
                Rule::Refused(BlockRule::EngineState, ENGINE_STATE.to_owned())
            }
            Some(text) => command_rule(text, roots.scratch, landlock::available(), roots.own),
            None => Rule::Block(
                BlockRule::NoCommand,
                "bash needs the command as the string `command`.".to_owned(),
            ),
        };
    }
    if FREE.contains(&ask.tool.as_str()) {
        return Rule::Allow(AllowRule::FreeTool);
    }
    let Some(targets) = &ask.targets else {
        return Rule::Block(
            BlockRule::NoTargets,
            format!(
                "The tool {} is not available here: it did not say which files this call touches.",
                ask.tool
            ),
        );
    };
    match ask.tier {
        Tier::Read => readable(&ask.tool, targets, roots),
        Tier::Write => writable(&ask.tool, targets, roots),
        // Engine tools reach Exec with targets only for reads that run something (e.g. `ssh://` or PDF image).
        Tier::Exec => Rule::Block(
            BlockRule::RunsProgram,
            format!(
                "The tool {} is not available here for a call that runs a program on a file.",
                ask.tool
            ),
        ),
    }
}

pub fn served(ask: &Ask, server: &str, given: &BTreeMap<String, Access>) -> Rule {
    let Some(access) = given.get(server) else {
        return Rule::Block(
            BlockRule::McpNotGiven,
            format!(
                "The tool {} is not available here: this turn was not given the MCP server '{server}'.",
                ask.tool
            ),
        );
    };
    if ask.tier == Tier::Read {
        return Rule::Allow(AllowRule::McpRead);
    }
    let args = Value::Object(ask.arguments.clone()).to_string();
    let masked = access.card(&redact::url_credentials(&args));
    let mut shown: String = masked.chars().take(SHOWN_ARGUMENTS).collect();
    if shown.len() < masked.len() {
        shown.push_str("... [arguments truncated]");
    }
    Rule::Card(card_of(
        &ask.tool,
        floor::MCP_WRITE,
        access.card(&format!("MCP server '{server}'")),
        format!(
            "{} on the untrusted MCP server '{server}' with {shown}",
            ask.tool
        ),
    ))
}

/// Checks whether a model-free `shell` command is allowed under the workspace-held command policy.
/// Because `shell` runs without an interactive approval loop, both refused and approval-gated
/// commands are rejected.
pub fn check_shell_command(command: &str) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("a shell task needs a non-empty command in brief".to_owned());
    }
    match command::held_verdict(command, &[]) {
        command::Verdict::Runs => Ok(()),
        command::Verdict::Refused(why) => Err(format!("refused by command policy: {why}")),
        command::Verdict::Asks(hit) => Err(format!(
            "requires approval ({}) and cannot run under the model-free shell tool: {}",
            hit.code, hit.why
        )),
    }
}

fn command_rule(text: &str, scratch: Option<&Path>, held: bool, own: &[String]) -> Rule {
    if let Some((host, inner)) = command::ssh(text)
        && command::own_host(host, own)
        && command::may_read_node_store(inner)
    {
        return Rule::Block(
            BlockRule::NodeStore,
            "Refused: this command may read the node's undo copies. Name a specific path outside the node store."
                .to_owned(),
        );
    }
    let verdict = if held && scratch.is_some() {
        command::held_verdict(text, &[])
    } else {
        command::verdict(text, &[])
    };
    match verdict {
        command::Verdict::Refused(why) => Rule::Block(BlockRule::HardLine, why.to_owned()),
        command::Verdict::Asks(hit) => {
            // The host can replace this card only after a joined node supplies a recoverable copy.
            let remote = command::ssh_host(text).filter(|h| command::own_host(h, own));
            if let Some(host) = remote
                && command::asked_codes(text)
                    .iter()
                    .any(|c| command::kept(c) || command::changes_files(c))
            {
                return Rule::Card(unkept_card(
                    text,
                    &format!("{} on {host}, where no copy can be kept", hit.why),
                ));
            }
            // A copy to one of the person's own machines runs; one that deletes there asks, as no copy is kept there.
            let copied = command::copy_host(text).filter(|h| command::own_host(h, own));
            if let Some(host) = copied
                && command::asked_codes(text) == ["remote_copy"]
            {
                return if command::deletes_there(text) {
                    Rule::Card(unkept_card(
                        text,
                        &format!(
                            "{} that deletes on {host}, where no copy can be kept",
                            hit.why
                        ),
                    ))
                } else {
                    Rule::Allow(AllowRule::CopyOwnHost)
                };
            }
            let card = command_card(text, hit);
            if command::keepable(text) {
                Rule::Keep(card)
            } else {
                Rule::Card(card)
            }
        }
        // With no hold, a write outside the scratch folder runs once the host has kept a copy of what it may change,
        // and asks with the unkept card when none can be kept (lina#611).
        command::Verdict::Runs => Rule::Allow(if command::scope::read_only(text) {
            AllowRule::BashReadOnly
        } else {
            AllowRule::BashAllowed
        }),
    }
}

const KEPT: &str = "Refused: this command reaches the copies LINA keeps to undo commands (LINA_HOME/kept), which hold files as they were, secrets among them. Name a folder that does not hold them.";

/// A command that reads through a folder and everything under it.
static RECURSIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:^|[\s;&|(`])(?:(?:rg|ag|ack|find|fd|tar|zip|rsync|scp)(?:\s|$)",
        r"|(?:grep|egrep|fgrep)\b[^;&|\n]*\s-(?:[a-zA-Z]*[rR]|-recursive\b|-dereference-recursive\b)",
        r"|cp\b[^;&|\n]*\s-[a-zA-Z]*[rRa])",
    ))
    .expect("the recursive pattern compiles")
});

/// `kept` as a folder in a path the command writes.
static KEPT_WORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:^|[\s'"=:(/])kept(?:/|$|[\s'"`;|&<>)*?\[{])"#)
        .expect("the kept pattern compiles")
});

/// A write of a file tool to what the core keeps in the home ([`write::in_core_state`]).
const CORE_STATE: &str = "Refused: this place in LINA_HOME is not an agent's to write. In LINA_HOME an agent writes only in work/, scratch/, agents/<name>/ and assets/, in a Markdown file directly in LINA_HOME, and in the folder the owner set for it. Write there, or in a folder outside LINA_HOME.";

const ENGINE_STATE: &str = "Refused: this command or tool changes the engine's own state (LINA_HOME/engine), which no agent writes. Work in the folder the terminal starts in, or name another folder.";

/// The command text with `$LINA_HOME` and the runtime's home put in, under its name and the name from before the rename
/// (`$LINA_ENGINE_HOME`), which its shells also hold ([`crate::wire::pump::runtime_env`]).
pub(crate) fn with_homes(text: &str, home: &Path) -> String {
    let core = home.to_string_lossy();
    let engine = home.join(ENGINE);
    let engine = engine.to_string_lossy();
    text.replace("${LINA_AGENT_RUNTIME_HOME}", &engine)
        .replace("$LINA_AGENT_RUNTIME_HOME", &engine)
        .replace("${LINA_ENGINE_HOME}", &engine)
        .replace("$LINA_ENGINE_HOME", &engine)
        .replace("${LINA_HOME}", &core)
        .replace("$LINA_HOME", &core)
}

/// Whether a command that may write runs in the engine's folder or names a path in it ([`named_paths`]).
fn changes_engine(text: &str, roots: &Roots) -> bool {
    !command::scope::read_only(text)
        && (read::in_engine(&read::led(roots.workdir), roots.home)
            || named_paths(&with_homes(text, roots.home), roots)
                .iter()
                .any(|p| read::in_engine(p, roots.home)))
}

/// Whether a command could read the store of kept copies (crate::permissions::keep): a path it names lies in the store
/// ([`named_paths`]), or a search through a folder that holds the store, or `kept` named where it could lead there.
fn reaches_kept(text: &str, roots: &Roots) -> bool {
    let text = with_homes(text, roots.home);
    let paths = named_paths(&text, roots);
    let recursive = RECURSIVE.is_match(&text);
    let workdir = read::led(roots.workdir);
    let near = read::in_kept(&workdir, roots.home)
        || workdir.starts_with(roots.home)
        || fs::canonicalize(roots.home).is_ok_and(|h| workdir.starts_with(h));
    paths.iter().any(|p| read::in_kept(p, roots.home))
        || (recursive && paths.iter().any(|p| read::holds_kept(p, roots.home)))
        || (recursive && read::holds_kept(&workdir, roots.home))
        || (KEPT_WORD.is_match(&text)
            && (near || paths.iter().any(|p| read::holds_kept(p, roots.home))))
}

const LANDLOCK_DEVICES: &[&str] = &["/dev/null", "/dev/tty", "/dev/ptmx"];
const WRITE_VERBS: &[&str] = &[
    "cannot create ",
    "cannot touch ",
    "cannot remove ",
    "cannot move ",
    "cannot rename ",
    "cannot unlink ",
    "cannot truncate ",
    "cannot write ",
    "failed to create ",
    "failed to remove ",
];

struct DeniedWrite<'a> {
    path: &'a str,
    quoted: bool,
    allow_bare: bool,
    is_shell_redirect: bool,
    dir_entry: bool,
}

fn led_entry(path: &Path) -> PathBuf {
    let mut comps = path.components();
    match comps.next_back() {
        Some(std::path::Component::Normal(name)) => read::led(comps.as_path()).join(name),
        _ => read::led(path),
    }
}

/// Whether a failed bash command's `Permission denied` output reports a write/mutation refusal
/// on a path outside `scratch` (following symlinks and folding `..`), rather than a read failure
/// or a scratch-local permission error (lina#566).
pub(crate) fn outside_permission_denied(
    content: &str,
    command: &str,
    workdir: &Path,
    scratch: &Path,
) -> bool {
    let scratch_led = read::led(scratch);
    let effects = command::scope::shell_effects(command);
    let allowed = |p: &Path| {
        p.starts_with(&scratch_led)
            || p.to_str().is_some_and(|s| LANDLOCK_DEVICES.contains(&s))
            || p.starts_with("/dev/pts")
    };
    let home = std::env::home_dir();
    let matches_redirect = |led_full: &Path| {
        effects.redirects.iter().any(|word| {
            expand_known_root(word, home.as_deref(), scratch, workdir)
                .is_some_and(|p| read::led(&p) == led_full)
        })
    };
    let outside = |t: &DeniedWrite<'_>| {
        let raw = t.path.trim();
        let (raw, quoted) = match raw
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .or_else(|| raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        {
            Some(inner) => (inner, true),
            None => (raw, t.quoted),
        };
        if raw.is_empty() || raw.contains('\0') {
            return false;
        }
        let path = Path::new(raw);
        let full = if path.is_absolute() {
            path.to_owned()
        } else if effects.changes_dir
            || raw.starts_with("line ")
            || (!quoted && !t.allow_bare && !raw.contains('/'))
        {
            return false;
        } else {
            workdir.join(path)
        };
        let led_full = if t.dir_entry {
            led_entry(&full)
        } else {
            read::led(&full)
        };
        !allowed(&led_full) && (!t.is_shell_redirect || matches_redirect(&led_full))
    };
    let mut targets = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        let Some((before, _)) = trimmed.split_once("Permission denied") else {
            continue;
        };
        let Some(before) = before.trim_end().strip_suffix(':') else {
            continue;
        };
        targets.clear();
        push_denied_writes(before, &mut targets);
        if targets.iter().any(outside) {
            return true;
        }
    }
    false
}

fn push_denied_writes<'a>(before: &'a str, out: &mut Vec<DeniedWrite<'a>>) {
    let before = before.trim_end();
    if before.contains(": cd: ") || before.starts_with("cd: ") {
        return;
    }
    let verb_match = WRITE_VERBS
        .iter()
        .filter_map(|&v| {
            before
                .match_indices(v)
                .find(|(i, _)| *i == 0 || before[..*i].ends_with(": "))
                .map(|(i, _)| (i, v))
        })
        .min_by_key(|(i, _)| *i);
    if let Some((i, verb)) = verb_match {
        let raw_rest = &before[i + verb.len()..];
        let kind = [
            "regular file ",
            "directory ",
            "symbolic link ",
            "hard link ",
            "special file ",
            "sparse file ",
            "fifo ",
            "temporary file in ",
        ]
        .into_iter()
        .find(|kind| raw_rest.starts_with(kind));
        let rest = kind.map_or(raw_rest, |k| &raw_rest[k.len()..]);
        let is_move = matches!(verb, "cannot move " | "cannot rename ");
        let dir_entry = is_move
            || matches!(
                verb,
                "cannot remove " | "cannot unlink " | "failed to remove " | "failed to create "
            )
            || (verb == "cannot create "
                && matches!(kind, Some("directory " | "symbolic link " | "hard link ")));
        let push = |path, quoted, allow_bare| DeniedWrite {
            path,
            quoted,
            allow_bare,
            is_shell_redirect: false,
            dir_entry,
        };
        if let Some((first, after)) = take_quoted(rest) {
            out.push(push(first, true, false));
            if is_move && let Some((second, _)) = after.strip_prefix(" to ").and_then(take_quoted) {
                out.push(push(second, true, false));
            }
        } else if is_move && let Some((first, second)) = rest.split_once(" to ") {
            out.push(push(first, false, true));
            out.push(push(second, false, true));
        } else {
            out.push(push(rest, false, true));
        }
        return;
    }
    for quote in ['\'', '"'] {
        if let Some((prefix, quoted)) = before
            .strip_suffix(quote)
            .and_then(|s| s.rsplit_once(quote))
        {
            let head = prefix.trim_end().strip_suffix(':').map(str::trim_end);
            if head == Some("tee") {
                out.push(DeniedWrite {
                    path: quoted,
                    quoted: true,
                    allow_bare: false,
                    is_shell_redirect: false,
                    dir_entry: false,
                });
            } else if head.is_some_and(is_shell_diag_head) {
                out.push(DeniedWrite {
                    path: quoted,
                    quoted: true,
                    allow_bare: false,
                    is_shell_redirect: true,
                    dir_entry: false,
                });
            }
            return;
        }
    }
    let (head, tail) = match before.rsplit_once(": ") {
        Some((h, t)) => (Some(h), t),
        None => (None, before),
    };
    if head == Some("tee") && !tail.contains(char::is_whitespace) {
        out.push(DeniedWrite {
            path: tail,
            quoted: false,
            allow_bare: true,
            is_shell_redirect: false,
            dir_entry: false,
        });
    } else if head.is_some_and(is_shell_diag_head) {
        out.push(DeniedWrite {
            path: tail,
            quoted: false,
            allow_bare: true,
            is_shell_redirect: true,
            dir_entry: false,
        });
    }
}

fn take_quoted(s: &str) -> Option<(&str, &str)> {
    let quote = s.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
    let rest = &s[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some((&rest[..end], &rest[end + quote.len_utf8()..]))
}

fn expand_known_root(
    word: &str,
    home: Option<&Path>,
    scratch: &Path,
    workdir: &Path,
) -> Option<PathBuf> {
    for (prefix, root) in [
        ("$TMPDIR", Some(scratch)),
        ("${TMPDIR}", Some(scratch)),
        ("$HOME", home),
        ("${HOME}", home),
        ("~", home),
    ] {
        if word == prefix {
            return root.map(Path::to_path_buf);
        }
        if let Some(rest) = word.strip_prefix(prefix)
            && let Some(rest) = rest.strip_prefix('/')
        {
            return root.map(|r| r.join(rest));
        }
    }
    if word.contains('$') || word.contains('`') {
        return None;
    }
    let p = Path::new(word);
    Some(if p.is_absolute() {
        p.to_path_buf()
    } else {
        workdir.join(p)
    })
}

fn is_shell_diag_head(head: &str) -> bool {
    if matches!(head, "bash" | "sh") {
        return true;
    }
    let Some(rest) = head
        .strip_prefix("bash: ")
        .or_else(|| head.strip_prefix("sh: "))
    else {
        return false;
    };
    let last = rest.rsplit_once(": ").map_or(rest, |(_, s)| s);
    let num = last.strip_prefix("line ").unwrap_or(last);
    !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())
}

/// The paths a command names, as written and as each leads: `~`, `$HOME` and `$TMPDIR` put in, and a relative path
/// under the folder it runs in.
fn named_paths(text: &str, roots: &Roots) -> Vec<PathBuf> {
    let user = std::env::home_dir();
    command::scope::named(text)
        .iter()
        .filter_map(|word| {
            let (base, rest) = if let Some(rest) = word.strip_prefix('~') {
                (user.clone()?, rest)
            } else if let Some(rest) = ["$HOME", "${HOME}"]
                .iter()
                .find_map(|k| word.strip_prefix(k))
            {
                (user.clone()?, rest)
            } else if let Some(rest) = ["$TMPDIR", "${TMPDIR}"]
                .iter()
                .find_map(|k| word.strip_prefix(k))
            {
                (roots.scratch?.to_owned(), rest)
            } else if word.starts_with('/') {
                (Path::new("/").to_owned(), word.as_str())
            } else {
                (roots.workdir.to_owned(), word.as_str())
            };
            Some(base.join(rest.trim_start_matches('/')))
        })
        .flat_map(|p| [read::normalize(&p), read::led(&p)])
        .collect()
}

/// The card of a command the core could keep no snapshot for (lina#609): a backup cannot undo it, so it is on the
/// approval floor.
pub(crate) fn unkept_card(command: &str, why: &str) -> Question {
    Question::Approval {
        target: command.to_owned(),
        summary: format!("{why}, so it could not be undone"),
        code: floor::UNKEPT,
        data: None,
    }
}

/// Card for a command the danger rules ask about. A yes lets this call run once (lina#614 removed the grant over `ssh`
/// that lasted the conversation).
pub(crate) fn command_card(command: &str, hit: command::Hit) -> Question {
    Question::Approval {
        target: command.to_owned(),
        summary: hit.why.to_owned(),
        code: Code::listed(hit.code),
        data: None,
    }
}

pub(crate) fn write_card(
    tool: &str,
    raw: &str,
    workdir: Option<&Path>,
    bytes: Option<usize>,
    code: Code,
) -> Question {
    let target = redact::file_content(raw, false);
    let verb = match read::resolve(raw, workdir) {
        Some(p) if p.exists() => "overwrite",
        _ => "create",
    };
    let size = bytes.map(|b| format!(" ({b} bytes)")).unwrap_or_default();
    let summary = format!("{tool}: {verb} {target}{size}");
    card_of(tool, code, target, summary)
}

fn readable(tool: &str, targets: &[String], roots: &Roots) -> Rule {
    if let Some(refusal) = targets.iter().find_map(|t| read_refusal(t, roots)) {
        return Rule::Block(BlockRule::ReadRefused, refusal);
    }
    targets
        .iter()
        .find(|t| private_address(t))
        .map_or(Rule::Allow(AllowRule::ReadAllowed), |t| {
            let target = redact::url_credentials(t);
            Rule::Card(card_of(
                tool,
                floor::PRIVATE_READ,
                target.clone(),
                format!("{tool}: {target} is on this machine or its private network"),
            ))
        })
}

/// Whether a URL host as written is local/private without DNS lookup (matches engine `isPrivateHostName`).
fn private_address(target: &str) -> bool {
    Url::parse(target).is_ok_and(|url| url.host().is_some_and(|h| private_host(&h)))
}

/// Whether a host as written names this machine or its private network, without asking DNS.
#[rustfmt::skip]
pub(crate) fn private_host(host: &Host<&str>) -> bool {
    match host {
        // Single-label names and RFC 6761/6762/8375 suffixes resolve locally; parser leaves trailing dot.
        Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            !name.contains('.') || [".localhost", ".local", ".internal", ".home.arpa"].iter().any(|s| name.ends_with(s))
        }
        Host::Ipv4(ip) => private_ip(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => private_ip(IpAddr::V6(*ip)),
    }
}

/// The IPv4 address an IPv6 address carries: mapped, translated, NAT64 (RFC 6052) or 6to4 (RFC 3056).
#[rustfmt::skip]
pub(crate) fn carried_ipv4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    match ip.segments() {
        [0, 0, 0, 0, 0, 0xffff, hi, lo] | [0, 0, 0, 0, 0xffff, 0, hi, lo] | [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] | [0x2002, hi, lo, ..] => {
            Some(Ipv4Addr::from(u32::from(hi) << 16 | u32::from(lo)))
        }
        _ => None,
    }
}

/// Whether an address is loopback, private, shared, link-local, unspecified or reserved. An IPv6 address that carries an
/// IPv4 address (mapped, translated, NAT64, 6to4) is also judged by the one it carries, where a gateway would take it.
#[rustfmt::skip]
pub(crate) fn private_ip(ip: IpAddr) -> bool {
    fn v4(ip: Ipv4Addr) -> bool {
        let [a, b, ..] = ip.octets();
        a == 0 || ip.is_loopback() || ip.is_private() || ip.is_link_local()
            || (a == 100 && b & 0xc0 == 64) || a >= 224
    }
    match ip {
        IpAddr::V4(ip) => v4(ip),
        IpAddr::V6(ip) => {
            let f = ip.segments()[0];
            // `::`, `::1` and the deprecated IPv4-compatible addresses, the NAT64 prefix for use inside one network (RFC 8215),
            // and Teredo, which tunnels to an IPv4 host (RFC 4380).
            let refused = matches!(ip.segments(), [0, 0, 0, 0, 0, 0, ..] | [0x64, 0xff9b, 1, ..] | [0x2001, 0, ..]);
            // fe80::/9 is link-local and the deprecated site-local fec0::/10.
            f & 0xfe00 == 0xfc00 || f & 0xff80 == 0xfe80 || refused || carried_ipv4(ip).is_some_and(v4)
        }
    }
}

fn read_refusal(target: &str, roots: &Roots) -> Option<String> {
    if target.starts_with("http://") || target.starts_with("https://") {
        return Url::parse(target).is_err().then(|| unknown(target));
    }
    let raw = target.strip_prefix(TREE).unwrap_or(target);
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Some(unknown(target));
    }
    let display = redact::file_content(raw, false);
    let written = read::normalize(path);
    let led = fs::canonicalize(path).unwrap_or_else(|_| written.clone());
    let led_home = fs::canonicalize(roots.home).ok();
    for p in [&written, &led] {
        // A search through a folder reads everything under it.
        if target.starts_with(TREE) && read::holds_kept(p, roots.home) {
            return Some(error(&read::Block::Kept.refusal(&display)));
        }
        if let Some(block) = read::blocked(p, roots.home) {
            return Some(error(&block.refusal(&display)));
        }
        // An rc file sets a secret in more shell forms than masking can tell (`readonly`, `declare -x`), so the engine
        // reads none; the masking of an engine result by file (lina#297) covers key blocks only.
        if read::is_secret_file(p) {
            return Some(format!(
                "Access denied: {display} holds secrets in its assignments, and their values are not shown here."
            ));
        }
        if let Some(skill) = [Some(roots.home), led_home.as_deref()]
            .into_iter()
            .flatten()
            .find_map(|h| skills::kept_from(h, p, roots.role))
        {
            return Some(format!(
                "Access denied: {display} is part of the skill '{skill}', which is not a skill of this agent's role ({}).",
                roots.role
            ));
        }
    }
    None
}

/// The refusal of a write to `target`, if its place refuses one.
fn unwritable(target: &str, roots: &Roots) -> Option<Rule> {
    let path = Path::new(target);
    if !path.is_absolute() {
        return Some(Rule::Block(BlockRule::UnknownTarget, unknown(target)));
    }
    if [read::normalize(path), read::led(path)]
        .iter()
        .any(|p| read::in_engine(p, roots.home))
    {
        return Some(Rule::Refused(
            BlockRule::EngineState,
            ENGINE_STATE.to_owned(),
        ));
    }
    if let Err(refusal) = write::authorize(target, Some(roots.workdir), roots.home) {
        return Some(Rule::Block(BlockRule::WriteRefused, error(&refusal)));
    }
    write::in_core_state(path, roots)
        .then(|| Rule::Refused(BlockRule::WriteRefused, CORE_STATE.to_owned()))
}

fn writable(tool: &str, targets: &[String], roots: &Roots) -> Rule {
    let (mut asks, mut kept) = (None, None);
    for target in targets {
        if let Some(refusal) = iter::once(target.as_str())
            .chain(write::containers(target))
            .find_map(|file| unwritable(file, roots))
        {
            return refusal;
        }
        let card = |code| Some(write_card(tool, target, Some(roots.workdir), None, code));
        match write::gate(target, Some(roots.workdir)) {
            Some(write::Gate::Asks) if asks.is_none() => asks = card(floor::GIT_CONFIG_WRITE),
            Some(write::Gate::Kept(_)) if kept.is_none() => kept = card(floor::WRITE_UNKEPT),
            _ => {}
        }
    }
    match (asks, kept) {
        (Some(question), _) => Rule::Card(question),
        (None, Some(question)) => Rule::Keep(question),
        (None, None) => Rule::Allow(AllowRule::WriteAllowed),
    }
}

fn unknown(target: &str) -> String {
    format!(
        "This call was not run: {} is not a file path or web address the rules here can judge.",
        redact::file_content(target, false)
    )
}

fn error(refusal: &Value) -> String {
    refusal["error"]
        .as_str()
        .map_or_else(|| refusal.to_string(), str::to_owned)
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;

    struct Place { root: PathBuf, workdir: PathBuf, home: PathBuf }

    impl Place {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("lina-core-rule-{name}-{}", uuid::Uuid::new_v4().simple()));
            let (workdir, home) = (root.join("work"), root.join("home"));
            fs::create_dir_all(&workdir).unwrap(); fs::create_dir_all(&home).unwrap();
            Self { workdir: fs::canonicalize(workdir).unwrap(), home: fs::canonicalize(home).unwrap(), root }
        }
        fn ruled(&self, ask: &Ask) -> Rule {
            rule(ask, &Roots { workdir: &self.workdir, home: &self.home, scratch: None, role: "planner", own: &[] })
        }
        fn rd(&self, t: &[String]) -> Rule { self.ruled(&asked("read", json!({}), Tier::Read, Some(t))) }
        fn wr(&self, tool: &str, t: &[String]) -> Rule { self.ruled(&asked(tool, json!({}), Tier::Write, Some(t))) }
    }
    impl Drop for Place { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.root); } }

    fn asked(tool: &str, args: Value, tier: Tier, targets: Option<&[String]>) -> Ask {
        Ask {
            id: "a1".into(), call: "call_1".into(), tool: tool.into(),
            arguments: args.as_object().unwrap().clone(), tier, targets: targets.map(<[String]>::to_vec), server: None, subagent: false, search: false,
        }
    }
    fn blocked(r: Rule) -> String { match r { Rule::Block(_, w) => w, _ => panic!("expected block") } }
    fn card(r: Rule) -> String { match r { Rule::Card(q) => q.asked().what, Rule::Allow(rule) => panic!("allowed: {}", rule.id()), Rule::Keep(_) => panic!("kept"), Rule::Block(_, w) | Rule::Refused(_, w) => panic!("blocked: {w}") } }
    /// The card a kept call asks with when no copy can be kept.
    fn kept(r: Rule) -> String { match r { Rule::Keep(q) => q.asked().what, Rule::Card(q) => panic!("card: {}", q.asked().what), Rule::Allow(rule) => panic!("allowed: {}", rule.id()), Rule::Block(_, w) | Rule::Refused(_, w) => panic!("blocked: {w}") } }

    #[test]
    fn every_allow_rule_has_a_unique_non_empty_id_and_reason() {
        let mut ids = std::collections::BTreeSet::new();
        for rule in AllowRule::ALL {
            assert!(!rule.id().trim().is_empty(), "{rule:?}");
            assert!(!rule.reason().trim().is_empty(), "{rule:?}");
            assert!(ids.insert(rule.id()), "duplicate allow rule id: {}", rule.id());
        }
        assert_eq!(ids.len(), AllowRule::ALL.len());
        // A stored id names one rule, so an allow and a block never share one.
        for rule in BlockRule::ALL {
            assert!(!rule.id().trim().is_empty(), "{rule:?}");
            assert!(ids.insert(rule.id()), "duplicate block rule id: {}", rule.id());
        }
    }

    #[test]
    fn mcp_approval_redaction_and_truncation() {
        let servers = BTreeMap::from([("shut".into(), Access { session: None, entry: String::new(), account: None, sign_in: None, secrets: vec!["plum-orchard-42".into()] })]);
        let mut ask = asked("task", json!({"text": "x".repeat(5_000)}), Tier::Read, None);
        assert!(matches!(served(&ask, "shut", &servers), Rule::Allow(AllowRule::McpRead)));
        assert!(blocked(served(&ask, "other", &servers)).contains("MCP server 'other'"));
        ask.tier = Tier::Write;
        let Rule::Card(Question::Approval { target, summary, .. }) = served(&ask, "shut", &servers) else { panic!("card"); };
        assert_eq!(target, "MCP server 'shut'");
        assert!(summary.starts_with("task on the untrusted MCP server 'shut' with {\"text\":\"x") && summary.ends_with("x... [arguments truncated]") && summary.chars().count() < 1_300);
        assert!(blocked(served(&ask, "other", &servers)).contains("MCP server 'other'"));
        let arguments = json!({"a": "https://someone:hunter2@example.test/x", "b": format!("{}plum-orchard-42", "x".repeat(1_135))});
        assert!((1_180..1_199).contains(&arguments.to_string().find("plum").unwrap()));
        let masked = card(served(&asked("mcp__shut_send", arguments, Tier::Write, None), "shut", &servers));
        assert!(!masked.contains("plum") && !masked.contains("hunter2"), "{masked}");
    }

    /// No command of a goal's turn runs in a scratch folder, but its engine saves a result's block in the conversation's.
    #[test]
    fn a_turn_without_a_scratch_folder_reads_the_block_its_engine_saved() {
        let p = Place::new("block");
        for saved in [p.root.join("tmp/tool-results/0123.txt"), p.home.join("scratch/c1/tool-results/0123.txt")] {
            fs::create_dir_all(saved.parent().unwrap()).unwrap();
            fs::write(&saved, "the full output").unwrap();
            assert!(matches!(p.rd(&[saved.display().to_string()]), Rule::Allow(_)));
        }
        assert!(blocked(p.rd(&["local://3.log".into()])).contains("not a file path or web address"));
    }

    #[test]
    fn the_kept_copies_are_never_read_by_a_command_or_a_file_tool() {
        let p = Place::new("kept");
        let shelf = p.home.join("kept/objects/ab");
        fs::create_dir_all(&shelf).unwrap();
        fs::write(shelf.join("cd"), "API_KEY=sk-kept").unwrap();
        let engine = p.home.join("engine");
        fs::create_dir_all(&engine).unwrap();
        let (file, home) = (shelf.join("cd").display().to_string(), p.home.display().to_string());
        let bash = |t: &str, workdir: &Path| {
            rule(&asked("bash", json!({"command": t}), Tier::Exec, None), &Roots { workdir, home: &p.home, scratch: None, role: "planner", own: &[] })
        };
        let refused = |r: Rule, t: &str| assert!(matches!(&r, Rule::Block(BlockRule::KeptStore, w) if w.contains("LINA_HOME/kept")), "{t}");
        for t in [
            format!("cat {file}"), format!("rg sk- {home}"), format!("grep -rn sk- {home}/"), format!("head -c 99 {home}/kept/objects/*/*"),
            "cat $LINA_HOME/kept/objects/ab/cd".into(), "cat ${LINA_HOME}/kept/objects/ab/cd".into(), format!("find {home} -type f -exec cat {{}} +"),
        ] {
            refused(bash(&t, &p.workdir), &t);
        }
        for t in ["cat ../kept/objects/ab/cd", "cd .. && cat kept/objects/ab/cd", "rg sk- ..", "grep -r sk- ../"] {
            refused(bash(t, &engine), t);
        }
        refused(bash("rg sk-", &p.home), "rg from the folder that holds it");
        for t in [format!("ls {home}"), format!("cat {home}/engine/notes.txt"), "rg sk- .".into(), "cat kept/notes.txt".into()] {
            assert!(matches!(bash(&t, &p.workdir), Rule::Allow(_)), "{t}");
        }
        let denied = |w: String| assert!(w.contains("copies LINA keeps to undo commands"), "{w}");
        denied(blocked(p.rd(std::slice::from_ref(&file))));
        denied(blocked(p.rd(&[format!("{TREE}{home}")])));
        denied(blocked(p.rd(&[format!("{TREE}{home}/kept")])));
        let Err(refusal) = read::authorize(&file, None, &p.home) else { panic!("the read tool opened a kept copy") };
        denied(refusal["error"].as_str().unwrap().to_owned());
        assert!(matches!(p.rd(&[format!("{TREE}{home}/engine")]), Rule::Allow(_)));
    }

    #[test]
    fn the_engines_state_is_never_written_by_a_command_or_a_file_tool() {
        let p = Place::new("engine");
        let (engine, work) = (p.home.join(ENGINE), p.home.join("work/c1"));
        fs::create_dir_all(&engine).unwrap(); fs::create_dir_all(&work).unwrap();
        let bash = |t: &str, workdir: &Path| {
            rule(&asked("bash", json!({"command": t}), Tier::Exec, None), &Roots { workdir, home: &p.home, scratch: None, role: "planner", own: &[] })
        };
        let refused = |r: Rule, t: &str| assert!(matches!(&r, Rule::Refused(BlockRule::EngineState, w) if w.contains("LINA_HOME/engine")), "{t}");
        for t in [
            format!("rm {}/agent.db", engine.display()), "rm -f $LINA_AGENT_RUNTIME_HOME/agent.db".into(), "echo x > ${LINA_AGENT_RUNTIME_HOME}/x".into(),
            "rm -f $LINA_ENGINE_HOME/agent.db".into(), "echo x > ${LINA_ENGINE_HOME}/x".into(),
            "cp notes.txt $LINA_HOME/engine/".into(), "echo x >$LINA_HOME/engine/agent.db".into(),
            "(echo x) >$LINA_HOME/engine/agent.db".into(), "echo x >../../engine/agent.db".into(), "rm -rf ../../engine".into(), "sqlite3 ../../engine/agent.db 'DELETE FROM t'".into(),
        ] {
            refused(bash(&t, &work), &t);
        }
        refused(bash("rm agent.db", &engine), "a write from the engine's folder");
        for t in ["rm notes.txt", "cat ../../engine/agent.db", "ls $LINA_AGENT_RUNTIME_HOME"] {
            assert!(!matches!(bash(t, &work), Rule::Refused(..) | Rule::Block(..)), "{t}");
        }
        refused(p.wr("write", &[engine.join("agent.db").display().to_string()]), "write tool");
        refused(p.wr("edit", &[format!("{}/../../engine/models.yml", work.display())]), "edit tool through ..");
        assert!(matches!(p.wr("write", &[work.join("notes.txt").display().to_string()]), Rule::Allow(_)));
    }

    /// What lies in the LINA home is the core's, but for the places named as an agent's own: a file or folder nobody
    /// listed is refused too.
    #[test]
    fn a_file_tool_writes_nothing_the_core_keeps_in_the_home() {
        let p = Place::new("core-state");
        let mut let_through = Vec::new();
        for path in [
            "artifacts/run/hash", "large-files/files/ab", "large-files/brain/ab", "large-files/partial/ab", "mcp.json",
            "kept/objects/ab/cd", "kept/snapshots/a.json", "engine/agent.db", "forge/a/b", "desk/inbox/a", "status/a.png",
            "person/avatar.png", "last-panic.json", "last-panic.json.partial", "channel-readers-state.json",
            "routine-checks/check.sh", "profiles/alpha/notes.md", "tool-results/a.txt", "natives/a.node", "env",
            "lina-core", "lina-node", "apps/web/index.html", "store/store.env", "repos/a.git/config", "not-listed/a", "unlisted", "notes.txt", "notes/a.md",
        ] {
            for there in [false, true] {
                let file = p.home.join(path);
                if there { fs::create_dir_all(file.parent().unwrap()).unwrap(); fs::write(&file, "the core's\n").unwrap(); }
                for tool in ["write", "edit"] {
                    let ruled = p.wr(tool, &[file.display().to_string()]);
                    if !matches!(ruled, Rule::Refused(..)) {
                        let_through.push(format!("{tool} {path} there={there} {}", match ruled {
                            Rule::Allow(_) => "allowed", Rule::Keep(_) => "kept", Rule::Card(_) => "asked", _ => "blocked",
                        }));
                    }
                }
                if there { fs::remove_file(&file).unwrap(); }
            }
        }
        assert!(let_through.is_empty(), "{let_through:#?}");
    }

    #[test]
    fn a_file_tool_does_not_edit_the_sign_ins_and_webhooks_it_may_not_read() {
        let p = Place::new("blind");
        let mut let_through = Vec::new();
        for folder in ["", "agents/beta/", "agents/unmade/"] {
            for name in ["auth.json", "webhook_subscriptions.json"] {
                let path = p.home.join(format!("{folder}{name}"));
                if !folder.ends_with("unmade/") { fs::create_dir_all(path.parent().unwrap()).unwrap(); fs::write(&path, "{}").unwrap(); }
                if !matches!(p.wr("edit", &[path.display().to_string()]), Rule::Block(..)) { let_through.push(path); }
            }
        }
        assert!(let_through.is_empty(), "{let_through:#?}");
    }

    #[test]
    fn neither_a_link_nor_dots_lead_a_file_tool_to_what_the_core_keeps() {
        use std::os::unix::fs::symlink;
        let p = Place::new("core-led");
        let (work, big) = (p.home.join("work/c1"), p.root.join("big"));
        for d in [&work, &big, &p.home.join("artifacts"), &p.home.join("agents/beta")] { fs::create_dir_all(d).unwrap(); }
        let big = fs::canonicalize(big).unwrap();
        fs::write(p.home.join("mcp.json"), "{}\n").unwrap();
        symlink(p.home.join("artifacts"), p.workdir.join("folder")).unwrap();
        symlink(p.home.join("mcp.json"), p.workdir.join("file")).unwrap();
        symlink(p.home.join("mcp.json"), p.home.join("notes.md")).unwrap();
        symlink(p.home.join("agents/beta"), p.workdir.join("inner")).unwrap();
        symlink(&p.home, p.root.join("alias")).unwrap();
        symlink(&big, p.home.join("large-files")).unwrap();
        let mut let_through = Vec::new();
        for path in [
            p.workdir.join("folder/a"), p.workdir.join("file"), p.home.join("notes.md"), p.workdir.join("inner/../../mcp.json"),
            work.join("../../mcp.json"), p.home.join("agents/beta/../../forge/a"), p.root.join("alias/mcp.json"),
            p.home.join("large-files/files/a"), big.join("files/a"),
        ] {
            if !matches!(p.wr("write", &[path.display().to_string()]), Rule::Refused(BlockRule::WriteRefused, _)) { let_through.push(path); }
        }
        // One path among several is enough.
        let both = [work.join("a.txt"), p.home.join("mcp.json")].map(|f| f.display().to_string());
        if !matches!(p.wr("edit", &both), Rule::Refused(..)) { let_through.push("two targets".into()); }
        assert!(let_through.is_empty(), "{let_through:#?}");
    }

    #[test]
    fn a_file_tool_writes_in_every_place_of_an_agent() {
        let p = Place::new("agent-places");
        let allowed = |roots: &Roots, path: &Path| {
            let target = [path.display().to_string()];
            assert!(matches!(rule(&asked("write", json!({}), Tier::Write, Some(&target)), roots), Rule::Allow(_)), "{}", path.display());
        };
        let outside = Roots { workdir: &p.workdir, home: &p.home, scratch: None, role: "planner", own: &[] };
        for path in [
            "work/c1/notes.txt", "work/c1/src/a.rs", "scratch/c1/a.txt", "agents/beta/notes.md", "agents/unmade/deep/notes.txt",
            "agents/beta/assets/avatar.png", "assets/avatar.png", "notes.md",
        ] {
            allowed(&outside, &p.home.join(path));
        }
        for path in ["AGENTS.md", "CLAUDE.md", "SOUL.md", "soul.overlay.md"] {
            kept(p.wr("write", &[p.home.join(path).display().to_string()]));
        }
        for path in [p.workdir.join("mcp.json"), p.workdir.join("artifacts/a"), p.root.join("elsewhere/a.txt")] {
            allowed(&outside, &path);
        }
        // The folder the owner gave the agent, also one inside the home, but not the home itself.
        let given = p.home.join("projects/site");
        fs::create_dir_all(&given).unwrap();
        let inside = Roots { workdir: &given, ..outside };
        allowed(&inside, &given.join("index.html"));
        for (workdir, path) in [(&given, p.home.join("projects/other/a")), (&given, p.home.join("mcp.json")), (&p.home, p.home.join("mcp.json"))] {
            let target = [path.display().to_string()];
            let ruled = rule(&asked("write", json!({}), Tier::Write, Some(&target)), &Roots { workdir, home: &p.home, scratch: None, role: "planner", own: &[] });
            assert!(matches!(ruled, Rule::Refused(..)), "{}", path.display());
        }
    }

    /// A row of a database or a member of an archive is written by opening the file before the mark.
    #[test]
    fn a_member_of_a_file_is_judged_by_the_file_it_opens() {
        use std::os::unix::fs::symlink;
        let p = Place::new("member");
        for d in ["engine", "agents/beta", "work/c1/dir"] { fs::create_dir_all(p.home.join(d)).unwrap(); }
        for f in ["engine/agent.db", "agents/beta/state.db"] { fs::write(p.home.join(f), "x").unwrap(); }
        symlink(p.home.join("engine/agent.db"), p.workdir.join("x.db")).unwrap();
        symlink(p.home.join("engine/agent.db"), p.workdir.join("plain")).unwrap();
        let at = |path: PathBuf| p.wr("write", &[path.display().to_string()]);
        let mut let_through = Vec::new();
        for path in [
            p.workdir.join("x.db:rows:1"), p.workdir.join("x.db?q=1"), p.workdir.join("plain:raw"), p.workdir.join("plain:a.md"), p.home.join("new.tar:note.md"), p.home.join(".tar:note.md"), p.home.join("a.db:rows:1.md"),
            p.home.join("agents/beta/state.db:rows:1"),
        ] {
            if !matches!(at(path.clone()), Rule::Refused(..) | Rule::Block(..)) { let_through.push(path); }
        }
        assert!(let_through.is_empty(), "{let_through:#?}");
        for path in ["work/c1/own.db:rows:1", "work/c1/new.tar:note.md", "work/c1/dir:a.md", "Meeting: june.md", "What now?.md"] {
            assert!(matches!(at(p.home.join(path)), Rule::Allow(_)), "{path}");
        }
    }

    #[test]
    fn a_core_folder_linked_below_the_first_level_is_refused_and_a_link_to_an_agents_place_is_not() {
        use std::os::unix::fs::symlink;
        let p = Place::new("inner-links");
        let disk = fs::canonicalize(&p.root).unwrap().join("disk");
        for d in [&disk, &p.home.join("large-files"), &p.home.join("agents/beta")] { fs::create_dir_all(d).unwrap(); }
        symlink(&disk, p.home.join("large-files/files")).unwrap();
        symlink(p.home.join("agents/beta"), p.home.join("mine")).unwrap();
        let at = |path: PathBuf| p.wr("write", &[path.display().to_string()]);
        assert!(matches!(at(p.home.join("agents/beta/notes.md")), Rule::Allow(_)));
        for path in [p.home.join("large-files/files/ab"), disk.join("ab")] {
            assert!(matches!(at(path.clone()), Rule::Refused(..)), "{}", path.display());
        }
    }

    #[test]
    fn a_store_of_an_agent_is_refused_in_any_letter_case() {
        let p = Place::new("case");
        for path in ["agents/beta/Skills/x/SKILL.md", "agents/beta/Auth.json"] {
            assert!(matches!(p.wr("write", &[p.home.join(path).display().to_string()]), Rule::Block(..)), "{path}");
        }
    }

    #[test]
    fn bash_rules_and_scratch_boundary() {
        let p = Place::new("bash");
        let cmd = |t: &str| p.ruled(&asked("bash", json!({"command": t}), Tier::Exec, None));
        let command::Verdict::Refused(expected) = command::verdict("rm -rf /", &[]) else { panic!("refuses"); };
        assert_eq!(blocked(cmd("rm -rf /")), expected);
        let command::Verdict::Asks(hit) = command::verdict("git push --force origin main", &[]) else { panic!("asks"); };
        assert_eq!(card(cmd("git push --force origin main")), hit.why);
        assert!(matches!(cmd("ls -la"), Rule::Allow(_)));
        blocked(p.ruled(&asked("bash", json!({"cmd": "ls"}), Tier::Exec, None)));
        // A write outside the scratch folder runs with or without the hold: with none, on a copy the host keeps (lina#611).
        let outside = "echo x > /srv/elsewhere/note";
        let under_home = std::env::home_dir().unwrap().join(".lina/scratch/c1");
        for scratch in [under_home.as_path(), Path::new("/var/lina/scratch/c1")] {
            let inside = format!("echo x > {}/note", scratch.display());
            for (text, held) in [(outside, false), (&inside, false), (outside, true)] {
                assert!(matches!(command_rule(text, Some(scratch), held, &[]), Rule::Allow(_)), "{text} {held}");
            }
        }
        assert!(matches!(command_rule(outside, None, false, &[]), Rule::Allow(_)));
    }

    #[test]
    fn each_recursive_delete_rule_runs_on_a_kept_copy_and_the_hard_line_still_refuses() {
        let p = Place::new("deletes");
        let cmd = |t: &str| p.ruled(&asked("bash", json!({"command": t}), Tier::Exec, None));
        for (text, code) in [
            ("rm -rf build", "recursive_delete"), ("rm /srv/app/notes.txt", "delete_in_root"),
            ("find build -name '*.o' -delete", "find_delete"), ("find build -name '*.o' -exec rm {} +", "find_exec_rm"),
            ("ls build/*.o | xargs rm -f", "xargs_rm"), ("find build -name '*.o' -{delete,print}", "find_dynamic"),
        ] {
            assert_eq!(command::asked_codes(text), [code], "{text}");
            assert!(matches!(cmd(text), Rule::Keep(_)), "{text}");
        }
        for text in ["rm -rf /", "rm -rf ~", "rm -rf $HOME", "rm -rf /etc", "rm -rf /usr/*", "sudo rm -rf /home"] {
            blocked(cmd(text));
        }
    }

    #[test]
    fn read_write_and_untargeted_rules() {
        let p = Place::new("rw");
        let (store, src) = (p.home.join("vault"), p.workdir.join("src"));
        fs::create_dir_all(&store).unwrap(); fs::create_dir_all(&src).unwrap();
        let (t_src, t_store) = (format!("{TREE}{}/", src.display()), format!("{TREE}{}/", store.display()));
        for tool in ["grep", "glob"] {
            assert!(blocked(p.ruled(&asked(tool, json!({}), Tier::Read, Some(&[t_src.clone(), t_store.clone()])))).contains("credential store"));
        }
        assert!(matches!(p.rd(&[t_src]), Rule::Allow(_)));
        let (env, rc, notes) = (p.home.join(".env"), p.workdir.join(".bashrc"), p.workdir.join("notes.md"));
        fs::write(&env, "TOKEN=x\n").unwrap(); fs::write(&rc, "export TOKEN=x\n").unwrap(); fs::write(&notes, "hello\n").unwrap();
        let (s_env, s_rc, s_notes): (String, String, String) = (env.to_str().unwrap().into(), rc.to_str().unwrap().into(), notes.to_str().unwrap().into());
        assert!(blocked(p.rd(std::slice::from_ref(&s_env))).contains("environment file"));
        assert!(blocked(p.rd(&[s_rc])).contains("values are not shown here"));
        assert!(matches!(p.rd(std::slice::from_ref(&s_notes)), Rule::Allow(_)));
        assert!(matches!(p.rd(&["https://example.com/a".into()]), Rule::Allow(_)));
        for t in ["skill://notes", "notes.md", "ssh://host/etc/passwd", "www.example.com/a", "mcp://notes/today"] {
            assert!(blocked(p.rd(&[t.into()])).contains("rules here can judge"), "{t}");
        }
        let Err(refusal) = write::authorize(&s_env, Some(&p.workdir), &p.home) else { panic!("refuses"); };
        assert_eq!(blocked(p.wr("write", &[s_env])), error(&refusal));
        let agents = p.workdir.join("AGENTS.md").to_str().unwrap().to_owned();
        assert_eq!(kept(p.wr("write", std::slice::from_ref(&agents))), format!("write: create {agents}"));
        assert_eq!(kept(p.wr("edit", &[s_notes.clone(), agents.clone()])), format!("edit: create {agents}"));
        // A git config can make the core's own git run a program when it keeps a copy: it asks, beside a kept file too.
        let config = p.workdir.join(".git/config").to_str().unwrap().to_owned();
        assert_eq!(card(p.wr("write", std::slice::from_ref(&config))), format!("write: create {config}"));
        assert_eq!(card(p.wr("edit", &[agents.clone(), config.clone()])), format!("edit: create {config}"));
        assert!(matches!(p.wr("write", &[s_notes]), Rule::Allow(_)));
        assert!(blocked(p.wr("write", &["AGENTS.md".into()])).contains("rules here can judge"));
        for tool in FREE { assert!(matches!(p.ruled(&asked(tool, json!({}), Tier::Read, None)), Rule::Allow(AllowRule::FreeTool)), "{tool}"); }
        assert_eq!(blocked(p.ruled(&asked("edit", json!({"input": "PUT 1:\n+x"}), Tier::Write, None))), "The tool edit is not available here: it did not say which files this call touches.");
        blocked(p.ruled(&asked("read", json!({}), Tier::Exec, Some(&[p.workdir.to_str().unwrap().into()]))));
    }

    /// Each card of an engine or MCP tool names its act and the tool, and a yes to an agent's question about the act
    /// grants it as it did before the card had a code.
    #[test]
    fn each_tool_card_names_its_code_and_its_tool_and_still_takes_a_yes_to_a_question() {
        let p = Place::new("codes");
        let at = |name: &str| [p.workdir.join(name).display().to_string()];
        let servers = BTreeMap::from([("shut".into(), Access::default())]);
        for (ruled, code, tool, ground) in [
            (served(&asked("mcp__shut_send", json!({}), Tier::Write, None), "shut", &servers), "mcp_write", "mcp__shut_send", Some(floor::Ground::Delivery)),
            (p.wr("write", &at(".git/config")), "git_config_write", "write", Some(floor::Ground::Irreversible)),
            (p.wr("edit", &at("AGENTS.md")), "write_unkept", "edit", Some(floor::Ground::Irreversible)),
            (p.rd(&["http://192.168.1.1/x".into()]), "private_read", "read", None),
        ] {
            let (Rule::Card(q) | Rule::Keep(q)) = ruled else { panic!("no card: {code}") };
            let shown = q.asked();
            assert_eq!((shown.code, shown.data), (Some(code), Some(json!({"action": tool}))));
            assert_eq!(floor::ground(code), ground, "{code}");
            assert!(!floor::on_floor(&q, None), "{code}");
        }
    }

    #[test]
    fn private_and_public_web_addresses() {
        let p = Place::new("private");
        let rd = |addr: &str| p.rd(&[addr.into()]);
        for addr in [
            "http://localhost:8080/x", "http://LOCALHOST./x", "http://api.localhost/x", "http://127.0.0.1:8080/x",
            "http://127.1/x", "http://2130706433/x", "https://10.1.2.3/x", "http://172.16.0.1/x",
            "http://172.31.255.255/x", "http://192.168.1.1/x", "http://169.254.169.254/latest/meta-data",
            "http://0.0.0.0/x", "http://[::1]/x", "http://[::]/x", "http://[fe80::1]/x", "http://[fd00::1]/x",
            "http://[::ffff:127.0.0.1]/x", "http://[::127.0.0.1]/x", "http://[::ffff:0:10.0.0.1]/x", "http://0.1.2.3/x", "http://[64:ff9b::a00:1]/x", "http://[64:ff9b:1::808:808]/x",
            "http://[2002:c0a8:101::1]/x", "http://metadata.google.internal/x", "http://100.100.100.200/x",
            "http://224.0.0.1/x", "http://255.255.255.255/x", "http://nas.local/", "http://printer.home.arpa/", "http://router/",
        ] { assert!(card(rd(addr)).contains("private network"), "{addr}"); }
        for addr in [
            "https://example.com/a", "http://172.32.0.1/x", "http://8.8.8.8/x", "http://[2001:db8::1]/x",
            "http://[64:ff9b::808:808]/x", "http://[2002:808:808::1]/x",
            "http://localhost.example.com/x", "http://100.63.0.1/x", "http://100.128.0.1/x",
        ] { assert!(matches!(rd(addr), Rule::Allow(_)), "{addr}"); }
        assert!(!card(rd("http://user:pw@127.0.0.1/x")).contains("pw"));
    }

    #[test]
    fn an_ssh_command_to_an_own_machine_is_judged_as_here_and_a_change_there_cannot_be_undone() {
        let own = ["build-host".to_owned()];
        let at = |text: &str| command_rule(text, None, false, &own);
        let asked = |text: &str| match at(text) { Rule::Card(q) => q.asked(), _ => panic!("no card: {text}") };
        for text in [
            "ssh build-host 'rm -rf ~/work/tmp/x'", "ssh me@Build-Host 'git reset --hard'",
            "timeout --kill-after=5 -s9 30 ssh -o BatchMode=yes -i ~/.ssh/key me@build-host 'rm -rf /srv/tmp/x'",
            "ssh build-host 'echo x > /etc/hosts'", "ssh build-host 'rm -rf ~/work/tmp/x && systemctl restart web'",
        ] {
            let a = asked(text);
            assert!(a.code == Some("unkept") && a.data.is_none() && a.what.contains("on ") && a.what.contains("could not be undone"), "{text}: {a:?}");
        }
        // Any other rule asks on its own card, each time; the approval floor too.
        for text in ["ssh build-host 'systemctl restart web'", "ssh build-host 'git push --force origin main'"] {
            let command::Verdict::Asks(hit) = command::verdict(text, &[]) else { panic!("{text}") };
            let a = asked(text);
            assert!(a.code == Some(hit.code) && a.data.is_none() && a.what == hit.why, "{text}: {a:?}");
        }
        for text in [
            "ssh build-host 'ls ~/work'",
            "ssh build-host 'ls ${HOME}/work'",
            r#"ssh build-host 'cat "$HOME/work/report file"'"#,
            "ssh build-host 'grep label ~/work/readme'",
            r#"ssh build-host 'grep "a.*b" ~/work/readme'"#,
            r#"ssh build-host 'cat "report[1].txt"'"#,
            "ssh build-host 'grep find ~/work/readme'",
            "ssh build-host 'git -C ~/work status'",
            "ssh build-host 'pwd'",
            "ssh build-host 'uname -s'",
            "ssh build-host 'ls -l /srv/project'",
            "ssh build-host 'ls $HOME/work'",
            "ssh build-host 'cat ~/work/readme'",
            r#"ssh build-host 'cat "/srv/project/report file"'"#,
            "ssh build-host 'head -n 3 ~/work/readme'"
        ] {
            assert!(matches!(at(text), Rule::Allow(_)), "{text}");
        }
        for text in [
            "ssh build-host 'ls ~/.lina-node'",
            "ssh build-host 'ls ~/example/kept'",
            "ssh build-host 'ls ~/example/*'",
            "ssh build-host 'find ~'",
            "ssh build-host 'ls ~/work/*.txt'",
            "ssh build-host 'find ~/work'",
            "ssh build-host 'rg label ~/work'",
            "ssh build-host 'grep -r label ~/work'",
        ] {
            assert!(matches!(at(text), Rule::Block(..)), "{text}");
        }
        // Another host, or a form that is not one plain `ssh` call to one host: its rule's card, as before.
        for text in [
            "ssh other 'rm -rf ~/x'", "ssh build-host.example.com 'rm -rf ~/x'", "ssh -p 2201 build-host 'rm -rf ~/x'",
            "ssh -J hop build-host 'rm -rf ~/x'", "ssh build-host rm -rf ~/x", "for h in build-host b; do ssh $h 'rm -rf ~/x'; done",
            "ssh build-host 'ls' && rm -rf ~/work/tmp/x",
        ] {
            let a = asked(text);
            assert!(a.code != Some("unkept") && a.data.is_none(), "{text}: {a:?}");
        }
    }

    /// Acts that deliver to others or cannot be undone ask with or without the hold; a push, a merge, a build, a test
    /// and a commit do not (lina#574).
    #[test]
    #[rustfmt::skip]
    fn acts_that_reach_others_or_cannot_be_undone_ask_with_or_without_the_hold_and_a_push_does_not() {
        let scratch = Some(Path::new("/var/lina/scratch/c1"));
        // `build-host` is a joined node, one of the person's own machines (lina#614).
        let own = ["build-host".to_owned()];
        for (text, code) in [
            ("git push --force origin main", "git_force_push"), ("git push origin --delete topic", "git_remote_delete"),
            ("gh repo delete owner/app --yes", "repo_delete"), ("aws s3 rm s3://reports --recursive", "cloud_delete"),
            ("aws s3 rb s3://reports --force", "cloud_delete"), ("gsutil rm -r gs://reports", "cloud_delete"),
            ("aws ec2 terminate-instances --instance-ids i-1 && aws ec2 delete-volume --volume-id v-1", "cloud_delete"),
            ("npm publish", "package_publish"), ("pnpm publish --access public", "package_publish"),
            ("yarn npm publish", "package_publish"), ("npm publish --dry-run && npm publish", "package_publish"),
            ("npm publish --dry-run=false", "package_publish"), ("cargo publish", "package_publish"),
            ("cargo publish -p lina-core", "package_publish"), ("cargo publish -n && cargo publish", "package_publish"),
            ("npm publish --help; npm publish", "package_publish"),
            ("npm run build && npm publish", "package_publish"),
            ("bun publish", "package_publish"),
            ("npm --registry https://registry.example.com publish", "package_publish"), ("npm --foo bar publish", "package_publish"),
            ("pnpm -C pkg publish", "package_publish"),
            ("npm -l publish", "package_publish"), ("npm -P publish", "package_publish"),
            ("rsync -a --exclude --dry-run src/ other-host:/srv/", "remote_copy"), ("rsync -h src/ other-host:/srv/", "remote_copy"),
            ("cargo publish --dry-run=false", "package_publish"),
            ("gcloud run services delete svc", "cloud_delete"), ("npm --prefix '' publish", "package_publish"), ("NPM PUBLISH", "package_publish"), ("bun --inspect publish", "package_publish"), ("npm publish --color", "package_publish"), ("echo \"$(npm publish)\"", "package_publish"),
            ("echo `aws s3 rm s3://reports/a`", "cloud_delete"), ("aws s3api delete-object --bucket b --key generate-cli-skeleton", "cloud_delete"),
            ("npm --color always publish", "package_publish"),
            ("aws s3api delete-object --key k --bucket help", "cloud_delete"), ("aws s3 rm s3://reports/help", "cloud_delete"),
            ("bun --inspect=127.0.0.1:6499 publish", "package_publish"),
            ("RSYNC -a src/ OTHER-HOST:/srv/", "remote_copy"), ("AWS s3 RM s3://reports/old.txt", "cloud_delete"),
            ("aws s3 --profile '' rm s3://reports/old.txt", "cloud_delete"), ("scp -i '' notes.md other-host:/srv/", "remote_copy"), ("gcloud deploy releases delete r-1", "cloud_delete"),
            ("gcloud compute instance-groups managed delete g-1", "cloud_delete"),
            ("poetry -C/tmp/project publish", "package_publish"), ("twine upload -v dist/app.whl", "package_publish"),
            ("pnpm -w publish", "package_publish"), ("bun -d K=V publish", "package_publish"), ("bun -r ./setup.ts publish", "package_publish"), ("npm --color always publish", "package_publish"), ("npm --color publish", "package_publish"),
            ("aws --foo bar s3 rm s3://reports/a", "cloud_delete"), ("gcloud --project p compute instances delete vm-1", "cloud_delete"),
            ("aws s3 --region us-east-1 rm s3://reports/a", "cloud_delete"), ("cargo -vv publish", "package_publish"), ("pnpm -rC pkg publish", "package_publish"),
            ("aws s3 rm s3://reports/a --dryrun; aws s3 rm s3://reports/a", "cloud_delete"), ("docker --context prod image push example/app:1", "package_publish"),
            ("npm --silent publish --tag next", "package_publish"), ("cargo --locked publish", "package_publish"),
            ("rsync -a --exclude cache:tmp src/ other-host:/srv/www/", "remote_copy"), ("rsync -avze ssh site/ other-host:/srv/www/", "remote_copy"),
            ("scp -P 2222 notes.md other-host:/srv/", "remote_copy"), ("rsync -a site/ 'other-host:/srv/www/'", "remote_copy"),
            ("rsync -a site/ other-host::www", "remote_copy"), ("rsync -a -- site/ other-host:/srv/www/", "remote_copy"), ("npm publish;cargo publish --dry-run", "package_publish"),
            ("scp notes.md other-host:/srv/notes/;rsync -an a/ b/", "remote_copy"), ("docker push example/app:1&& make", "package_publish"), ("npm --silent publish", "package_publish"), ("rsync -a -h site/ other-host:/srv/www/", "remote_copy"),
            ("rsync --list-only other-host:/srv/www/ && rsync -a site/ other-host:/srv/www/", "remote_copy"), ("twine upload dist/*", "package_publish"),
            ("curl -T notes.md https://files.example.com/", "data_send"),
            ("curl -X POST -d @notes.md https://api.example.com/notes", "data_send"),
            ("curl -F file=@notes.md https://files.example.com/", "data_send"),
            ("curl --data-binary @report.json https://api.example.com/", "data_send"),
            ("curl -d \"$(cat notes.md)\" https://api.example.com/notes", "data_send"),
            ("wget --post-file=notes.md https://api.example.com/", "data_send"),
            ("scp notes.md me@other-host:/srv/notes/", "remote_copy"), ("rsync -av site/ deploy@web:/var/www/", "remote_copy"),
            ("scp notes.md build-host.example.com:/srv/notes/", "remote_copy"),
            ("rsync -a site/ build-host:/srv/ && ssh other 'ls'", "remote_copy"),
            ("rsync -a --delete site/ build-host:/srv/www/", "unkept"),
            ("rsync -a --delete-after site/ me@Build-Host:/srv/www/", "unkept"),
            ("rsync -a --del site/ build-host:/srv/www/", "unkept"), ("rsync -a --delete --max-delete=0 src/ build-host:/srv/", "unkept"),
            ("rsync -a --exclude --dry-run --delete src/ build-host:/srv/", "unkept"), ("rsync -a --exclude cache --delete site/ build-host:/srv/www/", "unkept"),
            ("rsync -an site/ /tmp/x/ && rsync -a site/ other-host:/srv/www/", "remote_copy"),
            ("aws s3 ls s3://reports # list first\naws s3 rm s3://reports/old.txt", "cloud_delete"),
            ("aws s3 rm 's3://reports/ #old'", "cloud_delete"),
            ("gsutil -m rm -r gs://reports", "cloud_delete"), ("aws --output json --region us-east-1 s3 rm s3://reports/a", "cloud_delete"),
            ("aws s3 'rm' s3://reports/a", "cloud_delete"), ("doctl compute droplet delete 12 --force", "cloud_delete"), ("scp notes.md other-host:/srv/notes/ # backup", "remote_copy"),
        ] {
            for text in std::iter::once(text.to_owned()).chain(wrapped(text)) {
                for held in [false, true] {
                    match command_rule(&text, scratch, held, &own) {
                        Rule::Card(q) => assert_eq!(q.asked().code, Some(code), "{text} held={held}"),
                        _ => panic!("no card: {text} held={held}"),
                    }
                }
            }
        }
        for text in [
            "git push origin main", "git push", "gh pr merge 12 --merge", "cargo build --release", "cargo test",
            "npm test", "make", "git add -A && git commit -m 'notes'", "scp other-host:/srv/a.txt .", "rsync -a src/ build/",
            "curl -fsSL https://example.com/a -o a.html", "curl -D headers.txt https://example.com/",
            "aws s3 ls s3://reports", "aws s3 ls s3://reports # delete old reports after review",
            "aws s3api get-object --bucket reports --key delete report.json", "az storage blob list --prefix purge -c logs",
            "gcloud compute instances list --filter name:delete",
            "scp other-host:/srv/a.txt . # then copy it to other-host:/srv/b/", "npm run publish-docs --dry-run", "npm publish --dry-run", "npm --dry-run publish",
            "cargo publish --dry-run", "cargo publish -n", "npm publish --help", "npm --help publish", "bun publish-check", "npm --silent test publish", "npm --color test publish", "gcloud compute instances get-serial-port-output delete --zone us-central1-a",
            "gcloud compute instances add-tags delete --tags web", "az vm show-instance-view delete",
            "npm --prefix '' test publish", "bun --inspect test publish", "npm publish --color --help", "git commit -m 'Run $(npm publish) after review'",
            "git commit -m 'Clean with $(aws s3 rm s3://reports/a)'", "git commit -m 'Copy with `scp notes.md other-host:/srv/`'", "aws s3api delete-object --generate-cli-skeleton input",
            "aws ec2 terminate-instances --generate-cli-skeleton", "aws s3api delete-object --bucket b --key k --generate-cli-skeleton=output", "npm publish --color -h", "pnpm publish --color --dry-run", "aws s3 rm help", "aws s3api delete-object help",
            "aws --region us-east-1 ec2 terminate-instances help", "gcloud help compute instances delete", "doctl help compute droplet delete", "bun --inspect-brk test publish", "rsync -a src/ build/ '-T' cache:tmp", "RSYNC -a src/ build/ \"-T\" cache:tmp", "aws s3 --profile \"\" ls rm", "rsync -a -e '' src/ build/", "cargo publish -h", "npm publish -h", "gem push --help", "twine upload --help", "flit publish --help",
            "hatch publish --help", "poetry -C/tmp/project run publish", "pnpm -C/srv/app test publish", "npm -H publish", "pnpm publish --help",
            "rsync -a --only-write-batch=changes src/ other-host:/srv/", "rsync -a --only-write-batch changes src/ other-host:/srv/", "npm --progress test publish", "npm --no-audit test publish", "aws s3 ls delete", "aws s3 ls s3://reports/delete",
            "gcloud compute instances describe delete --zone us-central1-a", "gsutil ls gs://reports/rm", "cargo -vv test publish", "npm -sg test publish",
            "aws s3 rm s3://reports/old.txt --dryrun", "aws ec2 terminate-instances --instance-ids i-1 --dry-run", "npm test publish", "cargo -q test publish", "yarn run publish",
            "npm exec publish", "docker --context prod image ls push", "rsync -a src/ build/ --exclude cache:tmp", "rsync -a --exclude cache:tmp src/ build/",
            "rsync -e 'ssh -p 2222' other-host:/srv/a.txt .", "scp -o ProxyJump=gw:22 a.txt backup/", "rsync other-host:/srv/www/", "npm run publish:docs", "cargo publish-docs", "npm --silent run publish", "npm run-script publish", "pnpm run publish", "rsync --list-only other-host:/srv/www/",
            "rsync -a --list-only site/ other-host:/srv/www/", "cargo publish --help", "cargo publish -vn -p lina-core", "pnpm publish --dry-run --no-git-checks", "rsync -an site/ other-host:/srv/www/",
            "rsync -a --dry-run site/ other-host:/srv/www/", "rsync -a --delete --dry-run site/ build-host:/srv/www/", "curl -d 'q=lina' https://api.example.com/search",
            "curl -X POST https://api.example.com/builds", "scp notes.md build-host:/srv/notes/",
            "rsync -av site/ me@build-host:/srv/www/", "rsync -a --exclude --delete src/ build-host:/srv/", "rsync -a --only-write-batch=changes --delete src/ build-host:/srv/",
            "rsync -a --delay-updates site/ build-host:/srv/www/", "scp -r docs build-host.local:/srv/", "rsync -a site/ rsync://build-host/www/",
        ] {
            for text in std::iter::once(text.to_owned()).chain(wrapped(text)) {
                for held in [false, true] {
                    assert!(matches!(command_rule(&text, scratch, held, &own), Rule::Allow(_)), "{text} held={held}");
                }
            }
        }
    }

    /// [`in_shells`], but for a call to `build-host`: a copy to one of the person's own machines is judged as one plain
    /// `scp` or `rsync` call (lina#614), and in a shell it asks as a copy to another machine.
    fn wrapped(text: &str) -> Vec<String> {
        if text.to_ascii_lowercase().contains("build-host") { Vec::new() } else { in_shells(text) }
    }

    /// `text` as each shell wrapper the rules read into runs it (`bash -c`, `sh -c` behind `nohup` or `env`, one shell in
    /// another), quoted both ways: the command gets the same verdict there as alone.
    pub(super) fn in_shells(text: &str) -> Vec<String> {
        let quoted = text.replace('\\', "\\\\").replace('"', "\\\"").replace('$', "\\$").replace('`', "\\`");
        let mut out = vec![format!("bash -c \"{quoted}\""), format!("nohup sh -c \"{quoted}\"")];
        if !text.contains('\'') {
            out.extend([format!("bash -c '{text}'"), format!("env A=1 zsh -c '{text}'"), format!("sh -c \"bash -c '{quoted}'\"")]);
        }
        out
    }

    #[test]
    fn outside_permission_denied_distinguishes_confinement_from_scratch_local_errors() {
        use std::os::unix::fs::symlink;

        let p = Place::new("outside_denied");
        let scratch = p.root.join("scratch");
        let outside = p.root.join("outside");
        fs::create_dir_all(&scratch).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(scratch.join("ro.txt"), "x").unwrap();
        symlink(&outside, scratch.join("link")).unwrap();
        let scratch_canon = fs::canonicalize(&scratch).unwrap();
        let outside_file = outside.join("note.txt");
        let scratch_file = scratch_canon.join("ro.txt");
        let outside_to_scratch = outside.join("to_scratch");
        symlink(&scratch_file, &outside_to_scratch).unwrap();
        let outside_existing = outside.join("existing.txt");
        fs::write(&outside_existing, "x").unwrap();
        let file_link_escape = scratch_canon.join("file_link");
        symlink(&outside_existing, &file_link_escape).unwrap();
        let link_escape = scratch_canon.join("link/note.txt");
        let dotdot_escape = scratch_canon.join("../outside/note.txt");

        for (content, command) in [
            (
                format!("bash: line 1: {}: Permission denied", outside_file.display()),
                format!("echo x > '{}'", outside_file.display()),
            ),
            (
                format!("sh: 1: cannot create {}: Permission denied", outside_file.display()),
                format!("sh -c 'echo x > {}'", outside_file.display()),
            ),
            (
                format!("touch: cannot touch '{}': Permission denied", outside_file.display()),
                "touch outside/note.txt".to_owned(),
            ),
            (
                format!(
                    "mkdir: cannot create directory '{}': Permission denied",
                    outside_file.display()
                ),
                format!("mkdir '{}'", outside_file.display()),
            ),
            (
                format!("cp: cannot create regular file '{}': Permission denied", outside_file.display()),
                "cp \"$TMPDIR/note\" outside/note.txt".to_owned(),
            ),
            (
                format!("mv: cannot move 'a' to '{}': Permission denied", outside_file.display()),
                "mv a outside/note.txt".to_owned(),
            ),
            (
                format!(
                    "mv: cannot move '{}' to '{}': Permission denied",
                    outside_file.display(),
                    scratch_file.display()
                ),
                format!("mv '{}' '{}'", outside_file.display(), scratch_file.display()),
            ),
            (
                format!(
                    "cp: cannot create symbolic link '{}' to '{}': Permission denied",
                    outside_file.display(),
                    scratch_file.display()
                ),
                format!("cp -s '{}' '{}'", scratch_file.display(), outside_file.display()),
            ),
            (
                format!(
                    "ln: failed to create hard link '{}' => '{}': Permission denied",
                    outside_file.display(),
                    scratch_file.display()
                ),
                format!("ln '{}' '{}'", scratch_file.display(), outside_file.display()),
            ),
            (
                format!("rm: cannot remove '{}': Permission denied", outside_to_scratch.display()),
                format!("rm '{}'", outside_to_scratch.display()),
            ),
            (
                format!(
                    "mv: cannot move '{}' to '{}': Permission denied",
                    outside_to_scratch.display(),
                    scratch_canon.join("moved").display()
                ),
                format!("mv '{}' \"$TMPDIR/moved\"", outside_to_scratch.display()),
            ),
            (
                format!("bash: line 1: {}: Permission denied", file_link_escape.display()),
                "echo x > \"$TMPDIR/file_link\"".to_owned(),
            ),
            (
                format!("tee: {}: Permission denied", outside_file.display()),
                format!("echo x | tee '{}'", outside_file.display()),
            ),
            (
                format!("bash: line 1: {}: Permission denied", link_escape.display()),
                "echo x > \"$TMPDIR/link/note.txt\"".to_owned(),
            ),
            (
                format!("bash: line 1: {}: Permission denied", dotdot_escape.display()),
                "echo x > \"$TMPDIR/../outside/note.txt\"".to_owned(),
            ),
            (
                "touch: cannot touch 'rel.txt': Permission denied".to_owned(),
                "touch rel.txt".to_owned(),
            ),
            (
                "bash: line 1: note.txt: Permission denied".to_owned(),
                "echo x > note.txt".to_owned(),
            ),
            (
                "bash: line 1: my note.txt: Permission denied".to_owned(),
                "echo x > 'my note.txt'".to_owned(),
            ),
            (
                "sh: 1: note.txt: Permission denied".to_owned(),
                "sh -c 'echo x > note.txt'".to_owned(),
            ),
            (
                "bash: eval: line 1: note.txt: Permission denied".to_owned(),
                "eval 'echo x > note.txt'".to_owned(),
            ),
        ] {
            assert!(
                outside_permission_denied(&content, &command, &p.workdir, &scratch),
                "expected outside refusal: {content} ({command})"
            );
        }

        for (content, command) in [
            (
                format!("bash: line 1: {}: Permission denied", scratch_file.display()),
                "echo x > \"$TMPDIR/ro.txt\"".to_owned(),
            ),
            (
                format!("touch: cannot touch '{}': Permission denied", scratch_file.display()),
                "touch \"$TMPDIR/ro.txt\"".to_owned(),
            ),
            (
                format!("PermissionError: [Errno 13] Permission denied: '{}'", outside_file.display()),
                format!("python3 -c 'print(open(\"{}\").read())'", outside_file.display()),
            ),
            (
                format!("PermissionError: [Errno 13] Permission denied: '{}'", scratch_file.display()),
                "python3 -c 'open(...)'".to_owned(),
            ),
            (
                format!("bash: line 1: {}: Permission denied", outside_file.display()),
                format!("cat < '{}'", outside_file.display()),
            ),
            (
                format!("bash: line 1: {}: Permission denied", outside_file.display()),
                format!("cat < '{}' > \"$TMPDIR/ok\"", outside_file.display()),
            ),
            (
                format!("sh: 1: cannot open {}: Permission denied", outside_file.display()),
                format!("sh -c 'cat < {}'", outside_file.display()),
            ),
            (
                format!("cp: cannot open '{}' for reading: Permission denied", outside_file.display()),
                format!("cp '{}' \"$TMPDIR/ok\"", outside_file.display()),
            ),
            (
                format!(
                    "mv: cannot move '{}' to '{}': Permission denied",
                    scratch_file.display(),
                    scratch_canon.join("dst").display()
                ),
                format!("mv '{}' \"$TMPDIR/dst\"", scratch_file.display()),
            ),
            (
                format!(
                    "cp: cannot create symbolic link '{}' to '{}': Permission denied",
                    scratch_canon.join("new_link").display(),
                    outside_file.display()
                ),
                format!("cp -s '{}' \"$TMPDIR/new_link\"", outside_file.display()),
            ),
            (
                format!(
                    "ln: failed to create hard link '{}' => '{}': Permission denied",
                    scratch_canon.join("hard").display(),
                    outside_file.display()
                ),
                format!("ln '{}' \"$TMPDIR/hard\"", outside_file.display()),
            ),
            (
                format!(
                    "rm: cannot remove '{}': Permission denied",
                    scratch_canon.join("link").display()
                ),
                "rm \"$TMPDIR/link\"".to_owned(),
            ),
            (
                format!("jq: error: Could not open file '{}': Permission denied", outside_file.display()),
                format!("jq . '{}'", outside_file.display()),
            ),
            (
                "cat: /etc/shadow: Permission denied".to_owned(),
                "touch \"$TMPDIR/ok\"; cat /etc/shadow".to_owned(),
            ),
            (
                "bash: line 1: cd: /root: Permission denied".to_owned(),
                "cd /root; touch \"$TMPDIR/ok\"".to_owned(),
            ),
            (
                "bash: line 1: /dev/null: Permission denied".to_owned(),
                "echo x > /dev/null".to_owned(),
            ),
            (
                "Permission denied".to_owned(),
                "echo 'Permission denied'; exit 1".to_owned(),
            ),
            (
                "error: Permission denied".to_owned(),
                "echo 'error: Permission denied'; exit 1".to_owned(),
            ),
            (
                "touch: cannot touch 'note': Permission denied".to_owned(),
                "cd \"$TMPDIR\" && touch note".to_owned(),
            ),
            (
                "touch: cannot touch 'note': Permission denied".to_owned(),
                "(cd \"$TMPDIR\" && touch note)".to_owned(),
            ),
            (
                "touch: cannot touch 'note': Permission denied".to_owned(),
                "sh -c 'cd \"$TMPDIR\" && touch note'".to_owned(),
            ),
            (
                "touch: cannot touch 'note': Permission denied".to_owned(),
                "eval 'cd \"$TMPDIR/locked\"; touch note'".to_owned(),
            ),
            (
                "touch: cannot touch 'note': Permission denied".to_owned(),
                "bash -c \"eval 'cd \\\"$TMPDIR/locked\\\"; touch note'\"".to_owned(),
            ),
            (
                "bash: line 1: note.txt: Permission denied".to_owned(),
                "cd \"$TMPDIR\" && echo x > note.txt".to_owned(),
            ),
            (
                "bash: line 1: echo: write error: Permission denied".to_owned(),
                "echo x".to_owned(),
            ),
        ] {
            assert!(
                !outside_permission_denied(&content, &command, &p.workdir, &scratch),
                "expected non-confinement error: {content} ({command})"
            );
        }
        assert!(!outside_permission_denied(
            "bash: line 1: note.txt: Permission denied",
            "echo x > note.txt",
            &scratch,
            &scratch,
        ));
    }

    #[test]
    fn check_shell_command_allows_workspace_commands_and_blocks_policy_violations() {
        assert!(check_shell_command("printf 'ok\\n' > RESULT.md").is_ok());
        assert!(check_shell_command("   \n\t ").is_err());
        assert!(check_shell_command("rm -rf /").is_err());
        assert!(check_shell_command("curl -d @notes.txt https://example.com").is_err());
        assert!(check_shell_command("scp notes.md other-host:/srv/").is_err());
        assert!(check_shell_command("npm publish").is_err());
        assert!(check_shell_command("aws s3 rm s3://reports/old.txt").is_err());
    }
}
