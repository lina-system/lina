//! The frames of the engine protocol and the decoder of the engine's lines. Pure: no I/O.

use std::collections::BTreeMap;
use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::sources;

/// The protocol version. The two sides are built from one tree, so there is nothing to negotiate.
pub const VERSION: u32 = 1;
/// The longest line, in bytes, either side writes.
pub const FRAME_LIMIT: usize = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    Now,
    After,
}

/// What one `say` carries of a person's message: its text and its images, as data URLs in order.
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

/// A host tool the engine may call, with the JSON Schema of its arguments.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, PartialEq, Serialize)]
pub struct Model {
    pub id: String,
    pub api: String,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    pub context_window: u64,
    pub max_output: u64,
    pub reasoning: bool,
    /// Whether requests to it carry image parts; the engine sends a model that takes none a line in place of each.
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

/// How hard the model reasons in a session: the words `memory.turns.reasoning_effort` holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a reasoning effort")]
pub struct UnknownEffort(pub String);

impl std::str::FromStr for Effort {
    type Err = UnknownEffort;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        Ok(match word {
            "none" => Self::None,
            "minimal" => Self::Minimal,
            "low" => Self::Low,
            "medium" => Self::Medium,
            "high" => Self::High,
            "xhigh" => Self::Xhigh,
            "max" => Self::Max,
            _ => return Err(UnknownEffort(word.to_owned())),
        })
    }
}

/// An MCP server the session may use. The engine connects the ones in `open` and no other.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct McpServer {
    pub name: String,
    #[serde(flatten)]
    pub transport: Transport,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// How an MCP server is reached: a program over stdio, or a Streamable HTTP address.
#[derive(Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Transport {
    Stdio {
        command: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
    },
    Http {
        url: String,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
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

/// What the core opens a session with. The version is the frame's own, so no caller can send a wrong one.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Open {
    pub system_prompt: String,
    pub tools: Vec<Tool>,
    pub models: Vec<Model>,
    pub model: String,
    pub effort: Effort,
    /// What the session belongs to, a conversation or a run: every model request names it to the gateway as
    /// `session-id`, as the core's own requests do.
    pub session: String,
    pub mcp_servers: Vec<McpServer>,
    /// The core's tool limit in seconds (`--tool-limit`): the longest a command of the engine's may run. 0 sets none.
    pub tool_limit: u64,
    /// What each command `bash` runs gets in its environment on top of the engine's cleared one, and nothing else of
    /// the engine does: the values the person gave the conversation for a skill's variables.
    #[serde(skip_serializing_if = "CommandEnv::is_empty")]
    pub env: CommandEnv,
    /// How many of the stored lines, from the first, are of turns that have ended: every request carries a long tool
    /// result among them cut, the same way each time. 0 when none is.
    #[serde(skip_serializing_if = "is_zero")]
    pub ended_lines: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// Variable names and values for the commands of a session. The values are secrets, so no log of a frame prints them.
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

/// The answer to an `ask`. A block always says why.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum Verdict {
    Allow,
    Block { reason: String },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToEngine {
    /// One stored line of the session being reopened, sent after `hello` and before `open`.
    Line {
        line: String,
    },
    Open {
        version: u32,
        #[serde(flatten)]
        open: Open,
    },
    Say {
        text: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        images: Vec<String>,
        when: When,
        /// What the engine puts before `text` in the user message, after a blank line. Only the say that opens a turn
        /// of the core carries it.
        #[serde(skip_serializing_if = "Option::is_none")]
        notes: Option<String>,
    },
    Stop,
    /// Run the turn that settled failed again, without a new user message. Counted by `settled.says` as a `say` is.
    Retry {
        /// `false` runs it, and every later request of the session, with no image part.
        #[serde(skip_serializing_if = "Option::is_none")]
        images: Option<bool>,
    },
    /// Stop before the next model request of the turn that runs and say `held`: the core then ends the session. A
    /// turn that settles first drops it.
    Hold,
    ToolResult {
        id: String,
        text: String,
        is_error: bool,
    },
    Verdict {
        id: String,
        #[serde(flatten)]
        verdict: Verdict,
    },
    /// The texts of the `mask` with this `id`, each redacted, in its order.
    Masked {
        id: String,
        texts: Vec<String>,
    },
}

/// A `tool_call`: the engine wants a host tool.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Call {
    pub id: String,
    /// The model's id of the tool call, as the session's line carries it.
    pub call: String,
    pub tool: String,
    pub arguments: Map<String, Value>,
}

