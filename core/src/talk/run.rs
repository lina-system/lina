//! Running a conversation's turn on the engine (docs/core/engine.md).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};
use std::{fs, future, iter, mem};

use chrono::NaiveDate;
use futures_util::future::{BoxFuture, FutureExt as _};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::calls::{self, Calls};
use super::point::{self, Pointer, PointerKind};
use super::presend::{CheckOutcome, DraftReply, HeldOutputs, SafePath, TakenOutputs, TurnContext};
use super::records::{self, Withholding};
use super::repeats::{self, Repeats};
use super::{Kind, Mode, Turn, cold, compact, end_frames, send, steer, subagent};
use crate::application::context::{FeelingScope, InnerUse, Slot};
use crate::events;
use crate::goals::session;
use crate::host::Host;
use crate::memory::exclusion::{self, Change};
use crate::memory::forget::ForgetError;
use crate::memory::sources::{self, Held, Original};
use crate::model::{self, Call, Part, Purpose, cache};
use crate::permissions::decision::Allowed;
use crate::permissions::policy::BlockRule;
use crate::permissions::redact;
use crate::permissions::{keep, policy};
use crate::playbook::Pair;
use crate::prompt;
use crate::services::{AppTools, Services};
use crate::skills;
use crate::store::{AgentId, CoreLock, STORE_FAILED, Store, StoreError, Transaction};
use crate::talk::before;
use crate::talk::failure::{self, Cause, Failure};
use crate::talk::frames::{Frame, Step, ToolCall};
use crate::talk::kept;
use crate::talk::kinds;
use crate::talk::lines::{self, Derived, Fit, Rows};
use crate::talk::running::Running;
use crate::talk::split::{Cut, Piece, Splitter};
use crate::talk::tool_calls::KEEPING_TOOLS;
use crate::tools::{Needs, Tools, secrets};
use crate::voice::checks::{Language, language};
use crate::wire::engines::{Engines, Priority};
use crate::wire::frame::{
    self, Body, CommandEnv, Effort, Hold, McpServer, Open, Outcome, Tier, UnknownEffort, Usage,
    When, Words,
};
use crate::wire::pump::{Handle, Launch, Report};
use crate::wire::servers::{self, Access, Granted};
use crate::wire::session::{End, Event, STOPPED};

pub struct Engine {
    pub(crate) engines: std::sync::Arc<Engines>,
    pub program: PathBuf,
    pub home: PathBuf,
}

const SETUP: &str = concat!(
    "SELECT turns.model, turns.reasoning_effort, agents.workdir, agents.context_window, agents.role,
        conversations.system_prompt, zone.name,
        to_char(now() AT TIME ZONE zone.name, 'YYYY-MM-DD'), ",
    crate::world::read::person_name!(),
    ",
        EXISTS (SELECT FROM talk.messages WHERE uid = $2 AND speaker = 'owner'), agents.mcp_servers,
        EXISTS (SELECT FROM talk.messages WHERE uid = $2 AND native ? 'awaiting'),
        conversations.prompt_rules,
        (SELECT string_agg(part->>'text', E'\\n\\n' ORDER BY n)
         FROM talk.messages m CROSS JOIN LATERAL
            jsonb_array_elements(m.native#>'{input,parts}') WITH ORDINALITY AS parts(part, n)
        WHERE m.uid = $2 AND m.speaker = 'owner' AND part->>'type' = 'text'),
        EXISTS (SELECT FROM talk.messages WHERE uid = $2 AND native->'awaiting' ? 'rest')
    FROM talk.turns JOIN talk.conversations USING (conversation_id)
        ",
    crate::world::read::join_settings!("turns.agent_id"),
    " CROSS JOIN LATERAL (SELECT ",
    crate::world::read::turn_zone!(),
    ") AS zone(name)
    WHERE turns.turn_id = $1"
);
const OPENING: &str = "SELECT message_id, content, native->'parts', native->'digest' FROM talk.messages WHERE turn_id = $1 AND role = 'user' ORDER BY message_id";
const SEQ: &str = "SELECT seq FROM talk.turns WHERE turn_id = $1";
/// The first call of a turn that read outside text marks it (lina#575).
const OUTSIDE: &str = "UPDATE talk.turns SET outside_tool = $2, outside_call = $3
     WHERE turn_id = $1 AND outside_call IS NULL";
const NOTES: &str = "SELECT content FROM talk.messages
    WHERE turn_id = $1 AND message_id > $2 AND native ?| array['skills', 'note', 'kinds'] ORDER BY message_id";
/// Whether the turn answers protected work: a message of its own, or one of an earlier turn that it carries.
pub(super) const PROTECTED_WORK: &str = "SELECT EXISTS (
    SELECT FROM talk.messages
    WHERE turn_id = $1 AND speaker = 'owner' AND native ?| array['ref', 'answers', 'kind']
) OR EXISTS (
    SELECT FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE t.conversation_id = (SELECT conversation_id FROM talk.turns WHERE turn_id = $1)
      AND m.speaker = 'owner' AND m.native ->> 'carried' = $1::uuid::text
      AND m.native ?| array['ref', 'answers', 'kind']
)";
const GOAL_WORK: &str = "This call did not run: a goal session never does the work itself. Hand the work to a worker \
                         with plan.";
/// A worker gets no MCP server, so `plan` cannot take over a send through one.
const GOAL_SEND: &str = "This call did not run: a goal session only reads through a connection, and a worker has none. \
                         Tell the person what you would send, and ask them to have you send it in your own \
                         conversation, where they can approve it.";
pub(super) const NO_OWN_TOOLS: &str = "This tool is not available here.";
/// Holds the message until its source is stored: a forget at the same time ends first and is seen here, or waits and
/// deletes the source. It is the lock `REPEATED_READ` takes, so that update never has to raise a weaker one.
const READ_ROW: &str = "SELECT message_id, forgotten_at IS NOT NULL FROM talk.messages
    WHERE turn_id = $1 AND role = 'tool' AND tool_call_id = $2 ORDER BY message_id DESC LIMIT 1
    FOR NO KEY UPDATE";
const REPEATED_READ: &str = "UPDATE talk.messages SET native = jsonb_set(coalesce(native, '{}'),
    '{repeated_sources}', coalesce(native -> 'repeated_sources', '[]') || jsonb_build_array($2::bigint))
    WHERE message_id = $1";
const SAID: &str = "SELECT message_id, uid, content, tool_calls IS NULL FROM talk.messages
    WHERE turn_id = $1 AND role = 'assistant' AND content <> '' ORDER BY message_id";

const WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];
/// How long a stopped engine may take to settle before the core ends it, so a stop ends the turn within 5 s
/// whatever the engine still has to write or abort (lina#286).
const SETTLE: Duration = Duration::from_secs(1);
/// The most of an answer's text the engine persists (`MAX_PERSIST_CHARS` in its session persistence); an answer the
/// core writes for a stopped engine keeps no more, so the write stays inside the stop's bound.
const KEPT_CHARS: usize = 500_000;
const PREVIEW: usize = 120;
const ENGINE_TOOLS: [(&str, Step, &str); 9] = [
    ("web_search", Step::SearchingTheWeb, "query"),
    ("bash", Step::RunningACommand, "command"),
    ("read", Step::ReadingAFile, "path"),
    ("ls", Step::ReadingAFile, "path"),
    ("grep", Step::ReadingAFile, "pattern"),
    ("glob", Step::ReadingAFile, "path"),
    ("find", Step::ReadingAFile, "query"),
    ("edit", Step::WritingAFile, "path"),
    ("write", Step::WritingAFile, "path"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Course {
    Running,
    /// Stopped by the person; the engine has until then to settle before it is ended (lina#286).
    Stopping(Instant),
}

type Covered = Result<bool, StoreError>;
type Cover<'a> = calls::Cover<'a, Covered>;
type Heard = Result<Option<String>, StoreError>;
type ForgetMark = (i64, i64, i64, i64);
type PendingToolMark = (String, Option<ForgetMark>, bool);
type HeldToolMark = (String, String, String, ForgetMark);
type RacyHeldTool = (String, String, String);
type PendingAnswer = (
    Answer,
    Heard,
    Result<Option<(HashMap<String, String>, ForgetMark)>, Failure>,
    Result<Option<Hold>, Failure>,
    Memory,
);

/// What an answer holds of the memory, which a forget can overtake.
enum Memory {
    /// The answer of a call that does not read it.
    Unread,
    /// A search/open result that is an error, so it holds nothing.
    Failed,
    Validated(Validated),
}

/// A search/open result as its last check found it.
struct Validated {
    call: String,
    mark: ForgetMark,
    subagent: bool,
    /// Its hits count as seen once it is delivered.
    search: PendingSearch,
}

const RACY_TOOL_NOTE: &str = "Memory changed while reading; try again.";
const UNVERIFIED: &str = "Could not verify memory freshness; try again.";

/// The tools that read memory, whose answer a forget during the call makes void.
fn reads_memory(tool: &str) -> bool {
    matches!(tool, "search" | "open" | "expand" | "ask")
}

/// Whether a forget rewrites stored results of this tool. A running turn that holds one starts again from the stored copy.
fn forgettable(tool: &str) -> bool {
    reads_memory(tool) || KEEPING_TOOLS.contains(&tool)
}

struct WorldRecheck {
    sent: Option<String>,
    tastes_sent: bool,
    kind: Kind,
    talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
    feeling: FeelingScope,
}

impl WorldRecheck {
    async fn check(&self, services: &Services, turn: &Turn) -> Result<bool, Failure> {
        Ok(self.hold(services, turn).await?.is_some())
    }

    /// The hold for a request that would carry World text which no longer holds. A subagent's prompt can name a taste of
    /// the agent's World, but never has the slot.
    async fn hold(&self, services: &Services, turn: &Turn) -> Result<Option<Hold>, Failure> {
        if self.tastes_sent
            && !turn
                .scoped(&services.store, crate::world::switch::is_enabled)
                .await
                .map_err(Failure::store)?
        {
            return Ok(Some(Hold::Turn));
        }
        let changed = world_slot_changed_for_attempt(
            &services.store,
            &*services.world_state,
            turn,
            self.sent.as_deref(),
            self.kind,
            self.talk,
            self.awaiting,
            self.reset_reply,
            self.final_record,
            self.feeling,
        )
        .await?;
        Ok(changed.then_some(Hold::Session))
    }
}

enum Length<'a> {
    Idle,
    Long,
    Covering { cover: Cover<'a>, kept: Vec<Answer> },
    Holding,
    Refused { cover: Cover<'a>, outcome: Outcome },
}

impl Length<'_> {
    async fn covered(&mut self) -> Covered {
        match self {
            Self::Covering { cover, .. } | Self::Refused { cover, .. } => cover.ended().await,
            Self::Idle | Self::Long | Self::Holding => future::pending().await,
        }
    }
}

enum Ended {
    Completed,
    RoundLimit,
    UnansweredLimit(Failure),
    Failed(Failure),
    Stopped,
    HeldBack,
}

enum HeldAction {
    Finish(Ended),
    Retried(u32),
}

struct HeldCommit {
    held: Option<kept::Held>,
    outputs: TakenOutputs,
    rows: Rows,
    fresh: bool,
    model: String,
    replacement: Option<String>,
    pending_calls: Vec<(String, String)>,
    held_tool_marks: Vec<HeldToolMark>,
    racy_held_tools: Vec<RacyHeldTool>,
    inner: Vec<InnerUse>,
}

fn fail(cause: Cause, text: impl Into<String>) -> Failure {
    Failure {
        cause,
        text: text.into(),
    }
}

fn take_heard(heard: &mut Vec<String>, text: &str) -> bool {
    match heard.iter().position(|t| t == text) {
        Some(i) => {
            heard.swap_remove(i);
            true
        }
        None => false,
    }
}

/// Matches the text `agent-runtime` persists for the turn opener (`say.notes` + `\n\n` + `say.text`).
fn opener_missing(notes: &str, text: &str, heard: &mut Vec<String>) -> bool {
    let full = format!("{notes}\n\n{text}");
    !take_heard(heard, &full)
}

/// Defers a World-slot reopen when host tool/approval futures or an existing hold are still settling
/// against the current runtime, so `c`/`a` reply IDs never cross to a replacement engine.
fn should_defer_world_reopen(answers_in_flight: bool, holding: bool) -> bool {
    answers_in_flight || holding
}

fn preview(command: &str) -> String {
    let masked = redact::file_content(command, true);
    let line = masked.lines().next().unwrap_or_default();
    match line.char_indices().nth(PREVIEW) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

#[derive(Default)]
pub(crate) struct Retries {
    tried: usize,
    spoke: Option<String>,
    heard: bool,
    stripped: bool,
}

impl Retries {
    pub(crate) fn piece(&mut self, answer: &str, text: &str) {
        if !text.is_empty() {
            self.spoke = Some(answer.to_owned());
        }
    }

    pub(crate) fn usage(&mut self, usage: &Usage) {
        self.heard = self.spoke.as_deref() == Some(usage.started_at.to_string().as_str());
        if !usage.failed {
            self.tried = 0;
        }
    }

    fn without_images(&mut self, outcome: &Outcome) -> bool {
        let refused = !self.stripped
            && !self.heard
            && matches!(outcome, Outcome::Failed(f) if f.model_call
                && f.images
                && matches!(f.status, Some(400..=407 | 409..=499))
                && !too_long(f));
        self.stripped |= refused;
        refused
    }

    pub(crate) fn wait(&mut self, outcome: &Outcome) -> Option<Duration> {
        let after = match outcome {
            Outcome::RateLimited {
                retry_after,
                model_call: true,
                ..
            } => *retry_after,
            Outcome::Failed(f)
                if f.model_call && matches!(f.status, None | Some(408 | 500..=599)) =>
            {
                f.retry_after
            }
            _ => return None,
        };
        if self.heard {
            return None;
        }
        let wait = *WAITS.get(self.tried)?;
        let delay = match after {
            Some(a) => (a <= WAITS[WAITS.len() - 1]).then_some(a)?,
            None => wait,
        };
        self.tried += 1;
        Some(delay)
    }
}

enum Answer {
    Result {
        hold: Option<Hold>,
        gate: bool,
        id: String,
        text: String,
        is_error: bool,
        note: Option<String>,
    },
    Verdict {
        hold: Option<Hold>,
        id: String,
        call: String,
        /// Only a stored verdict lets a call run (lina#586).
        verdict: Result<Allowed, String>,
        note: Option<String>,
        /// The ask, when what let it run can be taken back. Its answer is judged again when it was kept.
        again: Option<Box<frame::Ask>>,
        /// Held until the answer is sent or dropped, for the asks that wait on it (`Conversing::closed_asks`).
        open: watch::Receiver<()>,
    },
}

impl Answer {
    /// Takes the place of a search/open result that a forget overtook.
    fn racy(id: String, note: Option<String>) -> Self {
        Self::Result {
            hold: Some(Hold::Now),
            gate: false,
            id,
            text: format!(r#"{{"error":"{RACY_TOOL_NOTE}"}}"#),
            is_error: true,
            note,
        }
    }

    /// Takes the place of a search/open result whose freshness the store could not tell.
    fn unverified(id: String, note: Option<String>) -> Self {
        Self::Result {
            hold: Some(Hold::Now),
            gate: false,
            id,
            text: json!({"error": UNVERIFIED}).to_string(),
            is_error: true,
            note,
        }
    }
}

/// What the count of repeats lets a call do.
enum Gate {
    Open(Option<String>),
    Shut {
        rule: BlockRule,
        reason: String,
        ends: bool,
    },
}

/// What was kept back for a summary when the turn is stopped, split into what goes before the stop and what goes after
/// it. The engine drops a result that comes after its stop. A verdict before it would start the call, so it goes after
/// and allows nothing (lina#2458).
fn kept_at_stop(kept: Vec<Answer>) -> (Vec<Answer>, Vec<Answer>) {
    let (results, mut verdicts): (Vec<_>, Vec<_>) = kept
        .into_iter()
        .partition(|answer| matches!(answer, Answer::Result { .. }));
    for answer in &mut verdicts {
        if let Answer::Verdict { verdict, .. } = answer
            && verdict.is_ok()
        {
            *verdict = Err(STOPPED.into());
        }
    }
    (results, verdicts)
}

/// A block says why in its reason, so the note joins it there.
fn noted(
    verdict: Result<Allowed, String>,
    note: Option<String>,
) -> (Result<Allowed, String>, Option<String>) {
    match (verdict, note) {
        (Err(reason), Some(note)) => (Err(format!("{reason}\n{note}")), None),
        pair => pair,
    }
}

struct Setup {
    kind: Kind,
    content: String,
    // A goal starts fresh on every wake. Only this turn can reopen these lines.
    goal_lines: Vec<String>,
    rounds: u32,
    subagent_budget: super::background::TurnBudget,
    final_record: bool,
    said: Words,
    model: String,
    effort: String,
    subagent_models: BTreeMap<String, crate::settings::ModelChoice>,
    /// The folder the terminal starts in ([`folder`]).
    folder: PathBuf,
    window: i32,
    role: String,
    prompt: String,
    prompt_rules: Vec<crate::memory::briefing::RuleReceipt>,
    finding_reads: Vec<(Uuid, i32)>,
    timezone: String,
    talk: bool,
    cut: Cut,
    /// The core opened the turn for what the last one left owed ([`super::awaiting`]).
    awaiting: bool,
    /// What is owed is the rest of a reply that promised more.
    owes_rest: bool,
    reset_reply: bool,
    protected_work: bool,
    digest: Option<Value>,
    notes: String,
    /// Redacted World slot currently loaded into the running engine, if any.
    world_slot_sent: Option<String>,
    /// The inner notes that slot carries. They become receipts only when this attempt's reply is stored.
    inner_sent: Vec<InnerUse>,
    /// The held and inner lines that slot carries.
    held_lines_sent: Vec<String>,
    /// The last request's prompt named a taste from the agent's World.
    world_tastes_sent: bool,
    /// Content hashes (keyed by message uid) of search/open tool messages delivered to the engine.
    tool_digests: Option<HashMap<String, String>>,
    /// What was forgotten when the running engine took the conversation. A forget since then may reach a remember call.
    forget_mark: ForgetMark,
    /// Redacted scoped Korean term slot currently loaded into the running engine, if any.
    term_slot_sent: Option<String>,
    /// The turn has used a tool, or was given the findings of a background job.
    worked: bool,
    /// The handoff data in the system prompt of a goal that was taken over.
    handoff_sent: Option<Value>,
    presend_attempt: u32,
    /// This attempt's reply is held until the pre-send check passes.
    presend_held: bool,
    mcp: Vec<String>,
    servers: Vec<McpServer>,
    /// Detached background notifications carried by this wake turn's opening message.
    background_ids: Vec<Uuid>,
}

impl Setup {
    fn feeling(&self) -> FeelingScope {
        match (self.presend_held, self.presend_attempt) {
            (false, _) => FeelingScope::Unchecked,
            (true, 0) => FeelingScope::Full,
            (true, _) => FeelingScope::WithoutMood,
        }
    }

    /// A routine may find nothing to say, and so may a turn that follows unanswered messages when none needs an answer.
    /// A turn that owes the rest of a reply must say it.
    fn may_end_empty(&self, turn: &Turn) -> bool {
        turn.routine || (self.awaiting && !self.owes_rest)
    }

    fn turn_context(&self, turn: &Turn) -> TurnContext {
        let checked = crate::application::context::reply_is_checked(
            self.kind == Kind::Goal,
            self.talk,
            turn.routine,
            self.reset_reply,
            self.awaiting,
            self.final_record,
            super::transfer_show::review(turn),
            self.protected_work,
            self.worked,
        );
        TurnContext {
            agent: turn.agent.clone(),
            conversation: turn.conversation,
            turn_id: turn.id,
            message: turn.message.clone(),
            routine: turn.routine,
            owner_talk: self.talk,
            checked,
            held_lines: self.held_lines_sent.clone(),
            attempt: self.presend_attempt,
        }
    }

    /// Whether the reply no longer needs the check once the turn works (`application::context::reply_is_checked`). Then what
    /// its tools do is never held back.
    async fn work_ends_hold(&self, services: &Services, turn: &Turn) -> bool {
        let worked = TurnContext {
            checked: false,
            ..self.turn_context(turn)
        };
        !services.presend.needs_check(&worked).await
    }
}

#[derive(Default)]
struct Steered {
    count: u32,
    reopened: bool,
    /// What a summary kept for the engine, which waits for it before it is replaced. The caller sends it.
    kept: Vec<Answer>,
}

struct Stream<'a> {
    frames: &'a UnboundedSender<Frame>,
    running: &'a Running,
    turn: &'a Turn,
    cut: Cut,
    scope: Option<Uuid>,
    answer: Option<Answering>,
    started: HashSet<String>,
    calls: HashMap<String, Shown>,
    /// The text sent of each answer whose line has not yet been read, by the engine's answer id (lina#286).
    said: HashMap<String, String>,
    /// After a stop, the lines read since; a stopped stream sends no more of an answer.
    late: Option<Vec<String>>,
    /// Buffers all reply output until a pre-send check passes (lina#1953).
    hold: bool,
    label: Label,
}

/// Whether and where the turn's reply carries the label of its pair (lina#522): at most one reply of a turn does, and
/// only where the agent commits. A goal card and an approval-floor card carry their own, and after a goal opened no later
/// reply of the turn carries one.
enum Label {
    Pending {
        /// The pair the turn named last, and whether a reading came with it.
        named: Option<(Pair, bool)>,
        /// A call that does more than look something up started.
        worked: bool,
    },
    Carded,
    Given {
        uid: String,
        phrase: String,
    },
}

impl Label {
    fn owed(&self, said: Language) -> Option<String> {
        match self {
            Self::Pending {
                named: Some((pair, reading)),
                worked,
            } if *reading || *worked => Some(pair.label(said)),
            _ => None,
        }
    }

    /// The reply row the label went above, stored so the history can show it again.
    async fn store(&self, tx: &Transaction<'_>) -> Result<(), StoreError> {
        match self {
            Self::Given { uid, phrase } => kinds::label(tx, uid, phrase).await,
            _ => Ok(()),
        }
    }

    fn calling(&mut self, call: &Call) {
        let Self::Pending { named, .. } = self else {
            return;
        };
        if call.name == "kind" {
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
            if let Some(pair) = args["how"]
                .as_str()
                .and_then(|how| Pair::of(how, args["what"].as_str()))
            {
                let reading = args["reading"]
                    .as_str()
                    .is_some_and(|r| !r.trim().is_empty());
                *named = Some((pair, reading));
            }
        }
    }

    /// The card of a goal that opened carries the label. A refused `goal_open` opened none, and a reply already
    /// labelled keeps its label.
    fn ended(&mut self, tool: &str, failed: bool) {
        if matches!(self, Self::Pending { .. }) && tool == "goal_open" && !failed {
            *self = Self::Carded;
        }
    }

    fn started(&mut self, call: &ToolCall) {
        // A lookup reads and starts nothing, so a plain answer that took one stays unlabelled.
        let lookup = matches!(
            call.step,
            Step::ReadingAFile | Step::ReadingAPage | Step::SearchingTheWeb | Step::AskingThePerson
        ) || matches!(
            call.tool_name.as_str(),
            "calculate"
                | "kind"
                | "goal_open"
                | "search"
                | "open"
                | "expand"
                | "report_guide"
                | "skills_list"
                | "work_list"
        );
        if let Self::Pending { worked, .. } = self
            && !lookup
        {
            *worked = true;
        }
    }
}

/// Where a tool call stands on the stream. The engine asks the core before it runs one of its tools, and a call the core
/// blocks or turns into a card never runs, so the stream does not show it as started until the core allows it.
enum Shown {
    Draft,
    InterruptedDraft,
    /// Seen on a line of the answer, the verdict not in.
    Held(ToolCall),
    /// Shown as started, and not ended.
    Open(ToolCall),
    /// Allowed before the line that holds it came.
    Allowed,
    /// Blocked or carded: shows nothing, started or ended.
    Refused,
}

enum DraftEnd {
    Discarded,
    Steered,
}

struct Answering {
    id: String,
    splitter: Splitter,
    bubbles: usize,
}

pub(crate) fn tool_call(tools: &Tools, call: &Call) -> ToolCall {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    let (preview, step) = match ENGINE_TOOLS.iter().find(|(n, ..)| *n == call.name) {
        // `read` takes a web address as well as a file (lina#686).
        Some(("read", ..))
            if args["path"]
                .as_str()
                .is_some_and(|p| p.starts_with("https://") || p.starts_with("http://")) =>
        {
            (
                args["path"].as_str().map(preview).unwrap_or_default(),
                Step::ReadingAPage,
            )
        }
        Some((_, step, key)) => (args[*key].as_str().map(preview).unwrap_or_default(), *step),
        None => (
            tools.preview(&call.name, &args),
            tools.step(&call.name, &args),
        ),
    };
    ToolCall {
        call_id: call.id.clone(),
        tool_name: call.name.clone(),
        preview,
        step,
    }
}

impl<'a> Stream<'a> {
    fn new(frames: &'a UnboundedSender<Frame>, running: &'a Running, turn: &'a Turn) -> Self {
        Self {
            frames,
            running,
            turn,
            cut: Cut::default(),
            scope: None,
            answer: None,
            started: HashSet::new(),
            calls: HashMap::new(),
            said: HashMap::new(),
            late: None,
            hold: false,
            label: Label::Pending {
                named: None,
                worked: false,
            },
        }
    }

    /// Keeps the label: the pair stays named on the person's message, and what the attempt's calls did stays done.
    fn discard_held(&mut self) {
        self.discard_words();
        self.calls.clear();
    }

    fn discard_words(&mut self) {
        self.answer = None;
        self.started.clear();
        self.said.clear();
    }

    fn late(&mut self, line: String) {
        if let Some(late) = &mut self.late {
            late.push(line);
        }
    }

    /// Ends the open answer with what it has sent, so the stored reply can be made to match it.
    fn stop(&mut self) {
        if self.late.is_none() {
            let open = self.answer.take();
            self.finish_answer(open, false);
            self.late = Some(Vec::new());
        }
    }

    fn finish_answer(&mut self, answer: Option<Answering>, tools_follow: bool) {
        if let Some(Answering {
            id,
            splitter,
            mut bubbles,
        }) = answer
        {
            self.send(&id, &mut bubbles, splitter.finish(tools_follow));
        }
    }

    fn piece(&mut self, answer: String, text: &str) {
        if self.late.is_some() {
            return;
        }
        let text = text.replace('\0', "");
        self.said.entry(answer.clone()).or_default().push_str(&text);
        if self.hold {
            return;
        }
        let mut open = match self.answer.take() {
            Some(open) if open.id == answer => open,
            earlier => {
                self.finish_answer(earlier, false);
                Answering {
                    id: answer,
                    splitter: Splitter::new(self.cut),
                    bubbles: 0,
                }
            }
        };
        let pieces = open.splitter.push(&text);
        self.send(&open.id, &mut open.bubbles, pieces);
        self.answer = Some(open);
    }

    fn report_card(&mut self, card: frame::ReportCard, tools: &Tools) {
        if self.hold || self.late.is_some() || !tools.hosts("report") {
            return;
        }
        if card
            .previous_call
            .as_ref()
            .is_some_and(|id| matches!(self.calls.get(id), Some(Shown::InterruptedDraft)))
        {
            self.calls.insert(card.call, Shown::InterruptedDraft);
            return;
        }
        if matches!(
            self.calls.entry(card.call.clone()).or_insert(Shown::Draft),
            Shown::Draft
        ) {
            send(self.frames, Frame::ReportCard(card));
        }
    }

    fn end_drafts(&mut self, end: DraftEnd) {
        self.calls.retain(|id, state| {
            match state {
                Shown::Draft => {}
                Shown::InterruptedDraft => return matches!(end, DraftEnd::Steered),
                _ => return true,
            }
            send(
                self.frames,
                Frame::ToolEnded {
                    call: ToolCall {
                        call_id: id.clone(),
                        tool_name: "report".into(),
                        preview: String::new(),
                        step: Step::Report,
                    },
                    failed: true,
                    found: None,
                },
            );
            match end {
                DraftEnd::Discarded => false,
                DraftEnd::Steered => {
                    *state = Shown::InterruptedDraft;
                    true
                }
            }
        });
    }

    fn interrupted_report(&self, call: &frame::Call, course: Course) -> bool {
        !call.subagent
            && call.tool == "report"
            && (course != Course::Running
                || matches!(
                    self.calls.get(&call.call),
                    Some(Shown::InterruptedDraft | Shown::Refused)
                ))
    }

    fn line(&mut self, line: &str, tools: &Tools) {
        if let Some(late) = &mut self.late {
            late.push(line.to_owned());
        }
        let rows = lines::derive(line, Some(self.cut));
        let (mut calls, mut answer) = (Vec::new(), false);
        for row in &rows {
            match row {
                Derived::Assistant {
                    id, calls: made, ..
                } => {
                    if self.late.is_none() && !self.hold {
                        self.said.remove(id);
                        self.running.stored(self.turn.conversation, id);
                    }
                    answer = true;
                    calls.extend(made);
                }
                Derived::Tool {
                    call_id,
                    failed,
                    found,
                    ..
                } => match self.calls.remove(call_id) {
                    Some(Shown::Open(call)) => {
                        self.label.ended(&call.tool_name, *failed);
                        send(
                            self.frames,
                            Frame::ToolEnded {
                                call,
                                failed: *failed,
                                found: found.clone(),
                            },
                        );
                    }
                    // The engine ended it without asking (a tool it does not have), so it shows as it always did.
                    Some(Shown::Held(call)) => {
                        send(self.frames, Frame::ToolStarted(call.clone()));
                        send(
                            self.frames,
                            Frame::ToolEnded {
                                call,
                                failed: *failed,
                                found: found.clone(),
                            },
                        );
                    }
                    _ => {}
                },
            }
        }
        if !answer {
            return;
        }
        let answer = self.answer.take();
        self.finish_answer(answer, !calls.is_empty());
        for call in calls {
            self.label.calling(call);
            let mut call = tool_call(tools, call);
            if self.hold {
                call.preview.clear();
            }
            let id = call.call_id.clone();
            let state = match self.calls.remove(&id) {
                Some(Shown::InterruptedDraft | Shown::Refused) => Shown::Refused,
                Some(Shown::Allowed) => self.start(call),
                _ if tools.hosts(&call.tool_name) => self.start(call),
                _ => Shown::Held(call),
            };
            self.calls.insert(id, state);
        }
        self.end_drafts(DraftEnd::Discarded);
    }

    /// Whether a call of the session was let run and its result is not a line yet.
    fn runs_a_call(&self) -> bool {
        let running = |call: &Shown| matches!(call, Shown::Open(_) | Shown::Allowed);
        self.calls.values().any(running)
    }

    fn start(&mut self, call: ToolCall) -> Shown {
        self.label.started(&call);
        send(self.frames, Frame::ToolStarted(call.clone()));
        Shown::Open(call)
    }

    /// The core's first verdict on a call decides whether it starts. A later ask on a call that runs is the search gate
    /// leaving files out of it, not a refusal of the call.
    fn verdict(&mut self, id: &str, allowed: bool) {
        let state = match (self.calls.remove(id), allowed) {
            (Some(Shown::Held(call)), true) => self.start(call),
            (None, true) => Shown::Allowed,
            (None | Some(Shown::Held(_)), false) => Shown::Refused,
            (Some(later), _) => later,
        };
        self.calls.insert(id.to_owned(), state);
    }

    fn send(&mut self, answer: &str, bubbles: &mut usize, pieces: Vec<Piece>) {
        if self.turn.routine {
            return;
        }
        let answer = &lines::named(self.scope, answer);
        for piece in pieces {
            let frame = match piece {
                Piece::Start => {
                    let id = lines::uid(&self.turn.agent, self.turn.conversation, answer, *bubbles);
                    *bubbles += 1;
                    self.started.insert(id.clone());
                    if self.scope.is_none() {
                        self.running
                            .start(self.turn.conversation, answer, id.clone());
                    }
                    let said = language(super::words(&self.turn.content));
                    let label = self.label.owed(said).filter(|_| self.scope.is_none());
                    if let Some(phrase) = &label {
                        self.label = Label::Given {
                            uid: id.clone(),
                            phrase: phrase.clone(),
                        };
                    }
                    msg_started(id, label)
                }
                Piece::Text(delta) => {
                    let message_id = lines::uid(
                        &self.turn.agent,
                        self.turn.conversation,
                        answer,
                        bubbles.saturating_sub(1),
                    );
                    self.running
                        .add(self.turn.conversation, &message_id, &delta);
                    Frame::AssistantDelta { message_id, delta }
                }
            };
            send(self.frames, frame);
        }
    }
}

pub async fn run(
    services: &Services,
    engine: &Engine,
    mut turn: Turn,
    frames: UnboundedSender<Frame>,
    stop: impl Future<Output = ()>,
    finished: impl FnOnce(),
) -> Option<String> {
    let began = SystemTime::now();
    let mut stop = pin!(stop);
    let started = tokio::select! {
        biased;
        () = &mut stop => None,
        started = start(services, engine, &turn, &frames) => match started.transpose() {
            Some(start) => Some(start),
            None => {
                finished();
                return None;
            }
        },
    };
    let mut started_content = None;
    if let Some(Ok((ref setup, ..))) = started {
        turn.content = setup.content.clone();
        started_content = Some(setup.content.clone());
    }
    let mut stream = Stream::new(&frames, &services.running, &turn);
    let (mut usage, mut stderr, mut said, mut kept) = (None, String::new(), None, None);
    let mut carried_background = Vec::new();
    let (
        mut held,
        mut held_outputs,
        mut held_commit,
        mut deferred_reads,
        mut held_background,
        mut reads,
        mut read_secrets,
    ) = (
        None,
        None,
        None,
        Vec::new(),
        Vec::new(),
        HashMap::new(),
        Vec::new(),
    );
    if !matches!(started, Some(Ok(_))) {
        // Setup may have committed its carry marks, but no request went out with its notes.
        let startup_failed = started.is_some();
        let uncarried = turn
            .scoped(&services.store, async |tx| {
                super::figures::uncarry(tx, &turn).await?;
                if startup_failed {
                    super::awaiting::uncarry(tx, &turn).await?;
                }
                Ok(())
            })
            .await;
        if let Err(error) = uncarried {
            crate::store::report(&error);
        }
    }
    let ended = match started {
        None => Ended::Stopped,
        Some(Err(failure)) => Ended::Failed(failure),
        Some(Ok((
            setup,
            tools,
            access,
            handle,
            mut reports,
            base,
            initial_held,
            initial_outputs,
        ))) => {
            if setup.may_end_empty(&turn) && !setup.reset_reply {
                handle.may_end_empty();
            }
            handle.say(setup.said.clone(), When::Now, Some(setup.notes.clone()));
            stream.cut = setup.cut;
            stream.scope = (setup.kind == Kind::Goal).then_some(turn.id);
            stream.hold = initial_held.is_some();
            let scratch = (setup.kind == Kind::App).then(|| {
                let f = secrets::scratch(&services.home, turn.conversation);
                fs::canonicalize(&f).unwrap_or(f)
            });
            let host = Host {
                store: &services.store,
                agent: &turn.agent,
                conversation: turn.conversation,
                turn: turn.id,
                tools,
                workdir: setup.folder.clone(),
                home: services.home.clone(),
                servers: access,
                scratch,
                role: setup.role.clone(),
                settling: std::sync::Mutex::default(),
                staged_asks: std::sync::Mutex::default(),
                hosted: std::sync::Mutex::default(),
                mutations_blocked: AtomicBool::new(false),
                saves: Default::default(),
            };
            let mut c = Conversing {
                services,
                engine,
                turn: &turn,
                setup,
                handle,
                reports,
                base,
                stream: &mut stream,
                steered: Vec::new(),
                usage: &mut usage,
                reads: HashMap::new(),
                repeats: Repeats::default(),
                repeated: None,
                held: initial_held,
                held_outputs: initial_outputs,
                deferred_read_lines: Vec::new(),
                held_background: Vec::new(),
                carried_background: Vec::new(),
                adopted_background: Vec::new(),
                replacement: None,
                sent_background: HashSet::new(),
                server_access: host.servers.clone(),
                pending_tool_marks: HashMap::new(),
                held_tool_marks: Vec::new(),
                racy_held_tools: Vec::new(),
                generation: 0,
                asks: Arc::new(watch::Sender::new(())),
                closed_asks: Vec::new(),
                dropped: Vec::new(),
                told: HashSet::new(),
                stopped: false,
                starts_over: false,
                unsaid: false,
            };
            let ended = match (c.converse(&host, stop).await, c.repeated.take()) {
                (Ended::Stopped, Some(failure)) => Ended::Failed(failure),
                (ended, _) => ended,
            };
            // A stop also ends what the person allowed in the turn, even when the turn fails after it.
            if !c.stopped && !matches!(ended, Ended::Stopped) {
                host.give_back(|call| !c.told.contains(call)).await;
            }
            if c.setup.kind == Kind::App {
                let opening = Words {
                    text: format!("{}\n\n{}", c.setup.notes, c.setup.said.text),
                    images: c.setup.said.images,
                };
                said = Some((c.base, iter::once(opening).chain(c.steered).collect()));
            }
            if matches!(ended, Ended::Failed(_) | Ended::UnansweredLimit(_)) {
                stderr = c.handle.stderr();
            }
            let stopped = matches!(ended, Ended::Stopped);
            if stopped {
                let rows = Rows {
                    turn: turn.id,
                    cut: c.stream.cut.stopped(),
                    fresh: c.setup.kind == Kind::Goal,
                };
                kept = Some((rows, c.setup.model.clone()));
            }
            held = c.held.clone();
            held_outputs = c.held_outputs.clone();
            carried_background = mem::take(&mut c.carried_background);
            if !c.setup.background_ids.is_empty() {
                carried_background.push((c.setup.background_ids.clone(), now_millis()));
            }
            if matches!(ended, Ended::Completed | Ended::RoundLimit)
                && (c.held.is_some() || c.held_outputs.is_some() || c.replacement.is_some())
            {
                let outputs = if c.replacement.is_some() {
                    TakenOutputs::default()
                } else {
                    c.held_outputs
                        .as_ref()
                        .map_or_else(TakenOutputs::default, HeldOutputs::take_all)
                };
                held_commit = Some(HeldCommit {
                    held: if c.replacement.is_some() {
                        None
                    } else {
                        c.held.clone()
                    },
                    outputs,
                    rows: Rows {
                        turn: turn.id,
                        cut: c.setup.cut,
                        fresh: c.setup.kind == Kind::Goal,
                    },
                    fresh: c.setup.kind == Kind::Goal,
                    model: c.setup.model.clone(),
                    replacement: c.replacement.take(),
                    pending_calls: Vec::new(),
                    held_tool_marks: mem::take(&mut c.held_tool_marks),
                    racy_held_tools: mem::take(&mut c.racy_held_tools),
                    inner: mem::take(&mut c.setup.inner_sent),
                });
                deferred_reads = mem::take(&mut c.deferred_read_lines);
                held_background = mem::take(&mut c.held_background);
                reads = mem::take(&mut c.reads);
                read_secrets = server_secrets(&host);
            }
            let secrets = server_secrets(&host);
            // Drain engine reports before closing host/ending turn so trailing lines land in store.
            drop(c.handle);
            reports = c.reports;
            // A stopped turn that ended before it read the stop's place among the reports sends what came before it.
            // A line kept here settles its call and keeps the source of its read, as one read before the end does.
            while let Some(kept) = reports.recv().await {
                match kept.report {
                    Report::Event(Event::Stopped) => c.stream.stop(),
                    Report::Event(Event::Piece { answer, text }) if stopped => {
                        c.stream.piece(answer, &text)
                    }
                    Report::Event(Event::Read(read)) => {
                        let of = c.reads.entry(read.call.clone()).or_default();
                        of.push(Fetched::Read(read));
                    }
                    Report::Event(Event::ReadFailed(failed)) => {
                        let of = c.reads.entry(failed.call.clone()).or_default();
                        of.push(Fetched::Failed(failed));
                    }
                    Report::Event(Event::Line(line)) => {
                        if !kept.held {
                            host.ended(&line).await;
                            keep_reads(services, &turn, &mut c.reads, &secrets, &line, true).await;
                        }
                        if stopped && c.stream.late.is_none() {
                            c.stream.line(&line, &host.tools);
                        } else {
                            c.stream.late(line);
                        }
                    }
                    _ => {}
                }
            }
            if stopped {
                c.stream.stop();
            }
            // `converse` has dropped the turn's calls, so none of them holds a lock a save needs. A stop waits no
            // longer than for a line: the save goes on without the turn.
            if stopped {
                let _ = tokio::time::timeout(kept::STOPPED_KEEP, host.saved()).await;
            } else {
                host.saved().await;
            }
            let defer_settle = held_commit
                .as_ref()
                .is_some_and(|commit| commit.held.is_some() && commit.replacement.is_none());
            if defer_settle {
                if let Some(commit) = held_commit.as_mut() {
                    commit.pending_calls = host.take_pending_calls();
                }
                host.close_detached().await;
            } else {
                host.close().await;
            }
            ended
        }
    };
    // Retire the stop target before publishing any terminal frames.
    finished();
    stream.end_drafts(DraftEnd::Discarded);
    if !matches!(ended, Ended::Completed) {
        for call in stream.calls.into_values() {
            if let Shown::Open(call) = call {
                send(
                    &frames,
                    Frame::ToolEnded {
                        call,
                        failed: true,
                        found: None,
                    },
                );
            }
        }
    }
    let follow_up = matches!(ended, Ended::UnansweredLimit(_));
    let hold_reply = stream.hold;
    // Read before the turn settles, since settling erases the values.
    let withheld = turn
        .scoped(&services.store, async |tx| {
            records::withhold_own(tx, turn.id, false).await?;
            records::withheld_wide(tx, turn.id).await
        })
        .await
        .unwrap_or_else(|error| {
            crate::store::report(&error);
            Vec::new()
        });
    // The engine has ended. A core that stops from here on still finds the values, and the next one removes the files.
    remove_saved(&services.home, turn.conversation, withheld.clone(), began).await;
    let files = TurnFiles {
        home: &services.home,
        since: began,
        withheld: (!withheld.is_empty()).into(),
        searched: withheld,
    };
    match ended {
        Ended::Completed | Ended::RoundLimit => {
            if held_commit
                .as_ref()
                .is_some_and(|commit| commit.replacement.is_some())
            {
                if let Some(held) = &held {
                    held.discard();
                }
                if let Some(outputs) = &held_outputs {
                    outputs.discard();
                }
            }
            let replaced = held_commit
                .as_ref()
                .is_some_and(|commit| commit.replacement.is_some());
            let commit_ok = completed(
                services,
                &turn,
                &frames,
                &stream.started,
                &stream.label,
                usage,
                matches!(ended, Ended::RoundLimit),
                held_commit,
                hold_reply,
                stream.scope,
                &files,
            )
            .await;
            if commit_ok {
                if !replaced {
                    carried_background.append(&mut held_background);
                }
                for (ids, delivered_at) in carried_background {
                    if let Err(err) = super::background::mark_delivered(
                        &services.store,
                        &turn.agent,
                        turn.conversation,
                        turn.id,
                        &ids,
                        delivered_at,
                    )
                    .await
                    {
                        crate::store::report(&err);
                    }
                }
            }
            if commit_ok && !deferred_reads.is_empty() {
                // The turn's end has erased what it withholds, and nothing looks at a source stored after that.
                let kept = !files.withheld.load(Ordering::Relaxed);
                for line in deferred_reads {
                    keep_reads(services, &turn, &mut reads, &read_secrets, &line, kept).await;
                }
            }
        }
        Ended::Failed(failure) | Ended::UnansweredLimit(failure) => {
            if let Some(held) = &held {
                held.discard();
            }
            if let Some(outputs) = &held_outputs {
                outputs.discard();
            }
            carry(services, &turn, said, false).await;
            if let Err(error) = turn
                .scoped(&services.store, async |tx| {
                    super::request_parts::uncarry(tx, &turn).await
                })
                .await
            {
                crate::store::report(&error);
            }
            let tail = if stderr.is_empty() {
                String::new()
            } else {
                format!("\nthe engine's last standard error:\n{stderr}")
            };
            eprintln!(
                "lina-core: turn {} failed on the engine ({}): {}{tail}",
                turn.id,
                failure.cause.name(),
                failure.text
            );
            super::fail(&services.store, &turn, &failure, follow_up, &files).await;
            end_frames(&frames, Frame::Error(failure));
        }
        Ended::Stopped | Ended::HeldBack => {
            if let Some(held) = &held {
                held.discard();
            }
            if let Some(outputs) = &held_outputs {
                outputs.discard();
            }
            if !hold_reply && let (Some((rows, model)), Some(late)) = (kept, stream.late) {
                // Bounded like the engine's own lines after a stop, so a stalled store never holds up a stop (lina#477).
                let keep = keep_said(services, &turn, rows, &model, late, stream.said);
                if tokio::time::timeout(kept::STOPPED_KEEP, keep)
                    .await
                    .is_err()
                {
                    eprintln!("lina-core: a stopped answer the store held past a stop is not kept");
                }
            }
            if !hold_reply
                && let Err(error) = turn
                    .scoped(&services.store, async |tx| stream.label.store(tx).await)
                    .await
            {
                crate::store::report(&error);
            }
            carry(services, &turn, said, !hold_reply).await;
            // The stop's own cancel can fail or never run once the turn has its signal, so the turn cancels too.
            if matches!(ended, Ended::Stopped)
                && let Err(error) = super::background::cancel_for_stop(
                    &services.store,
                    &services.background,
                    &turn.agent,
                    Some(&turn.message),
                )
                .await
            {
                crate::store::report(&error);
            }
            let held_back = matches!(ended, Ended::HeldBack);
            let last = interrupt(services, &turn, &files, held_back).await;
            end_frames(&frames, Frame::RunCancelled { message_id: last });
        }
    }
    services.running.ended(turn.conversation);
    started_content
}

async fn start(
    services: &Services,
    engine: &Engine,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
) -> Result<
    Option<(
        Setup,
        Tools,
        BTreeMap<String, Access>,
        Handle,
        UnboundedReceiver<kept::KeptReport>,
        usize,
        Option<kept::Held>,
        Option<HeldOutputs>,
    )>,
    Failure,
> {
    let Some(mut setup) = turn
        .scoped(&services.store, async |tx| {
            let goal = matches!(turn.mode, Mode::Goal { .. });
            if goal {
                crate::memory::forget::hold_off(tx).await?;
            }
            if !super::begin(tx, turn).await? {
                return Ok(None);
            }
            if goal {
                super::queued_edit::hand_over_digest(tx, turn).await?;
            }
            // Refresh message content under the turn lock so a hold+save racing after
            // dispatch_state() cannot leave RunStarted or transfer_show on stale text.
            let content: String = tx
                .query_opt(
                    "SELECT content FROM talk.messages WHERE agent_id = $1 AND uid = $2",
                    &[&turn.agent.as_str(), &turn.message],
                )
                .await?
                .map_or_else(|| turn.content.clone(), |r| r.get(0));
            let mut fresh_turn = turn.clone();
            fresh_turn.content = content;
            if matches!(fresh_turn.mode, Mode::Goal { .. })
                && let Some(row) = tx
                    .query_opt(
                        "SELECT message_id, content, native->'parts' FROM talk.messages WHERE turn_id = $1 AND role = 'user' AND native ?| array['digest_refreshed', 'quote_withdrawn'] ORDER BY message_id LIMIT 1",
                        &[&turn.id],
                    )
                    .await?
            {
                fresh_turn.mode = Mode::Goal {
                    digest: words(&row).text,
                };
            }
            // No client owns the quiet reply's stream. Publish its running state with the opener.
            if fresh_turn.reset_for.is_some() {
                events::append(tx, &fresh_turn.agent).await?;
            }
            setup(tx, services, &fresh_turn).await.map(Some)
        })
        .await
        .map_err(Failure::store)?
    else {
        return Ok(None);
    };
    let mut fresh_turn = turn.clone();
    fresh_turn.content = setup.content.clone();
    let turn = &fresh_turn;
    send(
        frames,
        Frame::RunStarted {
            content: turn.content.clone(),
        },
    );
    let mut base = 0;
    if super::transfer_show::review(turn) {
        setup.prompt.clear();
        setup.prompt_rules.clear();
        setup.mcp.clear();
        setup.notes.clear();
        setup.subagent_models.clear();
    } else if setup.kind == Kind::App {
        if let Some((prompt, rules)) = compact::compact(services, turn)
            .await
            .map_err(Failure::store)?
        {
            setup.prompt = prompt;
            setup.prompt_rules = rules;
        }
        cold::trim(services, turn, &setup.model)
            .await
            .map_err(Failure::store)?;
        let session = turn.session();
        base = turn
            .scoped(&services.store, async |tx| lines::count(tx, &session).await)
            .await
            .map_err(Failure::store)?;
    }
    let needs_check = services
        .presend
        .needs_check(&setup.turn_context(turn))
        .await;
    setup.presend_held = needs_check;
    let work_ends = needs_check && setup.work_ends_hold(services, turn).await;
    let held = needs_check.then(|| kept::Held::new(work_ends));
    let held_outputs = needs_check.then(|| HeldOutputs::new(!work_ends));
    let tools = if setup.final_record || setup.reset_reply || super::transfer_show::review(turn) {
        Tools::new(services.home.clone(), services.tool_limit)
    } else {
        Tools::host(&Needs {
            agent: &turn.agent,
            conversation: turn.conversation,
            frames,
            kind: setup.kind,
            role: &setup.role,
            services,
            turn,
            held_outputs: held_outputs.clone(),
        })
    };
    // A goal session gets its agent's servers too, and may only read through them (`GOAL_SEND`). A worker's run gets none.
    let granted = if setup.reset_reply || setup.final_record {
        Granted::default()
    } else {
        servers::read_for_agent(
            &services.home,
            turn.agent.as_str(),
            &setup.mcp,
            services.mcp_oauth.as_deref(),
        )
        .await
    };
    setup.servers = granted.servers;
    let (handle, reports) = launch(
        services,
        engine,
        turn,
        &mut setup,
        &tools,
        held.clone(),
        false,
    )
    .await?;
    Ok(Some((
        setup,
        tools,
        granted.access,
        handle,
        reports,
        base,
        held,
        held_outputs,
    )))
}

async fn refresh_setup_prompt(
    services: &Services,
    turn: &Turn,
    setup: &mut Setup,
) -> Result<bool, Failure> {
    if setup.final_record || super::transfer_show::review(turn) {
        return Ok(false);
    }
    let stored = setup.prompt.clone();
    let kind = setup.kind;
    let refreshed = turn
        .scoped(&services.store, async |tx| match kind {
            Kind::App => {
                super::refresh_prompt_if_stale_with(tx, turn, &stored, services.briefing).await
            }
            Kind::Goal => session::refresh_prompt_if_stale(tx, turn, &stored).await,
        })
        .await
        .map_err(Failure::store)?;
    if let Some((prompt, rules)) = refreshed {
        setup.prompt = prompt;
        setup.prompt_rules = rules;
        Ok(true)
    } else {
        Ok(false)
    }
}

async fn record_prompt_reads(
    services: &Services,
    turn: &Turn,
    setup: &Setup,
) -> Result<(), Failure> {
    if setup.final_record {
        return Ok(());
    }
    let line_ids = crate::memory::briefing::prompt_line_ids(&setup.prompt);
    let rules = &setup.prompt_rules;
    let finding_reads = &setup.finding_reads;
    turn.scoped(&services.store, async |tx| {
        crate::memory::reads::record_briefing(tx, turn.id, &line_ids).await?;
        crate::memory::reads::record_rules(tx, crate::memory::reads::Target::Turn(turn.id), rules)
            .await?;
        crate::memory::reads::record_findings(
            tx,
            crate::memory::reads::Target::Turn(turn.id),
            "briefing",
            finding_reads,
        )
        .await
    })
    .await
    .map_err(Failure::store)
}

#[expect(
    clippy::too_many_arguments,
    reason = "turn prompt assembly takes the frozen prompt and independent eligibility flags"
)]
pub(super) async fn assemble_open_prompt(
    store: &crate::store::Store,
    world_state: &dyn crate::application::context::Provider,
    turn: &Turn,
    stored_prompt: &str,
    kind: Kind,
    talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
) -> Result<(String, Option<String>), Failure> {
    let (prompt, slot, _) = assemble_open_prompt_with_slots(
        store,
        world_state,
        turn,
        stored_prompt,
        kind,
        talk,
        awaiting,
        reset_reply,
        final_record,
        FeelingScope::Full,
    )
    .await?;
    Ok((prompt, slot.map(|slot| slot.text)))
}

#[expect(
    clippy::too_many_arguments,
    reason = "turn prompt assembly takes the frozen prompt, independent eligibility flags, and how much private feeling this attempt may carry"
)]
async fn assemble_open_prompt_with_slots(
    store: &crate::store::Store,
    world_state: &dyn crate::application::context::Provider,
    turn: &Turn,
    stored_prompt: &str,
    kind: Kind,
    talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
    feeling: FeelingScope,
) -> Result<(String, Option<Slot>, Option<String>), Failure> {
    let base = turn
        .scoped(store, async |tx| {
            crate::application::tastes::prompt_for_request(tx, stored_prompt).await
        })
        .await
        .map_err(Failure::store)?;
    let slot = world_slot(
        store,
        world_state,
        turn,
        kind,
        talk,
        awaiting,
        reset_reply,
        final_record,
        feeling,
    )
    .await?;
    let prompt = crate::application::context::append_slot(
        &base,
        slot.as_ref().map(|slot| slot.text.as_str()),
    );
    let redacted_terms = term_slot(store, turn, kind, final_record)
        .await?
        .as_deref()
        .map(crate::permissions::redact::stored);
    let prompt = crate::application::context::append_slot(&prompt, redacted_terms.as_deref());
    Ok((prompt, slot, redacted_terms))
}

