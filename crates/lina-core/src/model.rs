mod magpie;
mod parts;
mod report_card;
mod stream;

use std::time::Duration;

pub(crate) use magpie::{Course, TOO_LONG, record};
pub use magpie::{Embedding, Magpie};
pub use parts::{Image, Part, summary, text, with_images};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::failure::{Cause, Failure};
use crate::store::AgentId;

/// One tool call of an assistant message, as the model sent it.
/// Serialized in the OpenAI shape, the one the request body and `memory.messages.tool_calls` share.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WireCall", into = "WireCall")]
pub struct Call {
    pub id: String,
    pub name: String,
    /// The model's JSON text, unparsed: the tool decides what it accepts.
    pub arguments: String,
}

#[derive(Serialize, Deserialize)]
struct WireCall {
    id: String,
    #[serde(rename = "type")]
    kind: Kind,
    function: Function,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Function,
}

#[derive(Serialize, Deserialize)]
struct Function {
    name: String,
    arguments: String,
}

impl From<WireCall> for Call {
    fn from(wire: WireCall) -> Self {
        Self {
            id: wire.id,
            name: wire.function.name,
            arguments: wire.function.arguments,
        }
    }
}

impl From<Call> for WireCall {
    fn from(call: Call) -> Self {
        Self {
            id: call.id,
            kind: Kind::Function,
            function: Function {
                name: call.name,
                arguments: call.arguments,
            },
        }
    }
}

#[derive(Clone, Debug)]
pub enum Message {
    /// A model that takes images reads `parts` in place of `content`, which is then their summary; a message sent
    /// with no image has none.
    User {
        content: String,
        parts: Vec<Part>,
    },
    Assistant {
        content: String,
        calls: Vec<Call>,
    },
    /// `call` is the id of the call this result answers. A model that takes images reads `parts` in place of
    /// `content`, which is then their summary; a plain text result has none.
    Tool {
        call: String,
        content: String,
        parts: Vec<Part>,
    },
}

/// How long the provider keeps a request's cached start. A request names no cache life, and the gateway writes each
/// cached start for an hour.
pub const CACHE_LIFE: Duration = Duration::from_secs(60 * 60);

/// What a model call is for, and the ids the call has: each variant holds exactly its caller's, so a call that needs a
/// turn id cannot be built without one. The call's row in `memory.model_calls` stores them.
#[derive(Clone, Copy)]
pub enum Purpose<'a> {
    /// A turn of the app chat.
    Turn {
        agent: &'a AgentId,
        turn: Uuid,
    },
    /// A turn of a goal's chat.
    GoalTurn {
        agent: &'a AgentId,
        turn: Uuid,
    },
    Summary {
        agent: &'a AgentId,
    },
    Extraction {
        agent: &'a AgentId,
    },
    Promotion {
        agent: &'a AgentId,
    },
    Consolidation {
        agent: &'a AgentId,
    },
    Person {
        agent: &'a AgentId,
    },
    /// The one sentence of a to-do or a notice.
    Sentence {
        agent: &'a AgentId,
    },
    /// A run of the plain subagent; `run` is the claimed run's id.
    Subagent {
        agent: &'a AgentId,
        run: Uuid,
    },
    /// The voice check's comparing model, which belongs to no agent.
    Comparison,
}