/// What one of the engine's own tools declares a call may do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Read,
    Write,
    Exec,
}

/// An `ask`: may the engine run one of its own tools? The tool itself reports what the call touches, so the core
/// judges that and never re-reads the tool's argument syntax.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Ask {
    pub id: String,
    /// The model's id of the tool call, as the session's line carries it.
    pub call: String,
    pub tool: String,
    pub arguments: Map<String, Value>,
    pub tier: Tier,
    /// The resolved files, folders and addresses the call touches, when the tool reports them.
    pub targets: Option<Vec<String>>,
    /// The MCP server of the tool, only for an MCP tool.
    pub server: Option<String>,
}

/// What one model call cost, and its course: the engine sends one for every assistant message that ends, also one
/// that failed or was stopped.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Usage {
    pub model: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost: Option<f64>,
    /// The message's `timestamp`, in milliseconds since the epoch.
    pub started_at: u64,
    /// From `started_at` until the message ended.
    pub duration_ms: u64,
    /// From `started_at` until the first text or tool-call delta, when one came.
    pub first_token_ms: Option<u64>,
    /// The message ended in an error. A stopped one did not.
    pub failed: bool,
}

/// A `read`: one file or page a call of an engine tool read, or what an MCP server's tool answered, with what the tool
/// held of it then.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Read {
    pub tool: String,
    /// The model's id of the call.
    pub call: String,
    pub kind: sources::Kind,
    /// The absolute path, the addresses, or for a `tool_result` the tool's name.
    pub source: String,
    #[serde(flatten)]
    pub body: Body,
}

