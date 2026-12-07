//! One turn: admit, call, then commit or fail, each step one scoped transaction, none open while the model answers or
//! a tool runs. A reply that asks for tools is a round (crate::round), and the model is called again. A stop drops the
//! turn wherever it waits and one more transaction ends it as interrupted. The turn row holds the committed state.
//! What a running turn has said and not stored is [`Running`], on [`Services`], and a restart forgets it.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::iter;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::NaiveDate;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::ask::{Questions, todo};
use crate::briefing;
use crate::compress::compress;
use crate::events;
use crate::failure::{Cause, Failure};
use crate::forge::Git;
use crate::frames::{Frame, ToolCall};
use crate::goal;
use crate::hooks::{At, Hooks};
use crate::mcp::Servers;
use crate::model::{
    self, Call, Embedding, Magpie, Message, Model, ModelError, Out, Part, Purpose, Request,
    with_images,
};
use crate::point::{Pointer, PointerKind};
use crate::prompt;
use crate::round::{self, Outcome, Round};
use crate::skills;
use crate::split::{Piece, Splitter};
use crate::steer::{self, Steers};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::tools::{Needs, Shells, Tools};
use crate::work::secrets::Vault;
use crate::work::{self, EndedBy};

/// An agent the core serves: a row with a model that is not deleted.
const AGENT: &str =
    "SELECT model, reasoning_effort, persona, timezone, display_name, specialty, workdir,
        context_window
    FROM memory.agents WHERE agent_id = $1 AND model IS NOT NULL AND deleted_at IS NULL";

const CREATE_CONVERSATION: &str =
    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
    VALUES ($1, $2, 'app', $3) ON CONFLICT (agent_id) WHERE kind = 'app' DO NOTHING";

const CONVERSATION: &str = "SELECT conversation_id FROM memory.conversations
    WHERE agent_id = $1 AND kind = 'app'";

/// The stored prompt of the conversation `$1` when none of its turns ended within the cache life of `$2` seconds. A
/// turn ends right after its last answer, so its end bounds the conversation's last model request.
const PAUSED: &str = "SELECT system_prompt FROM memory.conversations AS c
    WHERE conversation_id = $1 AND NOT EXISTS (SELECT FROM memory.turns AS t
        WHERE t.conversation_id = c.conversation_id AND t.ended_at > now() - make_interval(secs => $2))";

const RENDERED: &str =
    "UPDATE memory.conversations SET system_prompt = $2 WHERE conversation_id = $1";

/// Admission locks the conversation, so turn `seq` order is commit order within it.
const LOCK_CONVERSATION: &str =
    "SELECT conversation_id FROM memory.conversations WHERE conversation_id = $1 FOR UPDATE";

const QUEUE_TURN: &str =
    "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
    VALUES ($1, $2, $3, 'queued', $4, $5)";

/// The conversation's task starts a turn when every earlier one has ended.
const START_TURN: &str =
    "UPDATE memory.turns SET state = 'running' WHERE turn_id = $1 AND state = 'queued'";

/// The first line of a message that opens or steers a turn: who sent it, and the date in the agent's time zone by the
/// store's clock.
const FIRST_LINE: &str =
    "SELECT $1::text || ' ' || to_char(now() AT TIME ZONE $2::text, 'YYYY-MM-DD HH24:MI')
    || ' ' || $2";

const USER_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, speaker, scope, content, content_sha256, ts, native)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'user', $5, 'agent', $6, encode(sha256(convert_to($6, 'UTF8')), 'hex'), now(),
            $7)";

/// What every request of the turn shares, and the prompt tokens of the conversation's last answer before the turn.
const REQUEST: &str =
    "SELECT turns.model, turns.reasoning_effort, agents.workdir, agents.timezone, agents.context_window,
        (SELECT (last.usage ->> 'prompt_tokens')::numeric::bigint FROM memory.turns AS last
         WHERE last.conversation_id = turns.conversation_id AND last.seq < turns.seq
             AND jsonb_typeof(last.usage -> 'prompt_tokens') = 'number'
         ORDER BY last.seq DESC LIMIT 1),
        conversations.kind, agents.role, (SELECT name FROM work.person),
        EXISTS (SELECT FROM memory.messages WHERE uid = $2 AND speaker = 'owner')
    FROM memory.turns JOIN memory.conversations USING (conversation_id)
        JOIN memory.agents ON agents.agent_id = turns.agent_id
    WHERE turns.turn_id = $1";

/// The stored system prompt, the summary block that follows it, whether the block holds what the store lost,
/// today's date in the agent's time zone `$2` by the store's clock, and the cut.
const PROMPT: &str =
    "SELECT system_prompt, summary, stale, to_char(now() AT TIME ZONE $2::text, 'YYYY-MM-DD'), coalesce(after_turn, 0)
    FROM memory.conversations WHERE conversation_id = $1";

/// Every user row of the conversation, and every row of a complete or interrupted turn or of the running turn `$2`. A
/// turn that failed mid-round left a call row whose results may be missing, and a request that carries it fails; an
/// interrupted turn kept each result it stored, and a request drops its calls that have none (`answered`). A request
/// stops at its own turn: the message of a later turn that waits behind it is not in it. With no turn `$2` it is the
/// request of a next turn that has not started, every turn before it having ended. It starts after the cut `$4`: the
/// summary block stands for the turns up to it. A turn that stands alone (`$3`, a goal's) carries the rows of its own
/// turn only, whatever the cut. `ended` marks a row of a turn other than `$2`, whose tool results go out cut.
const TRANSCRIPT: &str = "SELECT messages.uid, messages.role, messages.content,
        extract(epoch FROM messages.ts)::float8 AS ts, messages.tool_calls, messages.tool_call_id,
        messages.native->'parts' AS parts, turns.turn_id IS DISTINCT FROM $2 AS ended,
        messages.message_id, messages.tool_name, turns.model
    FROM memory.messages JOIN memory.turns USING (turn_id)
    WHERE turns.conversation_id = $1
        AND (messages.role = 'user' OR turns.state IN ('complete', 'interrupted') OR turns.turn_id = $2)
        AND turns.seq <= coalesce((SELECT own.seq FROM memory.turns AS own WHERE own.turn_id = $2), turns.seq)
        AND CASE WHEN $3::boolean THEN turns.turn_id = $2 ELSE turns.seq > $4 END
    ORDER BY turns.seq, messages.message_id";