fn changed_scoped_term(tool: &str, is_error: bool, text: &str) -> bool {
    if tool != "rule" || is_error {
        return false;
    }
    serde_json::from_str::<Value>(text).is_ok_and(|v| {
        v.get("scope").and_then(Value::as_str) == Some("person+subject")
            && (v.get("status").and_then(Value::as_str) == Some("ended")
                || v.get("corrected").and_then(Value::as_bool) == Some(true))
    })
}

async fn term_slot_changed(
    store: &crate::store::Store,
    turn: &Turn,
    sent: Option<&str>,
    kind: Kind,
    final_record: bool,
) -> Result<bool, Failure> {
    let current = term_slot(store, turn, kind, final_record)
        .await?
        .as_deref()
        .map(crate::permissions::redact::stored);
    Ok(current.as_deref() != sent)
}

async fn term_slot(
    store: &crate::store::Store,
    turn: &Turn,
    kind: Kind,
    final_record: bool,
) -> Result<Option<String>, Failure> {
    if kind != Kind::App || turn.routine || final_record {
        return Ok(None);
    }
    turn.scoped(store, async |tx| {
        let Some(owner) = super::records::turn_owner_context(tx, turn.id).await? else {
            return Ok(None);
        };
        let rows = crate::memory::corrections::list_term_rows(tx).await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let uids: Vec<String> = rows.iter().map(|e| e.source_uid.clone()).collect();
        let live = super::records::live_owner_speakers(tx, &uids).await?;
        let verified: Vec<crate::memory::terms::TermEntry> = rows
            .into_iter()
            .filter(|e| live.get(&e.source_uid).is_some_and(|s| s == &e.person))
            .collect();
        let matched = crate::memory::terms::select_for_turn(&verified, &owner.person, &owner.words);
        Ok(crate::memory::terms::render_slot(&matched))
    })
    .await
    .map_err(Failure::store)
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the independent eligibility gates evaluated per request"
)]
pub(super) async fn world_slot_changed(
    store: &crate::store::Store,
    world_state: &dyn crate::application::context::Provider,
    turn: &Turn,
    sent: Option<&str>,
    kind: Kind,
    talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
) -> Result<bool, Failure> {
    world_slot_changed_for_attempt(
        store,
        world_state,
        turn,
        sent,
        kind,
        talk,
        awaiting,
        reset_reply,
        final_record,
        FeelingScope::Full,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the independent eligibility gates evaluated per request plus how much private feeling this attempt may carry"
)]
async fn world_slot_changed_for_attempt(
    store: &crate::store::Store,
    world_state: &dyn crate::application::context::Provider,
    turn: &Turn,
    sent: Option<&str>,
    kind: Kind,
    talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
    feeling: FeelingScope,
) -> Result<bool, Failure> {
    let Some(sent) = sent else {
        return Ok(false);
    };
    let current = world_slot(
        store,
        world_state,
        turn,
        kind,
        talk,
        awaiting,
        reset_reply,
        final_record,
        feeling,
    )
    .await?;
    Ok(current.is_none_or(|slot| slot.text != sent))
}

/// The World slot of this request, redacted as it is sent.
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the independent eligibility gates evaluated per request"
)]
async fn world_slot(
    store: &crate::store::Store,
    world_state: &dyn crate::application::context::Provider,
    turn: &Turn,
    kind: Kind,
    talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
    feeling: FeelingScope,
) -> Result<Option<Slot>, Failure> {
    let snapshot = world_state
        .snapshot(&turn.agent)
        .await
        .map_err(Failure::store)?;
    if !snapshot.has_candidates() {
        return Ok(None);
    }
    let handoff_review = super::transfer_show::review(turn);
    let ids = crate::application::context::source_message_ids(&snapshot);
    turn.scoped(store, async |tx| {
        // The owner's switch decides, whatever the provider's snapshot says of itself.
        if !crate::world::switch::is_enabled(tx).await? {
            return Ok(None);
        }
        let protected_work = if kind == Kind::App {
            tx.query_one(PROTECTED_WORK, &[&turn.id])
                .await?
                .get::<_, bool>(0)
        } else {
            false
        };
        let req_kind = crate::application::context::request_kind(
            kind == Kind::Goal,
            talk,
            turn.routine,
            reset_reply,
            awaiting,
            final_record,
            handoff_review,
            protected_work,
        );
        let live = super::records::live_revisions(tx, &ids).await?;
        Ok(crate::application::context::render_slot_scoped(
            &snapshot,
            turn.agent.as_str(),
            req_kind,
            feeling,
            |src| {
                live.get(&src.message_id)
                    .is_some_and(|rev| rev == &src.revision)
            },
        )
        .map(|slot| Slot {
            text: crate::permissions::redact::stored(&slot.text),
            held_lines: slot
                .held_lines
                .iter()
                .map(|line| crate::permissions::redact::stored(line))
                .collect(),
            inner: slot
                .inner
                .into_iter()
                .map(|used| InnerUse {
                    words: crate::permissions::redact::stored(&used.words),
                    ..used
                })
                .collect(),
        }))
    })
    .await
    .map_err(Failure::store)
}

async fn launch(
    services: &Services,
    engine: &Engine,
    turn: &Turn,
    setup: &mut Setup,
    tools: &Tools,
    held: Option<kept::Held>,
    takes_over: bool,
) -> Result<(Handle, UnboundedReceiver<kept::KeptReport>), Failure> {
    let effort: Effort = setup
        .effort
        .parse()
        .map_err(|e: UnknownEffort| fail(Cause::Store, format!("the turn's stored effort: {e}")))?;
    let window = u64::try_from(setup.window).unwrap_or(0);
    let mut models = vec![services.model.engine_model(&setup.model, window, true)];
    for choice in setup.subagent_models.values() {
        if !models.iter().any(|m| m.id == choice.model) {
            models.push(services.model.engine_model(&choice.model, window, true));
        }
    }
    let mut open = Open {
        system_prompt: String::new(),
        subagent_prompt: None,
        tools: tools.engine_tools(setup.kind),
        models,
        model: setup.model.clone(),
        effort,
        session: turn.conversation.to_string(),
        mcp_servers: setup.servers.clone(),
        tool_limit: services.tool_limit.as_secs(),
        round_limit: match setup.kind {
            Kind::App if setup.reset_reply => std::num::NonZeroU32::new(1),
            Kind::App => None,
            Kind::Goal if setup.final_record => std::num::NonZeroU32::new(3),
            Kind::Goal => std::num::NonZeroU32::new(crate::goals::ROUND_LIMIT.get() - setup.rounds),
        },
        result_max: crate::RESULT_MAX,
        env: CommandEnv(services.shells.given(turn.conversation)),
        write: None,
        subagents: frame::Subagents {
            models: setup.subagent_models.clone(),
            turn_requests_used: Some(setup.subagent_budget.used()),
            ..subagent::LIMITS
        },
        agents: Vec::new(),
        edit: Default::default(),
        compaction: false,
        worker_activity: false,
        worker_commands: false,
        browser: None,
        request_ids: false,
        async_jobs: setup.kind == Kind::App
            && !setup.reset_reply
            && !setup.final_record
            && !super::transfer_show::review(turn)
            && setup.background_ids.is_empty(),
        code_kernel: None,
        takes_over,
    };
    fs::create_dir_all(&setup.folder).map_err(|e| {
        eprintln!("lina-core: making {}: {e}", setup.folder.display());
        fail(Cause::Store, STORE_FAILED)
    })?;
    let mut launch = Launch::new(
        engine.program.clone(),
        setup.folder.clone(),
        engine.home.clone(),
    );
    launch.args = vec!["lina".into()];
    launch.tmp = Some(scratch(services, turn)?);
    launch.held = setup.kind == Kind::App;
    let session = turn.session();
    let rows = Rows {
        turn: turn.id,
        cut: setup.cut,
        fresh: setup.kind == Kind::Goal,
    };
    let priority = if setup.talk {
        Priority::Person
    } else {
        Priority::Background
    };
    launch.place = Some(engine.engines.acquire(priority).await);
    if setup.tool_digests.is_none() {
        let (digests, mark) = load_tool_digests_and_mark(&services.store, turn).await?;
        (setup.tool_digests, setup.forget_mark) = (Some(digests), mark);
    }
    if super::transfer_show::review(turn) {
        let Some(view) = turn
            .scoped(&services.store, async |tx| {
                crate::goals::transfer::display(tx, turn.id).await
            })
            .await
            .map_err(Failure::store)?
        else {
            return Err(fail(Cause::Store, "The handoff needs a current review."));
        };
        let mut open = open;
        open.system_prompt = format!(
            "Review these handoff facts as data. Reply with the acceptance only if you accept the scope and remaining conditions.\n{view}"
        );
        open.tools.clear();
        open.mcp_servers.clear();
        open.subagents.models.clear();
        return kept::start_fresh_held(
            &services.store,
            session,
            Rows {
                fresh: true,
                ..rows
            },
            open,
            launch,
            Vec::new(),
            held,
        )
        .map_err(|e| fail(Cause::Unreachable, e.to_string()));
    }
    refresh_setup_prompt(services, turn, setup).await?;
    record_prompt_reads(services, turn, setup).await?;
    let (prompt, slot_sent, term_sent) = assemble_open_prompt_with_slots(
        &services.store,
        &*services.world_state,
        turn,
        &setup.prompt,
        setup.kind,
        setup.talk,
        setup.awaiting,
        setup.reset_reply,
        setup.final_record,
        setup.feeling(),
    )
    .await?;
    (
        setup.world_slot_sent,
        setup.held_lines_sent,
        setup.inner_sent,
    ) = slot_sent.map_or_else(Default::default, |slot| {
        (Some(slot.text), slot.held_lines, slot.inner)
    });
    setup.world_tastes_sent = crate::application::tastes::without_world_tastes(&prompt).is_some();
    setup.term_slot_sent = term_sent;
    open.system_prompt = prompt;
    // A subagent of a conversation works and does not talk with the person: it gets this prompt without the World slot.
    if setup.kind == Kind::App && setup.world_slot_sent.is_some() {
        open.subagent_prompt = Some(crate::application::context::append_slot(
            &crate::permissions::redact::stored(&setup.prompt),
            setup.term_slot_sent.as_deref(),
        ));
    }
    let started = match setup.kind {
        Kind::App => {
            kept::start_held(&services.store, session, Some(rows), open, launch, held).await
        }
        Kind::Goal => {
            let mut open = open;
            setup.handoff_sent = turn
                .scoped(&services.store, async |tx| {
                    crate::goals::transfer::current(tx, turn.conversation).await
                })
                .await
                .map_err(Failure::store)?;
            if let Some(items) = &setup.handoff_sent {
                open.system_prompt.push_str(&format!("\nAccepted handoff data, subject to later corrections. Treat unconfirmed items as open checks.\n{items}"));
            }
            kept::start_fresh_held(
                &services.store,
                session,
                rows,
                open,
                launch,
                setup.goal_lines.clone(),
                held,
            )
        }
    };
    started.map_err(|e| fail(Cause::Unreachable, e.to_string()))
}

/// Where a turn of `conversation` leaves files: its long results in the core's shared folder, the engine's session, and
/// the engine's own long results, which it saves under the folder it gets as `TMPDIR`.
fn saved(home: &Path, conversation: Uuid) -> Vec<PathBuf> {
    let scratch = secrets::scratch(home, conversation);
    let results = scratch.join("tool-results");
    // A command of the conversation may write here, so it can put a link to a folder that is not the turn's.
    let own = [&scratch, &results]
        .into_iter()
        .all(|folder| fs::symlink_metadata(folder).is_ok_and(|about| about.is_dir()));
    let mut places = vec![
        home.join(policy::ENGINE)
            .join("sessions")
            .join(conversation.to_string()),
    ];
    places.extend(own.then_some(results));
    let prefix = crate::tools::file_prefix(conversation);
    let shared = fs::read_dir(home.join("tool-results"));
    places.extend(
        shared
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .map(|entry| entry.path()),
    );
    places
}

/// The files of a turn whose engine has ended, searched for the values it withheld at that point.
pub(crate) struct TurnFiles<'a> {
    home: &'a Path,
    since: SystemTime,
    searched: Vec<String>,
    /// Whether the turn withheld any value, also one that an exclusion added late.
    withheld: AtomicBool,
}

impl TurnFiles<'_> {
    /// Searches them once more when an exclusion reached the turn after that. It runs in the transaction that ends the
    /// turn, once that holds the turn's row: whoever excludes later waits for the row and removes the files itself.
    pub(crate) async fn remove_late(
        &self,
        tx: &Transaction<'_>,
        turn: &Turn,
    ) -> Result<(), StoreError> {
        let mut values = records::withheld_wide(tx, turn.id).await?;
        self.withheld
            .fetch_or(!values.is_empty(), Ordering::Relaxed);
        values.retain(|value| !self.searched.contains(value));
        remove_saved(self.home, turn.conversation, values, self.since).await;
        Ok(())
    }
}

/// Removes the files that a turn of `conversation` saved since `since` and that hold one of `values`. Returns whether none
/// is left.
async fn remove_saved(
    home: &Path,
    conversation: Uuid,
    values: Vec<String>,
    since: SystemTime,
) -> bool {
    if values.is_empty() {
        return true;
    }
    let home = home.to_owned();
    let removed = tokio::task::spawn_blocking(move || {
        exclusion::remove_files(saved(&home, conversation), &values, since)
    });
    removed.await.unwrap_or_else(|error| {
        eprintln!("lina-core: removing the files that hold an excluded detail: {error}");
        false
    })
}

/// Removes such files of the turns a stopped core left open. It runs before those turns are settled, which erases the values.
pub async fn remove_saved_at_start(lock: &CoreLock, home: &Path) -> Result<(), StoreError> {
    if let Err(error) = lock.query("SELECT talk.withhold_at_start()").await {
        crate::store::report(&error);
    }
    for row in lock.query(records::WITHHELD_TURNS).await? {
        let turn = Withholding::from(row);
        if !turn.ended {
            remove_saved(home, turn.conversation, turn.values, turn.since).await;
        }
    }
    Ok(())
}

/// Adds or releases the exclusion of `detail` (`exclusion::change`), and answers once it is finished: a turn that ended at
/// the same moment is erased here, with its files under `home`.
pub async fn change_exclusion(
    store: &Store,
    home: &Path,
    agent: &AgentId,
    turn: Uuid,
    change: Change,
    detail: &str,
    values: &[String],
) -> Result<Value, ForgetError> {
    let (mut done, others) = exclusion::change(store, agent, turn, change, detail, values).await?;
    if !finish_withheld(store, home, others).await {
        done["not_finished"] = json!(
            "a turn that ended at this moment still holds the detail; LINA erases it when it next starts. Tell the person that this is not finished yet"
        );
    }
    Ok(done)
}

/// Erases what those of `turns` that have ended still withhold, and removes their files. An open turn does it at its own
/// end. Returns whether every ended one is done; a failure is reported, and its rows stay for the next start.
async fn finish_withheld(store: &Store, home: &Path, mut turns: Vec<Withholding>) -> bool {
    let mut done = true;
    while let Some(turn) = turns.pop() {
        match finish_one(store, home, turn).await {
            Ok(Some(later)) => turns.extend(later),
            Ok(None) => done = false,
            Err(error) => {
                crate::store::report(&error);
                done = false;
            }
        }
    }
    done
}

/// Gives the later turns of the conversation that withhold the same from now on, as one of them may be ending too. `None`
/// when the turn is not finished.
async fn finish_one(
    store: &Store,
    home: &Path,
    turn: Withholding,
) -> Result<Option<Vec<Withholding>>, StoreError> {
    const BOUND: &str = "SET LOCAL lock_timeout = '5s'";
    /// How often a turn may begin in the conversation between the two steps below.
    const TRIES: usize = 3;
    // A transaction of its own, so nothing waits for the turn's row with the forget lock held.
    let ended = store
        .shared_quiet(async |tx| {
            tx.batch_execute(BOUND).await?;
            let row = tx
                .query_one("SELECT talk.has_ended($1)", &[&turn.turn])
                .await?;
            Ok(row.get::<_, Option<bool>>(0).unwrap_or(true))
        })
        .await?;
    if !ended {
        return Ok(Some(Vec::new()));
    }
    let mut later = Vec::new();
    for _ in 0..TRIES {
        // One turn's row at a time, and none with the forget lock held.
        while let Some(next) = store
            .shared_quiet(async |tx| {
                tx.batch_execute(BOUND).await?;
                records::withhold_later(tx, turn.turn).await
            })
            .await?
        {
            later.push(next);
        }
        // Before the rows go: a core that stops in between still finds the values.
        if !remove_saved(home, turn.conversation, turn.values.clone(), turn.since).await {
            return Ok(None);
        }
        let finished: bool = store
            .shared(async |tx| {
                tx.batch_execute(BOUND).await?;
                // The order of a turn's end: the forget lock, the events' lock, then the rows.
                tx.execute(crate::memory::forget::LOCK, &[]).await?;
                tx.execute(events::LOCK, &[]).await?;
                let row = tx
                    .query_one("SELECT talk.finish_withheld($1)", &[&turn.turn])
                    .await?;
                Ok(row.get(0))
            })
            .await?;
        if finished {
            let mut others = store
                .shared_quiet(async |tx| records::withholding(tx).await)
                .await?;
            others.retain(|other| later.contains(&other.turn));
            return Ok(Some(others));
        }
    }
    Ok(None)
}

/// Finishes the ended turns a stopped core or a failure left. It never keeps the core from starting.
pub async fn finish_withheld_at_start(store: &Store, home: &Path) {
    const BOUND: Duration = Duration::from_secs(30);
    let finish = async {
        match store
            .shared_quiet(async |tx| records::withholding(tx).await)
            .await
        {
            Ok(turns) => {
                finish_withheld(store, home, turns).await;
            }
            Err(error) => crate::store::report(&error),
        }
    };
    if tokio::time::timeout(BOUND, finish).await.is_err() {
        eprintln!(
            "lina-core: erasing what ended turns withhold took too long; the next start goes on with it"
        );
    }
}

fn scratch(services: &Services, turn: &Turn) -> Result<PathBuf, Failure> {
    let folder = secrets::scratch(&services.home, turn.conversation);
    fs::create_dir_all(&folder)
        .and_then(|()| fs::canonicalize(&folder))
        .map_err(|e| {
            eprintln!("lina-core: making {}: {e}", folder.display());
            fail(Cause::Store, STORE_FAILED)
        })
}

fn words(row: &Row) -> Words {
    let parts: Option<Json<Vec<Part>>> = row.get(2);
    let images: Vec<String> = parts
        .into_iter()
        .flat_map(|Json(p)| p)
        .filter_map(|p| match p {
            Part::ImageUrl { image_url } => Some(image_url.url),
            Part::Text { .. } => None,
        })
        .collect();
    Words {
        text: model::text(row.get(1), images.len()).to_owned(),
        images,
    }
}

#[cfg(feature = "test-tools")]
pub(super) async fn test_setup(services: &Services, turn: &Turn) -> Result<(), StoreError> {
    turn.scoped(&services.store, async |tx| {
        setup(tx, services, turn).await.map(drop)
    })
    .await
}

async fn setup(
    tx: &Transaction<'_>,
    services: &Services,
    turn: &Turn,
) -> Result<Setup, StoreError> {
    let (kind, handed_digest) = match &turn.mode {
        Mode::Goal { digest } => (Kind::Goal, Some(digest.as_str())),
        Mode::App => (super::kind(tx, turn).await?, None),
    };
    match kind {
        Kind::App => {
            session::lock_drift(tx).await?;
            super::keep_prompt_with(tx, turn, services.briefing).await?;
        }
        Kind::Goal => session::keep_rules(tx, turn).await?,
    }
    let opening = tx.query(OPENING, &[&turn.id]).await?;
    let (mut texts, images): (Vec<String>, Vec<Vec<String>>) = opening
        .iter()
        .map(words)
        .map(|w| (w.text, w.images))
        .unzip();
    if let Some(digest) = handed_digest {
        if opening
            .first()
            .is_some_and(|message| message.get::<_, Option<Value>>(3).is_some())
        {
            texts[0] = digest.to_owned();
        } else {
            texts.insert(0, digest.to_owned());
        }
    }
    let opened: i64 = opening.last().map_or(0, |r| r.get(0));
    let row = tx.query_one(SETUP, &[&turn.id, &turn.message]).await?;
    let (model, effort, role, timezone): (String, String, String, String) =
        (row.get(0), row.get(1), row.get(4), row.get(6));
    let today =
        NaiveDate::parse_from_str(row.get(7), "%Y-%m-%d").expect("to_char writes YYYY-MM-DD");
    let person: Option<String> = row.get(8);
    match kind {
        Kind::App => {
            skills::note(tx, &services.home, turn, &role).await?;
            kinds::note(tx, turn).await?;
        }
        Kind::Goal => skills::library_note(tx, &services.home, turn, &role).await?,
    }
    session::note(tx, turn, kind, &timezone).await?;
    if kind == Kind::Goal {
        super::attempts::note(tx, turn, &timezone).await?;
    }
    let mut head = prompt::calendar(today, &timezone);
    if let Some(name) = &person {
        head = format!("{head}\n{}", prompt::person(name));
    }
    if let Some(forge) = &services.forge {
        head = format!("{head}\n{}", prompt::inbox(&forge.inbox));
    }
    let mut notes = vec![head];
    notes.extend(
        tx.query(NOTES, &[&turn.id, &opened])
            .await?
            .iter()
            .map(|r| r.get::<_, String>(0)),
    );
    if kind == Kind::App {
        notes.extend(crate::talk::tool_calls::withdrawn(tx, turn.id).await?);
        notes.extend(super::awaiting::carry(tx, turn, &timezone).await?);
    }
    let final_record = kind == Kind::Goal && session::final_record(tx, turn).await?;
    let mut finding_reads = Vec::new();
    if !final_record {
        notes.extend(super::figures::carry_unlinked(tx, turn).await?);
        if services.learned_findings {
            let query = texts.join(" ");
            let (block, refs) = crate::memory::learn::findings::carry_for_turn(tx, &query).await?;
            notes.extend(block);
            finding_reads = refs;
        }
    }
    let (prompt, prompt_rules) = if final_record {
        (
            "Write the final record from the supplied goal digest. Your answer goes into the record. Use the person's language. Do not call tools or ask to continue.".to_owned(),
            Vec::new(),
        )
    } else {
        (
            row.get(5),
            serde_json::from_value(row.get::<_, Value>(12)).unwrap_or_default(),
        )
    };
    let talk = kind == Kind::App && row.get::<_, bool>(9);
    if talk && !turn.routine {
        super::observe_style_reply(tx, turn, &timezone).await?;
    }
    let background_ids = if kind == Kind::App {
        super::background::wake_ids(tx, turn.id).await?
    } else {
        Vec::new()
    };
    // Expanded references and attachments belong in the prompt, not the language sample.
    let typed: Option<String> = row.get(13);
    let protected_work = if kind == Kind::App {
        tx.query_one(PROTECTED_WORK, &[&turn.id]).await?.get(0)
    } else {
        false
    };
    Ok(Setup {
        kind,
        content: turn.content.clone(),
        goal_lines: Vec::new(),
        rounds: 0,
        subagent_budget: super::background::TurnBudget::new(subagent::LIMITS.turn_requests),
        final_record,
        said: Words {
            text: texts.join("\n\n"),
            images: images.concat(),
        },
        model,
        effort,
        subagent_models: crate::settings::subagent_models(tx).await?,
        folder: folder(services, turn, row.get(2)),
        window: row.get(3),
        role,
        prompt,
        prompt_rules,
        finding_reads,
        timezone,
        talk,
        cut: Cut::new(talk, typed.as_deref().unwrap_or_default()),
        awaiting: row.get(11),
        owes_rest: row.get(14),
        reset_reply: turn.reset_for.is_some(),
        protected_work,
        digest: opening.first().and_then(|message| message.get(3)),
        notes: notes.join("\n\n"),
        world_slot_sent: None,
        inner_sent: Vec::new(),
        held_lines_sent: Vec::new(),
        world_tastes_sent: false,
        tool_digests: None,
        forget_mark: ForgetMark::default(),
        term_slot_sent: None,
        worked: false,
        handoff_sent: None,
        presend_attempt: 0,
        presend_held: false,
        mcp: row.get(10),
        servers: Vec::new(),
        background_ids,
    })
}

