pub mod cache;
mod magpie;
mod outage;
mod parts;
mod stream;
pub mod world;

use std::time::Duration;

pub use magpie::usage_object;
pub(crate) use magpie::{Attempt, Course, Recorded, TOO_LONG, record, record_worker};
pub use magpie::{Embedding, Gateway, Magpie, Refused, run_models};
pub use outage::{Degraded, Reason};
pub use parts::{Image, Part, summary, text, with_images};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};
pub(crate) use crate::talk::failure::Cause;
use crate::talk::failure::Failure;

/// One tool call of an assistant message, as the model sent it.
/// Serialized in the OpenAI shape, the one the request body and `talk.messages.tool_calls` share.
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

/// The conversation a request's row belongs to and the prompt-cache evidence the row keeps (lina#20).
#[derive(Clone, Copy)]
pub struct CacheRow<'a> {
    pub conversation: Uuid,
    pub evidence: &'a Value,
}

/// How long the provider keeps a request's cached start. A request names no cache life, and the gateway writes each
/// cached start for an hour.
pub const CACHE_LIFE: Duration = Duration::from_secs(60 * 60);

/// What a model call is for, and the ids the call has: each variant holds exactly its caller's, so a call that needs a
/// turn id cannot be built without one. The call's row in `public.model_calls` stores them.
#[derive(Clone, Copy)]
pub enum Purpose<'a> {
    Turn {
        agent: &'a AgentId,
        turn: Uuid,
    },
    GoalTurn {
        agent: &'a AgentId,
        turn: Uuid,
        digest: Option<&'a Value>,
    },
    /// A request of a subagent the engine started for the turn: spent on that turn, but with a prefix of its own.
    Subagent {
        agent: &'a AgentId,
        turn: Uuid,
    },
    Summary {
        agent: &'a AgentId,
        goal_turn: Option<Uuid>,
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
    Sentence {
        agent: &'a AgentId,
    },
    /// One-shot learning review gated by independent sessions (lina#154).
    LearningReview {
        agent: &'a AgentId,
    },
    /// One-shot tool-free intake classification call (lina#58).
    Intake {
        agent: &'a AgentId,
    },
    /// One-shot grounded memory synthesis call (lina#1944).
    Ask {
        agent: &'a AgentId,
        turn: Uuid,
    },
    /// The comparing model of an offline check (the voice check, the goals' grade), which belongs to no agent.
    Comparison,
    /// The judge's reading of one decision point (lina#176), for whichever agent and turn asked, if any did.
    Judge {
        agent: Option<&'a AgentId>,
        turn: Option<Uuid>,
    },
    /// An embedding request for a batch of an agent's memory rows, made for no turn.
    Index {
        agent: &'a AgentId,
    },
    Search {
        agent: &'a AgentId,
        source: SearchSource,
    },
    /// The embedding request that checks the model at startup, which belongs to no agent.
    Probe,
    /// One request of a worker run on a node, which the node sends under its own fixed id: sent again, it is the
    /// same request, and its row is written once.
    Worker {
        agent: &'a AgentId,
        run: Uuid,
        request: Uuid,
        call: WorkerCall,
    },
    /// One physical request of a World step (lina#1951), grouped by its `activity` in `run_id`
    /// with step tag `selection = world:<step>` and its own `request_id`.
    World {
        agent: &'a AgentId,
        step: crate::world::models::WorldStep,
        activity: Uuid,
        request: Uuid,
    },
}

#[derive(Clone, Copy)]
pub enum SearchSource {
    Turn(Uuid),
    Run(Uuid),
}

#[derive(Clone, Copy)]
struct RunKey {
    run: Uuid,
    request: Option<Uuid>,
}

/// Who in a worker run made a request: the run itself, one of its subagents, or its compaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerCall {
    Own,
    Subagent,
    Summary,
}