/// The history's rows of the conversation `$2`, whose rows the core writes with `session_id` = the conversation: the
/// user rows but the core's notes and digests, what complete and interrupted turns said with text, and every row of no
/// turn, which is a message that points. A turn's row sorts by its turn's `seq`. A row of no turn sorts after the reply
/// stored last before it: turns of a conversation run one at a time and their replies are stored while they run, so
/// replies are in `seq` order by `message_id`, while the owner's message of a waiting turn is stored early and does not
/// count. A turn's notes, its skills note (crate::skills::note) and what its hooks told the model (hook_note), are for
/// the model only and stay out, as does the material that opens the turn of a goal's end (crate::goal_end).
/// The messages the history shows, and each question a call put to the person (crate::round), after the message that
/// carries its call: its words and options, and its answer, `open` while its turn runs and `unanswered` once the turn
/// ended without one. Only the person answers a question, in the app or in words on the talk route. The owner's message
/// carries the state of its turn, of a failed one its cause and when its usage limit resets, and the one of a to-do's
/// answer turn the item it answers.
const HISTORY: &str = "SELECT uid, role, content, ts, pointer, question, state, target, code, data, answers, cause, resets_at
    FROM (
        SELECT place, message_id, NULL::timestamptz AS asked_at, uid, role, content, ts, pointer, NULL::jsonb AS question,
            CASE WHEN role = 'user' THEN state END AS state, NULL::text AS target, NULL::text AS code,
            NULL::jsonb AS data, answers,
            CASE WHEN role = 'user' THEN cause END AS cause, CASE WHEN role = 'user' THEN resets_at END AS resets_at
        FROM (
            SELECT messages.message_id, messages.uid, messages.role, messages.content, messages.turn_id, turns.state,
                turns.cause, floor(extract(epoch FROM turns.resets_at))::bigint AS resets_at,
                extract(epoch FROM messages.ts)::float8 AS ts, messages.native -> 'ref' AS pointer,
                messages.native ->> 'answers' AS answers,
                coalesce(messages.native ? 'note', false) AS note,
                coalesce(turns.seq,
                         max(turns.seq) FILTER (WHERE messages.role <> 'user') OVER (ORDER BY messages.message_id),
                         0) AS place
            FROM memory.messages LEFT JOIN memory.turns ON turns.turn_id = messages.turn_id
            WHERE messages.agent_id = $1 AND messages.session_id = $2
                AND (messages.native ?| array['skills', 'machines', 'hook', 'ended']) IS NOT TRUE) AS said
        WHERE (role = 'user' AND NOT note) OR turn_id IS NULL
            OR (role = 'assistant' AND state IN ('complete', 'interrupted') AND content <> '')
        UNION ALL
        SELECT turns.seq, carrier.message_id, calls.asked_at, calls.call_id, calls.question ->> 'kind',
            calls.question ->> 'what', extract(epoch FROM calls.asked_at)::float8, NULL,
            jsonb_build_object(
                'options', calls.question -> 'options',
                'recommend', calls.question -> 'recommend',
                'state', CASE WHEN calls.answered_at IS NOT NULL THEN 'answered'
                              WHEN turns.state IN ('queued', 'running') THEN 'open'
                              ELSE 'unanswered' END,
                'answer', calls.answer,
                'answered_by', CASE WHEN calls.answered_at IS NOT NULL THEN 'person' END,
                'answered_at', extract(epoch FROM calls.answered_at)::float8),
            NULL, calls.question ->> 'target', calls.question ->> 'code', calls.question -> 'data', NULL,
            NULL, NULL
        FROM memory.tool_calls AS calls JOIN memory.turns ON turns.turn_id = calls.turn_id
            CROSS JOIN LATERAL (SELECT message_id FROM memory.messages
                WHERE messages.turn_id = calls.turn_id AND messages.role = 'assistant'
                    AND messages.tool_calls @> jsonb_build_array(jsonb_build_object('id', calls.call_id))
                ORDER BY message_id LIMIT 1) AS carrier
        WHERE calls.agent_id = $1 AND calls.conversation_id = $2::uuid AND calls.question IS NOT NULL) AS history
    ORDER BY place, message_id, asked_at NULLS FIRST";

/// Assistant text of the conversation's running turn. [`HISTORY`] hides it until the turn ends.
const RUNNING_REPLY: &str = "SELECT messages.uid, messages.content
    FROM memory.messages
    JOIN memory.turns ON turns.turn_id = messages.turn_id
    WHERE messages.session_id = $1
        AND messages.role = 'assistant'
        AND messages.content <> ''
        AND turns.state = 'running'
        AND (messages.native ?| array['skills', 'hook', 'note']) IS NOT TRUE
    ORDER BY messages.message_id";

/// Whether that conversation's turn is still running. The history reads again when the messages say it is and this
/// finds none.
const STILL_RUNNING: &str =
    "SELECT 1 FROM memory.turns WHERE conversation_id = $1 AND state = 'running' LIMIT 1";

const COMPLETE: &str = "UPDATE memory.turns SET state = 'complete', usage = $2, ended_at = now()
    WHERE turn_id = $1 AND state = 'running'";

const STATE: &str = "SELECT state FROM memory.turns WHERE turn_id = $1";

const ASSISTANT_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_calls)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'assistant', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(),
            $6)
    ON CONFLICT (uid) DO NOTHING";

/// Also from `queued`: a turn whose start failed never became `running`.
const FAIL: &str = "UPDATE memory.turns SET state = 'failed', error = $2, cause = $3, resets_at = $4, ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

/// The most of a stopped reply's text a stop stores, in bytes. Storing grows with the text, and a stop ends its turn
/// at once however much has streamed.
const STOPPED_KEPT: usize = 256 << 10;

/// Also from `queued`: a turn stopped while it waited never started.
const INTERRUPT: &str = "UPDATE memory.turns SET state = 'interrupted', ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

/// The turn's last message as the history shows it, so never a note or a goal turn's digest; a goal session's wake may
/// have none.
const LAST: &str = "SELECT uid FROM memory.messages
    WHERE turn_id = $1 AND (native ?| array['skills', 'machines', 'hook', 'note']) IS NOT TRUE
        AND (role = 'user' OR (role = 'assistant' AND content <> ''))
    ORDER BY message_id DESC LIMIT 1";

const NO_TEXT: &str = "the model answered with no text";
pub const STORE_FAILED: &str = "the store failed; the core's log has the detail";
const LOST: &str = "the turn ended before its reply was stored";

/// The most times the pre_verify hooks may keep one turn going.
const NUDGES: u32 = 3;

/// The waits before the second and the third attempt when magpie names none. A longer one that it names is not waited
/// out: a usage limit that resets in an hour is told now.
const WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

/// Which tools an app turn offers. A goal turn offers the goal tools either way.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AppTools {
    /// Every app tool, and the home's MCP servers.
    All,
    /// `goal_open`, `todo_open`, `search` and `open`, and `secrets` when [`Services::secrets`] is some, since
    /// `--secrets <vault>` is the switch that names a vault for the check to write to.
    Cards,
}

/// What turns are served with. The fields are in name order: a part that serves turns adds its field here and its value
/// where serve builds it, so run and answer take no argument for it.
pub struct Services {
    /// Which tools an app turn offers.
    pub app_tools: AppTools,
    /// Embeds what the search and the embed refiner read.
    pub embed: Embedding,
    /// Where a proven run's files are committed, and whose inbox is checked out for the agents' file tools; None when
    /// the core has no forge.
    pub forge: Option<Arc<Git>>,
    /// The LINA home, whose credential stores the tools never read.
    pub home: PathBuf,
    /// The shell hooks of the home, run at points of each turn.
    pub hooks: Hooks,
    pub model: Magpie,
    /// The questions the turns wait on. They are this process's memory, so a restart forgets them.
    pub questions: Arc<Questions>,
    /// Wakes the refine loop (crate::refine) when a turn ends; nothing waits for what it does.
    pub refine: Notify,
    /// The unstored reply of each conversation's running turn. This process's memory, as the steers are.
    pub running: Running,
    /// The install's vault: `terminal` reads an item from it for one command, a task reaches it through the plan tool
    /// and the claim, and the `secrets` tool lists and writes. None answers `secrets_off`.
    pub secrets: Option<Arc<Vault>>,
    /// The MCP servers of the home. An app turn offers their tools when [`AppTools`] is [`AppTools::All`].
    pub servers: Servers,
    /// Where each conversation's shell stands. They are this process's memory, so a restart forgets them.
    pub shells: Shells,
    /// The messages the person sent while a turn of their conversation ran. This process's memory, as the questions.
    pub steers: Steers,
    pub store: Store,
    /// The longest a tool call may hold a turn.
    pub tool_limit: Duration,
}