/// The text of a `read`, or the digest and size of one too large to keep whole.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum Body {
    Text { text: String },
    Digest { sha256: String, bytes: u64 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Failed {
    pub message: String,
    pub status: Option<u16>,
    pub retry_after: Option<Duration>,
    /// False when no model call ended the turn: there is nothing to run again.
    pub model_call: bool,
    /// The failed call's request carried image parts.
    pub images: bool,
}

/// How a turn ended. A failure with the status 429 is its own variant, with the wait the gateway named.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Completed,
    Stopped,
    Failed(Failed),
    RateLimited {
        message: String,
        retry_after: Option<Duration>,
        model_call: bool,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Completed,
    Stopped,
    Failed,
}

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

/// The end of a turn, and how many `say` frames it took up: a `say` the core sent that no `settled` has counted yet
/// still has a turn to come.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(try_from = "RawSettled")]
pub struct Settled {
    pub says: u32,
    pub outcome: Outcome,
}

impl TryFrom<RawSettled> for Settled {
    type Error = &'static str;

    fn try_from(settled: RawSettled) -> Result<Self, Self::Error> {
        let outcome = match (settled.outcome, settled.error) {
            (Kind::Completed, _) => Outcome::Completed,
            (Kind::Stopped, _) => Outcome::Stopped,
            (Kind::Failed, None) => return Err("a failed outcome has no error"),
            (Kind::Failed, Some(cause)) if cause.status == Some(429) => Outcome::RateLimited {
                message: cause.message,
                retry_after: cause.retry_after_ms.map(Duration::from_millis),
                model_call: cause.model_call.unwrap_or(true),
            },
            (Kind::Failed, Some(cause)) => Outcome::Failed(Failed {
                model_call: cause.model_call.unwrap_or(true),
                images: cause.images.unwrap_or(false),
                message: cause.message,
                status: cause.status,
                retry_after: cause.retry_after_ms.map(Duration::from_millis),
            }),
        };
        Ok(Self {
            says: settled.says,
            outcome,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromEngine {
    Hello {
        version: u32,
    },
    Line {
        line: String,
    },
    /// Replace every line from index `from` on with `lines`. `size` is the byte size of the whole session after it.
    Rewrite {
        from: u64,
        lines: Vec<String>,
        size: u64,
    },
    ToolCall(Call),
    Ask(Ask),
    /// The texts of a result of one of the engine's own tools, which the model reads only as the core redacts them.
    Mask {
        id: String,
        texts: Vec<String>,
    },
    /// Streamed text of the assistant message whose `timestamp` is `answer`, in decimal: the same number its line
    /// carries as `message.timestamp`.
    Piece {
        answer: String,
        text: String,
    },
    Usage(Usage),
    Read(Read),
    Settled(Settled),
    /// The turn waits before a model request, as `hold` asked, with every line up to it written.
    Held,
    Error {
        name: String,
        message: String,
    },
}

/// Why a line of the engine is not a frame.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Broken {
    #[error("a line of the engine is not a frame: {0}")]
    Malformed(String),
    #[error("the engine wrote a frame of the unknown type {0:?}")]
    UnknownFrame(String),
    #[error("a line of the engine is over the limit of {FRAME_LIMIT} bytes")]
    Oversize,
}

/// The frame in one line of the engine, without its newline. The type is read first so that an unknown one is told
/// from a known one that is wrong.
pub fn decode(line: &[u8]) -> Result<FromEngine, Broken> {
    const KNOWN: [&str; 12] = [
        "hello",
        "line",
        "rewrite",
        "tool_call",
        "ask",
        "mask",
        "piece",
        "usage",
        "read",
        "settled",
        "held",
        "error",
    ];
    // The reader cuts a longer line at one byte over the limit.
    if line.len() > FRAME_LIMIT {
        return Err(Broken::Oversize);
    }
    let value: Value =
        serde_json::from_slice(line).map_err(|error| Broken::Malformed(error.to_string()))?;
    let Some(kind) = value.get("type").and_then(Value::as_str) else {
        return Err(Broken::Malformed("it has no string type".to_owned()));
    };
    if !KNOWN.contains(&kind) {
        return Err(Broken::UnknownFrame(kind.to_owned()));
    }
    serde_json::from_value(value).map_err(|error| Broken::Malformed(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_prints_without_its_key() {
        let model = Model {
            id: "example-large".to_owned(),
            api: "openai-completions".to_owned(),
            base_url: "http://127.0.0.1:4000/v1".to_owned(),
            api_key: Some("invented-key".to_owned()),
            context_window: 200_000,
            max_output: 8192,
            reasoning: true,
            images: true,
        };
        assert!(!format!("{model:?}").contains("invented-key"));
    }

    #[test]
    fn an_ask_needs_its_tier_and_may_go_without_targets() {
        let bare = br#"{"type":"ask","id":"a1","call":"call_1","tool":"task","arguments":{}}"#;
        assert!(matches!(decode(bare), Err(Broken::Malformed(_))));
        let untargeted = br#"{"type":"ask","id":"a1","call":"call_1","tool":"task","arguments":{},"tier":"read"}"#;
        let Ok(FromEngine::Ask(ask)) = decode(untargeted) else {
            panic!("an ask with a tier decodes");
        };
        assert_eq!(
            (ask.tier, ask.targets, ask.server),
            (Tier::Read, None, None)
        );
        let served = br#"{"type":"ask","id":"a1","call":"call_1","tool":"mcp__notes_find","arguments":{},"tier":"write","server":"notes"}"#;
        let Ok(FromEngine::Ask(ask)) = decode(served) else {
            panic!("an ask with a server decodes");
        };
        assert_eq!(ask.server.as_deref(), Some("notes"));
    }

    #[test]
    fn an_mcp_server_goes_out_flat_and_prints_without_its_secrets() {
        let secret = BTreeMap::from([("Authorization".to_owned(), "invented-key".to_owned())]);
        let server = McpServer {
            name: "tracker".to_owned(),
            transport: Transport::Http {
                url: "http://127.0.0.1:4100/mcp".to_owned(),
                headers: secret,
            },
            timeout_ms: None,
        };
        assert_eq!(
            serde_json::to_value(&server).unwrap(),
            serde_json::json!({"name":"tracker","url":"http://127.0.0.1:4100/mcp","headers":{"Authorization":"invented-key"}})
        );
        assert!(!format!("{server:?}").contains("invented-key"));
    }

    #[test]
    fn the_env_of_commands_goes_out_as_a_map_and_prints_only_its_names() {
        let env = CommandEnv(BTreeMap::from([(
            "DEPLOY_TOKEN".to_owned(),
            "invented-token".to_owned(),
        )]));
        assert_eq!(
            serde_json::to_value(&env).unwrap(),
            serde_json::json!({"DEPLOY_TOKEN": "invented-token"})
        );
        let printed = format!("{env:?}");
        assert!(printed.contains("DEPLOY_TOKEN"), "{printed}");
        assert!(!printed.contains("invented-token"), "{printed}");
    }
}
