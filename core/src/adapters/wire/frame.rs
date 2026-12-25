//! The frames of the engine protocol and the decoder of the engine's lines. Pure: no I/O.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::permissions::redact;

/// Protocol version (both sides build from one tree, so nothing is negotiated).
pub const VERSION: u32 = 1;
pub const FRAME_LIMIT: usize = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[rustfmt::skip]
pub enum When { Now, After }

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words {
    pub text: String,
    pub images: Vec<String>,
}

impl<T: Into<String>> From<T> for Words {
    fn from(text: T) -> Self {
        Self {
            text: text.into(),
            images: Vec::new(),
        }
    }
}

/// Whether a tool's schema is in every model request (`Essential`) or the model finds it by search first (`Discoverable`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[rustfmt::skip]
pub enum ToolLoadMode { Essential, Discoverable }

/// The tool set a session offers; it fixes which of the core's tools are essential.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[rustfmt::skip]
pub enum ToolPackage { Conversation, Goal, Worker }

impl ToolPackage {
    pub fn load_mode(self, name: &str) -> ToolLoadMode {
        let essential: &[&str] = match self {
            Self::Conversation => &[
                "area_page",
                "clarify",
                "goal_open",
                "kind",
                "open",
                "remember",
                "request_parts",
                "rule",
                "search",
                "todo_open",
            ],
            Self::Goal => &[
                "area_page",
                "goal_set",
                "open",
                "plan",
                "rule",
                "search",
                "todo_open",
                "verify",
            ],
            Self::Worker => &["lina_recall", "lina_open", "lina_act"],
        };
        if essential.contains(&name) {
            ToolLoadMode::Essential
        } else {
            ToolLoadMode::Discoverable
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub load_mode: ToolLoadMode,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    pub api: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    pub context_window: u64,
    pub max_output: u64,
    pub reasoning: bool,
    /// Whether requests carry image parts; otherwise the engine sends a line in place of each.
    pub images: bool,
}

/// A model prints without its key, so no log of a frame holds one.
impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("id", &self.id)
            .field("api", &self.api)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

pub const EFFORTS: &[&str] = &include!("../../../../contracts/models/efforts.json");

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[rustfmt::skip]
pub enum Effort { None, Minimal, Low, Medium, High, Xhigh, Max }

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a reasoning effort")]
pub struct UnknownEffort(pub String);

impl std::str::FromStr for Effort {
    type Err = UnknownEffort;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        use serde::de::value::{Error, StrDeserializer};
        Self::deserialize(StrDeserializer::<Error>::new(word))
            .map_err(|_| UnknownEffort(word.to_owned()))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct McpServer {
    pub name: String,
    #[serde(flatten)]
    pub transport: Transport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// How the server's tools load unless `tool_modes` names one.
    pub load_mode: ToolLoadMode,
    /// Overrides of `load_mode`, keyed by the tool's name on the MCP server.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub tool_modes: BTreeMap<String, ToolLoadMode>,
}

#[derive(Clone, PartialEq, Serialize)]
#[serde(untagged)]
#[rustfmt::skip]
pub enum Transport {
    Stdio {
        command: String,
        #[serde(skip_serializing_if = "Vec::is_empty")] args: Vec<String>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")] env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")] headers: BTreeMap<String, String>,
    },
}

/// Arguments, variables and headers may hold keys, so no log of a frame prints them.
impl fmt::Debug for Transport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stdio { command, .. } => f
                .debug_struct("Stdio")
                .field("command", command)
                .finish_non_exhaustive(),
            Self::Http { .. } => f.debug_struct("Http").finish_non_exhaustive(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Open {
    pub system_prompt: String,
    /// What the session's subagents get in place of `system_prompt`, when it holds something that is not for them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_prompt: Option<String>,
    pub tools: Vec<Tool>,
    pub models: Vec<Model>,
    pub model: String,
    pub effort: Effort,
    /// Conversation or run id sent to the gateway as `session-id`.
    pub session: String,
    pub mcp_servers: Vec<McpServer>,
    /// Command timeout in seconds (`--tool-limit`); 0 sets none.
    pub tool_limit: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub round_limit: Option<std::num::NonZeroU32>,
    /// The most UTF-8 bytes one tool result may take; the engine turns a larger one into the core's block of a preview and a path.
    pub result_max: usize,
    /// Skill variables passed on top of the cleared command environment.
    #[serde(skip_serializing_if = "CommandEnv::is_empty")]
    pub env: CommandEnv,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write: Option<String>,
    /// What the subagents of a turn may spend.
    pub subagents: Subagents,
    /// The agents `task` offers beside the engine's own.
    pub agents: Vec<Agent>,
    /// The file edit tool by model pattern, from the worker package's table (`goals::worker::EDIT_TOOLS`); a model no
    /// pattern matches keeps the engine's default edit tool.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub edit: BTreeMap<String, EditTool>,
    /// The engine compacts the session itself, as a worker run's one long turn needs; a conversation's compaction is
    /// the core's, so its `open` leaves the key out.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub compaction: bool,
    /// The engine sends `subagent` and `retry` frames only to a core that keeps them (a node's run activity).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub worker_activity: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub worker_commands: bool,
    /// The browser host this session drives with its `browser` tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<Browser>,
    /// Each HTTP request to a model carries an id of its own, which its `usage` frame says ([`Usage::request`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub request_ids: bool,
    /// Enable async jobs, shell auto-backgrounding, and core-owned detached subagent handoff.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub async_jobs: bool,
    /// Gives the session the `kernel` tool. Only a worker run has it: a conversation's commands are judged one by one
    /// and a goal turn runs no program, so their `open` leaves the key out (docs/core/engine.md#code-kernel).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_kernel: Option<CodeKernel>,
    /// The session goes on with a turn whose first engine was ended because the turn became work. What that engine left
    /// running lives until the next turn ends, as with one engine (lina#1955).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub takes_over: bool,
}

/// The limits of a session's code kernels (lina#2002).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeKernel {
    /// Memory each kernel process may allocate.
    pub memory_mib: u64,
    /// Processor time each kernel process may use before it is ended.
    pub cpu_seconds: u64,
    /// How long a call waits for its cell before the cell is detached.
    pub detach_ms: u64,
}

/// The browser host a session drives with its `browser` tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Browser {
    pub url: String,
    pub run: String,
}

/// A file edit tool other than the engine's default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditTool {
    /// The patch format some models were trained on (`*** Begin Patch`).
    ApplyPatch,
}

/// The engine holds each as a hard stop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Subagents {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, crate::settings::ModelChoice>,
    /// How deep subagents nest: a subagent at this depth starts no subagent.
    pub depth: u32,
    /// How many subagents of a turn run at the same time; more wait their turn.
    pub at_once: u32,
    /// How many model requests one subagent may make.
    pub answers: u32,
    /// How many model requests all subagents of one turn may make together.
    pub turn_requests: u32,
    /// Present when the core owns the turn boundary. Includes requests before this engine opened.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_requests_used: Option<u32>,
}

