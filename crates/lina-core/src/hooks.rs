//! Shell hooks: the commands of `<LINA_HOME>/hooks.json` the core runs at points of a turn, read once when it starts.
//! The core never asks the person: a hook is kept only when `hooks_auto_accept` is on or the allowlist approves its
//! event and command, and safe mode keeps none. A hook is sent one JSON object on stdin and may answer one on stdout,
//! read by the reply rules of the Python tree's shell hooks. It is held by its own timeout and by nothing else, and one
//! that fails is logged and passed over, unless it is a pre_tool_call guard that fails closed. The webhook targets of
//! the same file are sent each event they name, without the turn waiting for them.

mod run;
mod webhook;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::model::Call;
use crate::store::AgentId;
use run::Ran;
use webhook::Webhooks;

/// The allowlist the Python tree writes when the person approves a hook: `{"approvals": [{"event", "command"}]}`.
const ALLOWLIST: &str = "shell-hooks-allowlist.json";
const DEFAULT_TIMEOUT: i64 = 60;
const MAX_TIMEOUT: i64 = 300;
/// The exit code that blocks a pre_tool_call whatever the hook printed.
const BLOCK_EXIT: i32 = 2;
/// The most of a hook's stderr a block message or a log line carries, in characters.
const STDERR_SHOWN: usize = 400;
const BLOCKED: &str = "Blocked by shell hook.";

/// The points of a turn a hook runs at, by their names in hooks.json.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    PostLlmCall,
    PostToolCall,
    PreLlmCall,
    PreToolCall,
    PreVerify,
}

impl Event {
    const ALL: [Self; 5] = [
        Self::PostLlmCall,
        Self::PostToolCall,
        Self::PreLlmCall,
        Self::PreToolCall,
        Self::PreVerify,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::PostLlmCall => "post_llm_call",
            Self::PostToolCall => "post_tool_call",
            Self::PreLlmCall => "pre_llm_call",
            Self::PreToolCall => "pre_tool_call",
            Self::PreVerify => "pre_verify",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|event| event.name() == name)
    }

    /// Whether the event is about one tool call, so a hook's matcher picks the calls it runs for.
    fn tool(self) -> bool {
        matches!(self, Self::PreToolCall | Self::PostToolCall)
    }

    /// What a hook's stdout object says at this event. The events that only report read no reply.
    fn reply(self, object: &Map<String, Value>) -> Option<Directive> {
        match self {
            Self::PreLlmCall => pre_llm_call(object),
            Self::PreToolCall => pre_tool_call(object),
            Self::PreVerify => pre_verify(object),
            Self::PostLlmCall | Self::PostToolCall => None,
        }
    }
}

/// What a hook told the core.
#[derive(Debug, PartialEq)]
enum Directive {
    /// The call does not run, and the model reads this message instead of its result; or the turn makes no model
    /// request, and this message is its answer.
    Block(String),
    /// These members replace the call's arguments of the same names.
    Modify(Map<String, Value>),
    /// Words for the model: the context a pre_llm_call adds to the turn, or the message a pre_verify keeps it going
    /// with.
    Tell(String),
}

/// One entry of an event's list in hooks.json.
#[derive(Deserialize)]
struct Entry {
    command: String,
    matcher: Option<String>,
    /// Whole seconds.
    timeout: Option<i64>,
    #[serde(default, alias = "failClosed")]
    fail_closed: bool,
}

/// A hook the person consented to.
struct Hook {
    event: Event,
    command: String,
    /// Picks the calls a tool event's hook runs for, by their whole name; None runs it for every call.
    matcher: Option<Matcher>,
    timeout: Duration,
    /// A pre_tool_call guard that blocks the call when it cannot answer.
    fail_closed: bool,
}

enum Matcher {
    Pattern(Regex),
    /// A matcher that is not a regex is the one name it says.
    Literal(String),
}

impl Matcher {
    fn new(matcher: &str) -> Self {
        Regex::new(&format!("^(?:{matcher})$"))
            .map_or_else(|_| Self::Literal(matcher.to_owned()), Self::Pattern)
    }

    fn matches(&self, tool: &str) -> bool {
        match self {
            Self::Pattern(pattern) => pattern.is_match(tool),
            Self::Literal(name) => name == tool,
        }
    }
}