pub enum Admission {
    Admitted(Turn),
    UnknownAgent,
}

/// The kind of a turn's conversation: the person's conversation with the agent, or a goal's, whose turns stand alone.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    App,
    Goal,
}

/// Where a message of the person's opens its turn, and the item it points at.
#[derive(Clone, Copy)]
pub struct Target {
    /// None for the agent's app conversation, made when it has none.
    pub conversation: Option<Uuid>,
    pub item: Option<Uuid>,
}

/// An admitted turn: its row is `queued` and the owner's message is stored.
pub struct Turn {
    pub agent: AgentId,
    pub conversation: Uuid,
    pub id: Uuid,
    /// The owner's message: its uid and its stored content.
    pub message: String,
    pub content: String,
}

/// One message of the reply, with the uid it got when its first text arrived.
#[derive(Clone)]
struct Said {
    uid: String,
    content: String,
}

/// What each running turn has said and not stored, keyed by conversation. One turn runs per conversation. A restart
/// forgets it, as it forgets a steer, and a kill of the core stores none of a stream.
#[derive(Default)]
pub struct Running {
    messages: Mutex<HashMap<Uuid, Vec<Said>>>,
}

impl Running {
    fn lock(&self) -> MutexGuard<'_, HashMap<Uuid, Vec<Said>>> {
        self.messages.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn clear(&self, conversation: Uuid) {
        self.lock().remove(&conversation);
    }

    fn snapshot(&self, conversation: Uuid) -> Vec<Said> {
        self.lock().get(&conversation).cloned().unwrap_or_default()
    }

    fn apply(&self, conversation: Uuid, piece: Piece, agent: &AgentId) -> Frame {
        let mut messages = self.lock();
        let said = messages.entry(conversation).or_default();
        match piece {
            Piece::Start => {
                let id = uid(agent);
                said.push(Said {
                    uid: id.clone(),
                    content: String::new(),
                });
                Frame::MessageStarted {
                    id,
                    pointer: None,
                    call_id: None,
                }
            }
            Piece::Text(delta) => {
                let message = said
                    .last_mut()
                    .expect("the splitter starts a message before its text");
                message.content.push_str(&delta);
                Frame::AssistantDelta {
                    message_id: message.uid.clone(),
                    delta,
                }
            }
        }
    }
}

/// Clears the conversation's unstored reply when dropped. [`run`] holds it across the `select`, so a stop can store
/// the text before the drop.
struct Unstored<'a> {
    running: &'a Running,
    conversation: Uuid,
}

impl Drop for Unstored<'_> {
    fn drop(&mut self) {
        self.running.clear(self.conversation);
    }
}

/// One reply of the model: the messages it said, the tool calls it ended with, and its usage.
pub struct Reply {
    messages: Vec<Said>,
    pub calls: Vec<Call>,
    usage: Option<Value>,
}

/// What every request of the turn shares, read once when the turn starts.
struct Context {
    model: String,
    effort: String,
    workdir: Option<PathBuf>,
    /// The agent's time zone, for the first line of a steer or a note the turn takes.
    timezone: String,
    kind: Kind,
    /// The model's context window in tokens.
    window: i64,
    /// The prompt tokens of the conversation's last answer before the turn.
    tokens: Option<i64>,
    /// The agent's role, which decides the skills it is offered.
    role: String,
    /// The person's display name, when the install has one.
    person: Option<String>,
    /// The person opened the turn in their conversation with the agent, so a blank line between blocks ends a message.
    talk: bool,
}

/// One model request as the store holds it: the system message, which is the stored prompt and the summary block, and
/// the messages after the cut.
struct Prompt {
    system: String,
    messages: Vec<Message>,
    /// The block holds what the store no longer has.
    stale: bool,
}

impl Context {
    /// What every hook event of `turn` shares.
    fn at<'a>(&'a self, turn: &'a Turn) -> At<'a> {
        At {
            agent: &turn.agent,
            conversation: turn.conversation,
            turn: turn.id,
            model: &self.model,
            workdir: self.workdir.as_deref(),
        }
    }
}

/// A committed turn: every message with text it said in any round, its last message, and the usage of its last call.
struct Answer {
    said: Vec<Said>,
    last: String,
    usage: Option<Value>,
}

/// One assistant message a running turn has said that [`History`]'s `messages` do not show yet.
#[derive(Serialize)]
struct Draft {
    id: String,
    content: String,
}

#[derive(Serialize)]
pub struct History {
    agent: String,
    session_id: Option<String>,
    messages: Vec<Entry>,
    /// Absent when the running turn has said nothing `messages` does not already show.
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<Vec<Draft>>,
}

#[derive(Serialize)]
pub(crate) struct Entry {
    id: String,
    pub(crate) role: String,
    pub(crate) content: String,
    timestamp: f64,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pointer: Option<Pointer>,
    /// On a question or approval only: its options and its answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    question: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<Value>,
    /// On the owner's message only: the state of the turn it opened or steered.
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    /// On the message of a to-do's answer turn only: the to-do's item id.
    #[serde(skip_serializing_if = "Option::is_none")]
    answers: Option<String>,
    /// On the owner's message of a failed turn only: why it failed, as [`Cause::name`] names it.
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<String>,
    /// With a usage limit whose end is known: that time, in Unix seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    resets_at: Option<i64>,
}

pub fn uid(agent: &AgentId) -> String {
    opening(agent, Uuid::new_v4())
}

/// The uid of the message that opens turn `id`, so a steer names its message before a turn stores it.
pub fn opening(agent: &AgentId, id: Uuid) -> String {
    format!("agent:{}:{}", agent.as_str(), id.simple())
}

/// A client that left does not stop its turn, so a closed response is not an error.
pub fn send(frames: &UnboundedSender<Frame>, frame: Frame) {
    let _ = frames.send(frame);
}

/// A pointing message a tool stored in the turn's conversation: it is whole once its commit is done, so it streams
/// at once with no delta.
pub fn pointed(
    frames: &UnboundedSender<Frame>,
    message: String,
    pointer: Pointer,
    content: &str,
    call_id: Option<String>,
) {
    send(
        frames,
        Frame::MessageStarted {
            id: message.clone(),
            pointer: Some(pointer),
            call_id,
        },
    );
    send(
        frames,
        Frame::AssistantCompleted {
            message_id: message,
            content: content.to_owned(),
        },
    );
}

/// The detail of a store error goes to stderr only; tokio-postgres keeps the server's message in the source.
pub fn report(error: &StoreError) {
    eprintln!("lina-core: {}", detail(error));
}

/// An error with every cause under it.
pub(crate) fn detail(error: &dyn Error) -> String {
    iter::successors(error.source(), |&cause| cause.source())
        .fold(error.to_string(), |message, cause| {
            format!("{message}: {cause}")
        })
}

