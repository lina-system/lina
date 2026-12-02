//! One turn: admit, call, then commit or fail, each step one scoped transaction, none open while the model answers or
//! a tool runs. A reply that asks for tools is a round (crate::round), and the model is called again. A stop drops the
//! turn wherever it waits and one more transaction ends it as interrupted. The turn row holds the turn's state; this
//! module keeps none of its own.

use std::error::Error as _;
use std::iter;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::sync::Notify;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::ask::{Questions, todo};
use crate::events;
use crate::frames::Frame;
use crate::hooks::{At, Hooks};
use crate::mcp::Servers;
use crate::model::{Call, Magpie, Message, Model, ModelError, Part, Request, summary, with_images};
use crate::point::Pointer;
use crate::prompt;
use crate::round::{self, Outcome, Round};
use crate::skills;
use crate::split::{Piece, Splitter};
use crate::steer::{self, Steers};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::tools::{Needs, Shells, Tools};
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

pub(crate) const USER_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, speaker, scope, content, content_sha256, ts, native)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'user', $5, 'agent', $6, encode(sha256(convert_to($6, 'UTF8')), 'hex'), now(),
            $7)";

const REQUEST: &str =
    "SELECT conversations.system_prompt, turns.model, turns.reasoning_effort, agents.workdir, agents.timezone
    FROM memory.turns JOIN memory.conversations USING (conversation_id)
        JOIN memory.agents ON agents.agent_id = turns.agent_id
    WHERE turns.turn_id = $1";

/// Every user row of the conversation, and every row of a complete or interrupted turn or of the running turn `$2`. A
/// turn that failed mid-round left a call row whose results may be missing, and a request that carries it fails; an
/// interrupted turn kept each result it stored, and a request drops its calls that have none (`answered`). A request
/// stops at its own turn: the message of a later turn that waits behind it is not in it.
const TRANSCRIPT: &str = "SELECT messages.uid, messages.role, messages.content,
        extract(epoch FROM messages.ts)::float8 AS ts, messages.tool_calls, messages.tool_call_id,
        messages.native->'parts' AS parts
    FROM memory.messages JOIN memory.turns USING (turn_id)
    WHERE turns.conversation_id = $1
        AND (messages.role = 'user' OR turns.state IN ('complete', 'interrupted') OR turns.turn_id = $2)
        AND turns.seq <= (SELECT own.seq FROM memory.turns AS own WHERE own.turn_id = $2)
    ORDER BY turns.seq, messages.message_id";

/// The history's rows of the conversation `$2`, whose rows the core writes with `session_id` = the conversation: the
/// owner's, what complete and interrupted turns said with text, and every row of no turn, which is a message that
/// points. A turn's row sorts by its turn's `seq`. A row of no turn sorts after the reply stored last before it: turns
/// of a conversation run one at a time and their replies are stored while they run, so replies are in `seq` order by
/// `message_id`, while the owner's message of a waiting turn is stored early and does not count. A turn's skills note
/// (crate::skills::note) is for the model only and stays out.
const HISTORY: &str = "SELECT uid, role, content, ts, pointer FROM (
        SELECT messages.message_id, messages.uid, messages.role, messages.content, messages.turn_id, turns.state,
            extract(epoch FROM messages.ts)::float8 AS ts, messages.native -> 'ref' AS pointer,
            coalesce(turns.seq,
                     max(turns.seq) FILTER (WHERE messages.role <> 'user') OVER (ORDER BY messages.message_id),
                     0) AS place
        FROM memory.messages LEFT JOIN memory.turns ON turns.turn_id = messages.turn_id
        WHERE messages.agent_id = $1 AND messages.session_id = $2
            AND (messages.native ? 'skills') IS NOT TRUE) AS conversation
    WHERE role = 'user' OR turn_id IS NULL
        OR (role = 'assistant' AND state IN ('complete', 'interrupted') AND content <> '')
    ORDER BY place, message_id";

const COMPLETE: &str = "UPDATE memory.turns SET state = 'complete', usage = $2, ended_at = now()
    WHERE turn_id = $1 AND state = 'running'";

const STATE: &str = "SELECT state FROM memory.turns WHERE turn_id = $1";