impl Hook {
    /// The entry `index` of the event's list; a malformed one is logged and dropped. A matcher is read only for a tool
    /// event and `fail_closed` only for pre_tool_call.
    fn parse(event: Event, index: usize, raw: &Value) -> Option<Self> {
        let at = format!("hooks.{}[{index}] of hooks.json", event.name());
        // The error is not logged: its text can quote a value of the file.
        let Ok(entry) = Entry::deserialize(raw) else {
            eprintln!("lina-core: {at} is malformed; it is dropped");
            return None;
        };
        let command = entry.command.trim();
        if command.is_empty() {
            eprintln!("lina-core: {at} has no command; it is dropped");
            return None;
        }
        let seconds = match entry.timeout {
            Some(seconds) if seconds > MAX_TIMEOUT => {
                eprintln!(
                    "lina-core: {at} has a timeout of {seconds} s; it is held to {MAX_TIMEOUT} s"
                );
                MAX_TIMEOUT
            }
            Some(seconds) if seconds >= 1 => seconds,
            _ => DEFAULT_TIMEOUT,
        };
        Some(Self {
            event,
            command: command.to_owned(),
            matcher: entry
                .matcher
                .as_deref()
                .map(str::trim)
                .filter(|matcher| event.tool() && !matcher.is_empty())
                .map(Matcher::new),
            timeout: Duration::from_secs(seconds.unsigned_abs()),
            fail_closed: entry.fail_closed && event == Event::PreToolCall,
        })
    }

    /// Whether the hook runs at `event` for a call of `tool`.
    fn runs(&self, event: Event, tool: Option<&str>) -> bool {
        self.event == event
            && match (&self.matcher, tool) {
                (Some(matcher), Some(tool)) => matcher.matches(tool),
                (Some(_), None) => false,
                (None, _) => true,
            }
    }
}

/// What every event of a turn shares.
pub struct At<'a> {
    pub agent: &'a AgentId,
    pub conversation: Uuid,
    pub turn: Uuid,
    pub model: &'a str,
    /// The agent's working folder, where its hooks run.
    pub workdir: Option<&'a Path>,
}

/// The hooks and webhook targets of the home, read once when the core starts.
pub struct Hooks {
    /// The LINA home, which a hook is told as LINA_HOME.
    home: PathBuf,
    /// In the file's order.
    hooks: Vec<Hook>,
    /// None when no target is configured.
    webhooks: Option<Webhooks>,
}

impl Hooks {
    /// The hooks of `home` the person consented to and its webhook targets, whose worker starts here; none in safe
    /// mode, which reads no file.
    pub fn read(home: &Path, safe_mode: bool) -> Self {
        let file = if safe_mode {
            eprintln!("lina-core: safe mode is on: no hook runs and no webhook is sent");
            None
        } else {
            object(&home.join("hooks.json"), "no hooks")
        };
        let outbound = file
            .as_ref()
            .and_then(|file| file.get("hooks"))
            .and_then(|hooks| hooks.get("outbound"));
        Self {
            home: home.to_owned(),
            hooks: file
                .as_ref()
                .map(|file| consented(home, file))
                .unwrap_or_default(),
            webhooks: outbound.and_then(Webhooks::start),
        }
    }

    /// Fires pre_tool_call for `call`: Ok holds the arguments it runs with, which a hook may have changed, and Err the
    /// message of the first hook that blocked it, which ends its hooks.
    pub async fn pre_tool_call(
        &self,
        at: &At<'_>,
        call: &Call,
        arguments: Value,
    ) -> Result<Value, String> {
        if !self.fires(Event::PreToolCall, Some(&call.name)) {
            return Ok(arguments);
        }
        let extra = json!({"tool_call_id": call.id, "turn_id": at.turn});
        self.fire(Event::PreToolCall, at, Some(&call.name), arguments, extra)
            .await
            .map(|fired| fired.input)
    }

    /// Fires post_tool_call for `call`, which ran with `arguments` and gave `result`.
    pub async fn post_tool_call(
        &self,
        at: &At<'_>,
        call: &Call,
        arguments: &Value,
        result: &Value,
    ) {
        if !self.fires(Event::PostToolCall, Some(&call.name)) {
            return;
        }
        let extra = json!({"tool_call_id": call.id, "turn_id": at.turn, "result": result});
        // A post_tool_call hook never blocks: its reply is not read.
        let _ = self
            .fire(
                Event::PostToolCall,
                at,
                Some(&call.name),
                arguments.clone(),
                extra,
            )
            .await;
    }