/// An agent `task` offers by name; its prompt is the role text of the subagent's block.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    pub description: String,
    pub prompt: String,
    /// Without a route, the usual size and session defaults apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<Route>,
}

/// The model an agent's subagents ask, and the one a subagent starts over on when the first is not served
/// (lina#166). Both are ids of `Open::models`; the engine refuses an `open` that names another.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawRoute")]
pub struct Route {
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    fallback: Option<String>,
}

#[derive(Deserialize)]
struct RawRoute {
    model: String,
    #[serde(default)]
    fallback: Option<String>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    #[error("a route names no model")]
    NoModel,
    #[error("the fallback of a route is its own model, {0}")]
    SameFallback(String),
}

impl Route {
    pub fn new(model: impl Into<String>, fallback: Option<String>) -> Result<Self, RouteError> {
        let model = model.into();
        if model.is_empty() || fallback.as_deref() == Some("") {
            return Err(RouteError::NoModel);
        }
        if fallback.as_deref() == Some(model.as_str()) {
            return Err(RouteError::SameFallback(model));
        }
        Ok(Self { model, fallback })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub fn fallback(&self) -> Option<&str> {
        self.fallback.as_deref()
    }
}

impl TryFrom<RawRoute> for Route {
    type Error = RouteError;

    fn try_from(raw: RawRoute) -> Result<Self, Self::Error> {
        Self::new(raw.model, raw.fallback)
    }
}

/// Command environment variables; values are secrets, so Debug prints only keys.
#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(transparent)]
pub struct CommandEnv(pub BTreeMap<String, String>);

impl CommandEnv {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for CommandEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.0.keys()).finish()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
#[rustfmt::skip]
pub enum Verdict { Allow, Block { reason: String } }

/// How far a `hold` reaches, the least first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Hold {
    /// The session's own next request. What it delegated goes on, and so does a process its shell left behind, which puts
    /// the pause off.
    Session,
    /// As `Session`, but no process puts the pause off.
    SessionNow,
    /// Also the next request of each running subagent.
    Turn,
    /// As `Turn`, but no process puts the pause off.
    Now,
}

impl Hold {
    /// The same reach, but no process puts the pause off.
    pub fn now(self) -> Self {
        match self {
            Self::Session | Self::SessionNow => Self::SessionNow,
            Self::Turn | Self::Now => Self::Now,
        }
    }