impl<'a> Purpose<'a> {
    pub(crate) async fn summary_goal_turn(
        tx: &Transaction<'_>,
        conversation: Uuid,
        to_turn: i64,
    ) -> Result<Option<Uuid>, StoreError> {
        let is_goal = tx
            .query_opt(
                "SELECT 1 FROM goals.goals WHERE conversation_id = $1 AND agent = public.lina_current_agent()",
                &[&conversation],
            )
            .await?
            .is_some();
        if !is_goal {
            return Ok(None);
        }
        crate::talk::queries::goal_turn_of_seq(tx, conversation, to_turn).await
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Turn { .. } => "turn",
            Self::GoalTurn { .. } => "goal_turn",
            Self::Subagent { .. } => "subagent",
            Self::Summary { .. } => "summary",
            Self::Extraction { .. } => "extraction",
            Self::Promotion { .. } => "promotion",
            Self::Consolidation { .. } => "consolidation",
            Self::Person { .. } => "person",
            Self::Sentence { .. } => "sentence",
            Self::LearningReview { .. } => "learning_review",
            Self::Intake { .. } => "intake",
            Self::Ask { .. } => "ask",
            Self::Comparison => "comparison",
            Self::Judge { .. } => "judge",
            Self::Index { .. } => "index",
            Self::Search { .. } => "search",
            Self::Probe => "probe",
            Self::Worker { call, .. } => match call {
                WorkerCall::Own => "worker",
                WorkerCall::Subagent => "subagent",
                WorkerCall::Summary => "summary",
            },
            Self::World { step, .. } => step.ledger_purpose(),
        }
    }

    pub fn agent(&self) -> Option<&'a AgentId> {
        match *self {
            Self::Turn { agent, .. }
            | Self::GoalTurn { agent, .. }
            | Self::Subagent { agent, .. }
            | Self::Summary { agent, .. }
            | Self::Extraction { agent }
            | Self::Promotion { agent }
            | Self::Consolidation { agent }
            | Self::Person { agent }
            | Self::Sentence { agent }
            | Self::LearningReview { agent }
            | Self::Intake { agent }
            | Self::Ask { agent, .. }
            | Self::Index { agent }
            | Self::Search { agent, .. }
            | Self::Worker { agent, .. }
            | Self::World { agent, .. } => Some(agent),
            Self::Judge { agent, .. } => agent,
            Self::Comparison | Self::Probe => None,
        }
    }

    pub fn turn(&self) -> Option<Uuid> {
        match self {
            Self::Turn { turn, .. }
            | Self::GoalTurn { turn, .. }
            | Self::Subagent { turn, .. }
            | Self::Ask { turn, .. }
            | Self::Search {
                source: SearchSource::Turn(turn),
                ..
            } => Some(*turn),
            Self::Summary { goal_turn, .. } => *goal_turn,
            Self::Judge { turn, .. } => *turn,
            _ => None,
        }
    }

    fn key(&self) -> Option<RunKey> {
        match *self {
            Self::Worker { run, request, .. } => Some(RunKey {
                run,
                request: Some(request),
            }),
            Self::World {
                activity, request, ..
            } => Some(RunKey {
                run: activity,
                request: Some(request),
            }),
            Self::Search {
                source: SearchSource::Run(run),
                ..
            } => Some(RunKey { run, request: None }),
            _ => None,
        }
    }

    pub(crate) fn selection(&self) -> Option<&'static str> {
        match *self {
            Self::World { step, .. } => Some(step.selection()),
            _ => None,
        }
    }

    pub(crate) fn request_id(&self) -> Option<Uuid> {
        match *self {
            Self::World { request, .. } => Some(request),
            _ => None,
        }
    }
}

/// One request of the core's own: a system text and one user text, with no tools and no earlier answer, so the
/// gateway answers it in one reply. Work that needs tools or several turns runs on the engine (docs/core/engine.md).
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub purpose: Purpose<'a>,
    pub model: &'a str,
    /// The turn's `reasoning_effort` column; the table's CHECK already validated it.
    pub effort: &'a str,
    /// Sent as the `session-id` header.
    pub conversation: &'a str,
    pub system: &'a str,
    pub input: &'a str,
}

