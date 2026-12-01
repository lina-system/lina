//! One turn: admit, call, then commit or fail, each step one scoped transaction, none open while the model answers or
//! a tool runs. A reply that asks for tools is a round: its call row is stored, the tools run, their results are
//! stored, and the model is called again. The turn row holds the turn's state; this module keeps none of its own.

use std::error::Error as _;
use std::iter;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::events;
use crate::frames::{Frame, ToolCall};
use crate::model::{Call, Message, Model, ModelError, Request};
use crate::prompt;
use crate::split::{Piece, Splitter};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::tools::{Progress, Tools};

/// An agent the core serves: a row with a model that is not deleted.
const AGENT: &str = "SELECT model, reasoning_effort, persona, timezone, display_name, specialty
    FROM memory.agents WHERE agent_id = $1 AND model IS NOT NULL AND deleted_at IS NULL";

const CREATE_CONVERSATION: &str =
    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
    VALUES ($1, $2, 'app', $3) ON CONFLICT (agent_id, kind) DO NOTHING";

const CONVERSATION: &str = "SELECT conversation_id FROM memory.conversations
    WHERE agent_id = $1 AND kind = 'app'";

/// Admission locks the conversation, so turn `seq` order is commit order within it.
const LOCK_CONVERSATION: &str = "SELECT conversation_id FROM memory.conversations
    WHERE agent_id = $1 AND kind = 'app' FOR UPDATE";

const START_TURN: &str =
    "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
    VALUES ($1, $2, $3, 'running', $4, $5)
    ON CONFLICT (conversation_id) WHERE state = 'running' DO NOTHING";

/// The owner's words under the app's first line, which tells the model the date in the agent's time zone.
const OWNER_MESSAGE: &str = r"INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, speaker, scope, content, content_sha256, ts)
    SELECT $1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', content,
           encode(sha256(convert_to(content, 'UTF8')), 'hex'), now()
    FROM (SELECT '[LINA app] ' || to_char(now() AT TIME ZONE $5::text, 'YYYY-MM-DD HH24:MI') || ' ' || $5
                 || E'\n\n' || $6 AS content) AS owner
    RETURNING content";

const REQUEST: &str =
    "SELECT conversations.system_prompt, turns.model, turns.reasoning_effort, agents.workdir
    FROM memory.turns JOIN memory.conversations USING (conversation_id)
        JOIN memory.agents ON agents.agent_id = turns.agent_id
    WHERE turns.turn_id = $1";

/// Every user row of the conversation, and every row of a complete turn or of the running turn `$2`. A turn that ended
/// mid-round left a call row whose results may be missing, and a request that carries it fails.
const TRANSCRIPT: &str = "SELECT messages.uid, messages.role, messages.content,
        extract(epoch FROM messages.ts)::float8 AS ts, messages.tool_calls, messages.tool_call_id
    FROM memory.messages JOIN memory.turns USING (turn_id)
    WHERE turns.conversation_id = $1
        AND (messages.role = 'user' OR turns.state = 'complete' OR turns.turn_id = $2)
    ORDER BY turns.seq, messages.message_id";

const COMPLETE: &str = "UPDATE memory.turns SET state = 'complete', usage = $2, ended_at = now()
    WHERE turn_id = $1 AND state = 'running'";

const STATE: &str = "SELECT state FROM memory.turns WHERE turn_id = $1";

const ASSISTANT_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_calls)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'assistant', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(),
            $6)
    ON CONFLICT (uid) DO NOTHING";

const TOOL_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_call_id, tool_name)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'tool', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(),
            $6, $7)";

const FAIL: &str = "UPDATE memory.turns SET state = 'failed', error = $2, ended_at = now()
    WHERE turn_id = $1 AND state = 'running'";

const NO_TEXT: &str = "the model answered with no text";
pub const STORE_FAILED: &str = "the store failed; the core's log has the detail";
const LOST: &str = "the turn ended before its reply was stored";

/// The waits before the second and the third attempt when magpie names none.
const WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

pub enum Admission {
    Admitted(Turn),
    UnknownAgent,
    /// A turn of the conversation is still running.
    Busy,
}

/// An admitted turn: its row is `running` and the owner's message is stored.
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
struct Reply {
    messages: Vec<Said>,
    calls: Vec<Call>,
    usage: Option<Value>,
}

/// What every request of the turn shares, read once when the turn starts.
struct Context {
    system: String,
    model: String,
    effort: String,
    workdir: Option<PathBuf>,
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
}