/// The agent row when the core serves the agent.
pub async fn agent(
    transaction: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Option<Row>, StoreError> {
    Ok(transaction.query_opt(AGENT, &[&agent.as_str()]).await?)
}

/// The agent's app conversation, made when it has none.
pub async fn app_conversation(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
) -> Result<Uuid, StoreError> {
    if let Some(found) = transaction
        .query_opt(CONVERSATION, &[&agent.as_str()])
        .await?
    {
        return Ok(found.get(0));
    }
    let system = system(transaction, agent, row).await?;
    transaction
        .execute(
            CREATE_CONVERSATION,
            &[&Uuid::new_v4(), &agent.as_str(), &system],
        )
        .await?;
    Ok(transaction
        .query_one(CONVERSATION, &[&agent.as_str()])
        .await?
        .get(0))
}

/// The prompt the agent's conversation stores, as it renders now from the agent row `row`.
pub(crate) async fn system(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
) -> Result<String, StoreError> {
    Ok(prompt::system(
        agent.as_str(),
        row.get("display_name"),
        row.get("specialty"),
        row.get("persona"),
        &briefing::render(transaction, agent).await?,
    ))
}

/// After a pause longer than the cache life, the conversation's cached start is written again anyway, so the turn
/// renders its stored prompt again and stores it when it differs. The summary block stays as it was.
async fn keep_prompt(transaction: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    let Some(stored) = transaction
        .query_opt(
            PAUSED,
            &[&turn.conversation, &model::CACHE_LIFE.as_secs_f64()],
        )
        .await?
    else {
        return Ok(());
    };
    let Some(row) = agent(transaction, &turn.agent).await? else {
        return Ok(());
    };
    let system = system(transaction, &turn.agent, &row).await?;
    if system != stored.get::<_, &str>(0) {
        transaction
            .execute(RENDERED, &[&turn.conversation, &system])
            .await?;
    }
    Ok(())
}

/// Who a turn's message is from: the label of its first line and its speaker. The core writes a goal turn's digest and
/// a note into a running turn.
#[derive(Clone, Copy)]
pub enum Opener {
    Owner,
    Routine,
    Goal,
    Note,
}

impl Opener {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Opener::Owner => "[LINA app]",
            Opener::Routine => "[LINA routine]",
            Opener::Goal => "[LINA goal]",
            Opener::Note => "[LINA note]",
        }
    }

    pub(crate) fn speaker(self) -> &'static str {
        match self {
            Opener::Routine | Opener::Goal | Opener::Note => "gateway",
            Opener::Owner => "owner",
        }
    }
}

/// The native members of a message that points at `item`.
pub(crate) fn pointing(item: Option<Uuid>) -> Option<Value> {
    item.map(|item| {
        json!({"ref": Pointer {
            kind: PointerKind::Item,
            id: item.to_string(),
        }})
    })
}

/// Queues a turn at the end of `conversation` with no message yet; its first message goes under `Turn.message`. Locks
/// the conversation row.
pub async fn queue_turn(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    conversation: Uuid,
    id: Uuid,
) -> Result<Turn, StoreError> {
    transaction
        .execute(LOCK_CONVERSATION, &[&conversation])
        .await?;
    let model: &str = row.get("model");
    let effort: &str = row.get("reasoning_effort");
    transaction
        .execute(
            QUEUE_TURN,
            &[&id, &agent.as_str(), &conversation, &model, &effort],
        )
        .await?;
    Ok(Turn {
        agent: agent.clone(),
        conversation,
        id,
        message: opening(agent, id),
        content: String::new(),
    })
}

/// Queues a turn at the end of `conversation` with its first message and that message's `native` members. Locks the
/// conversation row.
#[expect(
    clippy::too_many_arguments,
    reason = "a turn's identity, its agent row, its message and that message's native members"
)]
pub async fn queue(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    conversation: Uuid,
    id: Uuid,
    opener: Opener,
    words: &str,
    images: &[String],
    native: Option<Value>,
) -> Result<Turn, StoreError> {
    let mut turn = queue_turn(transaction, agent, row, conversation, id).await?;
    turn.content = insert_message(
        transaction,
        &turn,
        &turn.message,
        row.get("timezone"),
        opener,
        words,
        images,
        native,
    )
    .await?;
    Ok(turn)
}

/// Stores a message of `turn` under `uid`: the words under a first line that names who sent them and tells the model
/// the date in the agent's time zone, with the images sent with them and the caller's `native` members beside their
/// parts. Returns its stored content.
#[expect(
    clippy::too_many_arguments,
    reason = "a message's turn, uid and first line, then its words, images and native members"
)]
pub async fn insert_message(
    transaction: &Transaction<'_>,
    turn: &Turn,
    uid: &str,
    timezone: &str,
    opener: Opener,
    words: &str,
    images: &[String],
    native: Option<Value>,
) -> Result<String, StoreError> {
    let first: String = transaction
        .query_one(FIRST_LINE, &[&opener.label(), &timezone])
        .await?
        .get(0);
    let (content, parts) = with_images(format!("{first}\n\n{words}"), images.to_vec());
    let native = match (parts, native) {
        (Some(Value::Object(mut parts)), Some(Value::Object(members))) => {
            parts.extend(members);
            Some(Value::Object(parts))
        }
        (parts, native) => parts.or(native),
    };
    transaction
        .execute(
            USER_MESSAGE,
            &[
                &uid,
                &turn.agent.as_str(),
                &turn.conversation.to_string(),
                &turn.id,
                &opener.speaker(),
                &content,
                &native,
            ],
        )
        .await?;
    Ok(content)
}

/// The words under the first line [`insert_message`] writes.
pub(crate) fn words(content: &str) -> &str {
    content
        .split_once("\n\n")
        .map_or(content, |(_, words)| words)
}

/// Stores a note of `turn`: a user row for the model only, which every later request carries as stored and whose
/// `native` marker keeps it out of the history and of the turn's last message.
pub(crate) async fn insert_note(
    transaction: &Transaction<'_>,
    turn: &Turn,
    content: &str,
    native: Value,
) -> Result<(), StoreError> {
    transaction
        .execute(
            USER_MESSAGE,
            &[
                &uid(&turn.agent),
                &turn.agent.as_str(),
                &turn.conversation.to_string(),
                &turn.id,
                &"gateway",
                &content,
                &native,
            ],
        )
        .await?;
    Ok(())
}

/// Stores what a hook told the model as a note of `turn`, so a request never changes a message it already sent.
async fn hook_note(
    transaction: &Transaction<'_>,
    turn: &Turn,
    words: &str,
) -> Result<(), StoreError> {
    let content = format!("[LINA hook]\n\n{words}");
    insert_note(transaction, turn, &content, json!({"hook": true})).await
}

/// Admits a turn of the owner's under `id` in the target's conversation of the agent, its message with the images sent
/// with it, as data URLs, pointing at the target's item. Their words answer each question of the conversation that
/// became their to-do. In a goal's conversation the turn opens with its digest (crate::goal).
pub async fn admit(
    store: &Store,
    agent: &AgentId,
    target: Target,
    id: Uuid,
    words: &str,
    images: &[String],
) -> Result<Admission, StoreError> {
    store
        .scoped(agent, async |transaction| {
            let Some(row) = self::agent(transaction, agent).await? else {
                return Ok(Admission::UnknownAgent);
            };
            let conversation = match target.conversation {
                Some(conversation) => conversation,
                None => app_conversation(transaction, agent, &row).await?,
            };
            // Before the conversation's row lock: a work change takes the events lock first.
            for raised in work::todos_raised(transaction, &todo::prefix(conversation)).await? {
                work::todo_close(transaction, raised, Some(words), EndedBy::Person, None).await?;
            }
            let goal = goal::of_conversation(transaction, conversation).await?;
            if let Some(goal) = goal {
                let turn = goal::admit_words(
                    transaction,
                    &goal,
                    &row,
                    id,
                    words,
                    images,
                    pointing(target.item),
                )
                .await?;
                return Ok(Admission::Admitted(turn));
            }
            let mut turn = queue_turn(transaction, agent, &row, conversation, id).await?;
            turn.content = insert_message(
                transaction,
                &turn,
                &turn.message,
                row.get("timezone"),
                Opener::Owner,
                words,
                images,
                pointing(target.item),
            )
            .await?;
            Ok(Admission::Admitted(turn))
        })
        .await
}

