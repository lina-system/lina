//! Atomic edit holds for queued owner messages (lina#679).
//!
//! A hold pauses dispatch of the queued turn in the database (`talk.queued_edits`)
//! until the owner saves a replacement or cancels using the matching `edit_id`.
//! `hold`, `save`, `cancel`, and `talk::begin` serialize in `edit_id` -> `talk.turns` (ascending `seq`)
//! -> `talk.messages` -> `events::LOCK` order. The start of a goal turn, and a `hold` or `save` in a goal conversation,
//! keep forgets out first (`forget::hold_off`). A `save` of a message with a pasted or forwarded part takes
//! `forget::LOCK` before all of them, and the graph lock after `events::LOCK` if it deletes that part.

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Json;
use uuid::Uuid;

use super::input::Input;
use super::{AGENT, FIRST_LINE, add_user_msg, uid};
use crate::events;
use crate::memory::{forget, impact::LOCK_GRAPH, reads, summaries};
use crate::model::with_images;
use crate::store::{AgentId, Store, StoreError, Transaction};

const LOCK_EDIT: &str =
    "SELECT agent_id, conversation_id, turn_id, message_uid, state FROM talk.queued_edits
     WHERE edit_id = $1 FOR UPDATE";
const LOCK_MESSAGE_TURN: &str =
    "SELECT m.message_id, m.turn_id, t.conversation_id, c.kind AS conversation_kind,
            m.content, m.native, m.role, m.speaker,
            m.forgotten_at IS NOT NULL AS forgotten, t.state
     FROM talk.turns AS t
     JOIN talk.messages AS m ON m.turn_id = t.turn_id
     JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
     WHERE m.agent_id = $1 AND m.uid = $2
     FOR UPDATE OF t, m";
const HAS_ADMISSION_EFFECTS: &str = "SELECT EXISTS (
         SELECT 1 FROM talk.messages
         WHERE turn_id = $1
           AND (native -> 'note' ? 'numbered'
                OR native -> 'note' ? 'source_attached'
                OR native -> 'note' ? 'follow_up'
                OR native ? 'went_ahead'
                OR native ? 'desk_source'
                OR native ? 'opened'
                OR native ? 'answers'
                OR native ? 'admission_effect')
     )";
const MESSAGE_EXISTS: &str = "SELECT 1 FROM talk.messages WHERE agent_id = $1 AND uid = $2 LIMIT 1";
const ACTIVE_HOLD_ON_TURN: &str =
    "SELECT edit_id FROM talk.queued_edits WHERE turn_id = $1 AND state = 'held'";
const INSERT_HOLD: &str =
    "INSERT INTO talk.queued_edits (edit_id, agent_id, conversation_id, turn_id, message_uid, state)
     VALUES ($1, $2, $3, $4, $5, 'held')";
const FINISH_EDIT: &str = "UPDATE talk.queued_edits SET state = $2, finished_at = clock_timestamp()
     WHERE edit_id = $1 AND state = 'held'";
const UPDATE_MESSAGE: &str = "UPDATE talk.messages
     SET content = $2,
         content_sha256 = encode(sha256(convert_to($2, 'UTF8')), 'hex'),
         native = $3
     WHERE message_id = $1";
const FIND_OUTSIDE: &str = "SELECT message_id FROM talk.messages
     WHERE turn_id = $1 AND speaker = 'outside' AND message_id > $2
       AND native ?| array['forwarded', 'pasted']
     ORDER BY message_id LIMIT 1";
const HAS_OUTSIDE: &str = "SELECT EXISTS (
         SELECT FROM talk.messages AS m JOIN talk.messages AS o USING (turn_id)
         WHERE m.agent_id = $1 AND m.uid = $2 AND o.speaker = 'outside' AND o.message_id > m.message_id
           AND o.native ?| array['forwarded', 'pasted']
     )";
const IN_GOAL: &str = "SELECT EXISTS (
         SELECT FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id)
             JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
         WHERE m.agent_id = $1 AND m.uid = $2 AND c.kind = 'goal'
     )";