    /// Fires pre_llm_call before the turn's first model request, with its opening message: Ok holds the context its
    /// hooks add to that message, joined by a blank line, and Err the message of the first hook that vetoed the turn.
    pub async fn pre_llm_call(
        &self,
        at: &At<'_>,
        user_message: &str,
    ) -> Result<Option<String>, String> {
        if !self.fires(Event::PreLlmCall, None) {
            return Ok(None);
        }
        let extra = json!({"turn_id": at.turn, "model": at.model, "user_message": user_message});
        let fired = self
            .fire(Event::PreLlmCall, at, None, Value::Null, extra)
            .await?;
        Ok((!fired.told.is_empty()).then(|| fired.told.join("\n\n")))
    }

    /// Fires post_llm_call for a turn that completed with this answer.
    pub async fn post_llm_call(&self, at: &At<'_>, user_message: &str, assistant_response: &str) {
        if !self.fires(Event::PostLlmCall, None) {
            return;
        }
        let extra = json!({
            "turn_id": at.turn,
            "model": at.model,
            "user_message": user_message,
            "assistant_response": assistant_response,
        });
        // A post_llm_call hook only hears the turn: its reply is not read.
        let _ = self
            .fire(Event::PostLlmCall, at, None, Value::Null, extra)
            .await;
    }

    /// Fires pre_verify for a reply that would end a turn that edited `changed_paths`, the `attempt`-th time this turn:
    /// the message of the first hook that keeps the turn going.
    pub async fn pre_verify(
        &self,
        at: &At<'_>,
        attempt: u32,
        final_response: &str,
        changed_paths: &[PathBuf],
    ) -> Option<String> {
        if !self.fires(Event::PreVerify, None) {
            return None;
        }
        let changed_paths: Vec<_> = changed_paths
            .iter()
            .map(|path| path.to_string_lossy())
            .collect();
        let extra = json!({
            "turn_id": at.turn,
            "model": at.model,
            "attempt": attempt,
            "final_response": final_response,
            "changed_paths": changed_paths,
        });
        // A pre_verify reply never blocks, so firing it is never an Err.
        let fired = self
            .fire(Event::PreVerify, at, None, Value::Null, extra)
            .await
            .ok()?;
        fired.told.into_iter().next()
    }

    /// Whether a hook runs or a webhook is sent at `event` for a call of `tool`, so firing an event nobody listens for
    /// builds nothing.
    fn fires(&self, event: Event, tool: Option<&str>) -> bool {
        self.hooks.iter().any(|hook| hook.runs(event, tool)) || self.wanted(event, tool).is_some()
    }

    /// The webhooks when a target is sent `event` for a call of `tool`.
    fn wanted(&self, event: Event, tool: Option<&str>) -> Option<&Webhooks> {
        self.webhooks
            .as_ref()
            .filter(|webhooks| webhooks.wants(event, tool))
    }

    /// Queues the event's webhook deliveries with the payload it was fired with, then runs each hook of `event` for
    /// `tool` in the file's order, each sent the payload of the tool input at hand: a hook that modifies it changes what
    /// the next is sent. The first that blocks ends the event's hooks with its message; else what the hooks left.
    async fn fire(
        &self,
        event: Event,
        at: &At<'_>,
        tool: Option<&str>,
        mut input: Value,
        extra: Value,
    ) -> Result<Fired, String> {
        let mut told = Vec::new();
        let cwd = at
            .workdir
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let payload = |input: &Value| {
            json!({
                "hook_event_name": event.name(),
                "tool_name": tool,
                "tool_input": input.is_object().then_some(input),
                "session_id": at.conversation.to_string(),
                "cwd": cwd.to_string_lossy(),
                "agent": at.agent.as_str(),
                "extra": &extra,
            })
        };
        if let Some(webhooks) = self.wanted(event, tool) {
            webhooks.send(event, tool, &payload(&input));
        }
        for hook in self.hooks.iter().filter(|hook| hook.runs(event, tool)) {
            let payload = payload(&input);
            let ran = run::run(
                &hook.command,
                hook.timeout,
                payload.to_string().as_bytes(),
                &self.home,
                at.workdir,
            )
            .await;
            match evaluate(hook, ran) {
                Some(Directive::Block(message)) => return Err(message),
                Some(Directive::Modify(changes)) => {
                    if let Value::Object(input) = &mut input {
                        input.extend(changes);
                    }
                }
                Some(Directive::Tell(words)) => told.push(words),
                None => {}
            }
        }
        Ok(Fired { input, told })
    }
}

/// What the hooks of one event left.
struct Fired {
    /// The tool input as the last hook left it.
    input: Value,
    /// What the hooks told the model, in the file's order.
    told: Vec<String>,
}