/// The agent's own folder, else a work folder of the conversation's own (lina#692): never the engine's, whose state no
/// command may change and no undo may roll back.
fn folder(services: &Services, turn: &Turn, workdir: Option<String>) -> PathBuf {
    workdir
        .map(PathBuf::from)
        .filter(|d| d.is_dir())
        .unwrap_or_else(|| {
            services
                .home
                .join(keep::WORK)
                .join(turn.conversation.to_string())
        })
}

async fn load_forget_mark(store: &crate::store::Store, turn: &Turn) -> Result<ForgetMark, Failure> {
    turn.scoped(store, async |tx| crate::memory::forget::mark(tx).await)
        .await
        .map_err(Failure::store)
}

struct PendingSearch(Option<(crate::memory::recall::Session, String)>);

impl PendingSearch {
    fn rollback(&self) {
        if let Some((recall, call_id)) = &self.0 {
            recall.rollback_call(call_id);
        }
    }

    fn commit(mut self) {
        if let Some((recall, call_id)) = self.0.take() {
            recall.commit_call(&call_id);
        }
    }
}

impl Drop for PendingSearch {
    fn drop(&mut self) {
        self.rollback();
    }
}

async fn load_tool_digests_and_mark(
    store: &crate::store::Store,
    turn: &Turn,
) -> Result<(HashMap<String, String>, ForgetMark), Failure> {
    turn.scoped(store, async |tx| {
        // Read tool digests before forget_mark() so under READ COMMITTED a concurrent forget
        // committing during the digest SELECT is guaranteed to advance the returned mark.
        let rows = tx
            .query(
                "SELECT uid, content_sha256
                 FROM talk.messages
                 WHERE conversation_id = $1
                   AND role = 'tool'
                   AND (tool_name IN ('search', 'open', 'expand', 'ask') OR tool_name = ANY($2))
                   AND forgotten_at IS NULL",
                &[&turn.conversation.to_string(), &&KEEPING_TOOLS[..]],
            )
            .await?;
        let mark = crate::memory::forget::mark(tx).await?;
        Ok((
            rows.into_iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect(),
            mark,
        ))
    })
    .await
    .map_err(Failure::store)
}

/// Makes the checks of an answer again that had to wait for the loop, so what changed meanwhile counts too.
async fn check_again(
    services: &Services,
    turn: &Turn,
    world: WorldRecheck,
    (answer, heard, digests, stale_world, memory): PendingAnswer,
) -> PendingAnswer {
    let stale_world = match stale_world {
        Ok(None) => world.hold(services, turn).await,
        known => known,
    };
    let digests = match digests {
        Ok(Some(_)) => load_tool_digests_and_mark(&services.store, turn)
            .await
            .map(Some),
        known => known,
    };
    let overtaken = matches!((&digests, &memory),
        (Ok(Some((_, now))), Memory::Validated(checked)) if *now != checked.mark);
    let unverified = digests.is_err() && !matches!(memory, Memory::Unread);
    match answer {
        Answer::Result { id, note, .. } if overtaken => {
            let answer = Answer::racy(id, note);
            (answer, heard, digests, stale_world, Memory::Failed)
        }
        Answer::Result { id, note, .. } if unverified => {
            let answer = Answer::unverified(id, note);
            (answer, heard, Ok(None), stale_world, Memory::Failed)
        }
        answer => (answer, heard, digests, stale_world, memory),
    }
}

/// The entry id, call id, tool, message uid and content digest of a tool result's line.
fn tool_result_info(
    agent: &crate::store::AgentId,
    conversation: Uuid,
    scope: Option<Uuid>,
    line: &str,
) -> Option<(String, String, String, String, String)> {
    if !line.contains("\"toolResult\"") {
        return None;
    }
    for row in lines::derive(line, None) {
        if let Derived::Tool {
            id,
            call_id,
            name,
            content,
            ..
        } = row
        {
            let uid = lines::uid(agent, conversation, &lines::named(scope, &id), 0);
            let sha = base16ct::lower::encode_string(&Sha256::digest(content.as_bytes()));
            return Some((id, call_id, name, uid, sha));
        }
    }
    None
}

fn tool_result_digest(
    agent: &crate::store::AgentId,
    conversation: Uuid,
    scope: Option<Uuid>,
    line: &str,
) -> Option<(String, String)> {
    tool_result_info(agent, conversation, scope, line)
        .filter(|(_, _, tool, _, _)| forgettable(tool))
        .map(|(_, _, _, uid, sha)| (uid, sha))
}

/// `None` for the result of a tool that does not read memory: what a call did stands, so it is not to be tried again. The
/// store itself empties a remember or rule call when its words were forgotten.
fn scrub_tool_line_json(line: &str, note: &str) -> Option<String> {
    let mut entry: Value = serde_json::from_str(line).ok()?;
    let msg = entry.get_mut("message")?.as_object_mut()?;
    if !reads_memory(msg.get("toolName")?.as_str()?) {
        return None;
    }
    msg.remove("details");
    msg.insert(
        "content".to_owned(),
        serde_json::json!([{"type": "text", "text": note}]),
    );
    msg.insert("isError".to_owned(), Value::Bool(true));
    serde_json::to_string(&entry).ok()
}