const UPDATE_OUTSIDE: &str = "UPDATE talk.messages
     SET content = $2,
         content_sha256 = encode(sha256(convert_to($2, 'UTF8')), 'hex'),
         native = $3
     WHERE message_id = $1";
const DELETE_OUTSIDE: &str = "DELETE FROM talk.messages WHERE message_id = $1";
const CONVERSATION_PROMPT: &str =
    "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1";
const QUEUED_GOAL_DIGESTS: &str = "SELECT t.turn_id, m.message_id, m.content
     FROM talk.turns AS t
     JOIN talk.messages AS m ON m.turn_id = t.turn_id
     WHERE t.conversation_id = $1
       AND t.state = 'queued'
       AND t.seq > (SELECT seq FROM talk.turns WHERE turn_id = $2)
       AND m.role = 'user'
       AND m.native ? 'digest'
     ORDER BY t.seq, m.message_id
     FOR UPDATE OF t, m";
const NEWER_QUEUED_GOAL_DIGEST: &str = "SELECT EXISTS (
         SELECT 1
         FROM talk.turns AS t
         JOIN talk.messages AS m ON m.turn_id = t.turn_id
         WHERE t.conversation_id = $1
           AND t.state = 'queued'
           AND t.seq > (SELECT seq FROM talk.turns WHERE turn_id = $2)
           AND m.role = 'user'
           AND m.native ? 'digest'
           AND NOT (m.message_id = ANY($3))
     )";
/// `digest_dropped` keeps the ids of the summaries only an earlier render showed: a result may have copied that one.
const UPDATE_DIGEST: &str = "UPDATE talk.messages
     SET content = $2,
         content_sha256 = encode(sha256(convert_to($2, 'UTF8')), 'hex'),
         native = (native - 'quote_withdrawn') || $3::jsonb || jsonb_build_object('digest_refreshed', true, 'digest_dropped', (
             SELECT coalesce(jsonb_agg(DISTINCT id), '[]')
             FROM jsonb_array_elements(coalesce(native -> 'digest_dropped', '[]')
                 || coalesce(native -> 'digest_summaries', '[]')) AS shown (id)
             WHERE NOT $3::jsonb -> 'digest_summaries' @> id))
     WHERE message_id = $1";
const TURN_DIGEST: &str =
    "SELECT m.message_id, m.content, coalesce(m.native -> 'digest_summaries', '[]'),
        m.native ? 'quote_withdrawn'
     FROM talk.messages AS m
     WHERE m.turn_id = $1 AND m.role = 'user' AND m.native ? 'digest'
     ORDER BY m.message_id LIMIT 1";
const STORED_MESSAGE_TEXT: &str =
    "SELECT content, native -> 'input' FROM talk.messages WHERE agent_id = $1 AND uid = $2";
const TURN_DISPATCH_STATE: &str =
    "SELECT t.state,
            EXISTS (SELECT 1 FROM talk.queued_edits AS qe WHERE qe.turn_id = t.turn_id AND qe.state = 'held') AS held,
            (SELECT m.content FROM talk.messages AS m WHERE m.uid = $2 AND m.agent_id = $1 LIMIT 1) AS content
     FROM talk.turns AS t
     WHERE t.turn_id = $3 AND t.agent_id = $1";
const TURN_EDIT_HELD: &str =
    "SELECT EXISTS (SELECT 1 FROM talk.queued_edits WHERE turn_id = $1 AND state = 'held')";
const CANCEL_FOR_TURN: &str =
    "UPDATE talk.queued_edits SET state = 'cancelled', finished_at = clock_timestamp()
     WHERE turn_id = $1 AND state = 'held'";
const RECOVER_INTERRUPTED_HOLDS: &str = "WITH cancelled AS (
         UPDATE talk.queued_edits AS qe
         SET state = 'cancelled', finished_at = clock_timestamp()
         FROM talk.turns AS t
         WHERE qe.turn_id = t.turn_id
           AND qe.state = 'held'
           AND t.state <> 'queued'
         RETURNING qe.turn_id
     ),
     marked AS (
         UPDATE talk.messages AS m
         SET native = coalesce(m.native, '{}'::jsonb) || jsonb_build_object('carried', m.turn_id)
         FROM cancelled
         WHERE m.turn_id = cancelled.turn_id
           AND m.role = 'user'
           AND m.speaker = 'owner'
     )
     SELECT count(*) FROM cancelled";

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum EditOutcome {
    Held {
        message_id: String,
        edit_id: String,
    },
    Saved {
        message_id: String,
        edit_id: String,
        content: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        replayed: bool,
    },
    Cancelled {
        message_id: String,
        edit_id: String,
        replayed: bool,
    },
}