/// The hooks of the home's hooks.json that `hooks_auto_accept` or the allowlist consents to; each other one is logged.
fn consented(home: &Path, file: &Map<String, Value>) -> Vec<Hook> {
    let hooks = configured(file.get("hooks"));
    let accept = file.get("hooks_auto_accept") == Some(&Value::Bool(true));
    if hooks.is_empty() || accept {
        return hooks;
    }
    let approved = approved(&home.join(ALLOWLIST));
    hooks
        .into_iter()
        .filter(|hook| {
            let kept = approved.contains(&(hook.event.name().to_owned(), hook.command.clone()));
            if !kept {
                eprintln!(
                    "lina-core: hook {} ({}) is not in {ALLOWLIST} and hooks_auto_accept is off; it never runs",
                    hook.command,
                    hook.event.name()
                );
            }
            kept
        })
        .collect()
}

/// The hooks of the `hooks` member, by event in the file's order. Its `outbound` member holds webhook targets, not
/// hooks; any other name that is not an event is logged and ignored.
fn configured(hooks: Option<&Value>) -> Vec<Hook> {
    let Some(events) = hooks else {
        return Vec::new();
    };
    let Some(events) = events.as_object() else {
        eprintln!("lina-core: hooks of hooks.json is not an object; no hooks");
        return Vec::new();
    };
    let mut hooks = Vec::new();
    for (name, entries) in events {
        if name == "outbound" {
            continue;
        }
        let Some(event) = Event::named(name) else {
            eprintln!("lina-core: hooks.json names an unknown hook event {name:?}; it is ignored");
            continue;
        };
        let Some(entries) = entries.as_array() else {
            eprintln!("lina-core: hooks.{name} of hooks.json is not a list; it is ignored");
            continue;
        };
        hooks.extend(
            entries
                .iter()
                .enumerate()
                .filter_map(|(index, raw)| Hook::parse(event, index, raw)),
        );
    }
    hooks
}

/// The `(event, command)` pairs the allowlist approves; other members of an approval are not read.
fn approved(path: &Path) -> HashSet<(String, String)> {
    let file = object(path, "nothing is approved");
    file.as_ref()
        .and_then(|file| file.get("approvals"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|approval| {
            let text = |name| {
                approval
                    .get(name)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            Some((text("event")?, text("command")?))
        })
        .collect()
}

/// The JSON object of a home file; a missing file has none, and one that is unreadable, malformed or not an object is
/// logged with what that means, `without`.
fn object(path: &Path, without: &str) -> Option<Map<String, Value>> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            eprintln!("lina-core: {name} could not be read: {error}; {without}");
            return None;
        }
    };
    // The error names a position only: its text can quote a value of the file.
    match serde_json::from_str(&text) {
        Ok(Value::Object(object)) => Some(object),
        Ok(_) => {
            eprintln!("lina-core: {name} is not a JSON object; {without}");
            None
        }
        Err(error) => {
            eprintln!(
                "lina-core: {name} is malformed (line {}, column {}); {without}",
                error.line(),
                error.column()
            );
            None
        }
    }
}

/// What a hook printed on stdout, trimmed.
enum Printed {
    Nothing,
    Object(Map<String, Value>),
    /// Text that is not a JSON object, which is logged.
    Other,
}

fn printed(hook: &Hook, stdout: &str) -> Printed {
    let stdout = stdout.trim();
    if stdout.is_empty() {
        return Printed::Nothing;
    }
    if let Ok(Value::Object(object)) = serde_json::from_str(stdout) {
        return Printed::Object(object);
    }
    eprintln!(
        "lina-core: hook {} ({}) printed something that is not a JSON object; it is ignored",
        hook.command,
        hook.event.name()
    );
    Printed::Other
}