impl Purpose<'_> {
    /// The name `memory.model_calls.purpose` stores.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Turn { .. } => "turn",
            Self::GoalTurn { .. } => "goal_turn",
            Self::Summary { .. } => "summary",
            Self::Extraction { .. } => "extraction",
            Self::Promotion { .. } => "promotion",
            Self::Consolidation { .. } => "consolidation",
            Self::Person { .. } => "person",
            Self::Sentence { .. } => "sentence",
            Self::Subagent { .. } => "subagent",
            Self::Comparison => "comparison",
        }
    }

    pub fn agent(&self) -> Option<&AgentId> {
        match self {
            Self::Turn { agent, .. }
            | Self::GoalTurn { agent, .. }
            | Self::Summary { agent }
            | Self::Extraction { agent }
            | Self::Promotion { agent }
            | Self::Consolidation { agent }
            | Self::Person { agent }
            | Self::Sentence { agent }
            | Self::Subagent { agent, .. } => Some(agent),
            Self::Comparison => None,
        }
    }

    pub fn turn(&self) -> Option<Uuid> {
        match self {
            Self::Turn { turn, .. } | Self::GoalTurn { turn, .. } => Some(*turn),
            Self::Summary { .. }
            | Self::Extraction { .. }
            | Self::Promotion { .. }
            | Self::Consolidation { .. }
            | Self::Person { .. }
            | Self::Sentence { .. }
            | Self::Subagent { .. }
            | Self::Comparison => None,
        }
    }

    pub fn run(&self) -> Option<Uuid> {
        match self {
            Self::Subagent { run, .. } => Some(*run),
            Self::Turn { .. }
            | Self::GoalTurn { .. }
            | Self::Summary { .. }
            | Self::Extraction { .. }
            | Self::Promotion { .. }
            | Self::Consolidation { .. }
            | Self::Person { .. }
            | Self::Sentence { .. }
            | Self::Comparison => None,
        }
    }
}

#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub purpose: Purpose<'a>,
    pub model: &'a str,
    /// The turn's `reasoning_effort` column; the table's CHECK already validated it.
    pub effort: &'a str,
    /// Sent as the `session-id` header.
    pub conversation: &'a str,
    pub system: &'a str,
    pub messages: &'a [Message],
    /// The function definitions offered, each `{name, description, parameters}`.
    pub tools: &'a [Value],
}

pub struct Completion {
    /// Everything sent on the channel, concatenated.
    pub text: String,
    /// Magpie's last `usage` object, as it sent it.
    pub usage: Option<Value>,
    /// The tool calls the reply ended with, in the reply's order.
    pub calls: Vec<Call>,
}

/// Why a call failed; the message is redacted and capped, safe to store and to show.
#[derive(Debug)]
pub enum ModelError {
    /// No text reached the caller. The loop may call again.
    Retry {
        after: Option<Duration>,
        cause: Cause,
        message: String,
    },
    Final {
        cause: Cause,
        message: String,
    },
    /// Magpie refused the request as longer than the model's context window; the same request will not fit either.
    TooLong {
        message: String,
    },
}

impl ModelError {
    pub fn into_message(self) -> String {
        self.into_failure().text
    }

    pub fn into_failure(self) -> Failure {
        let (cause, text) = match self {
            Self::Retry { cause, message, .. } | Self::Final { cause, message } => (cause, message),
            Self::TooLong { message } => (Cause::Refused, message),
        };
        Failure { cause, text }
    }
}

/// What a completion sends as it arrives. Text is the visible reply. A report is the title and line of a `report`
/// call so far, and it is not part of the reply's text.
pub enum Out {
    Text(String),
    Report {
        call_id: String,
        title: String,
        line: String,
    },
}

pub trait Model: Send + Sync {
    fn complete(
        &self,
        request: Request<'_>,
        text: tokio::sync::mpsc::Sender<Out>,
    ) -> impl Future<Output = Result<Completion, ModelError>> + Send;
}

/// The width of every stored vector.
pub const WIDTH: usize = 1024;
/// The most characters of one text that is embedded.
pub const MAX_TEXT: usize = 24_000;

pub trait Embed: Send + Sync {
    /// One vector per text, each cut to WIDTH and L2-normalised again.
    fn embed(
        &self,
        texts: &[String],
    ) -> impl Future<Output = Result<Vec<Vec<f32>>, ModelError>> + Send;
    fn model(&self) -> &str;
}

/// A vector as pgvector reads one from text.
pub(crate) fn vector_text(vector: &[f32]) -> String {
    let values: Vec<String> = vector.iter().map(f32::to_string).collect();
    format!("[{}]", values.join(","))
}