const ASSISTANT_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_calls)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'assistant', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(),
            $6)
    ON CONFLICT (uid) DO NOTHING";

/// Also from `queued`: a turn whose start failed never became `running`.
const FAIL: &str = "UPDATE memory.turns SET state = 'failed', error = $2, ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

/// Also from `queued`: a turn stopped while it waited never started.
const INTERRUPT: &str = "UPDATE memory.turns SET state = 'interrupted', ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

/// The turn's last message as the history shows it, so never its skills note; the owner's message is always there.
const LAST: &str = "SELECT uid FROM memory.messages
    WHERE turn_id = $1 AND (native ? 'skills') IS NOT TRUE
        AND (role = 'user' OR (role = 'assistant' AND content <> ''))
    ORDER BY message_id DESC LIMIT 1";

const NO_TEXT: &str = "the model answered with no text";
pub const STORE_FAILED: &str = "the store failed; the core's log has the detail";
const LOST: &str = "the turn ended before its reply was stored";

/// The most times the pre_verify hooks may keep one turn going.
const NUDGES: u32 = 3;

/// The waits before the second and the third attempt when magpie names none.
const WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

/// What turns are served with. The fields are in name order: a part that serves turns adds its field here and its value
/// where serve builds it, so run and answer take no argument for it.
pub struct Services {
    /// The LINA home, whose credential stores the tools never read.
    pub home: PathBuf,
    /// The shell hooks of the home, run at points of each turn.
    pub hooks: Hooks,
    pub model: Magpie,
    /// The questions the turns wait on. They are this process's memory, so a restart forgets them.
    pub questions: Arc<Questions>,
    /// Wakes the refine loop (crate::refine) when a turn ends; nothing waits for what it does.
    pub refine: Notify,
    /// The MCP servers of the home; every turn offers their tools.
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
struct Said {
    uid: String,
    content: String,
}

/// One reply of the model: the messages it said, the tool calls it ended with, and its usage.
pub struct Reply {
    messages: Vec<Said>,
    pub calls: Vec<Call>,
    usage: Option<Value>,
}

/// What every request of the turn shares, read once when the turn starts.
struct Context {
    system: String,
    model: String,
    effort: String,
    workdir: Option<PathBuf>,
    /// The agent's time zone, for the first line of a steer the turn takes.
    timezone: String,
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

#[derive(Serialize)]
pub struct History {
    agent: String,
    session_id: Option<String>,
    messages: Vec<Entry>,
}

#[derive(Serialize)]
struct Entry {
    id: String,
    role: String,
    content: String,
    timestamp: f64,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pointer: Option<Pointer>,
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

/// The detail of a store error goes to stderr only; tokio-postgres keeps the server's message in the source.
pub fn report(error: &StoreError) {
    let message = iter::successors(error.source(), |&cause| cause.source())
        .fold(error.to_string(), |message, cause| {
            format!("{message}: {cause}")
        });
    eprintln!("lina-core: {message}");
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
    let system = prompt::system(
        agent.as_str(),
        row.get("display_name"),
        row.get("specialty"),
        row.get("persona"),
    );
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

/// Who a user message of a turn is from: the label of its first line and its speaker.
#[derive(Clone, Copy)]
pub enum Opener {
    /// A pre_verify hook that keeps the turn going.
    Hook,
    Owner,
    Schedule,
}

impl Opener {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Opener::Hook => "[LINA hook]",
            Opener::Owner => "[LINA app]",
            Opener::Schedule => "[LINA schedule]",
        }
    }

    pub(crate) fn speaker(self) -> &'static str {
        match self {
            Opener::Hook | Opener::Schedule => "gateway",
            Opener::Owner => "owner",
        }
    }
}

/// Queues a turn at the end of `conversation` with its first message. Locks the conversation row.
#[expect(
    clippy::too_many_arguments,
    reason = "a turn's identity, its agent row and its message"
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
    let mut turn = Turn {
        agent: agent.clone(),
        conversation,
        id,
        message: opening(agent, id),
        content: String::new(),
    };
    turn.content = insert_message(
        transaction,
        &turn,
        &turn.message,
        row.get("timezone"),
        opener,
        words,
        images,
    )
    .await?;
    Ok(turn)
}