/// What one run of `hook` comes to. A hook that could not start or ran past its timeout, exited with an error, or
/// printed something that is not a JSON object is logged and says nothing, but a fail_closed guard that gives no
/// directive then blocks. Exit code 2 blocks a pre_tool_call with the message of its block reply, else its stderr.
fn evaluate(hook: &Hook, ran: Ran) -> Option<Directive> {
    let closed = |reason: &str| {
        hook.fail_closed
            .then(|| Directive::Block(format!("hook {} failed closed: {reason}", hook.command)))
    };
    let (code, stdout, stderr) = match ran {
        Ran::Failed(reason) => {
            eprintln!(
                "lina-core: hook {} ({}) failed: {reason}",
                hook.command,
                hook.event.name()
            );
            return closed(&reason);
        }
        Ran::Exited {
            code,
            stdout,
            stderr,
        } => (code, stdout, stderr),
    };
    let stderr: String = stderr.trim().chars().take(STDERR_SHOWN).collect();
    let printed = printed(hook, &stdout);
    let reply = match &printed {
        Printed::Object(object) => hook.event.reply(object),
        Printed::Nothing | Printed::Other => None,
    };
    if code == BLOCK_EXIT && hook.event == Event::PreToolCall {
        return Some(match reply {
            Some(block @ Directive::Block(_)) => block,
            _ if stderr.is_empty() => Directive::Block(BLOCKED.to_owned()),
            _ => Directive::Block(stderr),
        });
    }
    if code != 0 {
        eprintln!(
            "lina-core: hook {} ({}) exited {code}: {stderr}",
            hook.command,
            hook.event.name()
        );
    }
    match (reply, printed) {
        (Some(reply), _) => Some(reply),
        (None, _) if code != 0 => closed(&format!("hook exited {code} with no directive")),
        (None, Printed::Other) => closed("unparseable stdout (expected a JSON object)"),
        (None, Printed::Nothing | Printed::Object(_)) => None,
    }
}

/// The two dialects of a pre_tool_call reply, in the order they are read: the member that holds the verb, the members
/// a block's message is read from, and the member that holds a modify's arguments.
const DIALECTS: [(&str, [&str; 2], &str); 2] = [
    ("action", ["message", "reason"], "args"),
    ("decision", ["reason", "message"], "tool_input"),
];

/// A block in either dialect, with its message or the default.
fn block(object: &Map<String, Value>) -> Option<Directive> {
    let (_, messages, _) = DIALECTS
        .iter()
        .find(|(member, ..)| object.get(*member).and_then(Value::as_str) == Some("block"))?;
    let message = messages
        .iter()
        .find_map(|member| object.get(*member).and_then(Value::as_str))
        .filter(|message| !message.is_empty())
        .unwrap_or(BLOCKED);
    Some(Directive::Block(message.to_owned()))
}

/// A block in either dialect, then a modify in either. The Python tree's `approve` is not read.
fn pre_tool_call(object: &Map<String, Value>) -> Option<Directive> {
    if let Some(block) = block(object) {
        return Some(block);
    }
    let verb = |member: &str| object.get(member).and_then(Value::as_str);
    DIALECTS.iter().find_map(|(member, _, changes)| {
        let changes = object.get(*changes).and_then(Value::as_object);
        (verb(member) == Some("modify"))
            .then(|| changes.cloned().map(Directive::Modify))
            .flatten()
    })
}

/// A block in either dialect vetoes the turn; else a `context` with text is added to it.
fn pre_llm_call(object: &Map<String, Value>) -> Option<Directive> {
    block(object).or_else(|| {
        object
            .get("context")
            .and_then(Value::as_str)
            .filter(|context| !context.trim().is_empty())
            .map(|context| Directive::Tell(context.to_owned()))
    })
}