fn uid(agent: &AgentId) -> String {
    format!("agent:{}:{}", agent.as_str(), Uuid::new_v4().simple())
}

/// A client that left does not stop its turn, so a closed response is not an error.
fn send(frames: &UnboundedSender<Frame>, frame: Frame) {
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

pub async fn admit(store: &Store, agent: &AgentId, words: &str) -> Result<Admission, StoreError> {
    let (conversation, turn, message) = (Uuid::new_v4(), Uuid::new_v4(), uid(agent));
    store
        .scoped(agent, async move |transaction| {
            let Some(row) = transaction.query_opt(AGENT, &[&agent.as_str()]).await? else {
                return Ok(Admission::UnknownAgent);
            };
            let system = prompt::system(
                agent.as_str(),
                row.get("display_name"),
                row.get("specialty"),
                row.get("persona"),
            );
            transaction
                .execute(
                    CREATE_CONVERSATION,
                    &[&conversation, &agent.as_str(), &system],
                )
                .await?;
            let conversation: Uuid = transaction
                .query_one(LOCK_CONVERSATION, &[&agent.as_str()])
                .await?
                .get(0);
            let model: &str = row.get("model");
            let effort: &str = row.get("reasoning_effort");
            let started = transaction
                .execute(
                    START_TURN,
                    &[&turn, &agent.as_str(), &conversation, &model, &effort],
                )
                .await?;
            if started == 0 {
                return Ok(Admission::Busy);
            }
            let timezone: &str = row.get("timezone");
            let content: String = transaction
                .query_one(
                    OWNER_MESSAGE,
                    &[
                        &message,
                        &agent.as_str(),
                        &conversation.to_string(),
                        &turn,
                        &timezone,
                        &words,
                    ],
                )
                .await?
                .get(0);
            Ok(Admission::Admitted(Turn {
                agent: agent.clone(),
                conversation,
                id: turn,
                message,
                content,
            }))
        })
        .await
}

/// Runs an admitted turn to its end, sending its frames from `talk.started` to `done`.
pub async fn run(
    store: &Store,
    model: &impl Model,
    home: &Path,
    turn: Turn,
    frames: UnboundedSender<Frame>,
) {
    send(
        &frames,
        Frame::TalkStarted {
            agent: turn.agent.as_str().to_owned(),
            session_id: turn.conversation.to_string(),
            message_id: turn.message.clone(),
        },
    );
    send(
        &frames,
        Frame::RunStarted {
            content: turn.content.clone(),
        },
    );
    let failure = match answer(store, model, home, &turn, &frames).await {
        Ok(answer) => {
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
            return;
        }
        Err(failure) => failure,
    };
    fail(store, &turn, &failure).await;
    send(&frames, Frame::Error { message: failure });
    send(&frames, Frame::Done);
}

/// Calls the model, a round for each reply that asks for tools, until a reply without calls is committed.
async fn answer(
    store: &Store,
    model: &impl Model,
    home: &Path,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
) -> Result<Answer, String> {
    let context = store
        .scoped(&turn.agent, async |transaction| {
            let row = transaction.query_one(REQUEST, &[&turn.id]).await?;
            Ok(Context {
                system: row.get(0),
                model: row.get(1),
                effort: row.get(2),
                workdir: row.get::<_, Option<String>>(3).map(PathBuf::from),
            })
        })
        .await
        .map_err(stored)?;
    let tools = Tools::new(context.workdir.clone(), home.to_owned());
    let mut said = Vec::new();
    loop {
        let reply = call(store, model, &context, &tools, turn, frames).await?;
        if reply.calls.is_empty() {
            let last = reply.messages.last().ok_or(NO_TEXT)?.uid.clone();
            return match commit(store, turn, &reply).await {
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
            };
        }
        round(store, &tools, turn, &reply, frames).await?;
        said.extend(reply.messages);
    }
}

fn stored(error: StoreError) -> String {
    report(&error);
    STORE_FAILED.to_owned()
}

/// Calls the model with the stored conversation and streams the reply's messages as they arrive.
async fn call(
    store: &Store,
    model: &impl Model,
    context: &Context,
    tools: &Tools,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
) -> Result<Reply, String> {
    let messages = store
        .scoped(&turn.agent, async |transaction| {
            Ok(transaction
                .query(TRANSCRIPT, &[&turn.conversation, &Some(turn.id)])
                .await?
                .iter()
                .map(message)
                .collect::<Vec<_>>())
        })
        .await
        .map_err(stored)?;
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
            match model.complete(request, text.clone()).await {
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
    match row.get("role") {
        "user" => Message::User(content),
        "tool" => Message::Tool {
            call: row.get("tool_call_id"),
            content,
        },
        _ => Message::Assistant {
            content,
            calls: row
                .get::<_, Option<Json<Vec<Call>>>>("tool_calls")
                .map_or_else(Vec::new, |Json(calls)| calls),
        },
    }
}

/// One round: the call row is stored before any tool runs, then the calls run, then the results are stored.
async fn round(
    store: &Store,
    tools: &Tools,
    turn: &Turn,
    reply: &Reply,
    frames: &UnboundedSender<Frame>,
) -> Result<(), String> {
    store
        .scoped(&turn.agent, async |transaction| {
            insert_reply(transaction, turn, reply).await
        })
        .await
        .map_err(stored)?;
    let arguments: Vec<Value> = reply
        .calls
        .iter()
        .map(|call| serde_json::from_str(&call.arguments).unwrap_or(Value::Null))
        .collect();
    let calls: Vec<(&str, &Value)> = reply
        .calls
        .iter()
        .zip(&arguments)
        .map(|(call, arguments)| (call.name.as_str(), arguments))
        .collect();
    let named: Vec<ToolCall> = reply
        .calls
        .iter()
        .zip(&arguments)
        .map(|(call, arguments)| ToolCall {
            call_id: call.id.clone(),
            tool_name: call.name.clone(),
            preview: tools.preview(&call.name, arguments),
        })
        .collect();
    let results = tools
        .run(&calls, |index, progress| {
            let call = named[index].clone();
            send(
                frames,
                match progress {
                    Progress::Started => Frame::ToolStarted(call),
                    Progress::Ended { failed } => Frame::ToolEnded { call, failed },
                },
            );
        })
        .await;
    let results = tools.fit(
        calls
            .iter()
            .zip(results)
            .map(|((name, _), result)| (*name, result.to_string()))
            .collect(),
    );
    store
        .scoped(&turn.agent, async |transaction| {
            let conversation = turn.conversation.to_string();
            for (call, result) in reply.calls.iter().zip(&results) {
                transaction
                    .execute(
                        TOOL_MESSAGE,
                        &[
                            &uid(&turn.agent),
                            &turn.agent.as_str(),
                            &conversation,
                            &turn.id,
                            result,
                            &call.id,
                            &call.name,
                        ],
                    )
                    .await?;
            }
            Ok(())
        })
        .await
        .map_err(stored)
}

/// Stores the reply's messages as assistant rows; its calls ride on the last, and a reply with calls that said nothing
/// gets one empty row to carry them.
async fn insert_reply(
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
            Frame::MessageStarted { id }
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
    let landed = match attempt().await {
        Err(error) => {
            report(&error);
            attempt().await
        }
        landed => landed,
    };
    if matches!(landed, Ok(true)) {
        store.appended();
    }
    landed
}

/// Ends a running turn as failed; the owner's message stays and the next request carries it.
async fn fail(store: &Store, turn: &Turn, message: &str) {
    let failed = store
        .scoped(&turn.agent, async |transaction| {
            // A turn that already ended gets no second event.
            if transaction.execute(FAIL, &[&turn.id, &message]).await? == 1 {
                events::append(transaction, &turn.agent).await?;
            }
            Ok(())
        })
        .await;
    match failed {
        Ok(()) => store.appended(),
        Err(error) => report(&error),
    }
}

/// The app conversation's messages in transcript order, or None when the core serves no such agent: the owner's, and
/// what complete turns said; a call row with no text and the tool rows stay out.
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
            let messages = transaction
                .query(TRANSCRIPT, &[&conversation, &None::<Uuid>])
                .await?
                .iter()
                .filter(|row| match row.get("role") {
                    "user" => true,
                    "assistant" => !row.get::<_, &str>("content").is_empty(),
                    _ => false,
                })
                .map(|row| Entry {
                    id: row.get("uid"),
                    role: row.get("role"),
                    content: row.get("content"),
                    timestamp: row.get("ts"),
                })
                .collect();
            Ok(Some(History {
                agent: agent.as_str().to_owned(),
                session_id: conversation.map(|id| id.to_string()),
                messages,
            }))
        })
        .await
}