/// The agent's app conversation, made when it has none; None when the core serves no such agent.
pub async fn conversation(store: &Store, agent: &AgentId) -> Result<Option<Uuid>, StoreError> {
    store
        .scoped(agent, async |transaction| {
            let Some(row) = self::agent(transaction, agent).await? else {
                return Ok(None);
            };
            Ok(Some(app_conversation(transaction, agent, &row).await?))
        })
        .await
}

/// What the references of a message expand against: the agent's working folder and its context window in tokens; None
/// when the core serves no such agent. A window below zero leaves no room.
pub async fn workspace(
    store: &Store,
    agent: &AgentId,
) -> Result<Option<(Option<PathBuf>, usize)>, StoreError> {
    store
        .scoped(agent, async |transaction| {
            Ok(self::agent(transaction, agent).await?.map(|row| {
                let workdir = row.get::<_, Option<String>>("workdir").map(PathBuf::from);
                let window = usize::try_from(row.get::<_, i32>("context_window")).unwrap_or(0);
                (workdir, window)
            }))
        })
        .await
}

/// Runs an admitted turn to its end, sending its frames from `run.started` to `done`. When `stop` resolves first, the
/// turn is dropped where it waits and ends as interrupted; one stopped before it started sends no `run.started`. A turn
/// that completed is then heard by the post_llm_call hooks.
pub async fn run(
    services: &Services,
    turn: Turn,
    frames: UnboundedSender<Frame>,
    stop: impl Future<Output = ()>,
) {
    // The calls of the round that runs now whose results are not stored yet, each with the result a stop stores for it.
    let mut open = Vec::new();
    // Outlives the select, so a stop still has the stream to store before this drop clears it.
    let _unstored = Unstored {
        running: &services.running,
        conversation: turn.conversation,
    };
    let ended = tokio::select! {
        biased;
        () = stop => None,
        ended = async {
            send(
                &frames,
                Frame::RunStarted {
                    content: turn.content.clone(),
                },
            );
            let context = start(services, &turn).await?;
            let answer = answer(services, &context, &turn, &frames, &mut open).await?;
            Ok::<_, Failure>((answer, context))
        } => Some(ended),
    };
    let failure = match ended {
        None => {
            let streaming = services.running.snapshot(turn.conversation);
            let last = interrupt(&services.store, &turn, &open, streaming).await;
            send(&frames, Frame::RunCancelled { message_id: last });
            send(&frames, Frame::Done);
            return;
        }
        Some(Ok((answer, context))) => {
            let response = answer
                .said
                .last()
                .map(|said| said.content.clone())
                .unwrap_or_default();
            for said in answer.said {
                send(
                    &frames,
                    Frame::AssistantCompleted {
                        message_id: said.uid,
                        content: said.content,
                    },
                );
            }
            send(
                &frames,
                Frame::RunCompleted {
                    message_id: answer.last,
                    usage: answer.usage,
                },
            );
            send(&frames, Frame::Done);
            // The stream ends when its sender drops, so the person has the whole reply before the hooks hear it.
            drop(frames);
            services
                .hooks
                .post_llm_call(&context.at(&turn), &turn.content, &response)
                .await;
            return;
        }
        Some(Err(failure)) => {
            // A failed turn stores none of the stream, so a reload must not keep showing it.
            services.running.clear(turn.conversation);
            failure
        }
    };
    eprintln!(
        "lina-core: turn {} failed ({}): {}",
        turn.id,
        failure.cause.name(),
        failure.text
    );
    fail(&services.store, &turn, &failure).await;
    send(&frames, Frame::Error(failure));
    send(&frames, Frame::Done);
}

/// Marks the turn running and reads what its requests share.
async fn start(services: &Services, turn: &Turn) -> Result<Context, Failure> {
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            transaction.execute(START_TURN, &[&turn.id]).await?;
            let row = transaction
                .query_one(REQUEST, &[&turn.id, &turn.message])
                .await?;
            let kind = match row.get(6) {
                "goal" => Kind::Goal,
                _ => Kind::App,
            };
            let role: String = row.get(7);
            // A goal turn stands alone. It reads the index with skills_list and names skills on a task; a note would
            // tell it to load them with skill_view, which it is not offered.
            match kind {
                Kind::App => {
                    keep_prompt(transaction, turn).await?;
                    skills::note(transaction, &services.home, turn, &role).await?;
                }
                Kind::Goal => goal::keep_rules(transaction, turn).await?,
            }
            Ok(Context {
                model: row.get(0),
                effort: row.get(1),
                workdir: row.get::<_, Option<String>>(2).map(PathBuf::from),
                timezone: row.get(3),
                window: row.get::<_, i32>(4).into(),
                tokens: row.get(5),
                kind,
                role,
                person: row.get(8),
                talk: kind == Kind::App && row.get::<_, bool>(9),
            })
        })
        .await
        .map_err(Failure::store)
}