pub(crate) enum SaveCheck {
    Ready { conversation_kind: String },
    Replayed(EditOutcome),
}

pub(crate) enum DispatchState {
    Ready(String),
    Held,
    Gone,
}

pub(crate) enum EditError {
    UnknownAgent,
    UnknownMessage,
    NotQueued,
    NotEditable,
    ActionInEdit,
    EditHeld,
    EditIdInUse,
    EditConflict,
    EditCancelled,
    EditSaved,
    Store(StoreError),
}

impl From<StoreError> for EditError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

pub(crate) fn valid_edit_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|b| (b'!'..=b'~').contains(&b))
}

fn is_unique_violation(error: &StoreError) -> bool {
    matches!(error, StoreError::Postgres(pg) if pg.code() == Some(&SqlState::UNIQUE_VIOLATION))
}

fn constraint_name(error: &StoreError) -> Option<&str> {
    match error {
        StoreError::Postgres(pg) => pg.as_db_error().and_then(|db| db.constraint()),
        _ => None,
    }
}

fn typed_text(input: Option<&Value>) -> Option<String> {
    let parts = input?.get("parts")?.as_array()?;
    let mut texts = Vec::new();
    for part in parts {
        if part.get("type").and_then(Value::as_str) == Some("text") {
            texts.push(part.get("text").and_then(Value::as_str)?.to_owned());
        }
    }
    Some(texts.join("\n\n"))
}