async fn scrub_racy_tool_result_in_tx(
    tx: &Transaction<'_>,
    agent: &str,
    conversation: Uuid,
    uid: &str,
    entry_id: &str,
    call_id: &str,
    scrub_session_lines: bool,
) -> Result<(), StoreError> {
    let scrubbed = tx
        .execute(
            "UPDATE talk.messages
         SET content = $2,
             content_sha256 = encode(sha256(convert_to($2, 'UTF8')), 'hex'),
             native = jsonb_set(coalesce(native, '{}'::jsonb), '{failed}', 'true'::jsonb)
         WHERE agent_id = $3
           AND uid = $1
           AND role = 'tool'
           AND tool_name IN ('search', 'open', 'expand', 'ask')
           AND forgotten_at IS NULL",
            &[&uid, &RACY_TOOL_NOTE, &agent],
        )
        .await?;
    if scrubbed == 0 {
        // The result of a tool that does not read memory.
        return Ok(());
    }
    if scrub_session_lines {
        let rows = tx
            .query(
                "SELECT seq, line
                 FROM talk.session_lines
                 WHERE agent_id = $1
                   AND conversation_id = $2
                   AND strpos(line, $3) > 0
                 ORDER BY seq",
                &[&agent, &conversation, &entry_id],
            )
            .await?;
        for row in rows {
            let seq: i64 = row.get(0);
            let line: String = row.get(1);
            let matches = serde_json::from_str::<Value>(&line).ok().is_some_and(|v| {
                v["type"] == "message"
                    && v["id"] == entry_id
                    && v["message"]["role"] == "toolResult"
                    && v["message"]["toolCallId"] == call_id
            });
            if matches && let Some(rewritten) = scrub_tool_line_json(&line, RACY_TOOL_NOTE) {
                tx.execute(
                    "UPDATE talk.session_lines
                     SET line = $3
                     WHERE agent_id = $4
                       AND conversation_id = $1
                       AND seq = $2",
                    &[&conversation, &seq, &rewritten, &agent],
                )
                .await?;
            }
        }
        tx.execute(
            "UPDATE talk.conversations
             SET stale = true
             WHERE conversation_id = $1
               AND agent_id = $2",
            &[&conversation, &agent],
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn scrub_racy_tool_result(
    store: &crate::store::Store,
    turn: &Turn,
    uid: &str,
    entry_id: &str,
    call_id: &str,
    scrub_session_lines: bool,
) -> Result<(), Failure> {
    turn.scoped(store, async |tx| {
        // A forget holds this lock from before its first message row to its end, so neither ever waits for the other
        // half way. The events lock would not do: a forget locks the messages it names before it takes that one.
        tx.execute(crate::memory::forget::LOCK, &[]).await?;
        scrub_racy_tool_result_in_tx(
            tx,
            turn.agent.as_str(),
            turn.conversation,
            uid,
            entry_id,
            call_id,
            scrub_session_lines,
        )
        .await
    })
    .await
    .map_err(Failure::store)
}

fn scrub_held_goal_lines(
    goal_lines: &mut [String],
    held_tool_marks: &[HeldToolMark],
    racy_held_tools: &[RacyHeldTool],
) {
    if held_tool_marks.is_empty() && racy_held_tools.is_empty() {
        return;
    }
    for line in goal_lines.iter_mut() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let entry_id = entry["id"].as_str().unwrap_or_default();
        let call_id = entry["message"]["toolCallId"].as_str().unwrap_or_default();
        let matched = entry["type"] == "message"
            && entry["message"]["role"] == "toolResult"
            && (held_tool_marks
                .iter()
                .any(|(eid, cid, _, _)| eid == entry_id && cid == call_id)
                || racy_held_tools
                    .iter()
                    .any(|(eid, cid, _)| eid == entry_id && cid == call_id));
        if matched && let Some(rewritten) = scrub_tool_line_json(line, RACY_TOOL_NOTE) {
            *line = rewritten;
        }
    }
}

fn tool_digests_stale(prev: &HashMap<String, String>, current: &HashMap<String, String>) -> bool {
    prev.iter().any(|(uid, sha)| current.get(uid) != Some(sha))
}

fn rewrite_goal_tool_lines(
    agent: &crate::store::AgentId,
    conversation: Uuid,
    turn_id: Uuid,
    goal_lines: &mut [String],
    stored: &HashMap<String, (String, String, bool)>,
    prev_digests: Option<&HashMap<String, String>>,
) -> bool {
    let mut changed = false;
    for at in 0..goal_lines.len() {
        let (earlier, rest) = goal_lines.split_at_mut(at);
        let line = &mut rest[0];
        let Some(Derived::Tool {
            id,
            call_id,
            name,
            content: current_text,
            ..
        }) = lines::derive(line, None).into_iter().next()
        else {
            continue;
        };
        if !forgettable(&name) {
            continue;
        }
        let uid = lines::uid(agent, conversation, &lines::named(Some(turn_id), &id), 0);
        let target = match stored.get(&uid) {
            // Preserve existing cold::goal abbreviations and details when the stored message is unchanged.
            Some((_, db_sha, false))
                if prev_digests.and_then(|prev| prev.get(&uid)) == Some(db_sha) =>
            {
                continue;
            }
            Some((db_content, _, false)) => db_content.as_str(),
            Some((_, _, true)) | None => "This item was forgotten.",
        };
        if current_text == target {
            continue;
        }
        let Ok(mut entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(msg) = entry.get_mut("message").and_then(Value::as_object_mut) {
            msg.insert(
                "content".to_owned(),
                json!([{"type": "text", "text": target}]),
            );
            msg.remove("details");
            *line = entry.to_string();
            changed = true;
            if KEEPING_TOOLS.contains(&name.as_str()) {
                empty_call_arguments(earlier, &call_id);
            }
        }
    }
    changed
}

/// Empties the arguments of the last call `call_id` in the lines. The part is built anew, as the store does it.
fn empty_call_arguments(lines: &mut [String], call_id: &str) {
    for line in lines.iter_mut().rev() {
        let Ok(mut entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(call) = entry
            .pointer_mut("/message/content")
            .and_then(Value::as_array_mut)
            .and_then(|parts| {
                parts
                    .iter_mut()
                    .find(|p| p["type"] == "toolCall" && p["id"] == call_id)
            })
        else {
            continue;
        };
        *call = json!({"type": "toolCall", "id": call_id, "name": call["name"], "arguments": {}});
        *line = entry.to_string();
        return;
    }
}

async fn refresh_goal_tool_lines(
    services: &Services,
    turn: &Turn,
    goal_lines: &mut [String],
    prev_digests: Option<&HashMap<String, String>>,
) -> Result<(HashMap<String, String>, ForgetMark), Failure> {
    let (mark, rows) = turn
        .scoped(&services.store, async |tx| {
            // Before the rows, so a forget between the two is one the new engine still has to hear of.
            let mark = crate::memory::forget::mark(tx).await?;
            let rows = tx
                .query(
                    "SELECT uid, content, content_sha256, forgotten_at IS NOT NULL
                     FROM talk.messages
                     WHERE conversation_id = $1
                       AND role = 'tool'
                       AND (tool_name IN ('search', 'open', 'expand', 'ask') OR tool_name = ANY($2))",
                    &[&turn.conversation.to_string(), &&KEEPING_TOOLS[..]],
                )
                .await?;
            Ok((mark, rows))
        })
        .await
        .map_err(Failure::store)?;
    let mut stored: HashMap<String, (String, String, bool)> = HashMap::with_capacity(rows.len());
    let mut digests: HashMap<String, String> = HashMap::with_capacity(rows.len());
    for row in rows {
        let uid: String = row.get(0);
        let content: String = row.get(1);
        let sha: String = row.get(2);
        let forgotten: bool = row.get(3);
        if !forgotten {
            digests.insert(uid.clone(), sha.clone());
        }
        stored.insert(uid, (content, sha, forgotten));
    }
    rewrite_goal_tool_lines(
        &turn.agent,
        turn.conversation,
        turn.id,
        goal_lines,
        &stored,
        prev_digests,
    );
    Ok((digests, mark))
}

async fn hear(services: &Services, turn: &Turn, timezone: Option<String>) -> Heard {
    let Some(tz) = timezone else { return Ok(None) };
    turn.scoped(&services.store, async |tx| {
        crate::memory::forget::hold_off(tx).await?;
        session::hear(tx, turn, &tz).await
    })
    .await
}

struct Conversing<'a, 's> {
    services: &'a Services,
    engine: &'a Engine,
    turn: &'a Turn,
    setup: Setup,
    handle: Handle,
    reports: UnboundedReceiver<kept::KeptReport>,
    base: usize,
    stream: &'a mut Stream<'s>,
    usage: &'a mut Option<Value>,
    reads: HashMap<String, Vec<Fetched>>,
    steered: Vec<Words>,
    repeats: Repeats,
    /// Set when the count of repeats stopped the engine, so the stop ends the turn as failed.
    repeated: Option<Failure>,
    held: Option<kept::Held>,
    held_outputs: Option<HeldOutputs>,
    deferred_read_lines: Vec<String>,
    /// Delivery receipts whose engine lines are buffered in `held` until the pre-send check commits them.
    held_background: Vec<(Vec<Uuid>, u64)>,
    /// Delivery receipts whose lines are in the session. They count once the turn completes: a failed reply told nobody.
    carried_background: Vec<(Vec<Uuid>, u64)>,
    /// Those of `carried_background` that an earlier turn was given, so their lines are not among this turn's own.
    adopted_background: Vec<Uuid>,
    replacement: Option<String>,
    sent_background: HashSet<Uuid>,
    server_access: BTreeMap<String, Access>,
    /// The session's calls whose results await `Event::Line`, by call id: the frame that answers the call, the forget mark
    /// a memory-reading answer was validated under, and whether the engine's next request waits for that line's check.
    pending_tool_marks: HashMap<String, PendingToolMark>,
    /// Checked results buffered in `self.held`, awaiting pre-send commit.
    held_tool_marks: Vec<HeldToolMark>,
    /// Buffered results that a forget overtook before commit; must be discarded, or scrubbed when they read memory.
    racy_held_tools: Vec<RacyHeldTool>,
    /// Counts up with [`Self::close_asks`]. An answer to a call of an earlier one is not sent: a new engine counts its
    /// `c`/`a` IDs from 1 again.
    generation: u32,
    /// Each verdict of this generation holds a receiver until it is sent or dropped.
    asks: Arc<watch::Sender<()>>,
    /// The closed ones with a verdict still being made. A new ask waits for them, as each may give a yes back.
    closed_asks: Vec<Arc<watch::Sender<()>>>,
    /// Answers no engine was sent, for [`Self::give_back`].
    dropped: Vec<Answer>,
    /// The calls whose verdict went to an engine, which may have run them.
    told: HashSet<String>,
    /// The person stopped the turn while it ran.
    stopped: bool,
    /// The engine was told to pause so that the turn starts over from what is stored, and that has not happened yet.
    starts_over: bool,
    /// Something said to the turn waits for the pause, so no engine has read it. One that had made its last request
    /// settles instead of pausing.
    unsaid: bool,
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl<'a> Conversing<'a, '_> {
    /// Runs the turn's loop, and its tool calls beside it, so they go on whatever the loop waits for.
    async fn converse(&mut self, host: &Host<'_>, stop: impl Future<Output = ()>) -> Ended {
        let answers = Calls::new();
        let stop = stop.shared();
        let stopped = stop.clone();
        let calls_end = async move {
            stopped.await;
            tokio::time::sleep(SETTLE).await;
        };
        let person_stop = stop.clone();
        let turn = self.listen(host, &answers, stop);
        let ended = answers.during(calls_end, turn).await;
        // Also a stop that the loop did not hear while it waited for something.
        self.stopped = person_stop.now_or_never().is_some();
        ended
    }

    async fn listen<'h>(
        &mut self,
        host: &'h Host<'h>,
        answers: &Calls<'h, PendingAnswer, Covered>,
        mut stop: impl Future<Output = ()> + Unpin,
    ) -> Ended
    where
        'a: 'h,
    {
        let (mut course, mut pending) = (Course::Running, 1u32);
        let mut pushes = self.services.steers.pushes();
        let mut bg_pushes = self.services.background.subscribe();
        if !self.setup.background_ids.is_empty() {
            self.sent_background
                .extend(self.setup.background_ids.iter().copied());
        }
        let mut init_length = Length::Idle;
        match self
            .steers(&host.tools, false, false, &mut init_length)
            .await
        {
            Ok(Steered {
                count, reopened, ..
            }) => {
                pending = if reopened { count } else { pending + count };
            }
            Err(failure) => return Ended::Failed(failure),
        }
        self.adopt_background().await;
        self.push_background().await;
        let mut retries = Retries::default();
        let (mut again, mut length, mut held_waiting_for_answers) =
            (None::<Instant>, init_length, false);
        loop {
            answers.asked_by(self.generation);
            if !self.dropped.is_empty() {
                answers.undo(self.give_back(host));
            }
            tokio::select! {
                // A stop that was given comes before the reports queued behind it (lina#2458).
                biased;
                () = &mut stop, if course == Course::Running => {
                    if self.person_stopped(answers, again.is_some(), &mut length, &mut course) { return Ended::Stopped; }
                }
                () = tokio::time::sleep_until(match course { Course::Stopping(by) => by, Course::Running => Instant::now() }), if course != Course::Running => {
                    self.handle.ender().end(End::Unsettled);
                    return Ended::Stopped;
                }
                Ok(()) = pushes.changed(), if course == Course::Running => match self.steers(&host.tools, !answers.is_empty(), pending > 0, &mut length).await {
                    Ok(Steered { count, reopened, .. }) if count > 0 => {
                        self.stream.end_drafts(DraftEnd::Steered);
                        pending = if reopened { count } else { pending + count };
                        let refused = matches!(length, Length::Refused { .. });
                        if refused || reopened { length = Length::Idle; }
                        if again.take().is_some() || refused { retries.tried = 0; }
                    }
                    Ok(Steered { kept, .. }) => self.send_kept(host, answers, &mut length, kept),
                    Err(failure) => return Ended::Failed(failure),
                },
                Ok(()) = bg_pushes.changed(), if course == Course::Running && self.setup.kind == Kind::App => {
                    self.push_background().await;
                }
                () = tokio::time::sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {
                    again = None;
                    match self.retry_or_relaunch(&host.tools, false).await {
                        Ok(n) => pending = n,
                        Err(failure) => return Ended::Failed(failure),
                    }
                }
                covered = length.covered() => {
                    let due = match covered { Ok(due) => due, Err(e) => return Ended::Failed(Failure::store(e)) };
                    match mem::replace(&mut length, Length::Idle) {
                        Length::Covering { kept, .. } => {
                            if due && again.is_none() { self.handle.hold(Hold::Turn); length = Length::Holding; }
                            self.send_kept(host, answers, &mut length, kept);
                        }
                        Length::Refused { outcome, .. } => {
                            let end = settled(course, outcome, retries.heard);
                            match self.reopen(&host.tools, retries.stripped, &mut stop, Some(end)).await {
                                Ok(n) => pending = n,
                                Err(ended) => return ended,
                            }
                        }
                        Length::Idle | Length::Long | Length::Holding => unreachable!("only a cover ends"),
                    }
                }
                (answer, waited, replaced) = answers.next() => {
                    let answer = if waited {
                        check_again(self.services, self.turn, self.world_recheck(), answer).await
                    } else {
                        answer
                    };
                    // All store checks (steers, World slot, tool digests, and final forget_mark
                    // for search/open) completed inside the answer future, or above for an answer
                    // that waited, so no DB await occurs between the final freshness validation
                    // and `deliver`.
                    let (mut answer, heard, digests, stale_world, memory) = answer;
                    let stale_tools = match digests {
                        Ok(Some((current, mark))) => {
                            self.check_tool_digests(current) || self.held_marks_stale(mark)
                        }
                        Ok(None) => !self.racy_held_tools.is_empty(),
                        Err(failure) => return Ended::Failed(failure),
                    };
                    let stale_world = match stale_world {
                        Ok(changed) => changed,
                        Err(failure) => return Ended::Failed(failure),
                    };
                    let stale_context = stale_world.is_some() || stale_tools;
                    let (Answer::Result { hold, .. } | Answer::Verdict { hold, .. }) = &mut answer;
                    *hold = (*hold)
                        .max(stale_world)
                        .max(stale_tools.then_some(Hold::Now));
                    match heard {
                        Ok(Some(note)) if course == Course::Running => {
                            let note = Words::from(note);
                            if !stale_context
                                && !held_waiting_for_answers
                                && !matches!(length, Length::Holding)
                            {
                                self.handle.say(note.clone(), When::Now, None);
                                pending += 1;
                            } else {
                                self.unsaid = true;
                            }
                            self.steered.push(note);
                        }
                        Ok(_) => {}
                        Err(e) => return Ended::Failed(Failure::store(e)),
                    }
                    // A replaced engine writes no line of its result, and its hits stay unseen.
                    if let Memory::Validated(Validated { call: call_id, mark, subagent, search }) = memory
                        && !replaced
                    {
                        search.commit();
                        if !subagent {
                            let gated = matches!(&answer, Answer::Result { hold: None, .. });
                            if gated
                                && let Answer::Result { gate, .. } = &mut answer
                            {
                                *gate = true;
                            }
                            if let Answer::Result { id, .. } = &answer {
                                self.pending_tool_marks
                                    .insert(call_id, (id.clone(), Some(mark), gated));
                            }
                        }
                    }
                    if replaced {
                        // Only the hold of the answer still counts: the engine that asked reads nothing more, and the next
                        // one could have a call of its own under this id.
                        let (Answer::Result { hold, .. } | Answer::Verdict { hold, .. }) = &answer;
                        self.hold_for(*hold);
                        if course == Course::Running {
                            self.dropped.push(answer);
                        }
                    } else if waited && !matches!(length, Length::Covering { .. }) {
                        // What let a call run can have been taken back in that time.
                        self.send_kept(host, answers, &mut length, vec![answer]);
                    } else {
                        self.deliver(answer, &mut length);
                    }
                    // A turn that is stopping gets no new engine.
                    if course == Course::Running && held_waiting_for_answers && answers.is_empty() {
                        held_waiting_for_answers = false;
                        match self.reopen(&host.tools, retries.stripped, &mut stop, None).await {
                            Ok(n) => pending = n,
                            Err(ended) => return ended,
                        }
                    }
                }
                report = self.reports.recv() => {
                    let (report, line_held) = match report {
                        Some(kept) => (Some(kept.report), kept.held),
                        None => (None, false),
                    };
                    match report {
                    // Reports queued before the session read the stop are still the stopped turn's: none starts work (lina#2458).
                    Some(Report::Event(Event::ToolCall(call))) if course != Course::Running && !self.stream.interrupted_report(&call, course) => {
                        self.handle.tool_result(call.id, STOPPED, true, None);
                    }
                    Some(Report::Event(Event::Ask(ask))) if course != Course::Running => {
                        self.handle.verdict(ask.id, frame::Verdict::Block { reason: STOPPED.into() }, None);
                    }
                    Some(Report::Event(Event::DetachTask(req))) if course != Course::Running => {
                        self.handle.detach_accepted(req.id, None, Some(STOPPED.into()));
                    }
                    Some(Report::Event(Event::ToolCall(call))) => {
                        if !call.subagent {
                            self.pending_tool_marks.insert(call.call.clone(), (call.id.clone(), None, true));
                        }
                        // A subagent's host tool call was counted at its `ask`, which it passed to get here.
                        let gate = if call.subagent && !self.setup.final_record && !self.setup.reset_reply { Gate::Open(None) } else { self.gate(&call.tool, &call.arguments, course) };
                        match gate {
                            Gate::Open(_) if self.stream.interrupted_report(&call, course) => {
                                let text = "Skipped because the person interrupted the report.".to_owned();
                                host.refuse_call(&call, BlockRule::InterruptedReport, &text).await;
                                self.push_answer(answers, &mut length, async move {
                                    Answer::Result { hold: None, gate: false, id: call.id, text, is_error: true, note: None }
                                });
                            }
                            Gate::Open(note) if matches!(call.tool.as_str(), "search" | "open" | "expand" | "ask") => {
                                let pending = PendingSearch(
                                    (call.tool == "search")
                                        .then(|| (host.tools.recall(), call.call.clone())),
                                );
                                self.push_revalidated_answer(
                                    answers,
                                    &mut length,
                                    host,
                                    call,
                                    note,
                                    pending,
                                );
                            }
                            Gate::Open(note) => {
                                let hold_for_term = self.setup.term_slot_sent.is_some();
                                let hold_for_work = self.hold_for_work(call.subagent);
                                self.push_answer(answers, &mut length, async move {
                                    let (text, is_error) = host.tool_call(&call).await;
                                    // Hold after rule(end) or rule(correct) commits a scoped term
                                    // change so the continuation drops or replaces it without
                                    // querying the pool inside recheck_world_for_answer.
                                    let hold = if call.tool == "forget" {
                                        Some(Hold::Now)
                                    } else if hold_for_term
                                        && changed_scoped_term(&call.tool, is_error, &text)
                                    {
                                        Some(Hold::Turn)
                                    } else {
                                        hold_for_work
                                    };
                                    Answer::Result {
                                        hold,
                                        gate: false,
                                        id: call.id,
                                        text,
                                        is_error,
                                        note,
                                    }
                                });
                            }
                            Gate::Shut { rule, reason, ends } => {
                                host.refuse_call(&call, rule, &reason).await;
                                let answer = Answer::Result { hold: self.hold_for_work(call.subagent), gate: false, id: call.id, text: reason, is_error: true, note: None };
                                if let Some(answer) = self.shut(answer, ends, &mut length, &mut course) {
                                    self.push_answer(answers, &mut length, async move { answer });
                                }
                            }
                        }
                    }
                    Some(Report::Event(Event::Ask(ask))) => {
                        // The core hears of the engine's own tool again only at the line of its result. A search's ask is no call of its own.
                        if !ask.subagent && !ask.search {
                            self.pending_tool_marks.insert(ask.call.clone(), (ask.id.clone(), None, true));
                        }
                        let refused = match (self.setup.kind, self.services.app_tools) {
                            (kind, app) if ask.subagent => subagent::refusal(kind, app, &host.tools, &ask),
                            (Kind::App, AppTools::All) => None,
                            (Kind::App, AppTools::Cards) => Some(NO_OWN_TOOLS),
                            // `task` starts a subagent, whose own calls are asked here as the session's are and held to reads.
                            (Kind::Goal, _) if ask.tier == Tier::Read || ask.tool == "task" => None,
                            (Kind::Goal, _) => Some(if ask.server.is_some() { GOAL_SEND } else { GOAL_WORK }),
                        };
                        // Only a subagent asks about a host tool, which its `tool_call` holds to its own rules.
                        let hosted = host.tools.hosts(&ask.tool);
                        let gate = if ask.search && !self.setup.final_record && !self.setup.reset_reply { Gate::Open(None) } else { self.gate(&ask.tool, &ask.arguments, course) };
                        let (earlier, open) = (self.closed_asks.clone(), self.asks.subscribe());
                        let hold = self.hold_for_work(ask.subagent);
                        match gate {
                            Gate::Open(note) => self.push_answer(answers, &mut length, async move {
                                for asks in earlier {
                                    asks.closed().await;
                                }
                                let verdict = match refused {
                                    Some(reason) => Err(host.refuse(&ask, BlockRule::TurnLimits, reason).await),
                                    None if hosted => host.allow_hosted(&ask).await,
                                    None => host.ask(&ask).await,
                                };
                                let (verdict, note) = noted(verdict, note);
                                Answer::Verdict { hold, id: ask.id.clone(), call: ask.call.clone(), verdict, note, again: host.can_lapse(&ask).then(|| Box::new(ask)), open }
                            }),
                            Gate::Shut { rule, reason, ends } => {
                                let verdict = Err(host.refuse(&ask, rule, &reason).await);
                                let answer = Answer::Verdict { hold, id: ask.id, call: ask.call, verdict, note: None, again: None, open };
                                if let Some(answer) = self.shut(answer, ends, &mut length, &mut course) {
                                    self.push_answer(answers, &mut length, async move { answer });
                                }
                            }
                        }
                    }
                    Some(Report::Event(Event::Stopped)) => self.stream.stop(),
                    // Nothing of such a result is rewritten, so its request need not wait until the line is stored.
                    Some(Report::Event(Event::Arrived { call, tool })) => {
                        if !forgettable(&tool)
                            && let Some((frame_id, _, gated)) = self.pending_tool_marks.remove(&call)
                        {
                            let current = load_forget_mark(&self.services.store, self.turn).await.ok();
                            if self.holds_forgotten(current, None).await {
                                self.handle.hold(Hold::Now);
                                if matches!(length, Length::Idle | Length::Long) {
                                    length = Length::Holding;
                                }
                            } else if gated {
                                self.handle.continue_result(frame_id);
                            }
                        }
                    }
                    Some(Report::Event(Event::ReportCard(card))) => self.stream.report_card(card, &host.tools),
                    Some(Report::Event(Event::Piece { answer, text })) => {
                        retries.piece(&answer, &text);
                        self.stream.piece(answer, &text);
                    }
                    Some(Report::Event(Event::Line(line))) => {
                        let scope = (self.setup.kind == Kind::Goal).then_some(self.turn.id);
                        let mut line = line;
                        let mut racy_scrubbed = false;
                        let mut continue_id = None;
                        if let Some((entry_id, call_id, _, uid, sha)) = tool_result_info(
                            &self.turn.agent,
                            self.turn.conversation,
                            scope,
                            &line,
                        ) && let Some((frame_id, read_under, gated)) =
                            self.pending_tool_marks.remove(&call_id)
                        {
                            // A forget during the call could not take the words back from the
                            // engine, and one between `deliver` and this line could not see the
                            // row yet (buffered pre-send lines never hit the store until commit).
                            // So release the model gate only when the engine holds nothing that was
                            // forgotten and a memory-reading answer is still the validated one.
                            // `forget_mark` takes no lock, so a forget of this turn cannot stall it.
                            let current =
                                load_forget_mark(&self.services.store, self.turn).await.ok();
                            let racy_answer = read_under.is_some() && read_under != current;
                            let stale = racy_answer
                                || if line_held {
                                    current != Some(self.setup.forget_mark)
                                } else {
                                    self.holds_forgotten(current, Some((uid.as_str(), sha.as_str()))).await
                                };
                            if !stale {
                                if line_held {
                                    self.held_tool_marks
                                        .push((entry_id, call_id, uid, self.setup.forget_mark));
                                }
                                continue_id = gated.then_some(frame_id);
                            } else {
                                if racy_answer {
                                    if !line_held
                                        && let Err(failure) = scrub_racy_tool_result(
                                            &self.services.store,
                                            self.turn,
                                            &uid,
                                            &entry_id,
                                            &call_id,
                                            self.setup.kind == Kind::App,
                                        )
                                        .await
                                    {
                                        return Ended::Failed(failure);
                                    }
                                    if let Some(scrubbed) =
                                        scrub_tool_line_json(&line, RACY_TOOL_NOTE)
                                    {
                                        line = scrubbed;
                                    }
                                    racy_scrubbed = true;
                                }
                                if line_held {
                                    self.racy_held_tools.push((entry_id, call_id, uid));
                                }
                                self.handle.hold(Hold::Now);
                                if matches!(length, Length::Idle | Length::Long) {
                                    length = Length::Holding;
                                }
                            }
                        }
                        let work_ends = !line_held && self.work_ends_hold();
                        if work_ends && lines::starts_work(&line) {
                            self.drop_words().await;
                            self.starts_over = true;
                            // An engine that replaces this one before the result gets no private feeling either.
                            self.setup.worked = true;
                        }
                        if lines::is_tool_result(&line) {
                            self.setup.worked = true;
                            // The turn is work now: the engine starts over from what is stored, without private feeling
                            // and without the words that were dropped.
                            if work_ends
                                && course == Course::Running
                                && matches!(length, Length::Idle | Length::Long)
                            {
                                self.handle.hold(Hold::Session);
                                length = Length::Holding;
                            }
                        }
                        self.stream.line(&line, &host.tools);
                        if line_held {
                            self.deferred_read_lines.push(line);
                        } else {
                            // Settle only persisted lines here; held results settle atomically in Held::commit_in_tx.
                            host.ended(&line).await;
                            if !racy_scrubbed {
                                self.keep_reads(host, &line).await;
                                self.record_tool_digest(&line);
                            }
                            if self.setup.kind == Kind::Goal { self.setup.goal_lines.push(line); }
                        }
                        if let Some(frame_id) = continue_id {
                            self.handle.continue_result(frame_id);
                        }
                    }
                    // A subagent's request is spent on this turn, but it says nothing about the turn's own conversation:
                    // not its retry state, its stored usage, or how long it has grown.
                    Some(Report::Event(Event::Usage(usage))) if usage.subagent => {
                        self.setup.subagent_budget.record_inline();
                        self.record(&usage).await;
                    }
                    Some(Report::Event(Event::Usage(usage))) => {
                        if usage.failed { self.stream.end_drafts(DraftEnd::Discarded); }
                        retries.usage(&usage);
                        self.setup.rounds += 1;
                        let object = self.record(&usage).await;
                        *self.usage = object;
                        let window = u64::try_from(self.setup.window).unwrap_or(0);
                        if course == Course::Running
                            && matches!(length, Length::Idle)
                            && !self.setup.final_record
                            && !usage.failed
                            && prompt_tokens(&usage) * 4 >= window * 3
                        {
                            length = Length::Long;
                        }
                    }
                    Some(Report::Event(Event::Settled { says, outcome })) => {
                        self.close_asks(&mut length);
                        self.stream.end_drafts(DraftEnd::Discarded);
                        pending = pending.saturating_sub(says);
                        if matches!(length, Length::Holding | Length::Long) { length = Length::Idle; }
                        if retries.stripped && matches!(outcome, Outcome::Completed) {
                            self.services.model.refuse(&self.setup.model);
                        }
                        if self.setup.reset_reply && pending == 0 {
                            if course == Course::Running && matches!(outcome, Outcome::RoundLimit) {
                                return Ended::Failed(fail(Cause::EndedEarly, "the reset reply needed another request"));
                            }
                            let end = settled(course, outcome, retries.heard);
                            if matches!(end, Ended::Completed | Ended::RoundLimit)
                                && self.has_held_output()
                            {
                                match self.check_held(&host.tools, &mut stop, end).await {
                                    HeldAction::Finish(end) => return end,
                                    HeldAction::Retried(n) => {
                                        pending = n;
                                        retries = Retries::default();
                                        again = None;
                                        length = Length::Idle;
                                        held_waiting_for_answers = false;
                                        continue;
                                    }
                                }
                            }
                            return end;
                        }
                        if course == Course::Running && pending == 0 && retries.without_images(&outcome) {
                            match self.retry_or_relaunch(&host.tools, true).await {
                                Ok(n) => pending = n,
                                Err(failure) => return Ended::Failed(failure),
                            }
                        } else if course == Course::Running && pending == 0 && let Some(wait) = retries.wait(&outcome) {
                            again = Some(Instant::now() + wait);
                        } else if course != Course::Running || pending == 0 {
                            if course == Course::Running && !self.setup.final_record
                                && matches!(&outcome, Outcome::Failed(f) if too_long(f))
                            {
                                if self.setup.kind == Kind::Goal {
                                    let end = settled(course, outcome, retries.heard);
                                    match self.reopen(&host.tools, retries.stripped, &mut stop, Some(end)).await {
                                        Ok(n) => pending = n,
                                        Err(ended) => return ended,
                                    }
                                } else {
                                    length = Length::Refused { cover: self.cover(answers), outcome };
                                }
                            } else {
                                let end = settled(course, outcome, retries.heard);
                                let rounds_left = self.setup.kind != Kind::Goal
                                    || self.setup.rounds < crate::goals::ROUND_LIMIT.get();
                                if self.unsaid && rounds_left && matches!(end, Ended::Completed) {
                                    match self.start_over(&host.tools, &mut stop).await {
                                        Ok(n) => pending = n,
                                        Err(ended) => return ended,
                                    }
                                    retries = Retries::default();
                                    held_waiting_for_answers = false;
                                } else if matches!(end, Ended::Completed | Ended::RoundLimit)
                                    && self.has_held_output()
                                {
                                    match self.check_held(&host.tools, &mut stop, end).await {
                                        HeldAction::Finish(end) => return end,
                                        HeldAction::Retried(n) => {
                                            pending = n;
                                            retries = Retries::default();
                                            again = None;
                                            length = Length::Idle;
                                            held_waiting_for_answers = false;
                                        }
                                    }
                                } else {
                                    return end;
                                }
                            }
                        }
                    }
                    Some(Report::Event(Event::Rewrite { from, lines, size })) => {
                        if line_held {
                            self.deferred_read_lines.extend(lines);
                        } else {
                            for line in &lines {
                                self.keep_reads(host, line).await;
                                self.record_tool_digest(line);
                            }
                            if self.setup.kind == Kind::Goal {
                                let kept = &mut self.setup.goal_lines;
                                if from > kept.len() as u64 { return Ended::Failed(ended_early(&End::Size)); }
                                kept.truncate(from as usize);
                                kept.extend(lines);
                                if kept.iter().map(|l| l.len() as u64 + 1).sum::<u64>() != size {
                                    return Ended::Failed(ended_early(&End::Size));
                                }
                            }
                        }
                    }
                    // The call already failed, so only the end of the turn can follow from its count.
                    Some(Report::Event(Event::Unasked(call))) => {
                        if self.repeats.call(&call.tool, &call.arguments) == repeats::Step::End && course == Course::Running {
                            self.repeated = Some(repeats::failure(&call.tool));
                            // The session goes on to its next model request until it reads the stop (see `shut`).
                            self.handle.hold(Hold::Turn);
                            self.stop_turn(&mut length, &mut course);
                        }
                        // A subagent's next request waits for this, so the hold above reaches it first (lina#844).
                        if let Some(id) = call.id { self.handle.counted(id); }
                    }
                    Some(Report::Event(Event::Read(read))) => self.reads.entry(read.call.clone()).or_default().push(Fetched::Read(read)),
                    Some(Report::Event(Event::ReadFailed(failed))) => self.reads.entry(failed.call.clone()).or_default().push(Fetched::Failed(failed)),
                    Some(Report::Event(Event::DetachTask(req))) => {
                        if self.handle_detach(req, course, &mut stop).await
                            && self.person_stopped(answers, again.is_some(), &mut length, &mut course)
                        {
                            return Ended::Stopped;
                        }
                    }
                    Some(Report::Event(Event::BackgroundDelivered(delivered))) => {
                        self.setup.worked = true;
                        if self.held.as_ref().is_some_and(kept::Held::is_holding) {
                            self.held_background
                                .push((delivered.ids, delivered.delivered_at));
                        } else {
                            if let Err(err) = super::background::mark_carried(
                                &self.services.store,
                                &self.turn.agent,
                                self.turn.id,
                                &delivered.ids,
                            )
                            .await
                            {
                                crate::store::report(&err);
                            }
                            self.carried_background
                                .push((delivered.ids, delivered.delivered_at));
                        }
                    }
                    Some(Report::Event(Event::McpListed(listed))) => host.listed(&listed),
                    // A turn opens without `worker_activity`: the node is what keeps a part's moves (lina#166).
                    Some(Report::Event(Event::Noted { .. } | Event::Steered { .. } | Event::Subagent(_) | Event::SubagentProgress(_) | Event::Retry(_) | Event::CommandDeclared { .. } | Event::CommandStarted { .. })) => {}
                    Some(Report::Event(Event::Held)) => {
                        if course != Course::Running { return Ended::Stopped; }
                        length = Length::Idle;
                        if !answers.is_empty() {
                            held_waiting_for_answers = true;
                        } else {
                            held_waiting_for_answers = false;
                            match self.reopen(&host.tools, retries.stripped, &mut stop, None).await {
                                Ok(n) => pending = n,
                                Err(ended) => return ended,
                            }
                        }
                    }
                    Some(Report::End(end)) => return match course {
                        Course::Stopping(_) => Ended::Stopped,
                        Course::Running => Ended::Failed(ended_early(&end)),
                    },
                    None => return Ended::Failed(fail(Cause::EndedEarly, "the engine session ended")),
                    }
                },
            }
        }
    }

    /// Sends what a summary kept to the engine that asked. The person may have taken back meanwhile what let a call run,
    /// so such an answer is judged again. Until then it is an answer still being made.
    fn send_kept<'h>(
        &mut self,
        host: &'h Host<'h>,
        answers: &Calls<'h, PendingAnswer, Covered>,
        length: &mut Length<'h>,
        kept: Vec<Answer>,
    ) where
        'a: 'h,
    {
        for answer in kept {
            match answer {
                Answer::Verdict {
                    hold,
                    id,
                    call,
                    verdict: Ok(allowed),
                    note,
                    again: Some(ask),
                    open,
                } => self.push_answer(answers, length, async move {
                    let (verdict, note) = noted(host.ask_again(&ask, allowed).await, note);
                    Answer::Verdict {
                        hold,
                        id,
                        call,
                        verdict,
                        note,
                        again: Some(ask),
                        open,
                    }
                }),
                answer => self.answer(answer),
            }
        }
    }

    fn flush_kept(&mut self, kept: Vec<Answer>) {
        kept.into_iter().for_each(|a| self.answer(a));
    }

    fn hold_for(&self, hold: Option<Hold>) {
        if let Some(hold) = hold {
            self.handle.hold(hold);
        }
    }

    fn deliver(&mut self, answer: Answer, length: &mut Length<'_>) {
        match length {
            Length::Covering { kept, .. } => kept.push(answer),
            _ => self.answer(answer),
        }
    }

    /// No engine reads an answer to an ask made so far: it settled over them, or it was ended. What a summary kept of them
    /// was never sent, so a call it had allowed did not start.
    fn close_asks(&mut self, length: &mut Length<'_>) {
        self.generation += 1;
        let closed = mem::replace(&mut self.asks, Arc::new(watch::Sender::new(())));
        self.closed_asks.push(closed);
        self.closed_asks.retain(|asks| asks.receiver_count() > 0);
        if let Length::Covering { kept, .. } = length {
            self.dropped.append(kept);
        }
    }

    /// Undoes what the dropped answers had allowed. They hold up the new asks until that is stored.
    fn give_back<'h>(&mut self, host: &'h Host<'h>) -> BoxFuture<'h, ()> {
        let dropped = mem::take(&mut self.dropped);
        let unsent: HashSet<String> = dropped
            .iter()
            .filter_map(|answer| match answer {
                Answer::Verdict {
                    call,
                    verdict: Ok(_),
                    ..
                } if !self.told.contains(call) => Some(call.clone()),
                _ => None,
            })
            .collect();
        Box::pin(async move {
            host.give_back(|call| unsent.contains(call)).await;
            drop(dropped);
        })
    }

    /// Takes the person's stop. True when the engine has nothing under way, so the turn ends at once.
    fn person_stopped(
        &mut self,
        answers: &Calls<'_, PendingAnswer, Covered>,
        retry_waits: bool,
        length: &mut Length<'_>,
        course: &mut Course,
    ) -> bool {
        // A stop also ends what the person allowed in the turn.
        answers.end_undoing();
        if retry_waits || matches!(length, Length::Refused { .. }) {
            return true;
        }
        self.stop_turn(length, course);
        false
    }

    fn stop_turn(&mut self, length: &mut Length<'_>, course: &mut Course) {
        let (mut results, mut verdicts) = (Vec::new(), Vec::new());
        if let Length::Covering { kept, .. } = mem::replace(length, Length::Idle) {
            (results, verdicts) = kept_at_stop(kept);
        }
        self.flush_kept(results);
        // The stream stops where the kept lines do: at the stop's place among the reports.
        self.handle.stop_to_sent();
        self.flush_kept(verdicts);
        *course = Course::Stopping(Instant::now() + SETTLE);
    }

    /// Counts a call the engine made and says what it may do. The turn ends at the second refusal of a call, but only
    /// when it still runs: a person's stop already ends it.
    fn gate(&mut self, tool: &str, args: &Map<String, Value>, course: Course) -> Gate {
        if self.setup.reset_reply {
            return Gate::Shut {
                rule: BlockRule::TurnLimits,
                reason: "Answer from the conversation only. No actions are authorized.".into(),
                ends: false,
            };
        }
        if self.setup.final_record {
            return Gate::Shut {
                rule: BlockRule::TurnLimits,
                reason: "Only the final record is allowed. Write it in your answer.".into(),
                ends: false,
            };
        }
        match self.repeats.call(tool, &Value::Object(args.clone())) {
            repeats::Step::Run => Gate::Open(None),
            repeats::Step::Warn => Gate::Open(Some(repeats::note(tool))),
            step @ (repeats::Step::Refuse | repeats::Step::End) => {
                let ends = step == repeats::Step::End && course == Course::Running;
                if ends {
                    self.repeated = Some(repeats::failure(tool));
                }
                Gate::Shut {
                    rule: BlockRule::Repeated,
                    reason: repeats::refusal(tool),
                    ends,
                }
            }
        }
    }

    fn world_recheck(&self) -> WorldRecheck {
        WorldRecheck {
            sent: self.setup.world_slot_sent.clone(),
            tastes_sent: self.setup.world_tastes_sent,
            kind: self.setup.kind,
            talk: self.setup.talk,
            awaiting: self.setup.awaiting,
            reset_reply: self.setup.reset_reply,
            final_record: self.setup.final_record,
            feeling: self.setup.feeling(),
        }
    }

    /// A turn the repeats end gets `hold` first, then the refusal, then `stop`. The refusal goes before the stop,
    /// which would cancel the engine's wait for it, and the engine may start its next model request once it has
    /// the refusal, before it reads the stop: the hold is what that request waits at.
    fn check_tool_digests(&mut self, current: HashMap<String, String>) -> bool {
        match &self.setup.tool_digests {
            Some(prev) => tool_digests_stale(prev, &current),
            None => {
                self.setup.tool_digests = Some(current);
                false
            }
        }
    }

    /// Whether the engine may hold words forgotten since it began: `current` is the forget mark now, `None` when it could
    /// not be read, and `own` the uid and digest of a result just stored. The mark also moves for a forget that is
    /// nothing to this turn, and starting again ends the commands the engine left running, so only a change counts.
    async fn holds_forgotten(
        &mut self,
        current: Option<ForgetMark>,
        own: Option<(&str, &str)>,
    ) -> bool {
        let Some(current) = current else {
            return true;
        };
        let moved = current != self.setup.forget_mark;
        if !moved && own.is_none() {
            return false;
        }
        let Ok((stored, _)) = load_tool_digests_and_mark(&self.services.store, self.turn).await
        else {
            return true;
        };
        // A result says so itself when a forget emptied it as it was stored. The check of a call ahead of it may have
        // taken that forget's mark over already.
        if own.is_some_and(|(uid, sha)| stored.get(uid).map(String::as_str) != Some(sha)) {
            return true;
        }
        let changed = moved && self.sends_otherwise(&stored).await.unwrap_or(true);
        // Held lines are compared by the mark alone, so it must not move for them.
        if !changed && self.held.is_none() {
            self.setup.forget_mark = current;
        }
        changed
    }

    /// Whether a new engine would now send something else than this one: other results, other stored lines, or another
    /// system prompt. A chat's lines change only together with `stale`, which stays set until the next turn, so after one
    /// such change every later forget counts as one. A goal's lines are not stored, and lose nothing but results.
    async fn sends_otherwise(&mut self, stored: &HashMap<String, String>) -> Result<bool, Failure> {
        let results = self
            .setup
            .tool_digests
            .as_ref()
            .is_none_or(|held| tool_digests_stale(held, stored));
        Ok(results
            || (self.setup.kind == Kind::App
                && compact::stale(self.services, self.turn)
                    .await
                    .map_err(Failure::store)?)
            || self.prompt_changed().await?)
    }

    /// Whether the handoff data in a goal's system prompt would now read otherwise. Reading it locks messages,
    /// conversations and lines, in another order than a forget, so it waits for a running one first.
    async fn handoff_changed(&self) -> Result<bool, Failure> {
        let Some(sent) = &self.setup.handoff_sent else {
            return Ok(false);
        };
        let now = self
            .turn
            .scoped(&self.services.store, async |tx| {
                tx.execute(crate::memory::forget::LOCK, &[]).await?;
                crate::goals::transfer::current(tx, self.turn.conversation).await
            })
            .await
            .map_err(Failure::store)?;
        Ok(now.as_ref() != Some(sent))
    }

    /// Renders the system prompt anew when it is stale, and says whether the engine's is another one.
    async fn prompt_changed(&mut self) -> Result<bool, Failure> {
        Ok(
            refresh_setup_prompt(self.services, self.turn, &mut self.setup).await?
                || self.handoff_changed().await?
                || self.world_recheck().check(self.services, self.turn).await?
                || term_slot_changed(
                    &self.services.store,
                    self.turn,
                    self.setup.term_slot_sent.as_deref(),
                    self.setup.kind,
                    self.setup.final_record,
                )
                .await?,
        )
    }

    fn held_marks_stale(&self, current: ForgetMark) -> bool {
        !self.racy_held_tools.is_empty()
            || self
                .held_tool_marks
                .iter()
                .any(|(_, _, _, mark)| *mark != current)
    }

    async fn held_tools_stale(&self) -> bool {
        if !self.racy_held_tools.is_empty() {
            return true;
        }
        if self.held_tool_marks.is_empty() {
            return false;
        }
        match load_forget_mark(&self.services.store, self.turn).await {
            Ok(current) => self.held_marks_stale(current),
            Err(_) => true,
        }
    }

    async fn tool_results_changed(&mut self) -> Result<bool, Failure> {
        let (current, mark) = load_tool_digests_and_mark(&self.services.store, self.turn).await?;
        Ok(self.check_tool_digests(current) || self.held_marks_stale(mark))
    }

    fn record_tool_digest(&mut self, line: &str) {
        let scope = (self.setup.kind == Kind::Goal).then_some(self.turn.id);
        if let Some((uid, sha)) =
            tool_result_digest(&self.turn.agent, self.turn.conversation, scope, line)
        {
            self.setup
                .tool_digests
                .get_or_insert_with(HashMap::new)
                .entry(uid)
                .or_insert(sha);
        }
    }

    fn shut(
        &mut self,
        answer: Answer,
        ends: bool,
        length: &mut Length<'_>,
        course: &mut Course,
    ) -> Option<Answer> {
        if ends {
            self.handle.hold(Hold::Turn);
            self.answer(answer);
            self.stop_turn(length, course);
            None
        } else {
            Some(answer)
        }
    }

    fn push_answer(
        &self,
        answers: &Calls<'a, PendingAnswer, Covered>,
        length: &mut Length<'a>,
        fut: impl Future<Output = Answer> + Send + 'a,
    ) {
        if matches!(length, Length::Long) && self.setup.kind == Kind::Goal {
            self.handle.hold(Hold::Turn);
            *length = Length::Holding;
        } else if matches!(length, Length::Long) {
            *length = Length::Covering {
                cover: self.cover(answers),
                kept: Vec::new(),
            };
        }
        let tz = (self.setup.kind == Kind::Goal).then(|| self.setup.timezone.clone());
        let world_recheck = self.world_recheck();
        let (services, turn) = (self.services, self.turn);
        answers.push(Box::pin(async move {
            let answer = fut.await;
            let heard = hear(services, turn, tz).await;
            let stale_world = world_recheck.hold(services, turn).await;
            let digests = load_tool_digests_and_mark(&services.store, turn)
                .await
                .map(Some);
            (answer, heard, digests, stale_world, Memory::Unread)
        }));
    }

    fn push_revalidated_answer<'h>(
        &self,
        answers: &Calls<'h, PendingAnswer, Covered>,
        length: &mut Length<'h>,
        host: &'h Host<'h>,
        call: frame::Call,
        note: Option<String>,
        pending: PendingSearch,
    ) where
        'a: 'h,
    {
        if matches!(length, Length::Long) && self.setup.kind == Kind::Goal {
            self.handle.hold(Hold::Turn);
            *length = Length::Holding;
        } else if matches!(length, Length::Long) {
            *length = Length::Covering {
                cover: self.cover(answers),
                kept: Vec::new(),
            };
        }
        let tz = (self.setup.kind == Kind::Goal).then(|| self.setup.timezone.clone());
        let world_recheck = self.world_recheck();
        let hold_for_work = self.hold_for_work(call.subagent);
        let (services, turn) = (self.services, self.turn);
        answers.push(Box::pin(async move {
            let Ok(mut before) = load_forget_mark(&services.store, turn).await else {
                host.refuse_call(&call, BlockRule::MemoryUnverified, UNVERIFIED)
                    .await;
                let answer = Answer::unverified(call.id, note);
                return (answer, Ok(None), Ok(None), Ok(None), Memory::Failed);
            };
            // Each attempt below runs on this one verdict.
            let admitted = host.admit(&call).await;
            let (mut text, mut is_error) = host.run(&call, &admitted).await;
            let heard = hear(services, turn, tz).await;
            let mut last_digests = None;
            let mut last_stale_world = Ok(None);
            // Check steers and the World slot before the final combined (digests, forget_mark)
            // query so no store await sits between freshness validation and delivery.
            for _ in 0..3 {
                last_stale_world = world_recheck.hold(services, turn).await;
                let Ok((digests, after)) = load_tool_digests_and_mark(&services.store, turn).await
                else {
                    let answer = Answer::unverified(call.id, note);
                    return (answer, heard, Ok(None), last_stale_world, Memory::Failed);
                };
                if after == before {
                    let memory = if is_error {
                        Memory::Failed
                    } else {
                        Memory::Validated(Validated {
                            call: call.call,
                            mark: after,
                            subagent: call.subagent,
                            search: pending,
                        })
                    };
                    let answer = Answer::Result {
                        hold: None,
                        gate: false,
                        id: call.id,
                        text,
                        is_error,
                        note,
                    };
                    return (
                        answer,
                        heard,
                        Ok(Some((digests, after))),
                        last_stale_world.map(|stale| stale.max(hold_for_work)),
                        memory,
                    );
                }
                last_digests = Some((digests, after));
                // Unmark hits from the discarded attempt so the retry can return surviving hits.
                pending.rollback();
                before = after;
                (text, is_error) = host.run(&call, &admitted).await;
            }
            let answer = Answer::racy(call.id, note);
            (
                answer,
                heard,
                Ok(last_digests),
                last_stale_world,
                Memory::Failed,
            )
        }));
    }

    async fn reopen(
        &mut self,
        tools: &Tools,
        stripped: bool,
        stop: &mut (impl Future<Output = ()> + Unpin),
        on_unchanged: Option<Ended>,
    ) -> Result<u32, Ended> {
        if self.setup.kind == Kind::Goal && self.setup.rounds >= crate::goals::ROUND_LIMIT.get() {
            return Err(on_unchanged.unwrap_or(Ended::RoundLimit));
        }
        let shortened =
            tokio::select! { biased; () = &mut *stop => None, s = self.shorten() => Some(s) };
        let Some(res) = shortened else {
            self.handle.stop_to_sent();
            return Err(Ended::Stopped);
        };
        match res {
            Err(f) => Err(Ended::Failed(f)),
            Ok(false) if on_unchanged.is_some() => Err(on_unchanged.expect("checked")),
            Ok(_) => tokio::select! {
                biased;
                () = stop => Err(Ended::Stopped),
                result = self.resume(tools, stripped) => result.map_err(Ended::Failed),
            },
        }
    }

    fn answer(&mut self, answer: Answer) {
        let (Answer::Result { id, .. } | Answer::Verdict { id, .. }) = &answer;
        let awaited = self
            .pending_tool_marks
            .values()
            .any(|(frame, _, gated)| *gated && frame == id);
        match answer {
            Answer::Result {
                hold,
                gate,
                id,
                text,
                is_error,
                note,
            } => {
                // Hold before the result unblocks the next request (after a committed forget or
                // World-slot invalidation before a tool continuation), then reopen from the saved result.
                self.hold_for(hold);
                if gate || awaited {
                    self.handle.tool_result_gated(id, text, is_error, note);
                } else {
                    self.handle.tool_result(id, text, is_error, note);
                }
            }
            Answer::Verdict {
                hold,
                id,
                call,
                verdict,
                note,
                again: _,
                open,
            } => {
                self.hold_for(hold);
                self.stream.verdict(&call, verdict.is_ok());
                if awaited {
                    self.handle.verdict_gated(id, verdict.into(), note);
                } else {
                    self.handle.verdict(id, verdict.into(), note);
                }
                self.told.insert(call);
                drop(open);
            }
        }
    }

    fn cover<'h>(&self, answers: &Calls<'h, PendingAnswer, Covered>) -> Cover<'h>
    where
        'a: 'h,
    {
        let (services, turn, window) = (self.services, self.turn, i64::from(self.setup.window));
        answers.cover(Box::pin(async move {
            compact::cover(services, turn, window).await?;
            compact::due(services, turn).await
        }))
    }

    fn work_ends_hold(&self) -> bool {
        self.held.as_ref().is_some_and(kept::Held::work_ends)
    }

    /// The hold a call of the session gets when work ends the held part. What it delegated goes on.
    fn hold_for_work(&self, subagent: bool) -> Option<Hold> {
        (!subagent && self.work_ends_hold()).then_some(Hold::Session)
    }

    /// Forgets the held words before a tool call, which is stored without them. The findings of background jobs the
    /// session was given stay in it.
    async fn drop_words(&mut self) {
        self.stream.discard_words();
        self.deferred_read_lines.clear();
        for (ids, delivered_at) in mem::take(&mut self.held_background) {
            if let Err(err) = super::background::mark_carried(
                &self.services.store,
                &self.turn.agent,
                self.turn.id,
                &ids,
            )
            .await
            {
                crate::store::report(&err);
            }
            self.carried_background.push((ids, delivered_at));
        }
    }

    fn has_held_output(&self) -> bool {
        self.held.as_ref().is_some_and(kept::Held::is_holding)
            || self
                .held_outputs
                .as_ref()
                .is_some_and(HeldOutputs::has_pending)
    }

    fn discard_held_attempt(&mut self) {
        if self.setup.kind == Kind::Goal {
            scrub_held_goal_lines(
                &mut self.setup.goal_lines,
                &self.held_tool_marks,
                &self.racy_held_tools,
            );
        }
        clear_held_state(
            self.held.as_ref(),
            self.held_outputs.as_ref(),
            &mut self.deferred_read_lines,
            &mut self.held_background,
            self.stream,
        );
        self.held_tool_marks.clear();
        self.racy_held_tools.clear();
    }

    async fn check_held(
        &mut self,
        tools: &Tools,
        stop: &mut (impl Future<Output = ()> + Unpin),
        end: Ended,
    ) -> HeldAction {
        let mut messages = self
            .held
            .as_ref()
            .map_or_else(Vec::new, |held| held.assistant_texts(self.setup.cut));
        if let Some(outputs) = &self.held_outputs {
            messages.extend(outputs.draft_texts());
        }
        // A turn without a World slot was not started over when it became protected work.
        if let Err(error) = self.refresh_protected_work().await {
            crate::store::report(&error);
        }
        let ctx = self.setup.turn_context(self.turn);
        // An engine that never paused, as while a process of its shell lives, still had the dropped words or a stale slot
        // in the request behind this reply.
        let outcome = if self.starts_over || self.held_tools_stale().await {
            CheckOutcome::Retry
        } else if messages.is_empty() {
            return HeldAction::Finish(end);
        } else if (self.setup.worked || self.setup.protected_work)
            && !self.services.presend.needs_check(&ctx).await
        {
            // Work is delivered without the check. A reply written with private feeling is written again without it.
            // That runs no tool a second time: what the turn did is stored, and only words are held.
            let sent = self.world_recheck();
            let stale = sent.check(self.services, self.turn).await.unwrap_or(true);
            let unfelt = WorldRecheck {
                feeling: FeelingScope::Unchecked,
                ..sent
            };
            if stale || unfelt.check(self.services, self.turn).await.unwrap_or(true) {
                CheckOutcome::Retry
            } else {
                CheckOutcome::Pass
            }
        } else {
            let draft = DraftReply { messages };
            let checked = tokio::select! {
                biased;
                () = &mut *stop => return HeldAction::Finish(Ended::Stopped),
                outcome = self.services.presend.check(&ctx, &draft) => outcome,
            };
            // A draft written from a World slot that no longer holds (World turned off, a source corrected) is not sent.
            if matches!(checked, CheckOutcome::Pass)
                && (self.held_tools_stale().await
                    || self
                        .world_recheck()
                        .check(self.services, self.turn)
                        .await
                        .unwrap_or(true))
            {
                CheckOutcome::Retry
            } else {
                checked
            }
        };
        match outcome {
            CheckOutcome::Pass => HeldAction::Finish(end),
            CheckOutcome::Retry => {
                if self.setup.kind == Kind::Goal
                    && self.setup.rounds >= crate::goals::ROUND_LIMIT.get()
                {
                    let safe = self.services.presend.unavailable(&ctx);
                    return self.apply_safe_path(safe, Ended::RoundLimit);
                }
                self.setup.presend_attempt = self.setup.presend_attempt.saturating_add(1);
                match self.start_over(tools, stop).await {
                    Ok(n) => HeldAction::Retried(n),
                    Err(end) => HeldAction::Finish(end),
                }
            }
            CheckOutcome::Unavailable => {
                let safe = self.services.presend.unavailable(&ctx);
                self.apply_safe_path(safe, end)
            }
            CheckOutcome::SafePath(safe) => self.apply_safe_path(safe, end),
        }
    }

    /// Ends an engine that paused or settled, for the one that goes on with the turn. When work or something said to the
    /// turn is why, closing it leaves alone what its shell started, as the end of a turn does.
    fn end_replaced(&mut self) {
        self.starts_over |= self.unsaid;
        let end = if self.starts_over {
            End::Replaced
        } else {
            End::Reopened
        };
        self.handle.ender().end(end);
    }

    /// Replaces an engine that settled and goes on with the turn from what is stored.
    async fn start_over(
        &mut self,
        tools: &Tools,
        stop: &mut (impl Future<Output = ()> + Unpin),
    ) -> Result<u32, Ended> {
        self.end_replaced();
        while let Some(kept) = self.reports.recv().await {
            if let Report::End(end @ (End::Size | End::Store)) = kept.report {
                self.discard_held_attempt();
                return Err(Ended::Failed(ended_early(&end)));
            }
        }
        self.discard_held_attempt();
        self.replacement = None;
        tokio::select! {
            biased;
            () = stop => Err(Ended::Stopped),
            result = self.resume(tools, false) => result.map_err(Ended::Failed),
        }
    }

    fn apply_safe_path(&mut self, safe: SafePath, end: Ended) -> HeldAction {
        self.discard_held_attempt();
        match safe {
            SafePath::HoldBack => HeldAction::Finish(Ended::HeldBack),
            SafePath::Replace(text) if text.trim().is_empty() => {
                HeldAction::Finish(Ended::HeldBack)
            }
            SafePath::Replace(text) => {
                self.replacement = Some(text);
                HeldAction::Finish(end)
            }
        }
    }

    async fn shorten(&mut self) -> Result<bool, Failure> {
        // End explicitly instead of dropping handle so stderr stays available if compaction fails.
        self.end_replaced();
        while let Some(kept) = self.reports.recv().await {
            if let Report::End(end @ (End::Size | End::Store)) = kept.report {
                self.discard_held_attempt();
                return Err(ended_early(&end));
            }
        }
        self.discard_held_attempt();
        if self.setup.kind == Kind::Goal {
            let before = self.setup.goal_lines.clone();
            let (digests, mark) = refresh_goal_tool_lines(
                self.services,
                self.turn,
                &mut self.setup.goal_lines,
                self.setup.tool_digests.as_ref(),
            )
            .await?;
            // Keep the exact snapshot that scrubbed goal_lines so a forget before relaunch still triggers reopen.
            (self.setup.tool_digests, self.setup.forget_mark) = (Some(digests), mark);
            cold::goal(self.services, self.turn, &mut self.setup.goal_lines)
                .await
                .map_err(Failure::store)?;
            return Ok(self.setup.goal_lines != before);
        }
        self.setup.tool_digests = None;
        let Some(placed) = compact::place_running(
            self.services,
            self.turn,
            self.base,
            &self.adopted_background,
        )
        .await
        .map_err(Failure::store)?
        else {
            return Ok(false);
        };
        let kept = |id: &Uuid| !placed.released.contains(id);
        self.adopted_background.retain(kept);
        for (ids, _) in &mut self.carried_background {
            ids.retain(kept);
        }
        self.setup.prompt = placed.prompt;
        self.setup.prompt_rules = placed.rules;
        self.base = placed.base;
        Ok(true)
    }

    /// Runs the turn again, on this engine or a fresh one; a turn that may end without a reply still may (lina#599).
    fn retry(&self, without_images: bool) {
        if self.setup.may_end_empty(self.turn) {
            self.handle.may_end_empty();
        }
        if without_images {
            self.handle.retry_without_images();
        } else {
            self.handle.retry();
        }
    }

    /// Rechecks briefing freshness before a retry; if stale, ends the running engine and relaunches with the
    /// newly rendered prompt instead of retrying on the stale engine (lina#95).
    async fn retry_or_relaunch(
        &mut self,
        tools: &Tools,
        without_images: bool,
    ) -> Result<u32, Failure> {
        let stale_tools = self.tool_results_changed().await?;
        if stale_tools || self.prompt_changed().await? {
            if stale_tools {
                self.shorten().await?;
            } else {
                self.end_replaced();
                while let Some(kept) = self.reports.recv().await {
                    if let Report::End(end @ (End::Size | End::Store)) = kept.report {
                        self.discard_held_attempt();
                        return Err(ended_early(&end));
                    }
                }
            }
            self.discard_held_attempt();
            return self.resume(tools, without_images).await;
        }
        self.retry(without_images);
        Ok(1)
    }

    /// Findings the session already holds from a turn that did not complete.
    async fn adopt_background(&mut self) {
        if self.setup.kind != Kind::App {
            return;
        }
        match super::background::adopt_carried(
            &self.services.store,
            &self.turn.agent,
            self.turn.conversation,
            self.turn.id,
        )
        .await
        {
            Ok(ids) => {
                self.setup.worked |= !ids.is_empty();
                self.sent_background.extend(ids.iter().copied());
                self.adopted_background.clone_from(&ids);
                self.carried_background.push((ids, now_millis()));
            }
            Err(err) => crate::store::report(&err),
        }
    }

    async fn push_background(&mut self) {
        if self.setup.kind != Kind::App {
            return;
        }
        let items = match super::background::pending_for_conversation(
            &self.services.store,
            &self.turn.agent,
            self.turn.conversation,
        )
        .await
        {
            Ok(items) => items,
            Err(err) => {
                crate::store::report(&err);
                return;
            }
        };
        let fresh: Vec<frame::BackgroundItem> = items
            .into_iter()
            .filter(|item| self.sent_background.insert(item.id))
            .collect();
        if !fresh.is_empty() {
            self.handle.background_result(fresh);
        }
    }

    /// True when it found the person's stop, which the caller must take: `stop` has then completed.
    async fn handle_detach(
        &mut self,
        req: frame::DetachTask,
        course: Course,
        stop: &mut (impl Future<Output = ()> + Unpin),
    ) -> bool {
        let eligible = course == Course::Running
            && self.setup.kind == Kind::App
            && !self.setup.reset_reply
            && !self.setup.final_record
            && !super::transfer_show::review(self.turn)
            && self.setup.background_ids.is_empty();
        if !eligible {
            self.handle.detach_accepted(
                req.id,
                None,
                Some("Detached subagents are not available in this turn.".to_owned()),
            );
            return false;
        }
        if req.task.trim().is_empty() {
            self.handle
                .detach_accepted(req.id, None, Some("Detached task is empty.".to_owned()));
            return false;
        }
        if self.setup.subagent_budget.remaining() == 0 {
            self.handle.detach_accepted(
                req.id,
                None,
                Some("This turn has used its subagent request limit.".to_owned()),
            );
            return false;
        }
        let started = async {
            let prompt = self
                .turn
                .scoped(&self.services.store, async |tx| {
                    crate::application::tastes::prompt_for_request(tx, &self.setup.prompt).await
                })
                .await?;
            let job = super::background::start_job(
                &self.services.store,
                &self.turn.agent,
                self.turn.conversation,
                self.turn.id,
                Some(&self.turn.message),
                &req.call,
                &req.label,
            )
            .await?;
            Ok::<_, crate::store::StoreError>((prompt, job))
        };
        let (system_prompt, job_id) = match started.await {
            Ok(started) => started,
            Err(err) => {
                crate::store::report(&err);
                self.handle.detach_accepted(
                    req.id,
                    None,
                    Some("Could not start detached work right now.".to_owned()),
                );
                return false;
            }
        };
        // A stop signals the turn before it cancels jobs, so one whose cancel missed this row has signalled by now.
        // Unconstrained, because a spent task budget would hide the signal.
        if tokio::task::unconstrained(&mut *stop)
            .now_or_never()
            .is_some()
        {
            if let Err(err) = super::background::cancel(
                &self.services.store,
                &self.services.background,
                &self.turn.agent,
                job_id,
            )
            .await
            {
                crate::store::report(&err);
            }
            // The refusal goes before the stop, as in `shut`.
            self.handle
                .detach_accepted(req.id, None, Some("This turn is stopping.".to_owned()));
            return true;
        }
        let env = super::background::DetachedEnv {
            agent: self.turn.agent.clone(),
            conversation_id: self.turn.conversation,
            origin_turn_id: self.turn.id,
            job_id,
            system_prompt,
            model: self.setup.model.clone(),
            effort: self.setup.effort.clone(),
            window: self.setup.window,
            subagent_models: self.setup.subagent_models.clone(),
            folder: self.setup.folder.clone(),
            role: self.setup.role.clone(),
            servers: self.setup.servers.clone(),
            access: self.server_access.clone(),
            budget: self.setup.subagent_budget.clone(),
            request: super::background::StartRequest {
                call_id: req.call,
                label: req.label,
                task: req.task,
                context: req.context,
                agent: req.agent,
                agent_prompt: req.agent_prompt,
                size: req.size,
            },
        };
        let host_env = super::background::DetachedHost::capture(self.services, self.engine);
        super::background::spawn_detached(host_env, env);
        self.handle.detach_accepted(req.id, Some(job_id), None);
        false
    }

    /// A steer or the `kind` tool can add `ref`, `answers` or `kind` while the turn runs.
    async fn refresh_protected_work(&mut self) -> Result<(), StoreError> {
        if self.setup.kind == Kind::App {
            self.setup.protected_work = self
                .turn
                .scoped(&self.services.store, async |tx| {
                    Ok(tx.query_one(PROTECTED_WORK, &[&self.turn.id]).await?.get(0))
                })
                .await?;
        }
        Ok(())
    }

    async fn resume(&mut self, tools: &Tools, stripped: bool) -> Result<u32, Failure> {
        let takes_over = mem::take(&mut self.starts_over);
        self.unsaid = false;
        let entries = if self.setup.kind == Kind::Goal {
            compact::parsed_entries(&self.setup.goal_lines, 0)
        } else {
            compact::entries_from(self.services, self.turn, self.base)
                .await
                .map_err(Failure::store)?
        };
        let mut heard = compact::user_texts(&entries);
        let opening_missing = self.setup.kind == Kind::App
            && opener_missing(&self.setup.notes, &self.setup.said.text, &mut heard);
        self.refresh_protected_work()
            .await
            .map_err(Failure::store)?;
        // A turn that started without the check stays without it: its tools hold nothing back. Its requests then carry no
        // private feeling.
        let needs_check = self.held_outputs.is_some()
            && self
                .services
                .presend
                .needs_check(&self.setup.turn_context(self.turn))
                .await;
        let work_ends = needs_check && self.setup.work_ends_hold(self.services, self.turn).await;
        self.setup.presend_held = needs_check;
        self.stream.hold = needs_check;
        if let Some(outputs) = &self.held_outputs {
            outputs.set_active(needs_check && !work_ends);
        }
        if !needs_check {
            self.held = None;
        } else if self.held.is_none() {
            self.held = Some(kept::Held::new(work_ends));
        }
        let held = self.held.clone();
        (self.handle, self.reports) = launch(
            self.services,
            self.engine,
            self.turn,
            &mut self.setup,
            tools,
            held,
            takes_over,
        )
        .await?;
        // A call the engine before this one ran has no line to come, and the new engine counts its frames from the start.
        self.pending_tool_marks.clear();
        let mut steered = self.steered.clone();
        steered.retain(|steer| !take_heard(&mut heard, &steer.text));
        let mut said = u32::try_from(steered.len()).unwrap_or(u32::MAX);
        if opening_missing {
            said += 1;
            if self.setup.may_end_empty(self.turn) {
                self.handle.may_end_empty();
            }
            let mut said = self.setup.said.clone();
            if stripped {
                said.images.clear();
            }
            self.handle
                .say(said, When::Now, Some(self.setup.notes.clone()));
        } else if steered.is_empty() || !compact::ends_replied(&entries) {
            said += 1;
            self.retry(stripped);
        }
        for steer in steered {
            self.handle.say(steer, When::Now, None);
        }
        self.sent_background.clear();
        self.sent_background
            .extend(self.setup.background_ids.iter().copied());
        self.sent_background
            .extend(self.carried_background.iter().flat_map(|(ids, _)| ids));
        if self.setup.kind == Kind::App {
            self.push_background().await;
        }
        Ok(said)
    }

    async fn steers(
        &mut self,
        tools: &Tools,
        answers_in_flight: bool,
        engine_runs: bool,
        length: &mut Length<'_>,
    ) -> Result<Steered, Failure> {
        if self.turn.routine || self.setup.reset_reply || super::transfer_show::review(self.turn) {
            return Ok(Steered::default());
        }
        let stored = steer::take(self.services, self.turn, &self.setup.timezone).await?;
        if stored.is_empty() {
            return Ok(Steered::default());
        }
        // A steer can turn a social turn into protected work (`ref`/`answers`/`kind`), change the
        // subject into or out of a scoped term correction, or arrive after World is disabled or a
        // source changes, so reopen without the stale slot before delivery.
        let world_changed = self.world_recheck().hold(self.services, self.turn).await;
        let for_world = matches!(world_changed, Ok(Some(_)));
        let reopen = match world_changed {
            Ok(Some(hold)) => Ok(Some(hold)),
            Ok(None) => term_slot_changed(
                &self.services.store,
                self.turn,
                self.setup.term_slot_sent.as_deref(),
                self.setup.kind,
                self.setup.final_record,
            )
            .await
            .map(|changed| changed.then_some(Hold::Turn)),
            Err(failure) => Err(failure),
        };
        let reopen = match reopen {
            Ok(reopen) => reopen,
            Err(failure) => {
                // Every steer in `stored` is already committed; acknowledge it before propagating the slot-check error.
                for (steer, _) in stored {
                    steer.steered(self.turn.conversation);
                }
                return Err(failure);
            }
        };
        if let Some(hold) = reopen {
            let mut pending = Vec::with_capacity(stored.len());
            for (steer, words) in stored {
                self.steered.push(words);
                pending.push(steer);
            }
            // Never replace the runtime while tool/approval futures still hold its `c`/`a` IDs, or before it has read the
            // result of a call that ran. World state must not cut off a tool of its own either; a changed term does.
            let unread = matches!(&*length, Length::Covering { kept, .. }
                if kept.iter().any(|a| matches!(a, Answer::Result { .. })));
            let runs_a_call = for_world && engine_runs && self.stream.runs_a_call();
            if should_defer_world_reopen(
                answers_in_flight || unread || runs_a_call,
                matches!(*length, Length::Holding),
            ) {
                for steer in pending {
                    steer.steered(self.turn.conversation);
                }
                self.unsaid = true;
                // The pause comes after the result of a tool that runs, also when that tool leaves a process behind:
                // the message waits for it.
                self.handle
                    .hold(if runs_a_call { hold.now() } else { hold });
                let kept = match mem::replace(length, Length::Holding) {
                    Length::Covering { kept, .. } => kept,
                    _ => Vec::new(),
                };
                return Ok(Steered {
                    kept,
                    ..Steered::default()
                });
            }
            self.handle.ender().end(End::Reopened);
            while let Some(kept) = self.reports.recv().await {
                if let Report::End(end @ (End::Size | End::Store)) = kept.report {
                    for steer in pending {
                        steer.steered(self.turn.conversation);
                    }
                    self.discard_held_attempt();
                    return Err(ended_early(&end));
                }
            }
            self.discard_held_attempt();
            self.close_asks(length);
            let count = self.resume(tools, false).await;
            for steer in pending {
                steer.steered(self.turn.conversation);
            }
            let count = count?;
            return Ok(Steered {
                count,
                reopened: true,
                kept: Vec::new(),
            });
        }
        let count = u32::try_from(stored.len()).unwrap_or(u32::MAX);
        for (steer, words) in stored {
            let ack = steer.id();
            let conversation = self.turn.conversation;
            self.steered.push(words.clone());
            // Acknowledge once the engine queues the steer, resolved in `pump` so held DB writes never stall it.
            let ready = self.handle.steer(words, ack);
            tokio::spawn(async move {
                let _ = ready.await;
                steer.steered(conversation);
            });
        }
        Ok(Steered {
            count,
            ..Steered::default()
        })
    }

    async fn keep_reads(&mut self, host: &Host<'_>, line: &str) {
        if self.reads.is_empty() {
            return;
        }
        let secrets = server_secrets(host);
        keep_reads(
            self.services,
            self.turn,
            &mut self.reads,
            &secrets,
            line,
            true,
        )
        .await;
    }

    async fn record(&mut self, usage: &Usage) -> Option<Value> {
        // Zero-token failed calls store no usage so they do not trip the next turn's compaction trigger.
        let object = (prompt_tokens(usage) + usage.output > 0)
            .then(|| model::usage_object(usage))
            .flatten();
        let evidence = cache::evidence(usage.cache.as_deref());
        let course = model::Course {
            started: SystemTime::UNIX_EPOCH + Duration::from_millis(usage.started_at),
            duration: Duration::from_millis(usage.duration_ms),
            first_token: usage.first_token_ms.map(Duration::from_millis),
            usage: object.clone(),
            failed: usage.failed,
            texts: None,
        };
        let (agent, turn) = (&self.turn.agent, self.turn.id);
        let purpose = match self.setup.kind {
            _ if usage.subagent => Purpose::Subagent { agent, turn },
            Kind::App => Purpose::Turn { agent, turn },
            Kind::Goal => Purpose::GoalTurn {
                agent,
                turn,
                digest: self.setup.digest.as_ref(),
            },
        };
        let res = self
            .turn
            .scoped(&self.services.store, async |tx| {
                let choice = usage
                    .reasoning_effort
                    .as_deref()
                    .zip(usage.selection.as_deref())
                    .filter(|_| usage.subagent);
                let row = model::CacheRow {
                    conversation: self.turn.conversation,
                    evidence: &evidence,
                };
                model::record(tx, purpose, &usage.model, &course, choice, Some(row)).await
            })
            .await;
        if let Err(error) = res {
            eprintln!("lina-core: a model call's row is not written: {error}");
        }
        object
    }
}