/// Calls the model, a round for each reply that asks for tools, until a reply without calls, or the reply of a halted
/// round, is committed. A pre_llm_call hook may veto the turn before its first request, its veto then the answer, or
/// tell the model context, stored before that request; a pre_verify hook may keep a turn that edited files going.
async fn answer(
    services: &Services,
    context: &Context,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
    open: &mut Vec<(Call, &'static str)>,
) -> Result<Answer, Failure> {
    let at = context.at(turn);
    match services.hooks.pre_llm_call(&at, &turn.content).await {
        Ok(None) => {}
        Ok(Some(told)) => services
            .store
            .scoped(&turn.agent, async |transaction| {
                hook_note(transaction, turn, &told).await
            })
            .await
            .map_err(Failure::store)?,
        Err(message) => {
            let reply = spoken(
                &services.running,
                turn.conversation,
                message,
                None,
                &turn.agent,
                frames,
            );
            return finish(&services.store, turn, Vec::new(), reply, None).await;
        }
    }
    let tools = Tools::offered(&Needs {
        agent: &turn.agent,
        conversation: turn.conversation,
        frames,
        kind: context.kind,
        role: &context.role,
        services,
        turn,
        workdir: context.workdir.clone(),
    })
    .await;
    let mut round = Round::new(tools);
    let mut said = Vec::new();
    let mut nudges = 0;
    let mut tokens = context.tokens;
    // A goal's turn stands alone, and a compression would put the person's prompt in place of the goal's.
    let compresses = context.kind == Kind::App;
    // A request refused as too long is sent once more, after a compression that moved the cut.
    let mut refused = false;
    loop {
        // A step boundary: the steers that wait join the turn, after every call before them has its result, and then
        // the step's one note.
        steer::take(services, turn, &context.timezone).await?;
        goal::note(services, turn, context.kind, &context.timezone).await?;
        let mut prompt = request(&services.store, turn, context)
            .await
            .map_err(Failure::store)?;
        // The trigger: the block lost what it stands for, or the last answer's prompt reached 3/4 of the window.
        if compresses
            && (prompt.stale || tokens.is_some_and(|tokens| tokens * 4 >= context.window * 3))
        {
            tokens = None;
            if compressed(services, turn, context.window).await? {
                prompt = request(&services.store, turn, context)
                    .await
                    .map_err(Failure::store)?;
            }
        }
        let mut reply = match call(services, context, &prompt, &round.tools, turn, frames).await {
            Ok(reply) => reply,
            Err(ModelError::TooLong { message }) if compresses && !refused => {
                refused = true;
                if compressed(services, turn, context.window).await? {
                    continue;
                }
                // The cut cannot move: the running turn alone is larger than the window.
                return Err(Failure {
                    cause: Cause::Refused,
                    text: message,
                });
            }
            Err(error) => return Err(error.into_failure()),
        };
        tokens = reply
            .usage
            .as_ref()
            .and_then(|usage| usage["prompt_tokens"].as_i64());
        if !reply.calls.is_empty() {
            let halt = match round
                .take(services, &at, turn, &mut reply, frames, open)
                .await?
            {
                Outcome::Dropped => {
                    // The call never ran, so the card already sent has no later failure to clear it.
                    retract(&round.tools, &reply.calls, frames);
                    continue;
                }
                Outcome::Stored => None,
                Outcome::Halted(text) => Some(text),
                Outcome::Asked => {
                    said.extend(reply.messages);
                    // A question left to the person ends the turn with no message; its to-do is what they see.
                    let last = said
                        .last()
                        .map_or_else(|| turn.message.clone(), |message| message.uid.clone());
                    let reply = Reply {
                        messages: Vec::new(),
                        calls: Vec::new(),
                        usage: reply.usage,
                    };
                    return finish(&services.store, turn, said, reply, Some(last)).await;
                }
            };
            said.extend(reply.messages);
            let Some(text) = halt else { continue };
            // The halt's reply is the turn's final answer, streamed as one message.
            reply = spoken(
                &services.running,
                turn.conversation,
                text,
                reply.usage,
                &turn.agent,
                frames,
            );
        } else if nudged(services, context, turn, &round, nudges, &reply).await? {
            nudges += 1;
            said.extend(reply.messages);
            continue;
        }
        return finish(&services.store, turn, said, reply, None).await;
    }
}

/// A reply of this one message and no calls, streamed as the model's are. The reply before it is stored already, when
/// there was one, so this replaces the buffer.
fn spoken(
    running: &Running,
    conversation: Uuid,
    text: String,
    usage: Option<Value>,
    agent: &AgentId,
    frames: &UnboundedSender<Frame>,
) -> Reply {
    running.clear(conversation);
    for piece in [Piece::Start, Piece::Text(text)] {
        send(frames, running.apply(conversation, piece, agent));
    }
    Reply {
        messages: running.snapshot(conversation),
        calls: Vec::new(),
        usage,
    }
}

/// Commits the reply that ends the turn, after the messages the turn `said` before it. `run.completed` names `last`
/// when given, else the reply's last message, which it must have.
async fn finish(
    store: &Store,
    turn: &Turn,
    mut said: Vec<Said>,
    reply: Reply,
    last: Option<String>,
) -> Result<Answer, Failure> {
    let last = match last {
        Some(last) => last,
        None => match reply.messages.last() {
            Some(message) => message.uid.clone(),
            None => {
                return Err(Failure {
                    cause: Cause::EndedEarly,
                    text: NO_TEXT.to_owned(),
                });
            }
        },
    };
    match commit(store, turn, &reply).await {
        Ok(true) => {
            said.extend(reply.messages);
            Ok(Answer {
                said,
                last,
                usage: reply.usage,
            })
        }
        Ok(false) => Err(Failure {
            cause: Cause::Store,
            text: LOST.to_owned(),
        }),
        Err(error) => Err(Failure::store(error)),
    }
}

/// Fires pre_verify for a reply without calls that would end a turn that edited files, at most [`NUDGES`] times a turn.
/// True when a hook keeps the turn going: the reply, then the hook's message as a note of the turn, are stored in one
/// transaction, so the next request carries both.
async fn nudged(
    services: &Services,
    context: &Context,
    turn: &Turn,
    round: &Round,
    nudges: u32,
    reply: &Reply,
) -> Result<bool, Failure> {
    let Some(last) = reply.messages.last() else {
        return Ok(false);
    };
    if nudges >= NUDGES || round.edited().is_empty() {
        return Ok(false);
    }
    let edited: Vec<PathBuf> = round.edited().iter().cloned().collect();
    let Some(message) = services
        .hooks
        .pre_verify(&context.at(turn), nudges, &last.content, &edited)
        .await
    else {
        return Ok(false);
    };
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            insert_reply(transaction, turn, reply).await?;
            hook_note(transaction, turn, &message).await
        })
        .await
        .map_err(Failure::store)?;
    Ok(true)
}

pub fn stored(error: StoreError) -> String {
    report(&error);
    STORE_FAILED.to_owned()
}

/// Whether a compression of the turn's conversation changed its row.
async fn compressed(services: &Services, turn: &Turn, window: i64) -> Result<bool, Failure> {
    compress(services, &turn.agent, turn.conversation, window)
        .await
        .map_err(Failure::store)
}

/// The next model request of the turn, from the conversation's row and its messages after the cut, with today's
/// calendar in the agent's time zone and the agent's setup first; a goal's turn has no summary block.
async fn request(store: &Store, turn: &Turn, context: &Context) -> Result<Prompt, StoreError> {
    let kind = context.kind;
    store
        .scoped(&turn.agent, async |transaction| {
            let row = transaction
                .query_one(PROMPT, &[&turn.conversation, &context.timezone])
                .await?;
            let system: String = row.get(0);
            let today = NaiveDate::parse_from_str(row.get(3), "%Y-%m-%d")
                .expect("to_char writes YYYY-MM-DD");
            let cut: i64 = row.get(4);
            let messages = transaction
                .query(
                    TRANSCRIPT,
                    &[
                        &turn.conversation,
                        &Some(turn.id),
                        &(kind == Kind::Goal),
                        &cut,
                    ],
                )
                .await?
                .iter()
                .map(message)
                .collect();
            let system = match row.get::<_, Option<&str>>(1) {
                Some(block) if kind == Kind::App => format!("{system}\n\n{block}"),
                _ => system,
            };
            Ok(Prompt {
                system: format!(
                    "{}\n{}\n\n{system}",
                    prompt::calendar(today, &context.timezone),
                    prompt::setup(&context.model, &context.effort, context.person.as_deref())
                ),
                messages: answered(messages),
                stale: row.get(2),
            })
        })
        .await
}

/// Calls the model with the request and streams the reply's messages as they arrive, keeping them in [`Running`] until
/// the next call, so a stop that drops the turn mid-stream still has them.
async fn call(
    services: &Services,
    context: &Context,
    prompt: &Prompt,
    tools: &Tools,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
) -> Result<Reply, ModelError> {
    let conversation = turn.conversation.to_string();
    let purpose = match context.kind {
        Kind::App => Purpose::Turn {
            agent: &turn.agent,
            turn: turn.id,
        },
        Kind::Goal => Purpose::GoalTurn {
            agent: &turn.agent,
            turn: turn.id,
        },
    };
    let request = Request {
        purpose,
        model: &context.model,
        effort: &context.effort,
        conversation: &conversation,
        system: &prompt.system,
        messages: &prompt.messages,
        tools: &tools.definitions(),
    };
    let (text, mut deltas) = mpsc::channel(32);
    let mut splitter = Splitter::new(context.talk);
    let model = &services.model;
    let running = &services.running;
    running.clear(turn.conversation);
    // A retry means no text reached the channel, so the splitter and the buffer start clean.
    let attempts = async move {
        let mut waits = WAITS.iter();
        loop {
            match model.complete(request, text.clone()).await {
                Err(ModelError::Retry {
                    after,
                    cause,
                    message,
                }) => match waits.next() {
                    Some(wait) if after.is_none_or(|after| after <= WAITS[WAITS.len() - 1]) => {
                        tokio::time::sleep(after.unwrap_or(*wait)).await;
                    }
                    _ => break Err(ModelError::Final { cause, message }),
                },
                result => break result,
            }
        }
    };
    let (completion, ()) = tokio::join!(attempts, async {
        while let Some(item) = deltas.recv().await {
            match item {
                Out::Text(delta) => {
                    for piece in splitter.push(&delta) {
                        send(frames, running.apply(turn.conversation, piece, &turn.agent));
                    }
                }
                Out::Report {
                    call_id,
                    title,
                    line,
                } => send(
                    frames,
                    Frame::ReportCard {
                        call_id,
                        title,
                        line,
                    },
                ),
            }
        }
    });
    let completion = completion?;
    for piece in splitter.finish(!completion.calls.is_empty()) {
        send(frames, running.apply(turn.conversation, piece, &turn.agent));
    }
    Ok(Reply {
        messages: running.snapshot(turn.conversation),
        calls: completion.calls,
        usage: completion.usage,
    })
}