    pub(super) fn frame(self) -> ToEngine {
        ToEngine::Hold {
            hard: matches!(self, Self::SessionNow | Self::Now),
            keep_subagents: matches!(self, Self::Session | Self::SessionNow),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[rustfmt::skip]
pub enum ToEngine {
    Line { line: String },
    Open { version: u32, #[serde(flatten)] open: Box<Open> },
    Note { note_id: uuid::Uuid, text: String },
    Say {
        text: String,
        #[serde(skip_serializing_if = "Vec::is_empty")] images: Vec<String>,
        when: When,
        /// Prepended before `text` in the user message on the turn-opening say.
        #[serde(skip_serializing_if = "Option::is_none")] notes: Option<String>,
        /// The turn this say opens may end with no words: the engine does not ask the model again for a reply.
        #[serde(skip_serializing_if = "std::ops::Not::not")] may_end_empty: bool,
        /// When set on a steering `say`, the engine replies with `steered` carrying the same id once queued.
        #[serde(skip_serializing_if = "Option::is_none")] ack: Option<uuid::Uuid>,
    },
    Stop,
    /// `false` drops image parts from this and all later requests of the session.
    Retry {
        #[serde(skip_serializing_if = "Option::is_none")] images: Option<bool>,
        /// As on `say`: a turn run again on a fresh engine may still end with no words.
        #[serde(skip_serializing_if = "std::ops::Not::not")] may_end_empty: bool,
    },
    /// Pause before the next model request and emit `held`; dropped if the turn settles first.
    /// When `hard` is true, stop immediately even while background shell processes run.
    /// When `keep_subagents` is true, running subagents go on, and the pause comes once they have ended.
    Hold {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hard: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        keep_subagents: bool,
    },
    /// `note` is the core's own text after the result, as a part of its own.
    /// When `gate` is true, the engine waits for `continue` (or `hold`) before its next model request.
    ToolResult {
        id: String,
        text: String,
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        gate: bool,
    },
    /// `note` follows the result of an allowed call. `gate` is as on `tool_result`, for the result the engine's own tool gives.
    Verdict {
        id: String,
        #[serde(flatten)] verdict: Verdict,
        #[serde(skip_serializing_if = "Option::is_none")] note: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")] gate: bool,
    },
    Masked { id: String, texts: Vec<String> },
    /// The core counted the call of the subagent's `unasked` frame `id`; the subagent's next model request waits for it.
    Counted { id: String },
    /// The core persisted and revalidated the result of the call whose gated `tool_result` or `verdict` was `id`; the
    /// next model request may run.
    Continue { id: String },
    /// Core accepted or refused a detached subagent requested by `detach_task`.
    DetachAccepted {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        job_id: Option<uuid::Uuid>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    /// Detached job results queued for delivery at the next tool boundary (never mid-generation).
    BackgroundResult { items: Vec<BackgroundItem> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[rustfmt::skip]
pub enum BackgroundStatus { Completed, Failed }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackgroundItem {
    pub id: uuid::Uuid,
    pub label: String,
    pub status: BackgroundStatus,
    pub text: String,
    pub observed_at: u64,
    pub queued_at: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct DetachTask {
    pub id: String,
    pub call: String,
    pub label: String,
    pub task: String,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub agent_prompt: Option<String>,
    #[serde(default)]
    pub size: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct BackgroundDelivered {
    pub ids: Vec<uuid::Uuid>,
    pub delivered_at: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Call {
    pub id: String,
    pub call: String,
    pub tool: String,
    pub arguments: Map<String, Value>,
    /// A call of a subagent the `task` tool started, which the core holds to what a subagent may use.
    #[serde(default)]
    pub subagent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[rustfmt::skip]
pub enum Tier { Read, Write, Exec }

/// Engine tool authorization request; targets are resolved by the engine so the core never parses tool args.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Ask {
    pub id: String,
    pub call: String,
    pub tool: String,
    pub arguments: Map<String, Value>,
    pub tier: Tier,
    pub targets: Option<Vec<String>>,
    pub server: Option<String>,
    /// Asked for a subagent the `task` tool started.
    #[serde(default)]
    pub subagent: bool,
    /// Asks about the files a running search found, not about a call: the count of repeats leaves it out.
    #[serde(default)]
    pub search: bool,
}

/// What a server of `open` listed when the session connected to it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct McpListed {
    pub server: String,
    /// False when the server did not connect.
    pub ok: bool,
    pub tools: Vec<ListedTool>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ListedTool {
    pub name: String,
    pub read_only: bool,
}

/// A call that failed before any gate asked about it (an unknown tool, arguments its schema refused).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Unasked {
    pub call: String,
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
    #[serde(default)]
    pub subagent: bool,
    /// A subagent's frame carries one: the core answers it with `counted` (lina#844).
    #[serde(default)]
    pub id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenField {
    Input,
    Output,
    CacheRead,
    CacheWrite,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub model: String,
    #[serde(default)]
    pub measured: bool,
    #[serde(default)]
    pub provided: Vec<TokenField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens: Option<u64>,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    #[serde(default, deserialize_with = "read_cost")]
    pub cost: Option<f64>,
    pub started_at: u64,
    pub duration_ms: u64,
    pub first_token_ms: Option<u64>,
    pub failed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<String>,
    #[serde(default)]
    pub subagent: bool,
    /// A summary request of the engine's own compaction: spent on the turn, but no answer of it.
    #[serde(default)]
    pub compaction: bool,
    /// What the gateway reported of the request's prompt cache, field by field; none when it reported nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<Box<CacheReport>>,
    /// The id the engine sent the HTTP request under, only with `request_ids`. The node's journal takes it as the
    /// request's id, so it is never written beside that.
    #[serde(default, skip_serializing)]
    pub request: Option<Box<uuid::Uuid>>,
    /// The model the gateway's response named, only when it named one: what the gateway says answered, which may be
    /// the requested `model` echoed back, never a model the engine put in its place (lina#166).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_model: Option<Box<str>>,
    /// How a failed request failed, as the engine sorted it; none for a request that did not fail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureKind>,
    /// The HTTP status the gateway itself gave a failed request, as the core's relay saw it; none when the gateway gave
    /// none, so a `502` of the relay's own is never here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
}

// The node's journal flattens this record, which buffers a fractional cost as an arbitrary-precision JSON number.
fn read_cost<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    let Some(cost) = Option::<serde_json::Number>::deserialize(d)? else {
        return Ok(None);
    };
    cost.as_f64()
        .map(Some)
        .ok_or_else(|| serde::de::Error::custom("invalid cost"))
}

/// How a failed model request failed (agent-runtime/lina/failure.ts, lina#166). Only a model not served and a transient
/// failure move a part; every kind is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[rustfmt::skip]
pub enum FailureKind { NotServed, Transient, Quota, SignIn, Refusal, Malformed, TooLong, Unknown }

impl FailureKind {
    /// The kind's name in a usage frame and in `public.model_calls.failure`.
    pub fn name(self) -> &'static str {
        match self {
            Self::NotServed => "not_served",
            Self::Transient => "transient",
            Self::Quota => "quota",
            Self::SignIn => "sign_in",
            Self::Refusal => "refusal",
            Self::Malformed => "malformed",
            Self::TooLong => "too_long",
            Self::Unknown => "unknown",
        }
    }
}

/// The prompt-cache facts a gateway reported for one request (lina#20). A field it left out stays out: nothing here is
/// derived from a total, a catalog price or a configured name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The reusable leading context of this request, which a later request of the same stream can read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligible_prefix_tokens: Option<u64>,
    /// The part of this request's cache writes that is new material, not a rewritten prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_suffix_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_micro_usd_per_mtok: Option<u64>,
    /// Epoch milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
}

/// The first `count` texts of a mask are outside text from `source`: the core quotes them (lina#575).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Quote {
    pub source: String,
    pub count: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    WebPage,
    File,
    ToolResult,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WebPage => "web_page",
            Self::File => "file",
            Self::ToolResult => "tool_result",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Read {
    pub tool: String,
    pub call: String,
    pub kind: SourceKind,
    pub source: String,
    /// Where a page was after redirects.
    #[serde(default)]
    pub final_url: Option<String>,
    #[serde(default)]
    pub feed: Option<Feed>,
    /// The address answered with an image or another file that has no text to keep; the text is empty then.
    #[serde(default)]
    pub no_text: bool,
    /// The text is the source as served, which the agent asked for with `:raw`, and not what the page or feed says.
    #[serde(default)]
    pub raw: bool,
    /// The text is only what the page shows before its scripts run.
    #[serde(default)]
    pub needs_javascript: bool,
    #[serde(flatten)]
    pub body: Body,
}

impl Read {
    /// The outcome of the address when what the engine says of the text already decides it.
    pub fn told(&self) -> Option<&'static str> {
        if self.raw {
            Some("raw")
        } else if self.no_text {
            Some("no_text")
        } else {
            self.needs_javascript.then_some("unchecked")
        }
    }

    /// Masks the text and what its entries state. Each entry is masked on its own, so what one hides never moves
    /// another's range. A mask that reaches from one entry into the next leaves no range to trust: the text stays as
    /// masked whole and the entries go.
    pub fn mask(&mut self, mask: impl Fn(&str) -> String) {
        let Body::Text { text } = &mut self.body else {
            return;
        };
        let whole = mask(text);
        if let Some(feed) = &mut self.feed {
            match masked_apart(text, &feed.entries, &mask) {
                Some((apart, ranges)) if apart == whole => {
                    for (entry, (start, end)) in feed.entries.iter_mut().zip(ranges) {
                        (entry.start, entry.end) = (start, end);
                        let shown = whole.chars().skip(start as usize);
                        let shown: String = shown.take((end - start) as usize).collect();
                        let title = mask(&entry.title);
                        if shown.contains(&title) {
                            entry.title = title;
                        } else {
                            // A secret that begins in the title and ends below it is masked only in the entry's text.
                            // The feed's identifier may hold it too, in a form that no mask knows.
                            entry.key = None;
                            let line = shown.lines().next().unwrap_or_default();
                            entry.title = mask(line.strip_prefix("## ").unwrap_or(line));
                        }
                        entry.key = entry.key.as_deref().map(&mask);
                        entry.link = entry.link.as_deref().map(&mask);
                    }
                }
                _ => feed.entries.clear(),
            }
        }
        *text = whole;
    }
}

/// `text` masked piece by piece with each entry's new range; `None` when the ranges do not follow one another inside it.
fn masked_apart(
    text: &str,
    entries: &[FeedEntry],
    mask: impl Fn(&str) -> String,
) -> Option<(String, Vec<(u32, u32)>)> {
    let (mut out, mut ranges) = (String::with_capacity(text.len()), Vec::new());
    let (mut rest, mut at, mut placed) = (text, 0, 0);
    let mut push = |piece: &str| {
        let piece = mask(piece);
        out.push_str(&piece);
        placed += piece.chars().count() as u32;
        placed
    };
    for entry in entries {
        let (gap, tail) = split_chars(rest, entry.start.checked_sub(at)?)?;
        let (own, tail) = split_chars(tail, entry.end.checked_sub(entry.start)?)?;
        if own.is_empty() {
            return None;
        }
        ranges.push((push(gap), push(own)));
        (rest, at) = (tail, entry.end);
    }
    push(rest);
    Some((out, ranges))
}

fn split_chars(text: &str, count: u32) -> Option<(&str, &str)> {
    let ends = text.char_indices().map(|(at, _)| at);
    let at = ends.chain([text.len()]).nth(count as usize)?;
    Some(text.split_at(at))
}

/// The entries a feed's text shows, and how many the feed holds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Feed {
    pub entries: Vec<FeedEntry>,
    pub total: u32,
}

/// `start` and `end` count characters of the text as sent, before any masking. The dates are as the feed wrote them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedEntry {
    #[serde(default)]
    pub key: Option<String>,
    /// Empty when the entry has none; the text then shows `Untitled`.
    pub title: String,
    #[serde(default)]
    pub link: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
    #[serde(default)]
    pub updated: Option<String>,
    pub start: u32,
    pub end: u32,
}

/// An address the `read` tool got no page from. The call itself did not fail, so only this frame says so.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ReadFailed {
    pub tool: String,
    pub call: String,
    pub source: String,
    #[serde(default)]
    pub final_url: Option<String>,
    pub code: ReadFailure,
    #[serde(default)]
    pub status: Option<u16>,
    #[serde(default)]
    pub retry_after_s: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFailure {
    Timeout,
    RateLimited,
    Refused,
    Blocked,
    NotFound,
    ServerError,
    HttpError,
    UnreadableFeed,
    UnreadableDocument,
    NeedsJavascript,
    PrivateAddress,
    Unreachable,
}

impl ReadFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::RateLimited => "rate_limited",
            Self::Refused => "refused",
            Self::Blocked => "blocked",
            Self::NotFound => "not_found",
            Self::ServerError => "server_error",
            Self::HttpError => "http_error",
            Self::UnreadableFeed => "unreadable_feed",
            Self::UnreadableDocument => "unreadable_document",
            Self::NeedsJavascript => "needs_javascript",
            Self::PrivateAddress => "private_address",
            Self::Unreachable => "unreachable",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
#[rustfmt::skip]
pub enum Body { Text { text: String }, Digest { sha256: String, bytes: u64 } }

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubagentState {
    Start,
    End,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetryReason {
    Unavailable,
    CheckFailed,
    LowConfidence,
}

/// A part at its start and at its end (lina#166), sent only when `open` asked for parts' activity.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Subagent {
    /// The engine's id of the part, one of a kind in its session; a part that starts over keeps it.
    pub id: String,
    /// One of `Open::agents`, or one of the engine's own.
    pub agent: String,
    pub state: SubagentState,
    /// The model the engine asks, never one a reply named.
    pub model: String,
    /// Input and output tokens so far: recorded, and nothing decides by them.
    pub tokens: u64,
}

/// Sent before the part `id` asks the model `to` for the first time. A part given again is a new `id`, and `from`
/// is the model of its first run.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Retry {
    pub id: String,
    pub from: String,
    pub to: String,
    pub reason: RetryReason,
}

/// The running part `id` answered a request or finished a tool (lina#1660): its own progress, apart from its siblings'.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct SubagentProgress {
    pub id: String,
    /// Input and output tokens so far.
    pub tokens: u64,
    /// The end of the part's own time budget in Unix seconds, only when the engine gives the part one.
    #[serde(default)]
    pub until: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Failed {
    pub message: String,
    pub status: Option<u16>,
    pub retry_after: Option<Duration>,
    /// False when no model call ended the turn (nothing to retry).
    pub model_call: bool,
    pub images: bool,
}

#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum Outcome {
    Completed,
    RoundLimit,
    Stopped,
    Failed(Failed),
    RateLimited { message: String, retry_after: Option<Duration>, model_call: bool },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
#[rustfmt::skip]
enum Kind { Completed, Stopped, Failed, RoundLimit }

#[derive(Deserialize)]
struct Cause {
    message: String,
    status: Option<u16>,
    retry_after_ms: Option<u64>,
    model_call: Option<bool>,
    images: Option<bool>,
}

#[derive(Deserialize)]
struct RawSettled {
    says: u32,
    outcome: Kind,
    error: Option<Cause>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawSettled")]
pub struct Settled {
    pub says: u32,
    pub outcome: Outcome,
}

impl TryFrom<RawSettled> for Settled {
    type Error = &'static str;

    fn try_from(s: RawSettled) -> Result<Self, Self::Error> {
        let outcome = match (s.outcome, s.error) {
            (Kind::Completed, _) => Outcome::Completed,
            (Kind::RoundLimit, _) => Outcome::RoundLimit,
            (Kind::Stopped, _) => Outcome::Stopped,
            (Kind::Failed, None) => return Err("a failed outcome has no error"),
            (Kind::Failed, Some(c)) => {
                let (retry_after, model_call) = (
                    c.retry_after_ms.map(Duration::from_millis),
                    c.model_call.unwrap_or(true),
                );
                if c.status == Some(429) {
                    Outcome::RateLimited {
                        message: c.message,
                        retry_after,
                        model_call,
                    }
                } else {
                    Outcome::Failed(Failed {
                        message: c.message,
                        status: c.status,
                        retry_after,
                        model_call,
                        images: c.images.unwrap_or(false),
                    })
                }
            }
        };
        Ok(Self {
            says: s.says,
            outcome,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ReportCard {
    pub call: String,
    pub previous_call: Option<String>,
    pub title: String,
    pub line: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Admission {
    Taken,
    Queued,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[rustfmt::skip]
pub enum FromEngine {
    Noted { note_id: uuid::Uuid, outcome: Admission },
    Steered { ack: uuid::Uuid },
    Hello { version: u32, #[serde(default)] build: Option<String> },
    Line { line: String },
    Rewrite { from: u64, lines: Vec<String>, size: u64 },
    ToolCall(Call),
    Ask(Ask),
    Unasked(Unasked),
    /// `quote` marks outside texts (lina#575). `files` are where the texts came from (a read's file, the files a
    /// search shows), which the core reads itself into `held` before the session masks the texts (lina#297).
    Mask {
        id: String,
        texts: Vec<String>,
        #[serde(default)]
        quote: Option<Quote>,
        #[serde(default)]
        files: Vec<PathBuf>,
        #[serde(skip)]
        held: redact::Held,
    },
    Piece { answer: String, text: String },
    ReportCard(ReportCard),
    Usage(Usage),
    Read(Read),
    ReadFailed(ReadFailed),
    Settled(Settled),
    Held,
    Subagent(Subagent),
    SubagentProgress(SubagentProgress),
    Retry(Retry),
    McpListed(McpListed),
    CommandDeclared { call: String },
    CommandStarted { call: String, until: Option<i64> },
    DetachTask(DetachTask),
    BackgroundDelivered(BackgroundDelivered),
    Error { name: String, message: String },
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Broken {
    #[error("a line of the engine is not a frame: {0}")]
    Malformed(String),
    #[error("the engine wrote a frame of the unknown type {0:?}")]
    UnknownFrame(String),
    #[error("a line of the engine is over the limit of {FRAME_LIMIT} bytes")]
    Oversize,
}

/// Decode one engine line (without trailing newline); inspects `type` first to distinguish unknown vs malformed frames.
pub fn decode(line: &[u8]) -> Result<FromEngine, Broken> {
    #[rustfmt::skip]
    const KNOWN: [&str; 25] = [
        "noted", "steered",
        "hello", "line", "rewrite", "tool_call", "ask", "unasked", "mask",
        "piece", "report_card", "usage", "read", "read_failed", "settled", "held", "subagent", "subagent_progress", "retry", "mcp_listed", "command_declared", "command_started", "detach_task", "background_delivered", "error",
    ];
    if line.len() > FRAME_LIMIT {
        return Err(Broken::Oversize);
    }
    let val: Value = serde_json::from_slice(line).map_err(|e| Broken::Malformed(e.to_string()))?;
    let Some(kind) = val.get("type").and_then(Value::as_str) else {
        return Err(Broken::Malformed("it has no string type".to_owned()));
    };
    if !KNOWN.contains(&kind) {
        return Err(Broken::UnknownFrame(kind.to_owned()));
    }
    serde_json::from_value(val).map_err(|e| Broken::Malformed(e.to_string()))
}

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*;

    #[test]
    fn a_usage_cost_is_read_in_every_notation_and_only_a_finite_number_is_taken() {
        let read = |cost: &str| match decode(format!(r#"{{"type":"usage","model":"m","input":0,"output":0,"cache_read":0,"cache_write":0,{cost}"started_at":1,"duration_ms":0,"failed":false}}"#).as_bytes()) {
            Ok(FromEngine::Usage(usage)) => Some(usage.cost),
            Err(Broken::Malformed(_)) => None,
            other => panic!("{other:?}"),
        };
        for (cost, want) in [
            ("", Some(None)), (r#""cost":null,"#, Some(None)), (r#""cost":0,"#, Some(Some(0.0))), (r#""cost":2,"#, Some(Some(2.0))),
            (r#""cost":0.25,"#, Some(Some(0.25))), (r#""cost":1e999,"#, None), (r#""cost":"0.25","#, None), (r#""cost":true,"#, None),
            (r#""cost":0.0000015,"#, Some(Some(0.000_001_5))), (r#""cost":0.10,"#, Some(Some(0.1))),
        ] {
            assert_eq!(read(cost), want, "{cost}");
        }
    }

    #[test]
    fn a_read_decodes_with_and_without_its_page_facts_and_a_failed_one_by_its_code() {
        let Ok(FromEngine::Read(old)) = decode(br#"{"type":"read","tool":"read","call":"c1","kind":"web_page","source":"https://example.test/","text":"x"}"#) else { panic!("read"); };
        assert_eq!((old.final_url, old.feed), (None, None));
        let Ok(FromEngine::Read(new)) = decode(br#"{"type":"read","tool":"read","call":"c1","kind":"web_page","source":"https://example.test/","final_url":"https://example.test/feed","text":"News","feed":{"total":3,"entries":[{"title":"A","start":0,"end":4}]}}"#) else { panic!("feed"); };
        assert_eq!(new.feed, Some(Feed { total: 3, entries: vec![FeedEntry { title: "A".into(), end: 4, ..FeedEntry::default() }] }));
        assert_eq!(new.body, Body::Text { text: "News".into() });
        let Ok(FromEngine::ReadFailed(failed)) = decode(br#"{"type":"read_failed","tool":"read","call":"c1","source":"https://example.test/","code":"rate_limited","status":429,"retry_after_s":120}"#) else { panic!("read_failed"); };
        assert_eq!((failed.code, failed.status, failed.retry_after_s), (ReadFailure::RateLimited, Some(429), Some(120)));
        assert!(matches!(decode(br#"{"type":"read_failed","tool":"read","call":"c1","source":"x","code":"tired"}"#), Err(Broken::Malformed(_))));
    }

    #[test]
    fn a_masked_entry_moves_its_own_range_only() {
        let entry = |start, end| FeedEntry { title: "가".into(), start, end, ..FeedEntry::default() };
        let read = |text: &str, entries| Read {
            tool: "read".into(), call: "c1".into(), kind: SourceKind::WebPage, source: String::new(), final_url: None, no_text: false, raw: false, needs_javascript: false,
            feed: Some(Feed { entries, total: 2 }), body: Body::Text { text: text.into() },
        };
        let mask = |text: &str| text.replace("hunter2", "«gone»").replace("a|b", "ab");
        let mut kept = read("# 새 소식\n\n## 가 hunter2\n\n## 나", vec![entry(8, 20), entry(22, 26)]);
        kept.mask(mask);
        let Body::Text { text } = &kept.body else { panic!("text"); };
        let cut: Vec<String> = kept.feed.unwrap().entries.iter().map(|e| text.chars().skip(e.start as usize).take((e.end - e.start) as usize).collect()).collect();
        assert_eq!(cut, ["## 가 «gone»", "## 나"]);
        for (text, entries) in [("a|b", vec![entry(0, 1), entry(1, 3)]), ("ab", vec![entry(0, 9)]), ("ab", vec![entry(1, 2), entry(0, 1)])] {
            let mut lost = read(text, entries);
            lost.mask(mask);
            assert_eq!((lost.body, lost.feed), (Body::Text { text: "ab".into() }, Some(Feed { entries: vec![], total: 2 })));
        }
    }

    #[test]
    fn an_unasked_call_and_a_search_ask_decode() {
        let Ok(FromEngine::Unasked(u)) = decode(br#"{"type":"unasked","call":"c1","tool":"nope","arguments":{"x":1},"subagent":true}"#) else { panic!("unasked"); };
        assert!(u.tool == "nope" && u.arguments == serde_json::json!({"x": 1}) && u.subagent);
        let Ok(FromEngine::Ask(ask)) = decode(br#"{"type":"ask","id":"a1","call":"c1","tool":"grep","arguments":{},"tier":"read","targets":["/x"],"search":true}"#) else { panic!("search ask"); };
        assert!(ask.search && !ask.subagent);
    }

    #[test]
    fn a_subagents_unasked_call_carries_the_id_the_cores_count_answers() {
        let Ok(FromEngine::Unasked(u)) = decode(br#"{"type":"unasked","call":"c1","tool":"nope","arguments":{},"subagent":true,"id":"u1"}"#) else { panic!("unasked"); };
        assert_eq!(u.id.as_deref(), Some("u1"));
        assert_eq!(serde_json::to_value(ToEngine::Counted { id: "u1".into() }).unwrap(), serde_json::json!({"type": "counted", "id": "u1"}));
        assert_eq!(serde_json::to_value(ToEngine::Continue { id: "c1".into() }).unwrap(), serde_json::json!({"type": "continue", "id": "c1"}));
        assert_eq!(
            serde_json::to_value(ToEngine::ToolResult { id: "c1".into(), text: "ok".into(), is_error: false, note: None, gate: true }).unwrap(),
            serde_json::json!({"type": "tool_result", "id": "c1", "text": "ok", "is_error": false, "gate": true})
        );
        assert_eq!(
            serde_json::to_value(ToEngine::ToolResult { id: "c1".into(), text: "ok".into(), is_error: false, note: None, gate: false }).unwrap(),
            serde_json::json!({"type": "tool_result", "id": "c1", "text": "ok", "is_error": false})
        );
        assert_eq!(
            serde_json::to_value(Hold::Turn.frame()).unwrap(),
            serde_json::json!({"type": "hold"})
        );
        assert_eq!(
            serde_json::to_value(Hold::Now.frame()).unwrap(),
            serde_json::json!({"type": "hold", "hard": true})
        );
        assert_eq!(
            serde_json::to_value(Hold::Session.frame()).unwrap(),
            serde_json::json!({"type": "hold", "keep_subagents": true})
        );
    }

    #[test]
    fn a_parts_activity_decodes_and_an_unknown_state_or_reason_is_malformed() {
        let Ok(FromEngine::Subagent(s)) = decode(br#"{"type":"subagent","id":"0-A","agent":"code","state":"failed","model":"m","tokens":47}"#) else { panic!("subagent"); };
        assert_eq!((s.id.as_str(), s.agent.as_str(), s.state, s.model.as_str(), s.tokens), ("0-A", "code", SubagentState::Failed, "m", 47));
        let Ok(FromEngine::Retry(r)) = decode(br#"{"type":"retry","id":"1-A","from":"m","to":"lead","reason":"low_confidence"}"#) else { panic!("retry"); };
        assert_eq!((r.id.as_str(), r.from.as_str(), r.to.as_str(), r.reason), ("1-A", "m", "lead", RetryReason::LowConfidence));
        assert!(matches!(decode(br#"{"type":"subagent","id":"0-A","agent":"code","state":"paused","model":"m","tokens":0}"#), Err(Broken::Malformed(_))));
        assert!(matches!(decode(br#"{"type":"retry","id":"0-A","from":"m","to":"n","reason":"cheaper"}"#), Err(Broken::Malformed(_))));
    }

    #[test]
    fn what_a_server_listed_decodes() {
        let Ok(FromEngine::McpListed(l)) = decode(br#"{"type":"mcp_listed","server":"notes","ok":true,"tools":[{"name":"find","read_only":true}]}"#) else { panic!("mcp_listed"); };
        assert!(l.server == "notes" && l.ok && l.tools.len() == 1);
    }

    #[test]
    fn a_steering_say_carries_its_ack_and_steered_decodes() {
        let ack: uuid::Uuid = "16d38cdc-50be-4cd8-b6bf-32768ca0e9a9".parse().unwrap();
        let plain = serde_json::to_value(ToEngine::Say { text: "hi".into(), images: Vec::new(), when: When::Now, notes: None, may_end_empty: false, ack: None }).unwrap();
        assert!(plain.get("ack").is_none());
        let acked = serde_json::to_value(ToEngine::Say { text: "hi".into(), images: Vec::new(), when: When::Now, notes: None, may_end_empty: false, ack: Some(ack) }).unwrap();
        assert_eq!(acked["ack"], "16d38cdc-50be-4cd8-b6bf-32768ca0e9a9");
        let Ok(FromEngine::Steered { ack: got }) = decode(br#"{"type":"steered","ack":"16d38cdc-50be-4cd8-b6bf-32768ca0e9a9"}"#) else { panic!("steered"); };
        assert_eq!(got, ack);
    }

    #[test]
    fn secrets_hidden_from_debug_and_ask_decodes() {
        let model = Model {
            id: "example-large".into(), api: "openai-completions".into(), base_url: "http://127.0.0.1:4000/v1".into(),
            api_key: Some("invented-key".into()), context_window: 200_000, max_output: 8192, reasoning: true, images: true,
        };
        assert!(!format!("{model:?}").contains("invented-key"));

        assert!(matches!(decode(br#"{"type":"ask","id":"a1","call":"call_1","tool":"task","arguments":{}}"#), Err(Broken::Malformed(_))));
        let Ok(FromEngine::Ask(ask)) = decode(br#"{"type":"ask","id":"a1","call":"call_1","tool":"task","arguments":{},"tier":"read"}"#) else { panic!("ask"); };
        assert_eq!((ask.tier, ask.targets, ask.server), (Tier::Read, None, None));
        let Ok(FromEngine::Ask(ask)) = decode(br#"{"type":"ask","id":"a1","call":"call_1","tool":"mcp__notes_find","arguments":{},"tier":"write","server":"notes"}"#) else { panic!("served"); };
        assert_eq!(ask.server.as_deref(), Some("notes"));

        let server = McpServer {
            name: "tracker".into(),
            transport: Transport::Http { url: "http://127.0.0.1:4100/mcp".into(), headers: BTreeMap::from([("Authorization".into(), "invented-key".into())]) },
            timeout_ms: None, load_mode: ToolLoadMode::Discoverable, tool_modes: BTreeMap::new(),
        };
        assert_eq!(serde_json::to_value(&server).unwrap(), serde_json::json!({"name":"tracker","url":"http://127.0.0.1:4100/mcp","headers":{"Authorization":"invented-key"},"load_mode":"discoverable"}));
        assert!(!format!("{server:?}").contains("invented-key"));

        let env = CommandEnv(BTreeMap::from([("DEPLOY_TOKEN".into(), "invented-token".into())]));
        assert_eq!(serde_json::to_value(&env).unwrap(), serde_json::json!({"DEPLOY_TOKEN": "invented-token"}));
        let printed = format!("{env:?}");
        assert!(printed.contains("DEPLOY_TOKEN") && !printed.contains("invented-token"));
    }

    #[test]
    fn load_modes_serialize_and_packages_name_their_essentials() {
        let tool = Tool { name: "open".into(), description: "d".into(), parameters: serde_json::json!({}), load_mode: ToolPackage::Goal.load_mode("open") };
        assert_eq!(serde_json::to_value(&tool).unwrap()["load_mode"], "essential");
        let server = McpServer {
            name: "notes".into(),
            transport: Transport::Stdio { command: "prog".into(), args: vec![], env: BTreeMap::new() },
            timeout_ms: None, load_mode: ToolLoadMode::Discoverable,
            tool_modes: BTreeMap::from([("find".into(), ToolLoadMode::Essential)]),
        };
        assert_eq!(serde_json::to_value(&server).unwrap(), serde_json::json!({"name":"notes","command":"prog","load_mode":"discoverable","tool_modes":{"find":"essential"}}));

        let essential = |package: ToolPackage, names: &[&str]| names.iter().filter(|n| package.load_mode(n) == ToolLoadMode::Essential).count();
        assert_eq!(essential(ToolPackage::Conversation, &["clarify", "goal_open", "kind", "open", "remember", "request_parts", "search", "todo_open", "plan", "lina_open", "bash"]), 8);
        assert_eq!(ToolPackage::Goal.load_mode("rule"), ToolLoadMode::Essential);
        assert_eq!(essential(ToolPackage::Goal, &["goal_set", "open", "plan", "search", "todo_open", "verify", "clarify", "remember", "request_parts", "lina_recall"]), 6);
        assert_eq!(essential(ToolPackage::Worker, &["lina_recall", "lina_open", "lina_act", "open", "request_parts", "search", "bash"]), 3);
    }

    #[test]
    fn hello_accepts_optional_build_and_browser_is_serializable() {
        let Ok(FromEngine::Hello { version, build }) = decode(br#"{"type":"hello","version":1}"#) else { panic!("hello without build"); };
        assert_eq!((version, build), (1, None));
        let Ok(FromEngine::Hello { version, build }) = decode(br#"{"type":"hello","version":1,"build":"0.1.0+sha256:abc"}"#) else { panic!("hello with build"); };
        assert_eq!((version, build.as_deref()), (1, Some("0.1.0+sha256:abc")));
        assert!(matches!(decode(br#"{"type":"hello","version":1,"build":123}"#), Err(Broken::Malformed(_))));
    }
}
