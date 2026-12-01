//! One turn: admit, call, then commit or fail, each step one scoped transaction, none open while the model answers.
//! The turn row holds the turn's state; this module keeps none of its own.

use std::error::Error as _;
use std::iter;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::sync::mpsc::{self, UnboundedSender};
use uuid::Uuid;

use crate::events;
use crate::frames::Frame;
use crate::model::{Message, Model, ModelError, Request, Role};
use crate::prompt;
use crate::split::{Piece, Splitter};
use crate::store::{AgentId, Store, StoreError};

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

const QUEUE_TURN: &str =
    "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
    VALUES ($1, $2, $3, 'queued', $4, $5) RETURNING seq";

/// The conversation's task starts a turn when every earlier one has ended.
const START_TURN: &str =
    "UPDATE memory.turns SET state = 'running' WHERE turn_id = $1 AND state = 'queued'";

/// The owner's words under the app's first line, which tells the model the date in the agent's time zone.
const OWNER_MESSAGE: &str = r"INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, speaker, scope, content, content_sha256, ts)
    SELECT $1, 'agent', $2, $3, $3, $4, 'user', 'owner', 'agent', content,
           encode(sha256(convert_to(content, 'UTF8')), 'hex'), now()
    FROM (SELECT '[LINA app] ' || to_char(now() AT TIME ZONE $5::text, 'YYYY-MM-DD HH24:MI') || ' ' || $5
                 || E'\n\n' || $6 AS content) AS owner
    RETURNING content";

const REQUEST: &str = "SELECT conversations.system_prompt, turns.model, turns.reasoning_effort
    FROM memory.turns JOIN memory.conversations USING (conversation_id) WHERE turns.turn_id = $1";

/// Up to turn `seq` $2 when given: a turn's request leaves out the message of a later turn that waits behind it.
const TRANSCRIPT: &str =
    "SELECT messages.uid, messages.role, messages.content, extract(epoch FROM messages.ts)::float8
    FROM memory.messages JOIN memory.turns USING (turn_id)
    WHERE turns.conversation_id = $1 AND ($2::bigint IS NULL OR turns.seq <= $2)
    ORDER BY turns.seq, messages.message_id";

const COMPLETE: &str = "UPDATE memory.turns SET state = 'complete', usage = $2, ended_at = now()
    WHERE turn_id = $1 AND state = 'running'";

const STATE: &str = "SELECT state FROM memory.turns WHERE turn_id = $1";

const ASSISTANT_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'assistant', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now())
    ON CONFLICT (uid) DO NOTHING";

/// Also from `queued`: a turn whose start failed never became `running`.
const FAIL: &str = "UPDATE memory.turns SET state = 'failed', error = $2, ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

const NO_TEXT: &str = "the model answered with no text";
pub const STORE_FAILED: &str = "the store failed; the core's log has the detail";
const LOST: &str = "the turn ended before its reply was stored";

/// The waits before the second and the third attempt when magpie names none.
const WAITS: [Duration; 2] = [Duration::from_secs(2), Duration::from_secs(4)];

pub enum Admission {
    Admitted(Turn),
    UnknownAgent,
}

/// An admitted turn: its row is `queued` and the owner's message is stored.
pub struct Turn {
    pub agent: AgentId,
    pub conversation: Uuid,
    pub id: Uuid,
    seq: i64,
    /// The owner's message: its uid and its stored content.
    pub message: String,
    pub content: String,
}

/// One message of the reply, with the uid it got when its first text arrived.
struct Said {
    uid: String,
    content: String,
}

struct Reply {
    messages: Vec<Said>,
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
            let seq: i64 = transaction
                .query_one(
                    QUEUE_TURN,
                    &[&turn, &agent.as_str(), &conversation, &model, &effort],
                )
                .await?
                .get(0);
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
                seq,
                message,
                content,
            }))
        })
        .await
}

/// Runs an admitted turn to its end, sending its frames from `run.started` to `done`.
pub async fn run(store: &Store, model: &impl Model, turn: Turn, frames: UnboundedSender<Frame>) {
    send(
        &frames,
        Frame::RunStarted {
            content: turn.content.clone(),
        },
    );
    let failure = match call(store, model, &turn, &frames).await {
        Err(message) => message,
        Ok(reply) => match reply.messages.last() {
            None => NO_TEXT.to_owned(),
            Some(last) => match commit(store, &turn, &reply).await {
                Ok(true) => {
                    for said in &reply.messages {
                        send(
                            &frames,
                            Frame::AssistantCompleted {
                                message_id: said.uid.clone(),
                                content: said.content.clone(),
                            },
                        );
                    }
                    send(
                        &frames,
                        Frame::RunCompleted {
                            message_id: last.uid.clone(),
                            usage: reply.usage.clone(),
                        },
                    );
                    send(&frames, Frame::Done);
                    return;
                }
                Ok(false) => LOST.to_owned(),
                Err(error) => {
                    report(&error);
                    STORE_FAILED.to_owned()
                }
            },
        },
    };
    fail(store, &turn, &failure).await;
    send(&frames, Frame::Error { message: failure });
    send(&frames, Frame::Done);
}

/// Calls the model with the stored conversation and streams the reply's messages as they arrive.
async fn call(
    store: &Store,
    model: &impl Model,
    turn: &Turn,
    frames: &UnboundedSender<Frame>,
) -> Result<Reply, String> {
    let (system, model_name, effort, messages) = store
        .scoped(&turn.agent, async |transaction| {
            transaction.execute(START_TURN, &[&turn.id]).await?;
            let row = transaction.query_one(REQUEST, &[&turn.id]).await?;
            let messages: Vec<Message> = transaction
                .query(TRANSCRIPT, &[&turn.conversation, &Some(turn.seq)])
                .await?
                .iter()
                .map(|row| Message {
                    role: if row.get::<_, &str>(1) == "user" {
                        Role::User
                    } else {
                        Role::Assistant
                    },
                    content: row.get(2),
                })
                .collect();
            Ok((
                row.get::<_, String>(0),
                row.get::<_, String>(1),
                row.get::<_, String>(2),
                messages,
            ))
        })
        .await
        .map_err(|error| {
            report(&error);
            STORE_FAILED.to_owned()
        })?;
    let conversation = turn.conversation.to_string();
    let request = Request {
        model: &model_name,
        effort: &effort,
        conversation: &conversation,
        system: &system,
        messages: &messages,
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
    for piece in splitter.finish() {
        take(&mut said, piece, &turn.agent, frames);
    }
    Ok(Reply {
        messages: said,
        usage: completion.usage,
    })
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
                let conversation = turn.conversation.to_string();
                for said in &reply.messages {
                    transaction
                        .execute(
                            ASSISTANT_MESSAGE,
                            &[
                                &said.uid,
                                &turn.agent.as_str(),
                                &conversation,
                                &turn.id,
                                &said.content,
                            ],
                        )
                        .await?;
                }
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

/// Ends the turn as failed; the owner's message stays and the next request carries it.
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

/// The app conversation's messages in transcript order, or None when the core serves no such agent.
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
                .query(TRANSCRIPT, &[&conversation, &None::<i64>])
                .await?
                .iter()
                .map(|row| Entry {
                    id: row.get(0),
                    role: row.get(1),
                    content: row.get(2),
                    timestamp: row.get(3),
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