pub(crate) fn retract(tools: &Tools, calls: &[Call], frames: &UnboundedSender<Frame>) {
    for call in calls
        .iter()
        .filter(|call| call.name == "report" && !call.id.is_empty())
    {
        send(
            frames,
            Frame::ToolEnded {
                call: ToolCall {
                    call_id: call.id.clone(),
                    tool_name: call.name.clone(),
                    preview: String::new(),
                    step: tools.step(&call.name),
                },
                failed: true,
            },
        );
    }
}

fn message(row: &Row) -> Message {
    let content = row.get("content");
    let parts = || {
        row.get::<_, Option<Json<Vec<Part>>>>("parts")
            .map_or_else(Vec::new, |Json(parts)| parts)
    };
    match row.get("role") {
        "user" => Message::User {
            content,
            parts: parts(),
        },
        "tool" => Message::Tool {
            call: row.get("tool_call_id"),
            content: if row.get("ended") {
                cut(content)
            } else {
                content
            },
            parts: parts(),
        },
        _ => Message::Assistant {
            content,
            calls: row
                .get::<_, Option<Json<Vec<Call>>>>("tool_calls")
                .map_or_else(Vec::new, |Json(calls)| calls),
        },
    }
}

/// The characters of an ended turn's tool result a request carries. A result over it was read in its own turn and
/// the reply holds what mattered, so later requests carry its start and a line to run the tool again. It is above the
/// block a result too large for its round already became (`tools::budget`, a 1,500-character preview and its saved
/// path), so that block and its path go out whole, and below the size of a web page or a long file.
const ENDED_RESULT: usize = 3_000;

/// The text a request carries of an ended turn's tool result: whole when it is within [`ENDED_RESULT`], else its
/// first characters and a line naming how many were left out. A function of the stored text alone, so every later
/// request sends the same bytes and the cached start of the conversation stays.
fn cut(content: String) -> String {
    let Some((end, _)) = content.char_indices().nth(ENDED_RESULT) else {
        return content;
    };
    let left = content[end..].chars().count();
    format!(
        "{}\n[{left} more characters of this result were left out once its turn ended; run the tool again to read them]",
        &content[..end]
    )
}

/// Keeps of each assistant message only the calls that the tool messages right after it answer, and drops one left
/// with no call and no text: a stopped turn stores no result for a call that only reads. A call pairs with the tool
/// messages that follow it, never with every id of the conversation, since a later round may send a call id again.
fn answered<T: AsMut<Message>>(messages: Vec<T>) -> Vec<T> {
    let mut kept = Vec::with_capacity(messages.len());
    // Walking backwards, the ids of the tool messages that directly follow the message at hand.
    let mut results = Vec::new();
    for mut item in messages.into_iter().rev() {
        match item.as_mut() {
            Message::Tool { call, .. } => results.push(call.clone()),
            Message::Assistant { content, calls } => {
                let asked = !calls.is_empty();
                calls.retain(|call| results.contains(&call.id));
                results.clear();
                if asked && calls.is_empty() && content.is_empty() {
                    continue;
                }
            }
            Message::User { .. } => results.clear(),
        }
        kept.push(item);
    }
    kept.reverse();
    kept
}

impl AsMut<Message> for Message {
    fn as_mut(&mut self) -> &mut Message {
        self
    }
}

/// A message of a conversation's next request, with the row it comes from: its id, its time in epoch seconds, the
/// model of its turn and the tool a result answers.
pub(crate) struct Carried {
    pub id: i64,
    pub ts: f64,
    pub model: String,
    pub tool: Option<String>,
    pub message: Message,
}

impl AsMut<Message> for Carried {
    fn as_mut(&mut self) -> &mut Message {
        &mut self.message
    }
}

/// What the next turn of an app conversation whose turns have all ended would carry after the cut `cut`, as
/// [`request`] builds it.
pub(crate) async fn carried(
    transaction: &Transaction<'_>,
    conversation: Uuid,
    cut: i64,
) -> Result<Vec<Carried>, StoreError> {
    let rows = transaction
        .query(TRANSCRIPT, &[&conversation, &None::<Uuid>, &false, &cut])
        .await?;
    Ok(answered(
        rows.iter()
            .map(|row| Carried {
                id: row.get("message_id"),
                ts: row.get("ts"),
                model: row.get("model"),
                tool: row.get("tool_name"),
                message: message(row),
            })
            .collect(),
    ))
}

/// Stores the reply's messages as assistant rows; its calls ride on the last, and a reply with calls that said nothing
/// gets one empty row to carry them.
pub async fn insert_reply(
    transaction: &Transaction<'_>,
    turn: &Turn,
    reply: &Reply,
) -> Result<(), StoreError> {
    let carrier;
    let messages = if reply.messages.is_empty() && !reply.calls.is_empty() {
        carrier = [Said {
            uid: uid(&turn.agent),
            content: String::new(),
        }];
        &carrier[..]
    } else {
        &reply.messages[..]
    };
    let conversation = turn.conversation.to_string();
    for (index, said) in messages.iter().enumerate() {
        let calls =
            (index + 1 == messages.len() && !reply.calls.is_empty()).then_some(Json(&reply.calls));
        transaction
            .execute(
                ASSISTANT_MESSAGE,
                &[
                    &said.uid,
                    &turn.agent.as_str(),
                    &conversation,
                    &turn.id,
                    &said.content,
                    &calls,
                ],
            )
            .await?;
    }
    Ok(())
}

/// Ok(true) when the turn is complete, by this commit or by an earlier attempt whose outcome was unknown.
async fn commit(store: &Store, turn: &Turn, reply: &Reply) -> Result<bool, StoreError> {
    let attempt = async || {
        store
            .scoped(&turn.agent, async |transaction| {
                if transaction
                    .execute(COMPLETE, &[&turn.id, &reply.usage])
                    .await?
                    == 0
                {
                    let state: String = transaction.query_one(STATE, &[&turn.id]).await?.get(0);
                    return Ok(state == "complete");
                }
                insert_reply(transaction, turn, reply).await?;
                events::append(transaction, &turn.agent).await?;
                Ok(true)
            })
            .await
    };
    match attempt().await {
        Err(error) => {
            report(&error);
            attempt().await
        }
        landed => landed,
    }
}

/// Ends the turn as failed; the owner's message stays and the next request carries it.
async fn fail(store: &Store, turn: &Turn, failure: &Failure) {
    let failed = store
        .scoped(&turn.agent, async |transaction| {
            transaction.execute(round::UNKNOWN, &[&turn.id]).await?;
            // A turn that already ended gets no second event.
            let ended = transaction
                .execute(
                    FAIL,
                    &[
                        &turn.id,
                        &failure.text,
                        &failure.cause.name(),
                        &failure.cause.resets(),
                    ],
                )
                .await?;
            if ended == 1 {
                events::append(transaction, &turn.agent).await?;
            }
            Ok(())
        })
        .await;
    if let Err(error) = failed {
        report(&error);
    }
}