/// `continue`, or the `block` of a Stop hook of the other dialect, keeps the turn going with its trimmed message; one
/// with no message says nothing.
fn pre_verify(object: &Map<String, Value>) -> Option<Directive> {
    let text = |members: [&str; 2]| {
        members.into_iter().find_map(|member| {
            object
                .get(member)
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
        })
    };
    let verb = text(["action", "decision"])?.trim().to_lowercase();
    let message = text(["message", "reason"])?.trim();
    (["continue", "block"].contains(&verb.as_str()) && !message.is_empty())
        .then(|| Directive::Tell(message.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(event: Event, entry: Value) -> Hook {
        Hook::parse(event, 0, &entry).expect("the entry is well formed")
    }

    fn exited(code: i32, stdout: &str, stderr: &str) -> Ran {
        Ran::Exited {
            code,
            stdout: stdout.to_owned(),
            stderr: stderr.to_owned(),
        }
    }

    fn block(message: &str) -> Option<Directive> {
        Some(Directive::Block(message.to_owned()))
    }

    #[test]
    fn a_timeout_above_the_maximum_is_clamped_and_one_below_a_second_is_the_default() {
        let timeout = |timeout: Value| {
            hook(
                Event::PreToolCall,
                json!({"command": "guard", "timeout": timeout}),
            )
            .timeout
        };

        assert_eq!(timeout(json!(900)), Duration::from_secs(300));
        assert_eq!(timeout(json!(0)), Duration::from_secs(60));
        assert_eq!(timeout(Value::Null), Duration::from_secs(60));
        assert_eq!(timeout(json!(5)), Duration::from_secs(5));
    }

    #[test]
    fn a_malformed_entry_is_dropped_and_fail_closed_and_the_matcher_hold_only_where_they_mean_something()
     {
        assert!(Hook::parse(Event::PreToolCall, 0, &json!({"command": "  "})).is_none());
        assert!(
            Hook::parse(
                Event::PreToolCall,
                0,
                &json!({"command": "x", "timeout": "soon"})
            )
            .is_none()
        );
        let post = hook(
            Event::PostLlmCall,
            json!({"command": "x", "matcher": "terminal", "failClosed": true}),
        );
        assert!(post.matcher.is_none() && !post.fail_closed);
        let guard = hook(
            Event::PreToolCall,
            json!({"command": "x", "matcher": "terminal|patch", "failClosed": true}),
        );
        assert!(guard.fail_closed);
        assert!(guard.runs(Event::PreToolCall, Some("patch")));
        assert!(!guard.runs(Event::PreToolCall, Some("terminal_x")));
        let literal = hook(
            Event::PreToolCall,
            json!({"command": "x", "matcher": "mcp(["}),
        );
        assert!(literal.runs(Event::PreToolCall, Some("mcp([")));
        assert!(!literal.runs(Event::PreToolCall, Some("mcp")));
    }

    #[test]
    fn exit_code_2_blocks_a_tool_call_with_the_reply_then_stderr_then_the_default() {
        let guard = hook(Event::PreToolCall, json!({"command": "guard"}));

        assert_eq!(
            evaluate(
                &guard,
                exited(2, r#"{"decision":"block","reason":"no"}"#, "err")
            ),
            block("no")
        );
        assert_eq!(
            evaluate(&guard, exited(2, "", &"e".repeat(500))),
            block(&"e".repeat(400))
        );
        assert_eq!(evaluate(&guard, exited(2, "", "")), block(BLOCKED));
        let post = hook(Event::PostToolCall, json!({"command": "audit"}));
        assert_eq!(
            evaluate(&post, exited(2, r#"{"action":"block"}"#, "err")),
            None
        );
    }

    #[test]
    fn a_tool_call_reply_blocks_or_modifies_in_either_dialect() {
        let guard = hook(Event::PreToolCall, json!({"command": "guard"}));
        let replied = |stdout: &str| evaluate(&guard, exited(0, stdout, ""));
        let changes =
            |changes: Value| Some(Directive::Modify(changes.as_object().unwrap().clone()));

        assert_eq!(
            replied(r#"{"action":"block","message":"m","reason":"r"}"#),
            block("m")
        );
        assert_eq!(
            replied(r#"{"decision":"block","message":"m","reason":"r"}"#),
            block("r")
        );
        assert_eq!(replied(r#"{"action":"block"}"#), block(BLOCKED));
        assert_eq!(
            replied(r#"{"action":"modify","args":{"path":"b"}}"#),
            changes(json!({"path": "b"}))
        );
        assert_eq!(
            replied(r#"{"decision":"modify","tool_input":{"path":"c"}}"#),
            changes(json!({"path": "c"}))
        );
        assert_eq!(replied(r#"{"action":"approve"}"#), None);
        assert_eq!(replied("not json"), None);
    }

    #[test]
    fn a_failing_hook_is_passed_over_unless_it_fails_closed() {
        let open = hook(Event::PreToolCall, json!({"command": "guard"}));
        let closed = hook(
            Event::PreToolCall,
            json!({"command": "guard", "fail_closed": true}),
        );
        let failed = || Ran::Failed("timed out after 1 s".to_owned());

        assert_eq!(evaluate(&open, failed()), None);
        assert_eq!(evaluate(&open, exited(1, "", "boom")), None);
        assert_eq!(evaluate(&open, exited(0, "oops", "")), None);
        assert_eq!(
            evaluate(&closed, failed()),
            block("hook guard failed closed: timed out after 1 s")
        );
        assert_eq!(
            evaluate(&closed, exited(1, "{}", "boom")),
            block("hook guard failed closed: hook exited 1 with no directive")
        );
        assert_eq!(
            evaluate(&closed, exited(0, "oops", "")),
            block("hook guard failed closed: unparseable stdout (expected a JSON object)")
        );
        assert_eq!(evaluate(&closed, exited(0, "{}", "")), None);
    }
}