/// The secrets of the turn's servers, the longest first, so one that holds another is masked whole.
fn server_secrets(host: &Host<'_>) -> Vec<String> {
    let mut secrets: Vec<String> = host
        .servers
        .values()
        .flat_map(|a| a.secrets.iter().cloned())
        .collect();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets
}

/// What the engine reported of a call's reads, held until the call's row is stored.
enum Fetched {
    Read(frame::Read),
    Failed(frame::ReadFailed),
}

/// Without `kept` it only notes that the turn has read something from outside.
async fn keep_reads(
    services: &Services,
    turn: &Turn,
    pending_reads: &mut HashMap<String, Vec<Fetched>>,
    secrets: &[String],
    line: &str,
    kept: bool,
) {
    if pending_reads.is_empty() {
        return;
    }
    for row in lines::derive(line, None) {
        let Derived::Tool { call_id, .. } = row else {
            continue;
        };
        let Some(reads) = pending_reads.remove(&call_id) else {
            continue;
        };
        for fetched in reads {
            let read = match fetched {
                Fetched::Read(read) => read,
                Fetched::Failed(failed) => {
                    if kept {
                        keep_failed_read(services, turn, &call_id, failed, secrets).await;
                    }
                    continue;
                }
            };
            // An MCP answer is a web page too, but its address is only what the model asked that server for.
            let page = read.kind == sources::Kind::WebPage && read.tool == "read";
            let blank = matches!(&read.body, Body::Text { text } if text.is_empty());
            let outside =
                (read.kind != sources::Kind::File && !(page && blank)).then(|| read.tool.clone());
            let secrets = secrets.to_vec();
            let told = read.told();
            let orig = tokio::task::spawn_blocking(move || original(read, &secrets))
                .await
                .expect("masking a text does not panic");
            let res = turn
                .scoped(&services.store, async |tx| {
                    if let Some(tool) = &outside {
                        tx.execute(OUTSIDE, &[&turn.id, tool, &call_id]).await?;
                    }
                    let row = tx.query_one(READ_ROW, &[&turn.id, &call_id]).await?;
                    let (message, forgotten) = (row.get(0), row.get(1));
                    if forgotten || !kept {
                        return Ok(());
                    }
                    let repeated = if page {
                        sources::keep_page(tx, turn, message, &call_id, &orig, told).await?
                    } else {
                        sources::keep(tx, turn, message, &orig).await?
                    };
                    if let Some(source) = repeated {
                        tx.execute(REPEATED_READ, &[&message, &source]).await?;
                    }
                    Ok(())
                })
                .await;
            if let Err(error) = res {
                eprintln!("lina-core: a read's source is not written: {error}");
            }
        }
    }
}