fn merge_native(existing: Option<Value>, parts: Option<Value>, input: &Input) -> Option<Value> {
    let next_version = existing
        .as_ref()
        .and_then(|v| v.get("edit_version"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        + 1;
    let mut members = match existing {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    members.remove("parts");
    members.remove("input");
    members.remove("owner_device");
    for set in [parts, Some(input.native())] {
        if let Some(Value::Object(map)) = set {
            members.extend(map);
        }
    }
    members.insert("edit_version".into(), json!(next_version));
    (!members.is_empty()).then_some(Value::Object(members))
}

fn outside_native(input: &Input) -> Option<Value> {
    let mut map = Map::new();
    if !input.forwarded().is_empty() {
        map.insert("forwarded".into(), json!(input.forwarded()));
    }
    if !input.pasted().is_empty() {
        map.insert("pasted".into(), json!(input.pasted()));
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

async fn saved_replay(
    tx: &Transaction<'_>,
    agent: &AgentId,
    message_uid: &str,
    edit_id: &str,
) -> Result<EditOutcome, StoreError> {
    let row = tx
        .query_one(STORED_MESSAGE_TEXT, &[&agent.as_str(), &message_uid])
        .await?;
    let content: String = row.get(0);
    let input: Option<tokio_postgres::types::Json<Value>> = row.get(1);
    Ok(EditOutcome::Saved {
        message_id: message_uid.to_owned(),
        edit_id: edit_id.to_owned(),
        content,
        text: typed_text(input.as_ref().map(|j| &j.0)),
        replayed: true,
    })
}

async fn missing_edit_error(
    tx: &Transaction<'_>,
    agent: &AgentId,
    message_uid: &str,
) -> Result<EditError, StoreError> {
    if tx
        .query_opt(MESSAGE_EXISTS, &[&agent.as_str(), &message_uid])
        .await?
        .is_none()
    {
        Ok(EditError::UnknownMessage)
    } else {
        Ok(EditError::EditConflict)
    }
}

/// Keeps forgets out if the message is in a goal conversation, the only kind with digests. A turn never changes its
/// conversation. A forget that changes a digest twice locks the digest's turn while it has `events::LOCK`.
async fn keep_digests(
    tx: &Transaction<'_>,
    agent: &AgentId,
    message_uid: &str,
) -> Result<(), StoreError> {
    let in_goal = tx
        .query_one(IN_GOAL, &[&agent.as_str(), &message_uid])
        .await?;
    if in_goal.get(0) {
        forget::hold_off(tx).await?;
    }
    Ok(())
}

pub(crate) async fn hold(
    store: &Store,
    agent: &AgentId,
    message_uid: &str,
    edit_id: &str,
) -> Result<EditOutcome, EditError> {
    let result = store
        .scoped(agent, async |tx| {
            if tx.query_opt(AGENT, &[&agent.as_str()]).await?.is_none() {
                return Ok(Err(EditError::UnknownAgent));
            }
            keep_digests(tx, agent, message_uid).await?;
            if let Some(existing) = tx.query_opt(LOCK_EDIT, &[&edit_id]).await? {
                let held_uid: String = existing.get("message_uid");
                let state: String = existing.get("state");
                if held_uid != message_uid {
                    return Ok(Err(EditError::EditIdInUse));
                }
                return Ok(match state.as_str() {
                    "held" => Ok(EditOutcome::Held {
                        message_id: message_uid.to_owned(),
                        edit_id: edit_id.to_owned(),
                    }),
                    "saved" => Err(EditError::EditSaved),
                    _ => Err(EditError::EditCancelled),
                });
            }
            let Some(msg) = tx
                .query_opt(LOCK_MESSAGE_TURN, &[&agent.as_str(), &message_uid])
                .await?
            else {
                let exists = tx
                    .query_opt(MESSAGE_EXISTS, &[&agent.as_str(), &message_uid])
                    .await?
                    .is_some();
                return Ok(Err(if exists {
                    EditError::NotQueued
                } else {
                    EditError::UnknownMessage
                }));
            };
            let turn_id: Uuid = msg.get("turn_id");
            let conversation_id: Uuid = msg.get("conversation_id");
            let role: &str = msg.get("role");
            let speaker: &str = msg.get("speaker");
            let forgotten: bool = msg.get("forgotten");
            let turn_state: &str = msg.get("state");
            if role != "user" || speaker != "owner" || forgotten || turn_state != "queued" {
                return Ok(Err(EditError::NotQueued));
            }
            if tx
                .query_one(HAS_ADMISSION_EFFECTS, &[&turn_id])
                .await?
                .get::<_, bool>(0)
            {
                return Ok(Err(EditError::NotEditable));
            }
            if let Some(active) = tx.query_opt(ACTIVE_HOLD_ON_TURN, &[&turn_id]).await? {
                let active_id: String = active.get(0);
                if active_id == edit_id {
                    return Ok(Ok(EditOutcome::Held {
                        message_id: message_uid.to_owned(),
                        edit_id: edit_id.to_owned(),
                    }));
                }
                return Ok(Err(EditError::EditHeld));
            }
            // The new row locks the conversation. A goal wake takes events::LOCK first; an app message takes it last.
            if msg.get::<_, &str>("conversation_kind") == "goal" {
                tx.execute(events::LOCK, &[]).await?;
            }
            tx.execute(
                INSERT_HOLD,
                &[
                    &edit_id,
                    &agent.as_str(),
                    &conversation_id,
                    &turn_id,
                    &message_uid,
                ],
            )
            .await?;
            events::append(tx, agent).await?;
            Ok(Ok(EditOutcome::Held {
                message_id: message_uid.to_owned(),
                edit_id: edit_id.to_owned(),
            }))
        })
        .await;
    match result {
        Ok(outcome) => outcome,
        Err(err) if is_unique_violation(&err) => {
            if constraint_name(&err) == Some("queued_edits_one_held_per_turn") {
                return Err(EditError::EditHeld);
            }
            Err(EditError::EditIdInUse)
        }
        Err(err) => Err(EditError::Store(err)),
    }
}

pub(crate) async fn check_save(
    store: &Store,
    agent: &AgentId,
    message_uid: &str,
    edit_id: &str,
) -> Result<SaveCheck, EditError> {
    store
        .scoped(agent, async |tx| {
            if tx.query_opt(AGENT, &[&agent.as_str()]).await?.is_none() {
                return Ok(Err(EditError::UnknownAgent));
            }
            let Some(edit) = tx.query_opt(LOCK_EDIT, &[&edit_id]).await? else {
                return Ok(Err(missing_edit_error(tx, agent, message_uid).await?));
            };
            let held_uid: String = edit.get("message_uid");
            if held_uid != message_uid {
                return Ok(Err(EditError::EditConflict));
            }
            let state: String = edit.get("state");
            match state.as_str() {
                "saved" => Ok(Ok(SaveCheck::Replayed(
                    saved_replay(tx, agent, message_uid, edit_id).await?,
                ))),
                "cancelled" => Ok(Err(EditError::EditCancelled)),
                "held" => {
                    let Some(msg) = tx
                        .query_opt(LOCK_MESSAGE_TURN, &[&agent.as_str(), &message_uid])
                        .await?
                    else {
                        return Ok(Err(EditError::NotQueued));
                    };
                    let turn_id: Uuid = msg.get("turn_id");
                    let conversation_kind: String = msg.get("conversation_kind");
                    let forgotten: bool = msg.get("forgotten");
                    let turn_state: &str = msg.get("state");
                    if forgotten || turn_state != "queued" {
                        return Ok(Err(EditError::NotQueued));
                    }
                    if tx
                        .query_one(HAS_ADMISSION_EFFECTS, &[&turn_id])
                        .await?
                        .get::<_, bool>(0)
                    {
                        return Ok(Err(EditError::NotEditable));
                    }
                    Ok(Ok(SaveCheck::Ready { conversation_kind }))
                }
                _ => Ok(Err(EditError::EditConflict)),
            }
        })
        .await?
}

const MAX_DIGEST_RETRIES: usize = 16;

struct QueuedDigest {
    turn_id: Uuid,
    message_id: i64,
    content: String,
}

enum SaveAttempt {
    Done(EditError),
    RetryDigests,
}

pub(crate) async fn save(
    store: &Store,
    agent: &AgentId,
    message_uid: &str,
    edit_id: &str,
    input: &Input,
) -> Result<EditOutcome, EditError> {
    for _ in 0..MAX_DIGEST_RETRIES {
        let attempt = store
            .scoped_attempt(agent, async |tx| {
                let Some(agent_row) = tx.query_opt(AGENT, &[&agent.as_str()]).await? else {
                    return Ok(Err(SaveAttempt::Done(EditError::UnknownAgent)));
                };
                // A pasted or forwarded part is a message of its own. Changing it locks messages in another order than
                // a forget, and removing it deletes every line that cites it. While the hold lasts, only this save
                // adds such a part, so what is read here stays true.
                if tx
                    .query_one(HAS_OUTSIDE, &[&agent.as_str(), &message_uid])
                    .await?
                    .get::<_, bool>(0)
                {
                    tx.execute(forget::LOCK, &[]).await?;
                }
                keep_digests(tx, agent, message_uid).await?;
                let timezone: String = agent_row.get("timezone");
                let context_window: i32 = agent_row.get("context_window");
                let Some(edit) = tx.query_opt(LOCK_EDIT, &[&edit_id]).await? else {
                    return Ok(Err(SaveAttempt::Done(
                        missing_edit_error(tx, agent, message_uid).await?,
                    )));
                };
                let held_uid: String = edit.get("message_uid");
                if held_uid != message_uid {
                    return Ok(Err(SaveAttempt::Done(EditError::EditConflict)));
                }
                let state: String = edit.get("state");
                match state.as_str() {
                    "saved" => return Ok(Ok(saved_replay(tx, agent, message_uid, edit_id).await?)),
                    "cancelled" => return Ok(Err(SaveAttempt::Done(EditError::EditCancelled))),
                    "held" => {}
                    _ => return Ok(Err(SaveAttempt::Done(EditError::EditConflict))),
                }
                let Some(msg) = tx
                    .query_opt(LOCK_MESSAGE_TURN, &[&agent.as_str(), &message_uid])
                    .await?
                else {
                    return Ok(Err(SaveAttempt::Done(EditError::NotQueued)));
                };
                let message_id: i64 = msg.get("message_id");
                let turn_id: Uuid = msg.get("turn_id");
                let conversation_id: Uuid = msg.get("conversation_id");
                let conversation_kind: String = msg.get("conversation_kind");
                let existing_content: String = msg.get("content");
                let existing_native: Option<tokio_postgres::types::Json<Value>> = msg.get("native");
                let role: &str = msg.get("role");
                let speaker: &str = msg.get("speaker");
                let forgotten: bool = msg.get("forgotten");
                let turn_state: &str = msg.get("state");
                if role != "user" || speaker != "owner" || forgotten || turn_state != "queued" {
                    return Ok(Err(SaveAttempt::Done(EditError::NotQueued)));
                }
                if tx
                    .query_one(HAS_ADMISSION_EFFECTS, &[&turn_id])
                    .await?
                    .get::<_, bool>(0)
                {
                    return Ok(Err(SaveAttempt::Done(EditError::NotEditable)));
                }
                let is_retry = existing_native
                    .as_ref()
                    .is_some_and(|j| j.0.get("retry_of").is_some());
                if !is_retry
                    && input.is_plain_text()
                    && super::numbered::read(&input.typed(), None, input.owner_device).is_some()
                {
                    return Ok(Err(SaveAttempt::Done(EditError::ActionInEdit)));
                }
                // Lock later queued goal turns and digest rows before acquiring events::LOCK
                // (directly below or via talk.messages_emit_event) so save(A) matches hold(B),
                // talk::begin(B), and talk.forget_message lock order.
                let pending_digests = if conversation_kind == "goal" {
                    lock_queued_goal_digests(tx, conversation_id, turn_id).await?
                } else {
                    None
                };
                if let Some((_, digests)) = &pending_digests {
                    tx.execute(events::LOCK, &[]).await?;
                    let locked_ids: Vec<i64> = digests.iter().map(|d| d.message_id).collect();
                    if tx
                        .query_one(
                            NEWER_QUEUED_GOAL_DIGEST,
                            &[&conversation_id, &turn_id, &locked_ids],
                        )
                        .await?
                        .get::<_, bool>(0)
                    {
                        return Ok(Err(SaveAttempt::RetryDigests));
                    }
                }
                let first = match existing_content.split_once("\n\n") {
                    Some((header, _)) => header.to_owned(),
                    None => tx
                        .query_one(FIRST_LINE, &[&"[LINA app]", &timezone])
                        .await?
                        .get(0),
                };
                let (content, parts) = with_images(
                    format!("{first}\n\n{}", input.words()),
                    input.images().to_vec(),
                );
                let native = merge_native(existing_native.map(|j| j.0), parts, input);
                tx.execute(UPDATE_MESSAGE, &[&message_id, &content, &native])
                    .await?;
                let existing_outside: Option<i64> = tx
                    .query_opt(FIND_OUTSIDE, &[&turn_id, &message_id])
                    .await?
                    .map(|r| r.get(0));
                match (existing_outside, input.outside()) {
                    (Some(outside_id), Some(block)) => {
                        tx.execute(
                            UPDATE_OUTSIDE,
                            &[&outside_id, &block, &outside_native(input)],
                        )
                        .await?;
                    }
                    (Some(outside_id), None) => {
                        tx.execute(events::LOCK, &[]).await?;
                        tx.execute(LOCK_GRAPH, &[]).await?;
                        tx.execute(DELETE_OUTSIDE, &[&outside_id]).await?;
                    }
                    (None, Some(block)) => {
                        let turn = super::Turn {
                            agent: agent.clone(),
                            conversation: conversation_id,
                            id: turn_id,
                            message: message_uid.to_owned(),
                            reset_for: None,
                            content: String::new(),
                            routine: false,
                            mode: super::Mode::App,
                        };
                        add_user_msg(
                            tx,
                            &uid(agent),
                            &turn,
                            "outside",
                            &block,
                            &outside_native(input),
                        )
                        .await?;
                    }
                    (None, None) => {}
                }
                if let Some((goal, digests)) = pending_digests {
                    refresh_queued_goal_digests(
                        tx,
                        &goal,
                        &digests,
                        conversation_id,
                        context_window,
                    )
                    .await?;
                }
                tx.execute(FINISH_EDIT, &[&edit_id, &"saved"]).await?;
                events::append(tx, agent).await?;
                Ok(Ok(EditOutcome::Saved {
                    message_id: message_uid.to_owned(),
                    edit_id: edit_id.to_owned(),
                    content,
                    text: Some(input.typed()),
                    replayed: false,
                }))
            })
            .await?;
        match attempt {
            Ok(outcome) => return Ok(outcome),
            Err(SaveAttempt::Done(err)) => return Err(err),
            Err(SaveAttempt::RetryDigests) => continue,
        }
    }
    Err(EditError::EditConflict)
}

pub(crate) async fn cancel(
    store: &Store,
    agent: &AgentId,
    message_uid: &str,
    edit_id: &str,
) -> Result<EditOutcome, EditError> {
    store
        .scoped(agent, async |tx| {
            if tx.query_opt(AGENT, &[&agent.as_str()]).await?.is_none() {
                return Ok(Err(EditError::UnknownAgent));
            }
            let Some(edit) = tx.query_opt(LOCK_EDIT, &[&edit_id]).await? else {
                return Ok(Err(missing_edit_error(tx, agent, message_uid).await?));
            };
            let held_uid: String = edit.get("message_uid");
            if held_uid != message_uid {
                return Ok(Err(EditError::EditConflict));
            }
            let state: String = edit.get("state");
            match state.as_str() {
                "cancelled" => Ok(Ok(EditOutcome::Cancelled {
                    message_id: message_uid.to_owned(),
                    edit_id: edit_id.to_owned(),
                    replayed: true,
                })),
                "saved" => Ok(Err(EditError::EditSaved)),
                "held" => {
                    tx.execute(FINISH_EDIT, &[&edit_id, &"cancelled"]).await?;
                    events::append(tx, agent).await?;
                    Ok(Ok(EditOutcome::Cancelled {
                        message_id: message_uid.to_owned(),
                        edit_id: edit_id.to_owned(),
                        replayed: false,
                    }))
                }
                _ => Ok(Err(EditError::EditConflict)),
            }
        })
        .await?
}

async fn lock_queued_goal_digests(
    tx: &Transaction<'_>,
    conversation_id: Uuid,
    edited_turn_id: Uuid,
) -> Result<Option<(crate::goals::session::Goal, Vec<QueuedDigest>)>, StoreError> {
    let Some(goal) = crate::goals::session::of_conversation(tx, conversation_id).await? else {
        return Ok(None);
    };
    let rows = tx
        .query(QUEUED_GOAL_DIGESTS, &[&conversation_id, &edited_turn_id])
        .await?;
    let digests = rows
        .into_iter()
        .map(|row| QueuedDigest {
            turn_id: row.get(0),
            message_id: row.get(1),
            content: row.get(2),
        })
        .collect();
    Ok(Some((goal, digests)))
}

async fn refresh_queued_goal_digests(
    tx: &Transaction<'_>,
    goal: &crate::goals::session::Goal,
    digests: &[QueuedDigest],
    conversation_id: Uuid,
    context_window: i32,
) -> Result<(), StoreError> {
    if digests.is_empty() {
        return Ok(());
    }
    let system: String = tx
        .query_one(CONVERSATION_PROMPT, &[&conversation_id])
        .await?
        .get(0);
    let window = usize::try_from(context_window).unwrap_or(0);
    for entry in digests {
        let Some((header, rest)) = entry.content.split_once("\n\n") else {
            continue;
        };
        let Some((_, why)) = rest.rsplit_once("\n\nWhy you are woken: ") else {
            continue;
        };
        let budget = window.saturating_sub(
            system.len() + header.len() + "\n\n\n\nWhy you are woken: ".len() + why.len(),
        );
        let digest = crate::goals::session::render_digest(tx, goal, entry.turn_id, budget).await?;
        let why = format!("\n\nWhy you are woken: {why}");
        let new_content = format!("{header}\n\n{}{why}", digest.body);
        tx.execute(
            UPDATE_DIGEST,
            &[&entry.message_id, &new_content, &digest.native(&why)],
        )
        .await?;
    }
    Ok(())
}

/// Settles the digest a goal turn receives as it is dispatched. One that waited while a summary it carries or a message it
/// quotes was withdrawn is rendered again. The turn's receipt names the summaries it goes out with.
pub(super) async fn hand_over_digest(
    tx: &Transaction<'_>,
    turn: &super::Turn,
) -> Result<(), StoreError> {
    let Some(row) = tx.query_opt(TURN_DIGEST, &[&turn.id]).await? else {
        return Ok(());
    };
    let Json(mut carried): Json<Vec<i64>> = row.get(2);
    if (row.get(3) || !summaries::all_live(tx, &carried).await?)
        && let Some(goal) = crate::goals::session::of_conversation(tx, turn.conversation).await?
    {
        let waiting = QueuedDigest {
            turn_id: turn.id,
            message_id: row.get(0),
            content: row.get(1),
        };
        let agent = super::required_agent(tx, &turn.agent).await?;
        let window = agent.get("context_window");
        refresh_queued_goal_digests(tx, &goal, &[waiting], turn.conversation, window).await?;
        Json(carried) = tx.query_one(TURN_DIGEST, &[&turn.id]).await?.get(2);
    }
    reads::record_summaries(tx, reads::Target::Turn(turn.id), &carried).await
}

pub(crate) async fn turn_is_held(tx: &Transaction<'_>, turn_id: Uuid) -> Result<bool, StoreError> {
    Ok(tx.query_one(TURN_EDIT_HELD, &[&turn_id]).await?.get(0))
}

pub(crate) async fn dispatch_state(
    store: &Store,
    agent: &AgentId,
    turn_id: Uuid,
    message_uid: &str,
) -> Result<DispatchState, StoreError> {
    store
        .scoped(agent, async |tx| {
            let Some(row) = tx
                .query_opt(
                    TURN_DISPATCH_STATE,
                    &[&agent.as_str(), &message_uid, &turn_id],
                )
                .await?
            else {
                return Ok(DispatchState::Gone);
            };
            let state: &str = row.get("state");
            let held: bool = row.get("held");
            let content: Option<String> = row.get("content");
            if state != "queued" {
                return Ok(DispatchState::Gone);
            }
            if held {
                return Ok(DispatchState::Held);
            }
            Ok(DispatchState::Ready(content.unwrap_or_default()))
        })
        .await
}

pub(crate) async fn cancel_for_turn(
    store: &Store,
    agent: &AgentId,
    turn_id: Uuid,
) -> Result<(), StoreError> {
    store
        .scoped(agent, async |tx| {
            let updated = tx.execute(CANCEL_FOR_TURN, &[&turn_id]).await?;
            if updated > 0 {
                events::append(tx, agent).await?;
            }
            Ok(())
        })
        .await
}

/// Cancels holds whose turns startup recovery interrupted and marks their drafts carried so
/// neither the edit hold nor the unreleased original text leaks across a core restart.
pub async fn recover_interrupted_holds(store: &Store, agents: &[AgentId]) {
    for agent in agents {
        let res = store
            .scoped(agent, async |tx| {
                let cancelled: i64 = tx.query_one(RECOVER_INTERRUPTED_HOLDS, &[]).await?.get(0);
                if cancelled > 0 {
                    events::append(tx, agent).await?;
                }
                Ok(())
            })
            .await;
        if let Err(error) = res {
            crate::store::report(&error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::valid_edit_id;

    #[test]
    fn valid_edit_id_checks_bounds_and_ascii_graphics() {
        assert!(valid_edit_id("edit-123_abc"));
        assert!(valid_edit_id("550e8400-e29b-41d4-a716-446655440000"));
        assert!(!valid_edit_id(""));
        assert!(!valid_edit_id("has space"));
        assert!(!valid_edit_id("has\nnewline"));
        assert!(!valid_edit_id(&"a".repeat(129)));
    }
}