/// Stores a message of `turn` under `uid`: the words under a first line that names who sent them and tells the model
/// the date in the agent's time zone, with the images sent with them. Returns its stored content.
pub async fn insert_message(
    transaction: &Transaction<'_>,
    turn: &Turn,
    uid: &str,
    timezone: &str,
    opener: Opener,
    words: &str,
    images: &[String],
) -> Result<String, StoreError> {
    let first: String = transaction
        .query_one(FIRST_LINE, &[&opener.label(), &timezone])
        .await?
        .get(0);
    let (content, native) = with_images(format!("{first}\n\n{words}"), images.to_vec());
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

/// Admits a turn of the owner's under `id`, its message with the images sent with it, as data URLs. Their words
/// answer each question of the conversation that became their to-do, and the turn carries them.
pub async fn admit(
    store: &Store,
    agent: &AgentId,
    id: Uuid,
    words: &str,
    images: &[String],
) -> Result<Admission, StoreError> {
    store
        .scoped(agent, async |transaction| {
            let Some(row) = self::agent(transaction, agent).await? else {
                return Ok(Admission::UnknownAgent);
            };
            let conversation = app_conversation(transaction, agent, &row).await?;
            // Before the conversation's row lock: a work change takes the events lock first.
            for raised in work::todos_raised(transaction, &todo::prefix(conversation)).await? {
                work::todo_close(transaction, raised, words, EndedBy::Person).await?;
            }
            let turn = queue(
                transaction,
                agent,
                &row,
                conversation,
                id,
                Opener::Owner,
                words,
                images,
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
            Ok::<_, String>((answer, context))
        } => Some(ended),
    };
    let failure = match ended {
        None => {
            let last = interrupt(&services.store, &turn, &open).await;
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
        Some(Err(failure)) => failure,
    };
    fail(&services.store, &turn, &failure).await;
    send(&frames, Frame::Error { message: failure });
    send(&frames, Frame::Done);
}

/// Marks the turn running and reads what its requests share.
async fn start(services: &Services, turn: &Turn) -> Result<Context, String> {
    services
        .store
        .scoped(&turn.agent, async |transaction| {
            transaction.execute(START_TURN, &[&turn.id]).await?;
            skills::note(transaction, &services.home, turn).await?;
            let row = transaction.query_one(REQUEST, &[&turn.id]).await?;
            Ok(Context {
                system: row.get(0),
                model: row.get(1),
                effort: row.get(2),
                workdir: row.get::<_, Option<String>>(3).map(PathBuf::from),
                timezone: row.get(4),
            })
        })
        .await
        .map_err(stored)
}

/// Calls the model, a round for each reply that asks for tools, until a reply without calls, or the reply of a halted
/// round, is committed. A pre_llm_call hook may veto the turn before its first request, its veto then the answer, or add
/// context to its opening message; a pre_verify hook may keep a turn that edited files going.
async fn answer(
    services: &Services,
    context: &Context,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
    open: &mut Vec<(Call, &'static str)>,
) -> Result<Answer, String> {
    let at = context.at(turn);
    let added = match services.hooks.pre_llm_call(&at, &turn.content).await {
        Ok(added) => added,
        Err(message) => {
            let reply = spoken(message, None, &turn.agent, frames);
            return finish(&services.store, turn, Vec::new(), reply).await;
        }
    };
    let tools = Tools::offered(&Needs {
        agent: &turn.agent,
        conversation: turn.conversation,
        frames,
        services,
        turn,
        workdir: context.workdir.clone(),
    })
    .await;
    let mut round = Round::new(tools);
    let mut said = Vec::new();
    let mut nudges = 0;
    loop {
        // A step boundary: the steers that wait join the turn, after every call before them has its result.
        steer::take(services, turn, &context.timezone).await?;
        let mut reply = call(
            services,
            context,
            &round.tools,
            turn,
            frames,
            added.as_deref(),
        )
        .await?;
        if !reply.calls.is_empty() {
            let halt = match round
                .take(services, &at, turn, &mut reply, frames, open)
                .await?
            {
                Outcome::Dropped => continue,
                Outcome::Stored => None,
                Outcome::Halted(text) => Some(text),
            };
            said.extend(reply.messages);
            let Some(text) = halt else { continue };
            // The halt's reply is the turn's final answer, streamed as one message.
            reply = spoken(text, reply.usage, &turn.agent, frames);
        } else if nudged(services, context, turn, &round, nudges, &reply).await? {
            nudges += 1;
            said.extend(reply.messages);
            continue;
        }
        return finish(&services.store, turn, said, reply).await;
    }
}

/// A reply of this one message and no calls, streamed as the model's are.
fn spoken(
    text: String,
    usage: Option<Value>,
    agent: &AgentId,
    frames: &UnboundedSender<Frame>,
) -> Reply {
    let mut messages = Vec::new();
    for piece in [Piece::Start, Piece::Text(text)] {
        take(&mut messages, piece, agent, frames);
    }
    Reply {
        messages,
        calls: Vec::new(),
        usage,
    }
}

/// Commits the reply that ends the turn, after the messages the turn `said` before it.
async fn finish(
    store: &Store,
    turn: &Turn,
    mut said: Vec<Said>,
    reply: Reply,
) -> Result<Answer, String> {
    let last = reply.messages.last().ok_or(NO_TEXT)?.uid.clone();
    match commit(store, turn, &reply).await {
        Ok(true) => {
            said.extend(reply.messages);
            Ok(Answer {
                said,
                last,
                usage: reply.usage,
            })
        }
        Ok(false) => Err(LOST.to_owned()),
        Err(error) => Err(stored(error)),
    }
}

/// Fires pre_verify for a reply without calls that would end a turn that edited files, at most [`NUDGES`] times a turn.
/// True when a hook keeps the turn going: the reply, then the hook's message as a user row of the turn, are stored in
/// one transaction, so the next request carries both.
async fn nudged(
    services: &Services,
    context: &Context,
    turn: &Turn,
    round: &Round,
    nudges: u32,
    reply: &Reply,
) -> Result<bool, String> {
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
            insert_message(
                transaction,
                turn,
                &uid(&turn.agent),
                &context.timezone,
                Opener::Hook,
                &message,
                &[],
            )
            .await?;
            Ok(())
        })
        .await
        .map_err(stored)?;
    Ok(true)
}

pub fn stored(error: StoreError) -> String {
    report(&error);
    STORE_FAILED.to_owned()
}

/// Calls the model with the stored conversation and streams the reply's messages as they arrive. The context the
/// turn's pre_llm_call hooks `added` rides on its opening message in every request and is never stored, so the
/// conversation's rows, and every request of a later turn, stay as they were.
async fn call(
    services: &Services,
    context: &Context,
    tools: &Tools,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
    added: Option<&str>,
) -> Result<Reply, String> {
    let messages = services
        .store
        .scoped(&turn.agent, async |transaction| {
            Ok(transaction
                .query(TRANSCRIPT, &[&turn.conversation, &turn.id])
                .await?
                .iter()
                .map(|row| {
                    let mut message = message(row);
                    if let Some(added) = added
                        && row.get::<_, &str>("uid") == turn.message
                    {
                        add(&mut message, added);
                    }
                    message
                })
                .collect::<Vec<_>>())
        })
        .await
        .map_err(stored)?;
    let messages = answered(messages);
    let conversation = turn.conversation.to_string();
    let request = Request {
        model: &context.model,
        effort: &context.effort,
        conversation: &conversation,
        system: &context.system,
        messages: &messages,
        tools: &tools.definitions(),
    };
    let (text, mut deltas) = mpsc::channel(32);
    let mut splitter = Splitter::default();
    let mut said = Vec::new();
    // A retry means no text reached the channel, so the splitter and `said` start clean.
    let attempts = async move {
        let mut waits = WAITS.iter();
        loop {
            match services.model.complete(request, text.clone()).await {
                Err(ModelError::Retry { after, message }) => match waits.next() {
                    Some(wait) => tokio::time::sleep(after.unwrap_or(*wait)).await,
                    None => break Err(message),
                },
                result => break result.map_err(ModelError::into_message),
            }
        }
    };
    let (completion, ()) = tokio::join!(attempts, async {
        while let Some(delta) = deltas.recv().await {
            for piece in splitter.push(&delta) {
                take(&mut said, piece, &turn.agent, frames);
            }
        }
    });
    let completion = completion?;
    for piece in splitter.finish(!completion.calls.is_empty()) {
        take(&mut said, piece, &turn.agent, frames);
    }
    Ok(Reply {
        messages: said,
        calls: completion.calls,
        usage: completion.usage,
    })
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
            content,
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

/// Appends `added` after a blank line to the text of a user message: to its text part when it has images.
fn add(message: &mut Message, added: &str) {
    let Message::User { content, parts } = message else {
        return;
    };
    let text = parts.iter_mut().find_map(|part| match part {
        Part::Text { text } => Some(text),
        Part::ImageUrl { .. } => None,
    });
    match text {
        Some(text) => {
            text.push_str(&format!("\n\n{added}"));
            *content = summary(parts);
        }
        None => content.push_str(&format!("\n\n{added}")),
    }
}

/// Keeps of each assistant message only the calls that the tool messages right after it answer, and drops one left
/// with no call and no text: a stopped turn stores no result for a call that only reads. A call pairs with the tool
/// messages that follow it, never with every id of the conversation, since a later round may send a call id again.
fn answered(messages: Vec<Message>) -> Vec<Message> {
    let mut kept = Vec::with_capacity(messages.len());
    // Walking backwards, the ids of the tool messages that directly follow the message at hand.
    let mut results = Vec::new();
    for message in messages.into_iter().rev() {
        match message {
            Message::Tool { ref call, .. } => {
                results.push(call.clone());
                kept.push(message);
            }
            Message::Assistant { content, mut calls } => {
                let asked = !calls.is_empty();
                calls.retain(|call| results.contains(&call.id));
                results.clear();
                if !asked || !calls.is_empty() || !content.is_empty() {
                    kept.push(Message::Assistant { content, calls });
                }
            }
            Message::User { .. } => {
                results.clear();
                kept.push(message);
            }
        }
    }
    kept.reverse();
    kept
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

fn take(said: &mut Vec<Said>, piece: Piece, agent: &AgentId, frames: &UnboundedSender<Frame>) {
    let frame = match piece {
        Piece::Start => {
            let id = uid(agent);
            said.push(Said {
                uid: id.clone(),
                content: String::new(),
            });
            Frame::MessageStarted { id, pointer: None }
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
    };
    send(frames, frame);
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
async fn fail(store: &Store, turn: &Turn, message: &str) {
    let failed = store
        .scoped(&turn.agent, async |transaction| {
            transaction.execute(round::UNKNOWN, &[&turn.id]).await?;
            // A turn that already ended gets no second event.
            if transaction.execute(FAIL, &[&turn.id, &message]).await? == 1 {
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
/// their results (crate::round), and the reply that was streaming is not stored. A turn that already ended
/// another way keeps its state. A store error leaves the owner's message as the last.
async fn interrupt(store: &Store, turn: &Turn, open: &[(Call, &'static str)]) -> String {
    let interrupted = store
        .scoped(&turn.agent, async |transaction| {
            if transaction.execute(INTERRUPT, &[&turn.id]).await? == 1 {
                round::interrupted(transaction, turn, open).await?;
                events::append(transaction, &turn.agent).await?;
            }
            Ok(transaction.query_one(LAST, &[&turn.id]).await?.get(0))
        })
        .await;
    match interrupted {
        Ok(last) => last,
        Err(error) => {
            report(&error);
            turn.message.clone()
        }
    }
}

/// The app conversation's messages in the order they were said, or None when the core serves no such agent: the
/// owner's, what complete and interrupted turns said, and the messages that point; a call row with no text and the
/// tool rows stay out.
pub async fn history(store: &Store, agent: &AgentId) -> Result<Option<History>, StoreError> {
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
            let session_id = conversation.map(|id| id.to_string());
            let messages = transaction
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
                })
                .collect();
            Ok(Some(History {
                agent: agent.as_str().to_owned(),
                session_id,
                messages,
            }))
        })
        .await
}