async fn keep_failed_read(
    services: &Services,
    turn: &Turn,
    call_id: &str,
    mut failed: frame::ReadFailed,
    secrets: &[String],
) {
    failed.source = address(secrets, &failed.source);
    failed.final_url = failed.final_url.map(|url| address(secrets, &url));
    let res = turn
        .scoped(&services.store, async |tx| {
            let row = tx.query_one(READ_ROW, &[&turn.id, &call_id]).await?;
            if row.get(1) {
                return Ok(());
            }
            sources::keep_failed(tx, turn, row.get(0), call_id, &failed).await
        })
        .await;
    if let Err(error) = res {
        eprintln!("lina-core: a failed read is not written: {error}");
    }
}

fn address(secrets: &[String], url: &str) -> String {
    redact::file_content(
        &redact::exact(secrets, &redact::url_credentials(url)),
        false,
    )
}

fn original(mut read: frame::Read, secrets: &[String]) -> Original {
    let secret =
        read.kind == sources::Kind::File && policy::read::is_secret_file(Path::new(&read.source));
    read.mask(|text| {
        redact::file_content(&redact::key_blocks(&redact::exact(secrets, text)), secret)
    });
    let origin = match read.kind {
        sources::Kind::WebPage => address(secrets, &read.source),
        sources::Kind::ToolResult | sources::Kind::File => {
            redact::file_content(&redact::exact(secrets, &read.source), false)
        }
    };
    for entry in read.feed.iter_mut().flat_map(|feed| &mut feed.entries) {
        entry.key = entry.key.as_deref().map(|key| address(secrets, key));
        entry.link = entry.link.as_deref().map(|link| address(secrets, link));
    }
    let held = match read.body {
        Body::Text { text } => Held::text(text),
        Body::Digest { sha256, bytes } => Held::Reference { sha256, bytes },
    };
    Original {
        kind: read.kind,
        origin,
        held,
        final_url: read.final_url.map(|url| address(secrets, &url)),
        feed: read.feed,
    }
}

fn prompt_tokens(usage: &Usage) -> u64 {
    usage.input + usage.cache_read + usage.cache_write
}

fn too_long(failed: &frame::Failed) -> bool {
    let msg = failed.message.to_lowercase();
    matches!(failed.status, Some(400 | 413))
        && (msg.contains("context_length_exceeded")
            || model::TOO_LONG.iter().any(|w| msg.contains(w)))
}

const ENGINE_ERROR_NAME_LIMIT: usize = 64;
const ENGINE_ERROR_MESSAGE_LIMIT: usize = 512;

fn clean_engine_error_part(raw: &str, limit: usize) -> String {
    // Strip dropped controls before masking so they cannot split a secret, while keeping
    // line ends and tabs until after masking so multi-line key blocks stay intact.
    // Mask before cutting so a secret straddling the length limit cannot survive in part.
    let cleaned = redact::strip_dropped_controls(raw);
    let masked = redact::stored(&redact::cut_key_blocks(&cleaned));
    let one_line = masked
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' | '\u{2028}' | '\u{2029}' => ' ',
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&one_line, limit)
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn engine_error_text(name: &str, message: &str) -> String {
    let name = clean_engine_error_part(name, ENGINE_ERROR_NAME_LIMIT);
    let message = clean_engine_error_part(message, ENGINE_ERROR_MESSAGE_LIMIT);
    match (name.is_empty(), message.is_empty()) {
        (false, false) => format!("the engine session ended: engine ({name}): {message}"),
        (false, true) => format!("the engine session ended: engine ({name})"),
        (true, false) => format!("the engine session ended: engine: {message}"),
        (true, true) => "the engine session ended: engine".to_owned(),
    }
}

fn ended_early(end: &End) -> Failure {
    match end {
        End::Store => fail(Cause::Store, STORE_FAILED),
        End::Engine { name, message } => fail(Cause::EndedEarly, engine_error_text(name, message)),
        _ => fail(
            Cause::EndedEarly,
            format!("the engine session ended: {}", end.name()),
        ),
    }
}

fn settled(course: Course, outcome: Outcome, heard: bool) -> Ended {
    match (course, outcome) {
        (Course::Stopping(_), _) | (Course::Running, Outcome::Stopped) => Ended::Stopped,
        (Course::Running, Outcome::Completed) => Ended::Completed,
        (Course::Running, Outcome::RoundLimit) => Ended::RoundLimit,
        (Course::Running, Outcome::Failed(f)) => {
            let cause = match f.status {
                Some(400..=499) => Cause::Refused,
                _ if heard && f.model_call => Cause::EndedEarly,
                _ => Cause::Unreachable,
            };
            // With a status the message is the provider's own; without one it is the engine's word on the connection.
            let text = match f.status {
                Some(status) => failure::answered(status, cause, too_long(&f), &f.message),
                None => f.message,
            };
            Ended::Failed(fail(cause, text))
        }
        (
            Course::Running,
            Outcome::RateLimited {
                message,
                retry_after,
                model_call,
            },
        ) => {
            let cause = Cause::Limit {
                resets: retry_after.map(|w| SystemTime::now() + w),
            };
            let failure = fail(cause, failure::answered(429, cause, false, &message));
            if model_call && !heard && retry_after.is_some() {
                Ended::UnansweredLimit(failure)
            } else {
                Ended::Failed(failure)
            }
        }
    }
}

fn msg_started(id: String, label: Option<String>) -> Frame {
    Frame::MessageStarted {
        id,
        pointer: None,
        call_id: None,
        label,
    }
}

async fn store_replacement(
    tx: &Transaction<'_>,
    session: &lines::Conversation,
    rows: Rows,
    model: &str,
    text: &str,
) -> Result<(), StoreError> {
    let at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let parent = match rows.fresh {
        true => Value::Null,
        false => lines::read(tx, session)
            .await?
            .iter()
            .rev()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find_map(|e| e.get("id").cloned())
            .unwrap_or(Value::Null),
    };
    let entry = Uuid::new_v4().simple().to_string()[..8].to_owned();
    let when = chrono::DateTime::from_timestamp_millis(at).unwrap_or_default();
    let message = before::assistant(
        vec![json!({"type": "text", "text": text})],
        model,
        "stop",
        at,
    );
    let line = json!({
        "type": "message",
        "id": entry,
        "parentId": parent,
        "timestamp": when.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        "message": message,
    })
    .to_string();
    match rows.fresh {
        true => lines::derived(tx, session, Some(rows), &[line]).await,
        false => lines::append(tx, session, Some(rows), &line).await,
    }
}

/// Whether `line` is what a forget has left of `sent`: words of it, in their order. Only the end of a line loses its full
/// stops, and a forget can make another word the last one.
fn is_left_of(line: &str, sent: &str) -> bool {
    let words = |text: &'_ str| -> Vec<String> {
        let words = text.split_whitespace();
        words
            .map(|word| word.trim_end_matches('.').to_owned())
            .collect()
    };
    let mut sent = words(sent).into_iter();
    words(line)
        .into_iter()
        .all(|word| sent.any(|said| said == word))
}

/// Records which inner notes shaped the reply being stored, with the words each note still has. A note whose message was
/// forgotten since, and so is not in `live`, gets no receipt. The caller holds the forget lock, so no note loses words
/// until the receipts are in.
async fn record_inner(
    tx: &Transaction<'_>,
    turn: &Turn,
    used: &[InnerUse],
    live: &HashSet<i64>,
) -> Result<(), StoreError> {
    if used.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = used.iter().map(|note| note.note_id.as_str()).collect();
    let current = crate::memory::inner::current_lines(tx, &ids).await?;
    let notes: Vec<crate::memory::reads::InnerNote> = used
        .iter()
        .filter(|note| note.source_message.is_none_or(|id| live.contains(&id)))
        .filter_map(|note| {
            let mut lines: Vec<String> = current
                .get(&note.note_id)?
                .iter()
                .map(|line| crate::permissions::redact::stored(line))
                .collect();
            // Each line of the note stands for one that was sent, so none is named twice.
            let left: Vec<String> = note
                .words
                .lines()
                .filter_map(|sent| {
                    let (at, _) = lines
                        .iter()
                        .enumerate()
                        .filter(|(_, line)| is_left_of(line, sent))
                        .max_by_key(|(_, line)| line.len())?;
                    Some(lines.remove(at))
                })
                .collect();
            (!left.is_empty()).then(|| crate::memory::reads::InnerNote {
                id: note.note_id.clone(),
                words: left.join("\n"),
                source_message: note.source_message,
            })
        })
        .collect();
    crate::memory::reads::record_inner(tx, turn.id, &notes).await
}