/// Ends a stopped turn as interrupted and returns its last message that is stored. Its rows stay, `open` gets
/// their results (crate::round), and what the reply that was `streaming` said so far is stored after them; its
/// messages a round already stored stay as they are. A turn that already ended another way keeps its state. A store
/// error, or a turn with no message the history shows, leaves its opening message as the last.
/// What a stop stores of the messages that were streaming: the ones with text, cut to [`STOPPED_KEPT`] bytes in all
/// at a character boundary.
fn kept(streaming: Vec<Said>) -> Vec<Said> {
    let mut room = STOPPED_KEPT;
    let mut messages = Vec::new();
    for mut said in streaming {
        if said.content.is_empty() || room == 0 {
            continue;
        }
        said.content
            .truncate(said.content.floor_char_boundary(room));
        room -= said.content.len();
        messages.push(said);
    }
    messages
}

async fn interrupt(
    store: &Store,
    turn: &Turn,
    open: &[(Call, &'static str)],
    streaming: Vec<Said>,
) -> String {
    let partial = Reply {
        messages: kept(streaming),
        calls: Vec::new(),
        usage: None,
    };
    let interrupted = store
        .scoped(&turn.agent, async |transaction| {
            if transaction.execute(INTERRUPT, &[&turn.id]).await? == 1 {
                round::interrupted(transaction, turn, open).await?;
                insert_reply(transaction, turn, &partial).await?;
                events::append(transaction, &turn.agent).await?;
            }
            Ok(transaction
                .query_opt(LAST, &[&turn.id])
                .await?
                .map(|row| row.get(0)))
        })
        .await;
    match interrupted {
        Ok(last) => last.unwrap_or_else(|| turn.message.clone()),
        Err(error) => {
            report(&error);
            turn.message.clone()
        }
    }
}

/// The app conversation's messages in the order they were said, or None when the core serves no such agent: the
/// owner's, what complete and interrupted turns said, the messages that point, and each question a call put to the
/// person in its place; a call row with no text and the tool rows stay out. `reply` is what the running turn has said
/// that this list does not show yet.
pub async fn history(
    store: &Store,
    agent: &AgentId,
    running: &Running,
) -> Result<Option<History>, StoreError> {
    store
        .scoped(agent, async |transaction| {
            if transaction
                .query_opt(AGENT, &[&agent.as_str()])
                .await?
                .is_none()
            {
                return Ok(None);
            }
            let conversation: Option<Uuid> = transaction
                .query_opt(CONVERSATION, &[&agent.as_str()])
                .await?
                .map(|row| row.get(0));
            let (session_id, messages, reply) = match conversation {
                Some(id) => {
                    let (messages, reply) = shown(transaction, agent, id, running).await?;
                    (Some(id.to_string()), messages, reply)
                }
                None => (None, entries(transaction, agent, None).await?, None),
            };
            Ok(Some(History {
                agent: agent.as_str().to_owned(),
                session_id,
                messages,
                reply,
            }))
        })
        .await
}

/// The messages of one conversation of the agent, as [`history`] gives the app conversation's.
pub async fn history_of(
    store: &Store,
    agent: &AgentId,
    conversation: Uuid,
    running: &Running,
) -> Result<History, StoreError> {
    store
        .scoped(agent, async |transaction| {
            let (messages, reply) = shown(transaction, agent, conversation, running).await?;
            Ok(History {
                agent: agent.as_str().to_owned(),
                session_id: Some(conversation.to_string()),
                messages,
                reply,
            })
        })
        .await
}

/// The messages and `reply` of one conversation. The stream is copied before the store is read, so a turn that ends
/// during the read cannot drop its words between the two queries. When the messages still say the turn is running
/// and it has ended, the read is done once more and that read sees the stored rows.
async fn shown(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    running: &Running,
) -> Result<(Vec<Entry>, Option<Vec<Draft>>), StoreError> {
    let session = conversation.to_string();
    let mut streamed = running.snapshot(conversation);
    let mut messages = entries(transaction, agent, Some(&session)).await?;
    let mut reply = draft(transaction, &session, &messages, &streamed).await?;
    if says_running(&messages)
        && transaction
            .query_opt(STILL_RUNNING, &[&conversation])
            .await?
            .is_none()
    {
        streamed = running.snapshot(conversation);
        messages = entries(transaction, agent, Some(&session)).await?;
        reply = draft(transaction, &session, &messages, &streamed).await?;
    }
    Ok((messages, reply))
}

fn says_running(messages: &[Entry]) -> bool {
    messages
        .iter()
        .any(|entry| entry.state.as_deref() == Some("running"))
}

/// Stored assistant text of the running turn, then `streamed`. Empty is absent.
async fn draft(
    transaction: &Transaction<'_>,
    session: &str,
    messages: &[Entry],
    streamed: &[Said],
) -> Result<Option<Vec<Draft>>, StoreError> {
    let mut reply: Vec<Draft> = transaction
        .query(RUNNING_REPLY, &[&session])
        .await?
        .iter()
        .map(|row| Draft {
            id: row.get("uid"),
            content: row.get("content"),
        })
        .collect();
    let stored: HashSet<String> = reply
        .iter()
        .map(|item| item.id.clone())
        .chain(messages.iter().map(|entry| entry.id.clone()))
        .collect();
    reply.extend(streamed.iter().filter_map(|said| {
        (!said.content.is_empty() && !stored.contains(&said.uid)).then_some(Draft {
            id: said.uid.clone(),
            content: said.content.clone(),
        })
    }));
    Ok((!reply.is_empty()).then_some(reply))
}

/// The history's messages of the conversation `session_id`, in order; none for no conversation.
pub(crate) async fn entries(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    session_id: Option<&str>,
) -> Result<Vec<Entry>, StoreError> {
    Ok(transaction
        .query(HISTORY, &[&agent.as_str(), &session_id])
        .await?
        .iter()
        .map(|row| Entry {
            id: row.get("uid"),
            role: row.get("role"),
            content: row.get("content"),
            timestamp: row.get("ts"),
            pointer: row
                .get::<_, Option<Json<Pointer>>>("pointer")
                .map(|Json(pointer)| pointer),
            question: row
                .get::<_, Option<Json<Value>>>("question")
                .map(|Json(question)| question),
            target: row.get("target"),
            code: row.get("code"),
            data: row
                .get::<_, Option<Json<Value>>>("data")
                .map(|Json(data)| data),
            state: row.get("state"),
            answers: row.get("answers"),
            cause: row.get("cause"),
            resets_at: row.get("resets_at"),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(content: String) -> Said {
        Said {
            uid: "m".to_owned(),
            content,
        }
    }

    #[test]
    fn a_stopped_reply_is_kept_whole_under_the_limit_and_cut_at_a_character_over_it() {
        let short = "안녕하세요".repeat(10);
        assert_eq!(kept(vec![said(short.clone())])[0].content, short);

        // Each syllable is three bytes and the limit is not a multiple of three, so it falls inside a syllable.
        let long = "가".repeat(STOPPED_KEPT);
        assert_ne!(STOPPED_KEPT % 3, 0);
        let cut = kept(vec![said(long)]).remove(0).content;
        assert!(cut.len() <= STOPPED_KEPT);
        assert!(cut.len() > STOPPED_KEPT - 3);
        assert!(cut.chars().all(|c| c == '가'));
    }
}