pub struct Completion {
    pub text: String,
    /// Magpie's last `usage` object, as it sent it.
    pub usage: Option<Value>,
    /// The model id reported in the gateway response, when present.
    pub model: Option<String>,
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
    /// The gateway answered vectors of a width the index asked for does not take.
    Width {
        answered: usize,
        asked: usize,
    },
    /// The gateway answered vectors of a model other than the one asked for, which no index may hold or be searched with.
    OtherModel {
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
            Self::OtherModel { message } => (Cause::Unreachable, message),
            Self::Width { answered, asked } => (
                Cause::Unreachable,
                format!("magpie answered a vector of {answered} values, not the {asked} asked for"),
            ),
        };
        Failure { cause, text }
    }
}

/// The width of the vectors of one index. Each width has its own table, and the table's column takes no other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Width {
    /// 1,024 values: what a store indexed before lina#1533 serves until `lina-core reembed` ends.
    Previous,
    /// 2,048 values: what a new store serves and `lina-core reembed` builds, kept as halfvec.
    Current,
}

impl Width {
    pub const fn values(self) -> usize {
        match self {
            Self::Previous => 1024,
            Self::Current => 2048,
        }
    }

    /// The width of a stored `dimensions`, whose CHECK takes these two alone.
    pub(crate) fn stored(dimensions: i32) -> Self {
        if dimensions == 1024 {
            Self::Previous
        } else {
            Self::Current
        }
    }

    pub(crate) fn dimensions(self) -> i32 {
        match self {
            Self::Previous => 1024,
            Self::Current => 2048,
        }
    }

    pub(crate) const fn table(self) -> &'static str {
        match self {
            Self::Previous => "memory.embeddings",
            Self::Current => "memory.embeddings_2048",
        }
    }

    /// The SQL type of the table's column, which a query vector is cast to before it is compared with one.
    pub(crate) const fn column(self) -> &'static str {
        match self {
            Self::Previous => "vector",
            Self::Current => "halfvec",
        }
    }

    /// Whether an answer of `values` belongs in this index. The previous one was built from the start of any longer
    /// answer, so its queries and rows still are; the current one takes exactly what it asked for.
    pub(crate) fn takes(self, values: usize) -> bool {
        match self {
            Self::Previous => values >= self.values(),
            Self::Current => values == self.values(),
        }
    }
}

/// One index of the store: the vectors of one model at one width. Vectors of two indexes are never compared.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Index {
    pub model: String,
    pub width: Width,
}

pub const WIDTH: usize = Width::Current.values();
pub const MAX_TEXT: usize = 24_000;

/// What an embedding request of an agent is for: the purposes of `Purpose` an `Embed` call may record. It owns its
/// ids, as the request outlives a caller that stops waiting for it.
#[derive(Clone)]
pub enum EmbedFor {
    Index {
        agent: AgentId,
    },
    Search {
        agent: AgentId,
        source: SearchSource,
    },
}

impl EmbedFor {
    pub fn purpose(&self) -> Purpose<'_> {
        match self {
            Self::Index { agent } => Purpose::Index { agent },
            Self::Search { agent, source } => Purpose::Search {
                agent,
                source: *source,
            },
        }
    }
}

pub trait Embed: Send + Sync {
    /// One vector per text, each of the index's width and L2-normalised again. The request leaves its row in the ledger,
    /// also when the caller stops waiting for it.
    fn embed(
        &self,
        texts: &[String],
        purpose: EmbedFor,
    ) -> impl Future<Output = Result<Vec<Vec<f32>>, ModelError>> + Send;
    fn model(&self) -> &str;
}

pub(crate) fn vector_text(vector: &[f32]) -> String {
    let values: Vec<String> = vector.iter().map(f32::to_string).collect();
    format!("[{}]", values.join(","))
}