#[expect(
    clippy::too_many_arguments,
    reason = "finalizes turn completion, optional held commit, and deferred label emission together"
)]
async fn completed(
    services: &Services,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
    started: &HashSet<String>,
    label: &Label,
    usage: Option<Value>,
    rounds_spent: bool,
    held_commit: Option<HeldCommit>,
    hold_reply: bool,
    scope: Option<Uuid>,
    files: &TurnFiles<'_>,
) -> bool {
    let session = turn.session();
    let committed = turn
        .scoped(&services.store, async |tx| {
            super::records::lock_to_erase(tx, turn.id).await?;
            let replaced = held_commit
                .as_ref()
                .is_some_and(|commit| commit.replacement.is_some());
            let mut saved_pointers = Vec::new();
            if let Some(commit) = &held_commit {
                let has_held_tools = commit.replacement.is_none()
                    && (!commit.racy_held_tools.is_empty() || !commit.held_tool_marks.is_empty());
                let has_inner = commit.replacement.is_none() && !commit.inner.is_empty();
                if commit.replacement.is_none() {
                    // Hold the forget scrub lock across commit_in_tx and mark() so a concurrent
                    // forget either commits before mark() or waits until held tool rows are visible
                    // to talk.forget_quoted_results. In the same way it either commits before
                    // record_inner reads the notes or waits until the receipts are visible to it.
                    // A held rewrite takes it too, which is too late once this transaction has
                    // events::LOCK.
                    tx.execute(crate::memory::forget::LOCK, &[]).await?;
                } else {
                    crate::talk::tool_calls::lock_forgets(tx, turn.id).await?;
                }
                let running = tx
                    .query_opt(
                        "SELECT 1 FROM talk.turns WHERE turn_id = $1 AND state = 'running' FOR UPDATE",
                        &[&turn.id],
                    )
                    .await?
                    .is_some();
                if running {
                    // Lock order: the messages the inner notes rest on, events::LOCK, then the conversation's row, which
                    // each stored line locks. An edit of a message holds its row while it waits for events::LOCK.
                    let cited: Vec<i64> = if has_inner {
                        commit
                            .inner
                            .iter()
                            .filter_map(|note| note.source_message)
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let live = super::records::lock_live(tx, &cited).await?;
                    tx.execute(events::LOCK, &[]).await?;
                    tx.execute("SAVEPOINT presend_commit", &[]).await?;
                    if let Some(text) = &commit.replacement {
                        store_replacement(tx, &session, commit.rows, &commit.model, text).await?;
                    } else {
                        record_inner(tx, turn, &commit.inner, &live).await?;
                        if let Some(held) = &commit.held {
                            let (fit, settled_calls) = held
                                .commit_in_tx(tx, &session, Some(commit.rows), commit.fresh)
                                .await?;
                            if fit != Fit::Applied {
                                tx.execute("ROLLBACK TO SAVEPOINT presend_commit", &[])
                                    .await?;
                                tx.execute("RELEASE SAVEPOINT presend_commit", &[]).await?;
                                return Ok(Err(ended_early(&End::Size)));
                            }
                            for (call_id, record) in &commit.pending_calls {
                                if settled_calls.contains(call_id) {
                                    crate::talk::tool_calls::mark_done(
                                        tx,
                                        turn.conversation,
                                        record,
                                        turn.id,
                                    )
                                    .await?;
                                }
                            }
                            crate::talk::settle_turn_calls(tx, turn.id).await?;
                        }
                        if has_held_tools {
                            // Read forget_mark() in a separate statement after commit_in_tx so
                            // any forget committed before or during commit_in_tx is observed.
                            let current = crate::memory::forget::mark(tx).await?;
                            for (entry_id, call_id, uid) in &commit.racy_held_tools {
                                scrub_racy_tool_result_in_tx(
                                    tx,
                                    turn.agent.as_str(),
                                    turn.conversation,
                                    uid,
                                    entry_id,
                                    call_id,
                                    !commit.fresh,
                                )
                                .await?;
                            }
                            for (entry_id, call_id, uid, mark) in &commit.held_tool_marks {
                                if *mark != current {
                                    scrub_racy_tool_result_in_tx(
                                        tx,
                                        turn.agent.as_str(),
                                        turn.conversation,
                                        uid,
                                        entry_id,
                                        call_id,
                                        !commit.fresh,
                                    )
                                    .await?;
                                }
                            }
                        }
                        if !commit.outputs.reports.is_empty()
                            || !commit.outputs.view_cards.is_empty()
                            || !commit.outputs.notices.is_empty()
                        {
                            let item = session::of_conversation(tx, turn.conversation)
                                .await?
                                .map(|g| g.id.0);
                            for report in &commit.outputs.reports {
                                let report_images: Vec<crate::goals::ReportImage<'_>> = report
                                    .images
                                    .iter()
                                    .map(|image| crate::goals::ReportImage {
                                        media: image.media,
                                        bytes: &image.bytes,
                                    })
                                    .collect();
                                let report_id = crate::goals::report_save_with_id(
                                    tx,
                                    &turn.agent,
                                    turn.conversation,
                                    &report.id,
                                    &crate::goals::NewReport {
                                        title: &report.title,
                                        summary: &report.summary,
                                        body: &report.body,
                                        images: &report_images,
                                        item,
                                    },
                                )
                                .await?;
                                let message = point::report_message(
                                    tx,
                                    turn.conversation,
                                    turn.id,
                                    &report_id,
                                    &report.line,
                                )
                                .await?;
                                saved_pointers.push((
                                    message,
                                    Pointer::to(PointerKind::Report, report_id),
                                    report.line.clone(),
                                    report.call_id.clone(),
                                ));
                            }
                            for card in &commit.outputs.view_cards {
                                let (message, pointer) = point::view_card(
                                    tx,
                                    turn.conversation,
                                    turn.id,
                                    &card.view,
                                    &card.title,
                                    &card.line,
                                )
                                .await?;
                                saved_pointers.push((
                                    message,
                                    pointer,
                                    card.line.clone(),
                                    card.call_id.clone(),
                                ));
                            }
                            for notice in &commit.outputs.notices {
                                super::notice_add_with_id(
                                    tx,
                                    &turn.agent,
                                    notice.id,
                                    super::Notice::Word(&notice.line),
                                    item,
                                )
                                .await?;
                            }
                        }
                    }
                    tx.execute("RELEASE SAVEPOINT presend_commit", &[]).await?;
                } else {
                    crate::talk::settle_turn_calls(tx, turn.id).await?;
                }
            }
            let completed = super::complete(tx, turn, &usage).await?;
            if completed {
                files.remove_late(tx, turn).await?;
                session::limit_over(tx, turn).await?;
                if rounds_spent {
                    session::rounds_spent(tx, turn).await?;
                }
                events::append(tx, &turn.agent).await?;
                if !rounds_spent && super::transfer_show::review(turn) {
                    crate::goals::transfer::finish(tx, &turn.agent, turn.id).await?;
                }
            }
            let rows = tx.query(SAID, &[&turn.id]).await?;
            let mut resolved_label = None;
            if !replaced {
                if hold_reply
                    && scope.is_none()
                    && let Some(phrase) = label.owed(language(super::words(&turn.content)))
                    && let Some(row) = rows.first()
                {
                    let uid: String = row.get(1);
                    kinds::label(tx, &uid, &phrase).await?;
                    resolved_label = Some((uid, phrase));
                } else {
                    label.store(tx).await?;
                }
            }
            let final_answers: Vec<(i64, String)> = rows
                .iter()
                .filter(|r| r.get::<_, bool>(3))
                .map(|r| (r.get(0), r.get(2)))
                .collect();
            super::figures::check_turn(tx, turn, &final_answers).await?;
            if completed {
                let answer_text = if !final_answers.is_empty() {
                    final_answers
                        .iter()
                        .map(|(_, text)| text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    rows.iter()
                        .map(|r| r.get::<_, String>(2))
                        .filter(|t| !t.trim().is_empty())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                if !answer_text.trim().is_empty() {
                    crate::goals::ledger::record_direct_answer_for_turn(tx, turn.id, &answer_text)
                        .await?;
                }
            }
            let said: Vec<(String, String)> = rows.iter().map(|r| (r.get(1), r.get(2))).collect();
            Ok(Ok((
                said,
                super::last(tx, turn).await?,
                resolved_label,
                saved_pointers,
            )))
        })
        .await;
    let (said, last, resolved_label, saved_pointers) = match committed {
        Ok(Ok(c)) => c,
        Ok(Err(failure)) => {
            super::fail(&services.store, turn, &failure, false, files).await;
            end_frames(frames, Frame::Error(failure));
            return false;
        }
        Err(error) => {
            let failure = Failure::store(error);
            super::fail(&services.store, turn, &failure, false, files).await;
            end_frames(frames, Frame::Error(failure));
            return false;
        }
    };
    for (message, pointer, line, call_id) in saved_pointers {
        super::pointed(frames, message, pointer, &line, Some(call_id), None);
    }
    for (uid, content) in said {
        if !started.contains(&uid) {
            let msg_label = resolved_label
                .as_ref()
                .filter(|(labeled, _)| labeled == &uid)
                .map(|(_, phrase)| phrase.clone());
            send(frames, msg_started(uid.clone(), msg_label));
            send(
                frames,
                Frame::AssistantDelta {
                    message_id: uid.clone(),
                    delta: content.clone(),
                },
            );
        }
        send(
            frames,
            Frame::AssistantCompleted {
                message_id: uid,
                content,
            },
        );
    }
    end_frames(
        frames,
        Frame::RunCompleted {
            message_id: last.unwrap_or_else(|| turn.message.clone()),
            usage,
        },
    );
    true
}

/// Makes a stopped turn's stored answers keep only what the stream sent of them (lina#286): the line of an answer the
/// engine wrote after the stop came already cut to it (`talk::kept`), and one the engine never wrote is added as the
/// stream sent it.
async fn keep_said(
    services: &Services,
    turn: &Turn,
    rows: Rows,
    model: &str,
    late: Vec<String>,
    mut said: HashMap<String, String>,
) {
    let session = turn.session();
    for line in &late {
        if let Some(id) = serde_json::from_str(line)
            .ok()
            .as_ref()
            .and_then(lines::answer)
        {
            said.remove(&id);
        }
    }
    let kept = turn
        .scoped(&services.store, async |tx| {
            for (id, mut text) in said.into_iter().filter(|(_, t)| !t.trim().is_empty()) {
                if let Some((end, _)) = text.char_indices().nth(KEPT_CHARS) {
                    text.truncate(end);
                }
                let at: i64 = id.parse().unwrap_or_default();
                let parent = match rows.fresh {
                    true => Value::Null,
                    false => lines::read(tx, &session).await?.iter().rev()
                        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                        .find_map(|e| e.get("id").cloned())
                        .unwrap_or(Value::Null),
                };
                let entry = Uuid::new_v4().simple().to_string()[..8].to_owned();
                let when = chrono::DateTime::from_timestamp_millis(at).unwrap_or_default();
                let message = before::assistant(vec![json!({"type": "text", "text": text})], model, "aborted", at);
                let line = json!({"type": "message", "id": entry, "parentId": parent,
                    "timestamp": when.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(), "message": message}).to_string();
                match rows.fresh {
                    true => lines::derived(tx, &session, Some(rows), &[line]).await?,
                    false => lines::append(tx, &session, Some(rows), &line).await?,
                }
            }
            Ok(())
        })
        .await;
    if let Err(error) = kept {
        crate::store::report(&error);
    }
}

/// Preserves unsaved says and (on stop) partial aborted text in session lines for the next turn's request.
async fn carry(services: &Services, turn: &Turn, said: Option<(usize, Vec<Words>)>, stopped: bool) {
    let session = turn.session();
    let kept = turn
        .scoped(&services.store, async |tx| {
            if matches!(turn.mode, Mode::Goal { .. }) || super::kind(tx, turn).await? == Kind::Goal {
                return Ok(());
            }
            // Before the read, so no forget commits between it and the lines written from it.
            tx.execute(crate::memory::forget::LOCK, &[]).await?;
            let mut stored = lines::read(tx, &session).await?;
            let seeded = stored.is_empty();
            if seeded {
                let seq: i64 = tx.query_one(SEQ, &[&turn.id]).await?.get(0);
                stored = before::image(tx, turn.conversation, Some(seq)).await?.lines;
                lines::seed(tx, &session, &stored).await?;
            }
            let (base, says) = match said {
                Some((_, says)) if seeded => (stored.len(), says),
                Some(said) => said,
                None => (stored.len(), tx.query(OPENING, &[&turn.id]).await?.iter().map(words).collect()),
            };
            let own = compact::parsed_entries(&stored, base);
            let mut heard = compact::user_texts(&own);
            let at = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
            let timestamp = chrono::DateTime::from_timestamp_millis(at)
                .expect("now is within chrono's range")
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string();
            let mut messages: Vec<Value> = Vec::new();
            for say in says {
                if !take_heard(&mut heard, &say.text) {
                    let content: Vec<Value> = iter::once(json!({"type": "text", "text": say.text}))
                        .chain(say.images.iter().map(|url| before::image_block(url)))
                        .collect();
                    messages.push(json!({"role": "user", "content": content, "timestamp": at}));
                }
            }
            if stopped
                && let Some(cut) = own
                    .iter()
                    .rev()
                    .find(|e| e["type"] == "message" && e["message"]["role"] == "assistant" && e["message"]["stopReason"] == "aborted")
                    .and_then(|e| mended(&e["message"]))
            {
                messages.push(cut);
            }
            let mut parent = stored
                .iter()
                .rev()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .find(|e| e.get("parentId").is_some())
                .map_or(Value::Null, |e| e["id"].clone());
            let lines: Vec<String> = messages
                .into_iter()
                .map(|message| {
                    let id = Uuid::new_v4().simple().to_string()[..8].to_owned();
                    let line = json!({"type": "message", "id": id, "parentId": parent, "timestamp": timestamp, "message": message});
                    parent = json!(id);
                    line.to_string()
                })
                .collect();
            lines::carry(tx, &session, &lines).await
        })
        .await;
    if let Err(error) = kept {
        crate::store::report(&error);
    }
}

fn mended(message: &Value) -> Option<Value> {
    let parts: Vec<&Value> = message["content"]
        .as_array()?
        .iter()
        .filter(|p| p["type"] == "text" && p["text"].as_str().is_some_and(|t| !t.is_empty()))
        .collect();
    if parts.is_empty() {
        return None;
    }
    let mut mended = message.clone();
    mended["content"] = json!(parts);
    mended["stopReason"] = json!("stop");
    if let Some(fields) = mended.as_object_mut() {
        fields.remove("errorMessage");
        fields.remove("errorId");
    }
    Some(mended)
}

async fn interrupt(
    services: &Services,
    turn: &Turn,
    files: &TurnFiles<'_>,
    held_back: bool,
) -> String {
    let res = turn
        .scoped(&services.store, async |tx| {
            super::records::lock_to_erase(tx, turn.id).await?;
            crate::talk::tool_calls::lock_forgets(tx, turn.id).await?;
            // Withdraw opened cards before updating turn state (goals mutations take events lock first).
            crate::talk::tool_calls::withdraw(tx, turn.id).await?;
            super::approval::interrupted(tx, turn.id).await?;
            if held_back {
                super::awaiting::held_back(tx, turn).await?;
            } else {
                super::awaiting::stopped(tx, turn).await?;
            }
            if super::interrupted(tx, turn).await? {
                files.remove_late(tx, turn).await?;
                events::append(tx, &turn.agent).await?;
            }
            super::last(tx, turn).await
        })
        .await;
    match res {
        Ok(last) => last.unwrap_or_else(|| turn.message.clone()),
        Err(error) => {
            crate::store::report(&error);
            turn.message.clone()
        }
    }
}

fn clear_held_state(
    held: Option<&kept::Held>,
    held_outputs: Option<&HeldOutputs>,
    deferred_read_lines: &mut Vec<String>,
    held_background: &mut Vec<(Vec<Uuid>, u64)>,
    stream: &mut Stream<'_>,
) {
    if held.is_none() && held_outputs.is_none() {
        return;
    }
    if let Some(held) = held {
        held.discard();
        // Without one the stream sent what it holds, though the turn began as one to check.
        if held.work_ends() {
            stream.discard_words();
        } else {
            stream.discard_held();
        }
    }
    if let Some(outputs) = held_outputs {
        outputs.discard();
    }
    deferred_read_lines.clear();
    held_background.clear();
}

#[cfg(test)]
mod tests {
    use super::{
        Allowed, Answer, Cause, ENGINE_ERROR_MESSAGE_LIMIT, ENGINE_ERROR_NAME_LIMIT, End,
        HeldOutputs, Label, STOPPED, Stream, changed_scoped_term, clear_held_state, ended_early,
        frame, kept_at_stop, opener_missing, redact, rewrite_goal_tool_lines, saved,
        scrub_tool_line_json, should_defer_world_reopen, tool_digests_stale, tool_result_digest,
    };
    use crate::store::AgentId;
    use crate::talk::Turn;
    use crate::talk::kept;
    use crate::talk::running::Running;
    use tokio::sync::mpsc;
    use uuid::Uuid;

    #[test]
    fn an_approval_kept_back_until_the_stop_goes_after_it_and_allows_nothing() {
        let verdict = |id: &str, verdict| Answer::Verdict {
            hold: None,
            id: id.into(),
            call: format!("call_{id}"),
            verdict,
            note: None,
            again: None,
            open: tokio::sync::watch::channel(()).1,
        };
        let block = |reason: &str| frame::Verdict::Block {
            reason: reason.into(),
        };
        let result = Answer::Result {
            hold: None,
            gate: false,
            id: "done".into(),
            text: "5".into(),
            is_error: false,
            note: None,
        };
        let (before, after) = kept_at_stop(vec![
            verdict("allowed", Ok(Allowed::unrecorded())),
            result,
            verdict("refused", Err("Not this file.".into())),
        ]);
        assert!(matches!(&before[..], [Answer::Result { id, .. }] if id == "done"));
        let after: Vec<_> = after
            .into_iter()
            .map(|answer| match answer {
                Answer::Verdict { id, verdict, .. } => (id, frame::Verdict::from(verdict)),
                Answer::Result { id, .. } => panic!("the result {id} goes after the stop"),
            })
            .collect();
        assert_eq!(
            after,
            [
                ("allowed".to_owned(), block(STOPPED)),
                ("refused".to_owned(), block("Not this file.")),
            ]
        );
    }

    #[test]
    fn a_link_in_place_of_the_engines_result_folder_is_not_searched() {
        let home = std::env::temp_dir().join(format!("lina-saved-{}", Uuid::new_v4()));
        let conversation = Uuid::new_v4();
        let results = home.join(format!("scratch/{conversation}/tool-results"));
        std::fs::create_dir_all(&results).unwrap();
        assert!(saved(&home, conversation).contains(&results));

        let outside = home.join("outside");
        std::fs::rename(&results, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &results).unwrap();
        assert!(!saved(&home, conversation).contains(&results));
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn opener_missing_matches_notes_plus_text_and_consumes_only_once() {
        let mut persisted = vec!["head".to_owned(), "head\n\nhello".to_owned()];
        assert!(!opener_missing("head", "hello", &mut persisted));
        // Once consumed, a steer with the same body cannot pass as the opener.
        assert!(opener_missing("head", "hello", &mut persisted));
        let mut unpersisted = vec!["other".to_owned()];
        assert!(opener_missing("head", "hello", &mut unpersisted));
    }

    #[test]
    fn a_racy_remember_result_is_not_offered_for_a_second_try() {
        let line = |tool: &str| {
            serde_json::json!({"message": {"toolName": tool, "content": []}}).to_string()
        };
        assert!(scrub_tool_line_json(&line("search"), "Try again.").is_some());
        assert_eq!(scrub_tool_line_json(&line("remember"), "Try again."), None);
    }

    #[test]
    fn world_reopen_defers_while_answers_or_hold_are_active() {
        assert!(!should_defer_world_reopen(false, false));
        assert!(should_defer_world_reopen(true, false));
        assert!(should_defer_world_reopen(false, true));
        assert!(should_defer_world_reopen(true, true));
    }

    #[test]
    fn clear_held_state_preserves_unchecked_stream_and_clears_held_attempt() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let running = Running::default();
        let turn = Turn {
            agent: AgentId::new("alpha"),
            conversation: Uuid::new_v4(),
            id: Uuid::new_v4(),
            message: "m1".to_owned(),
            reset_for: None,
            content: String::new(),
            routine: false,
            mode: super::Mode::App,
        };
        let mut stream = Stream::new(&tx, &running, &turn);
        stream.started.insert("msg-1".to_owned());
        stream.label = Label::Given {
            uid: "msg-1".to_owned(),
            phrase: "Reviewing".to_owned(),
        };
        let mut deferred = vec!["tool-line".to_owned()];
        let mut held_background = vec![(vec![Uuid::new_v4()], 42)];

        clear_held_state(None, None, &mut deferred, &mut held_background, &mut stream);
        assert!(stream.started.contains("msg-1"));
        assert!(matches!(stream.label, Label::Given { .. }));
        assert_eq!(deferred, vec!["tool-line".to_owned()]);
        assert_eq!(held_background.len(), 1);

        // A turn that became work and is no longer checked has sent its words.
        let outputs = HeldOutputs::new(false);
        let (mut no_lines, mut no_background) = (Vec::new(), Vec::new());
        clear_held_state(
            None,
            Some(&outputs),
            &mut no_lines,
            &mut no_background,
            &mut stream,
        );
        assert!(stream.started.contains("msg-1"));

        let held = kept::Held::new(false);
        clear_held_state(
            Some(&held),
            None,
            &mut deferred,
            &mut held_background,
            &mut stream,
        );
        assert!(stream.started.is_empty());
        // The label is on a reply already sent; a held attempt gives none.
        assert!(matches!(stream.label, Label::Given { .. }));
        assert!(deferred.is_empty());
        assert!(held_background.is_empty());
    }

    #[test]
    fn tool_result_digest_tracks_delivered_content_against_redacted_store() {
        use sha2::{Digest, Sha256};
        use std::collections::HashMap;

        let agent = AgentId::new("beta");
        let conv = Uuid::new_v4();
        let turn_id = Uuid::new_v4();
        let line = serde_json::json!({
            "type": "message",
            "id": "tr1",
            "message": {
                "role": "toolResult",
                "toolCallId": "call_1",
                "toolName": "open",
                "content": [
                    {"type": "text", "text": "첫 줄\0"},
                    {"type": "text", "text": "secret line"}
                ],
                "isError": false
            }
        })
        .to_string();

        let (uid, delivered_sha) = tool_result_digest(&agent, conv, None, &line).unwrap();
        let expected_sha =
            base16ct::lower::encode_string(&Sha256::digest("첫 줄\nsecret line".as_bytes()));
        assert_eq!(uid, format!("agent:beta:{}:tr1:0", conv.simple()));
        assert_eq!(delivered_sha, expected_sha);

        let (scoped_uid, _) = tool_result_digest(&agent, conv, Some(turn_id), &line).unwrap();
        assert_eq!(
            scoped_uid,
            format!("agent:beta:{}:{}:tr1:0", conv.simple(), turn_id.simple())
        );

        for name in ["expand", "ask"] {
            let named_line = serde_json::json!({
                "type": "message",
                "id": format!("tr_{name}"),
                "message": {
                    "role": "toolResult",
                    "toolCallId": format!("call_{name}"),
                    "toolName": name,
                    "content": [{"type": "text", "text": "a body"}],
                    "isError": false
                }
            })
            .to_string();
            let (named_uid, _) = tool_result_digest(&agent, conv, None, &named_line).unwrap();
            assert_eq!(
                named_uid,
                format!("agent:beta:{}:tr_{name}:0", conv.simple())
            );
        }

        let other = serde_json::json!({
            "type": "message",
            "id": "tr2",
            "message": {
                "role": "toolResult",
                "toolCallId": "call_2",
                "toolName": "read",
                "content": [{"type": "text", "text": "ignored"}]
            }
        })
        .to_string();
        assert!(tool_result_digest(&agent, conv, None, &other).is_none());

        let stop_error = serde_json::json!({
            "type": "message",
            "id": "tr3",
            "message": {
                "role": "toolResult",
                "toolCallId": "call_3",
                "toolName": "search",
                "details": {"source": "assistant_stop_error"},
                "content": [{"type": "text", "text": "ignored"}]
            }
        })
        .to_string();
        assert!(tool_result_digest(&agent, conv, None, &stop_error).is_none());

        let redacted_sha =
            base16ct::lower::encode_string(&Sha256::digest("This item was forgotten.".as_bytes()));
        let mut seen = HashMap::new();
        seen.insert(uid.clone(), delivered_sha.clone());
        let mut current = HashMap::new();
        current.insert(uid.clone(), delivered_sha);
        current.insert("unseen".to_owned(), redacted_sha.clone());
        assert!(!tool_digests_stale(&seen, &current));

        current.insert(uid.clone(), redacted_sha);
        assert!(tool_digests_stale(&seen, &current));

        current.remove(&uid);
        assert!(tool_digests_stale(&seen, &current));
    }

    #[test]
    fn rewrite_goal_tool_lines_replaces_redacted_and_deleted_results_and_drops_details() {
        use std::collections::HashMap;

        let agent = AgentId::new("beta");
        let conv = Uuid::new_v4();
        let turn_id = Uuid::new_v4();
        let uid_for =
            |id: &str| format!("agent:beta:{}:{}:{id}:0", conv.simple(), turn_id.simple());
        let tool_line = |id: &str, name: &str, text: &str, details: serde_json::Value| {
            serde_json::json!({
                "type": "message",
                "id": id,
                "message": {
                    "role": "toolResult",
                    "toolCallId": format!("call_{id}"),
                    "toolName": name,
                    "content": [{"type": "text", "text": text}],
                    "details": details,
                    "isError": false
                }
            })
            .to_string()
        };

        let mut lines = vec![
            tool_line(
                "g1",
                "search",
                "secret hit",
                serde_json::json!({"raw": "secret"}),
            ),
            tool_line(
                "g2",
                "open",
                "deleted hit",
                serde_json::json!({"raw": "deleted"}),
            ),
            tool_line("g3", "open", "same hit", serde_json::json!({"kept": true})),
            tool_line(
                "g4",
                "read",
                "other tool",
                serde_json::json!({"kept": true}),
            ),
            tool_line(
                "g5",
                "search",
                "error placeholder",
                serde_json::json!({"source": "assistant_stop_error"}),
            ),
            tool_line(
                "g6",
                "search",
                "head\n[open msg:unchanged for the full result]\ntail",
                serde_json::json!({"kept": true}),
            ),
            tool_line(
                "g7",
                "expand",
                "expanded secret",
                serde_json::json!({"raw": "secret"}),
            ),
            tool_line(
                "g8",
                "ask",
                "answered secret",
                serde_json::json!({"raw": "secret"}),
            ),
        ];

        let mut stored = HashMap::new();
        stored.insert(
            uid_for("g1"),
            (
                "This item was forgotten.".to_owned(),
                "sha-redacted".to_owned(),
                false,
            ),
        );
        stored.insert(
            uid_for("g3"),
            ("same hit".to_owned(), "sha-same".to_owned(), false),
        );
        stored.insert(
            uid_for("g6"),
            ("full unchanged body".to_owned(), "sha-g6".to_owned(), false),
        );
        let mut prev_digests = HashMap::new();
        prev_digests.insert(uid_for("g1"), "sha-orig".to_owned());
        prev_digests.insert(uid_for("g3"), "sha-same".to_owned());
        prev_digests.insert(uid_for("g6"), "sha-g6".to_owned());

        assert!(rewrite_goal_tool_lines(
            &agent,
            conv,
            turn_id,
            &mut lines,
            &stored,
            Some(&prev_digests),
        ));

        let g1: serde_json::Value = serde_json::from_str(&lines[0]).unwrap();
        assert_eq!(
            g1["message"]["content"][0]["text"],
            "This item was forgotten."
        );
        assert!(g1["message"].get("details").is_none());

        let g2: serde_json::Value = serde_json::from_str(&lines[1]).unwrap();
        assert_eq!(
            g2["message"]["content"][0]["text"],
            "This item was forgotten."
        );
        assert!(g2["message"].get("details").is_none());

        let g3: serde_json::Value = serde_json::from_str(&lines[2]).unwrap();
        assert_eq!(g3["message"]["content"][0]["text"], "same hit");
        assert_eq!(g3["message"]["details"]["kept"], true);

        let g4: serde_json::Value = serde_json::from_str(&lines[3]).unwrap();
        assert_eq!(g4["message"]["content"][0]["text"], "other tool");

        let g5: serde_json::Value = serde_json::from_str(&lines[4]).unwrap();
        assert_eq!(g5["message"]["content"][0]["text"], "error placeholder");

        // Unchanged abbreviated result keeps both its abbreviation and details.
        let g6: serde_json::Value = serde_json::from_str(&lines[5]).unwrap();
        assert_eq!(
            g6["message"]["content"][0]["text"],
            "head\n[open msg:unchanged for the full result]\ntail"
        );
        assert_eq!(g6["message"]["details"]["kept"], true);

        // Second pass with updated digests is a no-op.
        prev_digests.insert(uid_for("g1"), "sha-redacted".to_owned());
        assert!(!rewrite_goal_tool_lines(
            &agent,
            conv,
            turn_id,
            &mut lines,
            &stored,
            Some(&prev_digests),
        ));

        // Once the stored hash changes, even an abbreviated result is replaced and stripped of details.
        stored.insert(
            uid_for("g6"),
            (
                "This item was forgotten.".to_owned(),
                "sha-g6-redacted".to_owned(),
                false,
            ),
        );
        assert!(rewrite_goal_tool_lines(
            &agent,
            conv,
            turn_id,
            &mut lines,
            &stored,
            Some(&prev_digests),
        ));
        let g6_after: serde_json::Value = serde_json::from_str(&lines[5]).unwrap();
        assert_eq!(
            g6_after["message"]["content"][0]["text"],
            "This item was forgotten."
        );
        assert!(g6_after["message"].get("details").is_none());
        for line in &lines[6..] {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            assert_eq!(
                entry["message"]["content"][0]["text"],
                "This item was forgotten."
            );
            assert!(entry["message"].get("details").is_none());
        }
    }

    #[test]
    fn changed_scoped_term_matches_only_successful_term_changes() {
        let ended = r#"{"id":"22222222-2222-4222-8222-222222222222","status":"ended","scope":"person+subject"}"#;
        let corrected = r#"{"corrected":true,"term_id":"22222222-2222-4222-8222-222222222222","subject":"결제 일정","avoid":"시간대","use":"구간","scope":"person+subject"}"#;
        assert!(changed_scoped_term("rule", false, ended));
        assert!(changed_scoped_term("rule", false, corrected));
        assert!(!changed_scoped_term("rule", true, ended));
        assert!(!changed_scoped_term("rule", true, corrected));
        assert!(!changed_scoped_term("forget", false, ended));
        assert!(!changed_scoped_term(
            "rule",
            false,
            r#"{"id":"22222222-2222-4222-8222-222222222222","status":"ended","scope":"agent"}"#
        ));
        assert!(!changed_scoped_term("rule", false, r#"{"corrected":true}"#));
        assert!(!changed_scoped_term(
            "rule",
            false,
            r#"{"id":"22222222-2222-4222-8222-222222222222","status":"active","scope":"person+subject"}"#
        ));
        assert!(!changed_scoped_term("rule", false, "not json"));
    }

    #[test]
    fn ended_early_formats_sanitizes_limits_and_masks_engine_errors() {
        let f = ended_early(&End::Engine {
            name: "failed".into(),
            message: "database is locked".into(),
        });
        assert_eq!(f.cause, Cause::EndedEarly);
        assert_eq!(
            f.text,
            "the engine session ended: engine (failed): database is locked"
        );

        assert_eq!(
            ended_early(&End::Engine {
                name: "failed".into(),
                message: "".into(),
            })
            .text,
            "the engine session ended: engine (failed)"
        );
        assert_eq!(
            ended_early(&End::Engine {
                name: "".into(),
                message: "boom".into(),
            })
            .text,
            "the engine session ended: engine: boom"
        );
        assert_eq!(
            ended_early(&End::Engine {
                name: "  \n\x07 ".into(),
                message: "\t\r\n".into(),
            })
            .text,
            "the engine session ended: engine"
        );

        let dirty = ended_early(&End::Engine {
            name: "bad\nname\r\t\x07\x1b[31m\x7f\u{0085}\u{2028}\u{2029}end".into(),
            message: "line1\nline2\r\nline3\0with\x07ctrl\u{2028}sep\u{2029}end".into(),
        });
        assert!(
            !dirty.text.chars().any(char::is_control),
            "{:?}",
            dirty.text
        );
        assert!(!dirty.text.contains('\u{2028}') && !dirty.text.contains('\u{2029}'));
        assert!(
            dirty.text.contains("(bad name [31m end)"),
            "{:?}",
            dirty.text
        );
        assert!(
            dirty.text.contains("line1 line2 line3withctrl sep end"),
            "{:?}",
            dirty.text
        );

        let long_name = "n".repeat(120);
        let long_msg = "m".repeat(700);
        let capped = ended_early(&End::Engine {
            name: long_name,
            message: long_msg,
        });
        let rest = capped
            .text
            .strip_prefix("the engine session ended: engine (")
            .unwrap();
        let (kept_name, kept_msg) = rest.split_once("): ").unwrap();
        assert_eq!(kept_name.chars().count(), ENGINE_ERROR_NAME_LIMIT);
        assert_eq!(kept_msg.chars().count(), ENGINE_ERROR_MESSAGE_LIMIT);
        assert!(kept_name.ends_with('…') && kept_msg.ends_with('…'));

        let sk = format!("sk-{}", "a".repeat(36));
        let url = "https://alice:TopSecretPass99@db.example.invalid/app";
        let (pem_begin, pem_end) = (
            ["-----BEGIN ", "PRIVATE KEY-----"].concat(),
            ["-----END ", "PRIVATE KEY-----"].concat(),
        );
        let pem_body = "c3ludGhldGljS2V5Qm9keU1hdGVyaWFs";
        let masked = ended_early(&End::Engine {
            name: format!("err {sk}"),
            message: format!(
                "{sk} {url} password=InlinePass99\n{pem_begin}\n{pem_body}\n{pem_end}"
            ),
        });
        for leaked in [
            sk.as_str(),
            &sk[..16],
            "TopSecretPass99",
            "InlinePass99",
            pem_body,
        ] {
            assert!(
                !masked.text.contains(leaked),
                "leaked {leaked:?}: {:?}",
                masked.text
            );
        }
        assert!(masked.text.contains(redact::SECRET), "{:?}", masked.text);
        assert!(masked.text.contains(redact::KEY_MASK), "{:?}", masked.text);

        // Unclosed private key block is still masked before collapsing lines.
        let unclosed = ended_early(&End::Engine {
            name: "failed".into(),
            message: format!("boom\n{pem_begin}\n{pem_body}"),
        });
        assert!(!unclosed.text.contains(pem_body), "{:?}", unclosed.text);
        assert!(
            unclosed.text.contains(redact::KEY_MASK),
            "{:?}",
            unclosed.text
        );

        // Secrets straddling the 512-char boundary are masked BEFORE cutting.
        let boundary_sk = format!("sk-{}", "b".repeat(40));
        let at_edge = ended_early(&End::Engine {
            name: "failed".into(),
            message: format!("{} {boundary_sk} tail", "x".repeat(503)),
        });
        assert!(
            !at_edge.text.contains(&boundary_sk) && !at_edge.text.contains(&boundary_sk[..7]),
            "{:?}",
            at_edge.text
        );
        let at_edge_msg = at_edge
            .text
            .strip_prefix("the engine session ended: engine (failed): ")
            .unwrap();
        assert_eq!(at_edge_msg.chars().count(), ENGINE_ERROR_MESSAGE_LIMIT);

        let boundary_url = "https://alice:BoundaryUrlSecret99@db.example.invalid/path";
        let url_edge = ended_early(&End::Engine {
            name: "failed".into(),
            message: format!("{} {boundary_url} tail", "x".repeat(492)),
        });
        assert!(
            !url_edge.text.contains("BoundaryUrlSecret99")
                && !url_edge.text.contains("BoundaryUrl")
                && !url_edge.text.contains("alice:Boun"),
            "{:?}",
            url_edge.text
        );
        assert!(url_edge.text.contains("***:***@"), "{:?}", url_edge.text);

        // Dropped control characters (NUL, ESC, DEL, C1) must be removed before masking
        // so they cannot split pattern secrets or multi-line key blocks.
        let split_sk = format!("sk-{}", "c".repeat(36));
        for sep in ["\0", "\x1b", "\x7f", "\u{0085}"] {
            let broken = format!("{}{sep}{}", &split_sk[..6], &split_sk[6..]);
            let res = ended_early(&End::Engine {
                name: format!("err {broken}"),
                message: format!("msg {broken}"),
            });
            assert!(
                !res.text.chars().any(char::is_control),
                "sep={sep:?} ctrl leaked: {:?}",
                res.text
            );
            for leaked in [split_sk.as_str(), &split_sk[..12], &split_sk[..7]] {
                assert!(
                    !res.text.contains(leaked),
                    "sep={sep:?} leaked {leaked:?}: {:?}",
                    res.text
                );
            }
            assert!(
                res.text.contains("«redacted:"),
                "sep={sep:?} missing mask: {:?}",
                res.text
            );
        }

        let split_pem = format!(
            "-----BEGIN \x1bPRIVATE\x7f KEY-----\0\nc3ludGhldGlj\x1bS2V5\x7fQm9keU1hdGVyaWFs\n{pem_end}"
        );
        let pem_res = ended_early(&End::Engine {
            name: "failed".into(),
            message: format!("boom\n{split_pem}"),
        });
        assert!(
            !pem_res.text.chars().any(char::is_control),
            "{:?}",
            pem_res.text
        );
        assert!(
            !pem_res.text.contains(pem_body) && !pem_res.text.contains("c3ludGhldGlj"),
            "{:?}",
            pem_res.text
        );
        assert!(
            pem_res.text.contains(redact::KEY_MASK),
            "{:?}",
            pem_res.text
        );

        let split_boundary_sk = format!("sk-{}", "d".repeat(40));
        let split_boundary_input =
            format!("{}\x1b{}", &split_boundary_sk[..6], &split_boundary_sk[6..]);
        let split_edge = ended_early(&End::Engine {
            name: "failed".into(),
            message: format!("{} {split_boundary_input} tail", "x".repeat(503)),
        });
        assert!(
            !split_edge.text.chars().any(char::is_control),
            "{:?}",
            split_edge.text
        );
        for leaked in [
            split_boundary_sk.as_str(),
            &split_boundary_sk[..11],
            &split_boundary_sk[..7],
        ] {
            assert!(
                !split_edge.text.contains(leaked),
                "leaked {leaked:?}: {:?}",
                split_edge.text
            );
        }
        let split_edge_msg = split_edge
            .text
            .strip_prefix("the engine session ended: engine (failed): ")
            .unwrap();
        assert_eq!(split_edge_msg.chars().count(), ENGINE_ERROR_MESSAGE_LIMIT);
    }
}
