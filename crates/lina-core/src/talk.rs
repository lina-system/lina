//! The stored side of a conversation: its rows, its queue of turns with the messages that open them and the replies
//! they store, the states a turn goes through, and its history. The loops that run a turn are crate::turn and run.

mod compact;
pub mod history;
pub mod run;

use std::path::PathBuf;

use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::ask::todo;
use crate::briefing;
use crate::events;
use crate::failure::Failure;
use crate::frames::Frame;
use crate::goal;
use crate::model::{self, Call, with_images};
use crate::point::{Pointer, PointerKind};
use crate::prompt;
use crate::round;
use crate::shells::Shells;
use crate::store::{AgentId, Store, StoreError, Transaction, report};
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

/// The first line of a message that opens or steers a turn: who sent it, and the date in the agent's time zone by the
/// store's clock.
const FIRST_LINE: &str =
    "SELECT $1::text || ' ' || to_char(now() AT TIME ZONE $2::text, 'YYYY-MM-DD HH24:MI')
    || ' ' || $2";

const USER_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, speaker, scope, content, content_sha256, ts, native)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'user', $5, 'agent', $6, encode(sha256(convert_to($6, 'UTF8')), 'hex'), now(),
            $7)";

const ASSISTANT_MESSAGE: &str = "INSERT INTO memory.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, scope, content, content_sha256, ts, tool_calls)
    VALUES ($1, 'agent', $2, $3, $3, $4, 'assistant', 'agent', $5, encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(),
            $6)
    ON CONFLICT (uid) DO NOTHING";

/// The stored prompt of the conversation `$1` when none of its turns ended within the cache life of `$2` seconds. A
/// turn ends right after its last answer, so its end bounds the conversation's last model request.
const PAUSED: &str = "SELECT system_prompt FROM memory.conversations AS c
    WHERE conversation_id = $1 AND NOT EXISTS (SELECT FROM memory.turns AS t
        WHERE t.conversation_id = c.conversation_id AND t.ended_at > now() - make_interval(secs => $2))";

const RENDERED: &str =
    "UPDATE memory.conversations SET system_prompt = $2 WHERE conversation_id = $1";

/// The conversation's task starts a turn when every earlier one has ended.
const START_TURN: &str =
    "UPDATE memory.turns SET state = 'running' WHERE turn_id = $1 AND state = 'queued'";

const COMPLETE: &str = "UPDATE memory.turns SET state = 'complete', usage = $2, ended_at = now()
    WHERE turn_id = $1 AND state = 'running'";

const STATE: &str = "SELECT state FROM memory.turns WHERE turn_id = $1";

/// Also from `queued`: a turn whose start failed never became `running`.
const FAIL: &str = "UPDATE memory.turns SET state = 'failed', error = $2, cause = $3, resets_at = $4, ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

/// Also from `queued`: a turn stopped while it waited never started.
const INTERRUPT: &str = "UPDATE memory.turns SET state = 'interrupted', ended_at = now()
    WHERE turn_id = $1 AND state IN ('queued', 'running')";

/// The turn's last message as the history shows it, so never a note or a goal turn's digest; a goal session's wake may
/// have none.
const LAST: &str = "SELECT uid FROM memory.messages
    WHERE turn_id = $1 AND (native ?| array['skills', 'machines', 'hook', 'note']) IS NOT TRUE
        AND (role = 'user' OR (role = 'assistant' AND content <> ''))
    ORDER BY message_id DESC LIMIT 1";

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
pub(crate) struct Said {
    pub(crate) uid: String,
    pub(crate) content: String,
}

/// One reply of the model: the messages it said, the tool calls it ended with, and its usage.
pub struct Reply {
    pub(crate) messages: Vec<Said>,
    pub calls: Vec<Call>,
    pub(crate) usage: Option<Value>,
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

/// Admits a turn of the owner's under `id` in the target's conversation of the agent, its message with the images sent
/// with it, as data URLs, pointing at the target's item. Their words answer each question of the conversation that
/// became their to-do, and set the variable a secret one among them names in the conversation's shell. In a goal's
/// conversation the turn opens with its digest (crate::goal).
pub async fn admit(
    store: &Store,
    shells: &Shells,
    agent: &AgentId,
    target: Target,
    id: Uuid,
    words: &str,
    images: &[String],
) -> Result<Admission, StoreError> {
    let mut settings = Vec::new();
    let admitted = store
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
                let told = work::todo_told(transaction, raised).await?;
                settings.extend(
                    told.and_then(|told| told.once_key)
                        .and_then(|once_key| todo::Setting::of(&once_key, words)),
                );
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
        .await?;
    for setting in settings {
        setting.set(shells);
    }
    Ok(admitted)
}

const KIND: &str = "SELECT kind FROM memory.conversations WHERE conversation_id = $1";

/// The kind of the turn's conversation.
pub(crate) async fn kind(transaction: &Transaction<'_>, turn: &Turn) -> Result<Kind, StoreError> {
    let row = transaction.query_one(KIND, &[&turn.conversation]).await?;
    Ok(match row.get(0) {
        "goal" => Kind::Goal,
        _ => Kind::App,
    })
}

/// Marks a queued turn running.
pub(crate) async fn begin(transaction: &Transaction<'_>, turn: &Turn) -> Result<(), StoreError> {
    transaction.execute(START_TURN, &[&turn.id]).await?;
    Ok(())
}

/// After a pause longer than the cache life, the conversation's cached start is written again anyway, so the turn
/// renders its stored prompt again and stores it when it differs. The summary block stays as it was.
pub(crate) async fn keep_prompt(
    transaction: &Transaction<'_>,
    turn: &Turn,
) -> Result<(), StoreError> {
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

/// Ends a running turn as complete with its usage. False when it was not running: an earlier attempt may have
/// completed it, which [`state`] tells.
pub(crate) async fn complete(
    transaction: &Transaction<'_>,
    turn: &Turn,
    usage: &Option<Value>,
) -> Result<bool, StoreError> {
    Ok(transaction.execute(COMPLETE, &[&turn.id, usage]).await? == 1)
}

pub(crate) async fn state(
    transaction: &Transaction<'_>,
    turn: &Turn,
) -> Result<String, StoreError> {
    Ok(transaction.query_one(STATE, &[&turn.id]).await?.get(0))
}

/// Ends a queued or running turn as interrupted; false when it had already ended.
pub(crate) async fn interrupted(
    transaction: &Transaction<'_>,
    turn: &Turn,
) -> Result<bool, StoreError> {
    Ok(transaction.execute(INTERRUPT, &[&turn.id]).await? == 1)
}

/// The uid of the turn's last message the history shows, if it has one.
pub(crate) async fn last(
    transaction: &Transaction<'_>,
    turn: &Turn,
) -> Result<Option<String>, StoreError> {
    Ok(transaction
        .query_opt(LAST, &[&turn.id])
        .await?
        .map(|row| row.get(0)))
}

/// Ends the turn as failed; the owner's message stays and the next request carries it.
pub(crate) async fn fail(store: &Store, turn: &Turn, failure: &Failure) {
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
