//! Conversation rows, turn queue, lifecycle state transitions, and history.

pub(crate) mod approval;
#[cfg(feature = "test-tools")]
pub use approval::{interrupted as interrupt_approval, take as take_approval};
pub(crate) mod attempts;
pub(crate) mod awaiting;
pub mod background;
pub mod before;
pub mod bond_guard;
pub mod calculate;
mod calls;
pub(crate) mod cold;
mod compact;
pub mod consult;
pub(crate) mod desk_notice;
pub mod failure;
pub mod figures;
pub(crate) mod frames;
pub(crate) mod goals;
pub(crate) mod history;
#[cfg(feature = "test-tools")]
pub use history::{HISTORY_SQL, RECENT_HISTORY_SQL, history_pairs, recent_pairs};
pub(crate) mod input;
pub mod kept;
pub(crate) mod kinds;
pub mod lines;
pub(crate) mod lists;
pub(crate) mod notice;
pub(crate) mod numbered;
pub(crate) mod period;
pub(crate) mod picture;
pub mod point;
pub mod presend;
pub mod queries;
pub(crate) mod queued_edit;
pub use queued_edit::recover_interrupted_holds;
pub use run::{change_exclusion, finish_withheld_at_start, remove_saved_at_start};
mod questions;
pub(crate) mod recorded;
pub(crate) mod records;
pub(crate) mod references;
pub(crate) mod repeats;
pub mod request_parts;
pub(crate) mod routes;
pub mod routing;
pub(crate) mod run;
pub(crate) mod running;
pub(crate) mod said;
pub(crate) mod shells;
pub(crate) mod source_quote;
pub(crate) mod speech;
pub(crate) mod split;
pub(crate) mod steer;
pub mod subagent;
pub mod tool_calls;
pub(crate) mod tool_notice;
pub(crate) mod tools;
pub(crate) mod transfer_show;

pub(crate) use notice::notice_reference;
pub use notice::{
    Notice, NoticeId, NoticeOwed, NoticeRead, Reference, incident_known, incident_open,
    incident_over, notice_add, notice_add_once, notice_add_with_id, notice_alert,
    notice_desk_saved, notice_over, notice_read, notice_say, notices_owed, notices_read_through,
    refusals_over,
};

use std::path::PathBuf;

use serde_json::{Map, Value, json};
use tokio::sync::mpsc::UnboundedSender;
use tokio_postgres::Row;
use uuid::Uuid;

use crate::events;
use crate::goals::follow_up;
use crate::goals::session as goal;
use crate::memory::briefing;
use crate::model::{self, with_images};
use crate::permissions::ask::todo;
use crate::prompt;
use crate::store::{AgentId, Store, StoreError, Transaction, report};
use crate::world::others::others;
pub(crate) use crate::world::read::{agent, required_agent};
use crate::world::{self, responsibilities};
use failure::Failure;
use frames::Frame;
use input::Input;
use lines::Conversation;
use point::{Pointer, PointerKind};

const CREATE_CONVERSATION: &str =
    "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
     VALUES ($1, $2, 'app', $3, $4) ON CONFLICT (agent_id, holder) WHERE kind = 'app' DO NOTHING";
const CONVERSATION: &str = "SELECT conversation_id FROM talk.conversations
     WHERE agent_id = $1 AND kind = 'app' AND holder = public.lina_current_person()";
const CREATE_AGENT_CONVERSATION: &str =
    "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt, prompt_rules)
     VALUES ($1, $2, 'agent', '', '[]'::jsonb)
     ON CONFLICT (agent_id, holder) WHERE kind = 'agent' DO NOTHING";
const AGENT_CONVERSATION: &str = "SELECT conversation_id FROM talk.conversations
     WHERE agent_id = $1 AND kind = 'agent' AND holder = public.lina_current_person()";
const RECORD_AGENT_CHAT_MESSAGE: &str =
    "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                role, speaker, scope, content, content_sha256, ts, native)
     VALUES ($1, 'agent', $2, $3, $3, NULL, 'user', 'agent', 'agent', $4,
             encode(sha256(convert_to($4, 'UTF8')), 'hex'), now(), $5)
     ON CONFLICT (uid) DO NOTHING";
const RUNNING_TURN: &str =
    "SELECT turn_id FROM talk.turns WHERE conversation_id = $1 AND state = 'running' LIMIT 1";
const HAS_ACTIVE_TURN: &str = "SELECT EXISTS (
     SELECT 1 FROM talk.turns WHERE conversation_id = $1 AND state IN ('queued', 'running'))";
const MID_RUN_NOTE: &str =
    "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                role, speaker, scope, content, content_sha256, ts, native)
     VALUES ($1, 'agent', $2, $3, $3, $4, 'user', 'gateway', 'agent', $5,
             encode(sha256(convert_to($5, 'UTF8')), 'hex'), now(), $6)
     ON CONFLICT (uid) DO NOTHING";
/// Serializes turn `seq` order with commit order within a conversation.
const LOCK_CONVERSATION: &str =
    "SELECT conversation_id FROM talk.conversations WHERE conversation_id = $1 FOR UPDATE";
/// `created_at` is the clock when the turn is queued, not the transaction's start: the goal driver begins its
/// transaction before it waits on events::LOCK, and an answer committed in that wait is newer than `now()` though the
/// turn already reacts to it (lina#1233).
const QUEUE_TURN: &str =
    "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, created_at)
     VALUES ($1, $2, $3, 'queued', $4, $5, clock_timestamp())";
/// `memory.bond_without_quotes` in the store takes this line off a message, so a new form or label has to be known there.
pub(super) const FIRST_LINE: &str = "SELECT $1::text || ' ' || to_char(now() AT TIME ZONE $2::text, 'YYYY-MM-DD HH24:MI') || ' ' || $2";
const USER_MESSAGE: &str = "INSERT INTO talk.messages (uid, source, agent_id, session_id, conversation_id, turn_id,
                                 role, speaker, scope, content, content_sha256, ts, native)
     VALUES ($1, 'agent', $2, $3, $3, $4, 'user', $5, 'agent', $6, encode(sha256(convert_to($6, 'UTF8')), 'hex'), now(), $7)";
const PAUSED: &str = "SELECT system_prompt, prompt_rules FROM talk.conversations AS c
     WHERE conversation_id = $1 AND NOT EXISTS (SELECT FROM talk.turns AS t
         WHERE t.conversation_id = c.conversation_id AND t.ended_at > now() - make_interval(secs => $2))";
/// For how many days a taste the agent spoke of to the person is not brought up unasked again (lina#96).
const SPOKEN_LATELY_DAYS: i32 = 3;
const SAID_LATELY: &str = "SELECT m.content FROM talk.messages m
    JOIN talk.conversations c ON c.conversation_id::text = m.conversation_id AND c.kind = 'app'
    WHERE m.agent_id = $1 AND m.role = 'assistant' AND m.speaker = 'agent' AND m.forgotten_at IS NULL
      AND coalesce(m.ts, m.observed_at) > now() - make_interval(days => $2)";
const STORED_PROMPT: &str =
    "SELECT system_prompt, prompt_rules FROM talk.conversations WHERE conversation_id = $1";
const WARM_EMPTY_RULES: &str = "SELECT system_prompt FROM talk.conversations WHERE conversation_id = $1 AND prompt_rules = '[]'::jsonb";
const RENDERED: &str = "UPDATE talk.conversations SET system_prompt = $2, prompt_rules = $3 WHERE conversation_id = $1";
/// Each placement of a summary in one of the conversations' prefixes in `($2, $3]`, kept by the store as the placement
/// is written.
const COMPACTED: &str =
    "SELECT c.agent_id, c.conversation_id, (extract(epoch FROM t.at) * 1000)::bigint
     FROM talk.conversations AS c CROSS JOIN LATERAL unnest(c.compacted_at) AS t(at)
     WHERE c.conversation_id = ANY($1) AND t.at > $2 AND t.at <= $3";
const SET_PROMPT_RULES: &str =
    "UPDATE talk.conversations SET prompt_rules = $2 WHERE conversation_id = $1";
const LOCK_QUEUED_TURN: &str =
    "SELECT 1 FROM talk.turns WHERE turn_id = $1 AND state = 'queued' FOR UPDATE";
const SETTLE_TURN_CALLS: &str = "SELECT talk.settle_turn_calls($1)";
const START_TURN: &str =
    "UPDATE talk.turns SET state = 'running' WHERE turn_id = $1 AND state = 'queued'";
const COMPLETE: &str = "UPDATE talk.turns SET state = 'complete', usage = $2, ended_at = now()
     WHERE turn_id = $1 AND state = 'running'";
/// Includes `queued`: a turn can fail or be stopped before starting.
const FAIL: &str = "UPDATE talk.turns SET state = 'failed', error = $2, cause = $3, resets_at = $4, ended_at = now()
     WHERE turn_id = $1 AND state IN ('queued', 'running')";
const INTERRUPT: &str = "UPDATE talk.turns SET state = 'interrupted', ended_at = now()
     WHERE turn_id = $1 AND state IN ('queued', 'running')";
/// Excludes internal notes and goal digests; goal wakes may have none.
const LAST: &str = "SELECT uid FROM talk.messages
     WHERE turn_id = $1 AND (native ?| array['skills', 'machines', 'hook', 'note', 'forwarded', 'pasted', 'kinds']) IS NOT TRUE
         AND (role = 'user' OR (role = 'assistant' AND content <> ''))
     ORDER BY message_id DESC LIMIT 1";
const SEEN: &str = "SELECT (SELECT speaker FROM talk.messages WHERE uid = $1),
         EXISTS (SELECT FROM talk.turns WHERE turn_id = $2)";
const KIND: &str = "SELECT kind FROM talk.conversations WHERE conversation_id = $1";
/// The owner's message that opened goal `$2`, while no turn of conversation `$3` has completed.
const OPENED_BY: &str = "SELECT message_id, turn_id FROM talk.messages
    WHERE agent_id = $1 AND role = 'user' AND speaker = 'owner' AND native -> 'opened' ? $2
        AND NOT EXISTS (SELECT FROM talk.turns WHERE conversation_id = $3 AND state = 'complete')
    ORDER BY message_id DESC LIMIT 1";
const OPENED_IMAGES: &str = "SELECT p.part #>> '{image_url,url}' FROM talk.messages m
    CROSS JOIN LATERAL jsonb_array_elements(m.native -> 'parts') WITH ORDINALITY AS p (part, n)
    WHERE m.message_id = $1 AND jsonb_typeof(m.native -> 'parts') = 'array' AND p.part ->> 'type' = 'image_url'
    ORDER BY p.n";
/// The forwarded or pasted text of the owner's message `$1`: the `outside` row right after it in its turn.
const OPENED_OUTSIDE: &str =
    "SELECT o.content, o.native -> 'forwarded', o.native -> 'pasted' FROM talk.messages o
    WHERE o.speaker = 'outside' AND o.native ?| array['forwarded', 'pasted'] AND o.message_id = (
        SELECT min(n.message_id) FROM talk.messages n WHERE n.turn_id = $2 AND n.message_id > $1)";

/// What the store holds under a message id a client made.
pub(crate) enum Seen {
    Fresh,
    /// The owner's message with this id is stored: a repeat of it.
    Owner,
    /// The id names a turn or a message that is not the owner's.
    Other,
}

pub(crate) enum Admission {
    Admitted(Turn),
    UnknownAgent,
    /// The message tries again one this conversation does not hold as the person's.
    UnknownRetry,
    UnavailableGoal,
    ClosedQuestion,
    Duplicate,
    IdInUse,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    App,
    Goal,
}

/// How `talk::run` launches a turn. Goal turns start from the digest `goals` hands them,
/// replay no stored session lines, and never run conversation compaction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    App,
    Goal {
        digest: String,
    },
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub(crate) conversation: Option<Uuid>,
    pub(crate) item: Option<Uuid>,
    pub(crate) direct_goal: Option<goal::Destination>,
    pub(crate) clarification: bool,
}

impl Target {
    pub(crate) fn goal(&self) -> Option<Uuid> {
        self.direct_goal.map(|goal| goal.id)
    }
}

#[derive(Clone)]
pub struct Turn {
    pub agent: AgentId,
    pub conversation: Uuid,
    pub id: Uuid,
    pub message: String,
    /// The visible owner message when a quiet reset reply opens with a hidden note.
    pub(crate) reset_for: Option<String>,
    pub content: String,
    pub(crate) routine: bool,
    pub(crate) mode: Mode,
}

impl Turn {
    pub(crate) async fn scoped<R>(
        &self,
        store: &Store,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        store.scoped(&self.agent, work).await
    }

    pub(crate) fn session(&self) -> Conversation {
        Conversation {
            agent: self.agent.clone(),
            id: self.conversation,
        }
    }

    #[cfg(feature = "test-tools")]
    pub fn test_new(
        agent: AgentId,
        conversation: Uuid,
        id: Uuid,
        message: String,
        content: String,
        routine: bool,
    ) -> Self {
        Self {
            agent,
            conversation,
            id,
            message,
            reset_for: None,
            content,
            routine,
            mode: Mode::App,
        }
    }

    #[cfg(feature = "test-tools")]
    pub fn test_with_reset_for(mut self, message: String) -> Self {
        self.reset_for = Some(message);
        self
    }

    #[cfg(feature = "test-tools")]
    pub fn test_with_goal_digest(mut self, digest: String) -> Self {
        self.mode = Mode::Goal { digest };
        self
    }

    #[cfg(feature = "test-tools")]
    pub fn test_clone(&self) -> Self {
        Self {
            agent: self.agent.clone(),
            conversation: self.conversation,
            id: self.id,
            message: self.message.clone(),
            reset_for: self.reset_for.clone(),
            content: self.content.clone(),
            routine: self.routine,
            mode: self.mode.clone(),
        }
    }
}

pub(crate) async fn pending_owner_references(
    tx: &Transaction<'_>,
    include_failed: bool,
) -> Result<Vec<Uuid>, StoreError> {
    const REFERRED: &str = "SELECT DISTINCT native #>> '{ref,id}' FROM talk.messages m
        WHERE role = 'user' AND speaker = 'owner' AND native ? 'ref'
        AND (NOT native ? 'told' OR ($1 AND EXISTS (SELECT FROM talk.turns t
            WHERE t.turn_id::text = m.native ->> 'told' AND t.state = 'failed')))";
    Ok(tx
        .query(REFERRED, &[&include_failed])
        .await?
        .iter()
        .filter_map(|r| r.get::<_, Option<&str>>(0)?.parse().ok())
        .collect())
}

/// Turn `t` met a model limit with a known reset. It began no review, so no count of failed tries holds it (lina#1677).
macro_rules! at_known_limit {
    ($t:literal) => {
        concat!(
            "(",
            $t,
            ".state = 'failed' AND ",
            $t,
            ".cause IS NOT DISTINCT FROM 'limit' AND ",
            $t,
            ".resets_at IS NOT NULL)"
        )
    };
}
pub(crate) use at_known_limit;

/// The model of the conversation's last turn that met a known limit, and when that turn began.
pub(crate) async fn last_limited(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<Option<(String, std::time::SystemTime)>, StoreError> {
    const LIMITED: &str = concat!(
        "SELECT t.model, t.created_at FROM talk.turns t WHERE t.conversation_id = $1 AND ",
        at_known_limit!("t"),
        " ORDER BY t.seq DESC LIMIT 1"
    );
    Ok(tx
        .query_opt(LIMITED, &[&conversation])
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

/// When the conversation's last turn that no known limit ended began.
pub(crate) async fn last_past_limits(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<Option<std::time::SystemTime>, StoreError> {
    const PAST: &str = concat!(
        "SELECT max(t.created_at) FROM talk.turns t WHERE t.conversation_id = $1 AND NOT ",
        at_known_limit!("t")
    );
    Ok(tx.query_one(PAST, &[&conversation]).await?.get(0))
}

pub(crate) fn uid(agent: &AgentId) -> String {
    opening(agent, Uuid::new_v4())
}

/// Opening message uid of turn `id`, used so steers can name the message before storage.
/// The person's message of this conversation a new try names by its client id (crate::talk::attempts).
const RETRIED: &str = "SELECT message_id FROM talk.messages
    WHERE agent_id = $1 AND uid = $2 AND conversation_id = $3 AND role = 'user' AND speaker = 'owner'";
const REPLIED: &str = "SELECT 1 FROM talk.messages
    WHERE agent_id = $1 AND conversation_id = $2 AND uid = $3 AND forgotten_at IS NULL LIMIT 1";

pub(crate) fn opening(agent: &AgentId, id: Uuid) -> String {
    format!("agent:{}:{}", agent.as_str(), id.simple())
}

/// Dropped receivers do not stop the running turn.
pub(crate) fn send(frames: &UnboundedSender<Frame>, frame: Frame) {
    let _ = frames.send(frame);
}

pub(crate) fn end_frames(frames: &UnboundedSender<Frame>, frame: Frame) {
    send(frames, frame);
    send(frames, Frame::Done);
}

pub(crate) fn pointed(
    frames: &UnboundedSender<Frame>,
    message: String,
    pointer: Pointer,
    content: &str,
    call_id: Option<String>,
    label: Option<&str>,
) {
    send(
        frames,
        Frame::MessageStarted {
            id: message.clone(),
            pointer: Some(pointer),
            call_id,
            label: label.map(str::to_owned),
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

/// The owner's own messages among `ids`: their id, what the owner says in them and when they were said.
pub(crate) async fn owner_words(
    tx: &Transaction<'_>,
    ids: &[i64],
) -> Result<Vec<(i64, said::Said, std::time::SystemTime)>, StoreError> {
    const SQL: &str = concat!(
        "SELECT m.message_id, coalesce(m.ts, m.observed_at), ",
        said::said!(),
        " FROM talk.messages AS m WHERE m.message_id = ANY($1) AND m.role = 'user' AND m.speaker = 'owner'"
    );
    let rows = tx.query(SQL, &[&ids]).await?;
    let said = said::read(tx, &rows).await?;
    Ok(rows
        .iter()
        .zip(said)
        .map(|(r, said)| (r.get(0), said, r.get(1)))
        .collect())
}

/// Which of the stall marks `marks` a message of `conversation` quotes (`native.stalls`, lina#71).
pub(crate) async fn stalls_quoted(
    tx: &Transaction<'_>,
    conversation: Uuid,
    marks: &[i64],
) -> Result<Vec<i64>, StoreError> {
    let q = concat!(
        "SELECT mark FROM unnest($2::bigint[]) AS mark WHERE EXISTS (SELECT FROM talk.messages m
            JOIN talk.turns t ON t.turn_id = m.turn_id
        WHERE m.conversation_id = $1 AND m.native -> 'stalls' @> to_jsonb(mark) AND NOT ",
        at_known_limit!("t"),
        ")"
    );
    let rows = tx.query(q, &[&conversation.to_string(), &marks]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// When a compaction placed a summary in each of `conversations` between `after` and `until`: its agent, its
/// conversation and the epoch milliseconds of the placement (lina#20).
pub(crate) async fn compacted(
    tx: &Transaction<'_>,
    conversations: &[Uuid],
    after: std::time::SystemTime,
    until: std::time::SystemTime,
) -> Result<Vec<(String, Uuid, i64)>, StoreError> {
    let rows = tx
        .query(COMPACTED, &[&conversations, &after, &until])
        .await?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

pub(crate) async fn app_conversation(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
) -> Result<Uuid, StoreError> {
    app_conversation_with(tx, agent, row, briefing::Options::default()).await
}

pub(crate) async fn app_conversation_with(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    briefing: briefing::Options,
) -> Result<Uuid, StoreError> {
    if let Some(found) = tx.query_opt(CONVERSATION, &[&agent.as_str()]).await? {
        return Ok(found.get(0));
    }
    let (system, rules) = system_with(tx, agent, row, briefing).await?;
    let rules_json = serde_json::to_value(&rules).expect("rule receipts serialize");
    tx.execute(
        CREATE_CONVERSATION,
        &[&Uuid::new_v4(), &agent.as_str(), &system, &rules_json],
    )
    .await?;
    Ok(tx.query_one(CONVERSATION, &[&agent.as_str()]).await?.get(0))
}

/// Returns the target agent's single agent-to-agent chat conversation (`kind = 'agent'`), creating it once.
pub(crate) async fn agent_chat_conversation(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Uuid, StoreError> {
    if let Some(found) = tx.query_opt(AGENT_CONVERSATION, &[&agent.as_str()]).await? {
        return Ok(found.get(0));
    }
    tx.execute(
        CREATE_AGENT_CONVERSATION,
        &[&Uuid::new_v4(), &agent.as_str()],
    )
    .await?;
    Ok(tx
        .query_one(AGENT_CONVERSATION, &[&agent.as_str()])
        .await?
        .get(0))
}

/// Stores one incoming agent-to-agent message on `conversation` (`turn_id = NULL`), idempotent by `uid`.
pub(crate) async fn record_agent_chat_message(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    uid: &str,
    content: &str,
    native: &Value,
) -> Result<(), StoreError> {
    let conv = conversation.to_string();
    tx.execute(
        RECORD_AGENT_CHAT_MESSAGE,
        &[&uid, &agent.as_str(), &conv, &content, native],
    )
    .await?;
    Ok(())
}

/// Returns the running turn ID for `conversation`, if any.
pub(crate) async fn running_turn(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    Ok(tx
        .query_opt(RUNNING_TURN, &[&conversation])
        .await?
        .map(|row| row.get(0)))
}

/// True when `conversation` currently has a `queued` or `running` turn.
pub(crate) async fn has_active_turn(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(HAS_ACTIVE_TURN, &[&conversation])
        .await?
        .get(0))
}

/// Records a quoted core-marked agent note directly onto a running or newly queued turn, idempotent by `uid`.
pub(crate) async fn insert_agent_note_message(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn_id: Uuid,
    uid: &str,
    content: &str,
    native: &Value,
) -> Result<(), StoreError> {
    let conv = conversation.to_string();
    tx.execute(
        MID_RUN_NOTE,
        &[&uid, &agent.as_str(), &conv, &turn_id, &content, native],
    )
    .await?;
    Ok(())
}

/// Deterministic quoted core-marked agent note queued for a turn.
pub(crate) struct AgentNote<'a> {
    pub uid: &'a str,
    pub content: &'a str,
    pub native: &'a Value,
}

/// Queues a new turn carrying a quoted core-marked agent note with a deterministic `uid`.
pub(crate) async fn queue_agent_note_with_uid(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    conversation: Uuid,
    turn_id: Uuid,
    note: AgentNote<'_>,
) -> Result<Turn, StoreError> {
    let mut turn = queue_turn(tx, agent, row, conversation, turn_id).await?;
    turn.message = note.uid.to_owned();
    turn.content = note.content.to_owned();
    insert_agent_note_message(
        tx,
        agent,
        conversation,
        turn_id,
        note.uid,
        note.content,
        note.native,
    )
    .await?;
    Ok(turn)
}

pub(crate) async fn system_with(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    options: briefing::Options,
) -> Result<(String, Vec<briefing::RuleReceipt>), StoreError> {
    let said = tx
        .query(SAID_LATELY, &[&agent.as_str(), &SPOKEN_LATELY_DAYS])
        .await?;
    let said: Vec<String> = said.iter().map(|row| row.get(0)).collect();
    let tastes = crate::application::tastes::frozen_block(tx, &said).await?;
    system_with_tastes(tx, agent, row, tastes.as_deref(), options).await
}

async fn system_with_tastes(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    tastes: Option<&str>,
    options: briefing::Options,
) -> Result<(String, Vec<briefing::RuleReceipt>), StoreError> {
    let mut rendered = if options.place == briefing::Place::None {
        briefing::Briefing::default()
    } else {
        briefing::render_with(tx, agent, row.get("own_timezone"), options.caps).await?
    };
    if options.place != briefing::Place::None
        && let Some(style_block) = crate::memory::style::frozen_block(tx, "owner").await?
    {
        rendered = rendered.with_style(style_block);
    }
    let others = others(tx, agent).await?;
    let text = prompt::system_with_briefing(
        agent.as_str(),
        row.get("display_name"),
        row.get("specialty"),
        row.get("persona"),
        &rendered,
        &others,
        options.place,
    );
    let note = responsibilities::prompt_note(tx, agent).await?;
    let mut text = responsibilities::apply_note(text, note.as_deref());
    if let Some(fixed) = crate::application::tastes::nothing_unlisted(tx).await? {
        text.push_str("\n\n");
        text.push_str(fixed);
    }
    if let Some(tastes) = tastes
        && !tastes.is_empty()
    {
        text.push_str("\n\n");
        text.push_str(tastes);
    }
    Ok((text, rendered.rule_receipts().to_vec()))
}

/// Observes how the person answered the previous assistant reply in an app conversation and records
/// fixed core behavioral signals (never model-authored prose) into `memory.style_lines`.
pub(crate) async fn observe_style_reply(
    tx: &Transaction<'_>,
    turn: &Turn,
    timezone: &str,
) -> Result<(), StoreError> {
    let Some(owner_row) = tx
        .query_opt(
            "SELECT message_id,
                    (SELECT string_agg(part->>'text', E'\\n\\n' ORDER BY n)
                     FROM jsonb_array_elements(coalesce(native #> '{input,parts}', '[]'::jsonb))
                          WITH ORDINALITY AS p(part, n)
                     WHERE part->>'type' = 'text'),
                    extract(hour FROM ts AT TIME ZONE $2)::integer
             FROM talk.messages
             WHERE uid = $1 AND agent_id = public.lina_current_agent()
               AND role = 'user' AND speaker = 'owner' AND grade = 'owner'
               AND forgotten_at IS NULL AND NOT (coalesce(native, '{}'::jsonb) ? 'answers')",
            &[&turn.message, &timezone],
        )
        .await?
    else {
        return Ok(());
    };
    let owner_id: i64 = owner_row.get(0);
    let Some(owner_text) = owner_row
        .get::<_, Option<String>>(1)
        .filter(|s| !s.trim().is_empty())
    else {
        return Ok(());
    };
    let hour: i32 = owner_row.get(2);
    let Some(prev_row) = tx
        .query_opt(
            "SELECT content
             FROM talk.messages
             WHERE conversation_id = $1 AND agent_id = public.lina_current_agent()
               AND role = 'assistant' AND content <> '' AND forgotten_at IS NULL
               AND message_id < $2
             ORDER BY message_id DESC LIMIT 1",
            &[&turn.conversation.to_string(), &owner_id],
        )
        .await?
    else {
        return Ok(());
    };
    let prev_content: String = prev_row.get(0);
    let prev_asked_q = crate::memory::style::asks_question(&prev_content);
    // Preserve delayed replies as answers rather than treating idle expiry as unanswered.
    let signals = crate::memory::style::observe_answer(
        prev_content.chars().count(),
        prev_asked_q,
        owner_text.chars().count(),
    );
    if signals.is_empty() {
        return Ok(());
    }
    let goal = if crate::goals::has_running_goal(tx, &turn.agent).await? {
        crate::memory::style::GoalContext::GoalRunning
    } else {
        crate::memory::style::GoalContext::NoGoal
    };
    let time = match hour {
        5..=11 => crate::memory::style::TimeContext::Morning,
        12..=16 => crate::memory::style::TimeContext::Afternoon,
        17..=21 => crate::memory::style::TimeContext::Evening,
        _ => crate::memory::style::TimeContext::Night,
    };
    let context = crate::memory::style::StyleContext {
        goal,
        time,
        state: crate::memory::style::StateContext::Any,
    };
    let existing = crate::memory::style::list_for_agent(tx, "owner").await?;
    for (code, sign) in signals {
        // Record contrary signals only against an already-tracked line so negative observations
        // never create empty candidate rows for behaviors the person never favored.
        if sign < 0
            && !existing.iter().any(|line| {
                line.kind == crate::memory::style::StyleKind::Behavior
                    && line.behavior_code == Some(code)
                    && line.context == context
            })
        {
            continue;
        }
        crate::memory::style::record_behavior_evidence(
            tx,
            "owner",
            turn.conversation,
            &turn.message,
            code,
            context,
            sign,
            None,
            None,
        )
        .await?;
    }
    Ok(())
}

/// Who a user-role row is from. The owner's row is written only from an [`Input`], so every owner row keeps its client
/// and its parts; the core writes its own words under an [`Opener`] and never carries images.
#[derive(Clone, Copy)]
pub(crate) enum Said<'a> {
    Owner(&'a Input),
    Core(Opener, &'a str),
    /// The core's words with the pictures of an owner's message it passes on, read back from that message's row.
    Relayed(Opener, &'a str, &'a [String]),
}

#[derive(Clone, Copy)]
pub(crate) enum Opener {
    Routine,
    Goal,
    Note,
}

impl Opener {
    fn label(self) -> &'static str {
        match self {
            Self::Routine => "[LINA routine]",
            Self::Goal => "[LINA goal]",
            Self::Note => "[LINA note]",
        }
    }
}

impl<'a> Said<'a> {
    fn label(self) -> &'static str {
        match self {
            Self::Owner(_) => "[LINA app]",
            Self::Core(opener, _) | Self::Relayed(opener, ..) => opener.label(),
        }
    }

    fn speaker(self) -> &'static str {
        match self {
            Self::Owner(_) => "owner",
            Self::Core(..) | Self::Relayed(..) => "gateway",
        }
    }

    fn words(self) -> &'a str {
        match self {
            Self::Owner(input) => input.words(),
            Self::Core(_, words) | Self::Relayed(_, words, _) => words,
        }
    }

    fn images(self) -> &'a [String] {
        match self {
            Self::Owner(input) => input.images(),
            Self::Core(..) => &[],
            Self::Relayed(_, _, images) => images,
        }
    }
}

pub(crate) fn pointing(item: Option<Uuid>) -> Option<Value> {
    item.map(|item| json!({"ref": Pointer::to(PointerKind::Item, item.to_string())}))
}

pub(crate) async fn queue_turn(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    conversation: Uuid,
    id: Uuid,
) -> Result<Turn, StoreError> {
    queue_turn_with_model(tx, agent, row, conversation, id, None).await
}

pub(crate) async fn queue_turn_with_model(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    conversation: Uuid,
    id: Uuid,
    choice: Option<crate::settings::ModelChoice>,
) -> Result<Turn, StoreError> {
    tx.execute(LOCK_CONVERSATION, &[&conversation]).await?;
    let (model, effort): (&str, &str) = match &choice {
        Some(choice) => (&choice.model, &choice.reasoning_effort),
        None => (row.get("model"), row.get("reasoning_effort")),
    };
    tx.execute(
        QUEUE_TURN,
        &[&id, &agent.as_str(), &conversation, &model, &effort],
    )
    .await?;
    Ok(Turn {
        agent: agent.clone(),
        conversation,
        id,
        message: opening(agent, id),
        reset_for: None,
        content: String::new(),
        routine: false,
        mode: Mode::App,
    })
}

/// `native` holds the members a caller adds to the row (a pointer, the to-dos an answer ended); an owner's row also keeps
/// the client and parts of its input.
pub(crate) async fn queue(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &Row,
    conversation: Uuid,
    id: Uuid,
    said: Said<'_>,
    native: Option<Value>,
) -> Result<Turn, StoreError> {
    let mut turn = queue_turn(tx, agent, row, conversation, id).await?;
    turn.routine = matches!(said, Said::Core(Opener::Routine, _));
    let tz = row.get("timezone");
    turn.content = insert_message(tx, &turn, &turn.message, tz, said, native).await?;
    Ok(turn)
}

pub(super) async fn add_user_msg(
    tx: &Transaction<'_>,
    uid: &str,
    turn: &Turn,
    speaker: &str,
    content: &str,
    native: &Option<Value>,
) -> Result<(), StoreError> {
    let conv = turn.conversation.to_string();
    tx.execute(
        USER_MESSAGE,
        &[
            &uid,
            &turn.agent.as_str(),
            &conv,
            &turn.id,
            &speaker,
            &content,
            native,
        ],
    )
    .await?;
    Ok(())
}

/// The one writer of a user-role row. Its native column is the image parts, then `native`, then an owner's input. An
/// owner's forwarded or pasted text is a second row of the turn right after it, spoken by `outside`: the turn's opening joins both
/// for the model. An owner's correction on a done goal's item opens the goal that follows it with the row, which names
/// that goal in `opened` (crate::goals::follow_up).
pub(crate) async fn insert_message(
    tx: &Transaction<'_>,
    turn: &Turn,
    uid: &str,
    timezone: &str,
    said: Said<'_>,
    native: Option<Value>,
) -> Result<String, StoreError> {
    let first: String = tx
        .query_one(FIRST_LINE, &[&said.label(), &timezone])
        .await?
        .get(0);
    let (content, parts) = with_images(
        format!("{first}\n\n{}", said.words()),
        said.images().to_vec(),
    );
    let (owner, next) = match said {
        Said::Owner(input) => {
            // The item the message was written on, as `pointing` names it.
            let item = native.as_ref().and_then(|n| n.pointer("/ref/id")?.as_str());
            let retried = native.as_ref().and_then(|n| n.get("retry_of")?.as_i64());
            let earlier = match retried {
                Some(message) => attempts::same(tx, &turn.agent, message).await?,
                None => Vec::new(),
            };
            let typed = input.typed();
            let said = follow_up::Said {
                uid,
                item,
                earlier: &earlier,
                typed: &typed,
                words: input.words(),
            };
            let next = follow_up::on_correction(tx, &turn.agent, turn.conversation, said).await?;
            (Some(input.native()), next)
        }
        Said::Core(..) | Said::Relayed(..) => (None, None),
    };
    let opened = next.map(|id| json!({"opened": [id.0.to_string()]}));
    let mut members = Map::new();
    for set in [parts, native, owner, opened] {
        if let Some(Value::Object(set)) = set {
            members.extend(set);
        }
    }
    let native = (!members.is_empty()).then_some(Value::Object(members));
    add_user_msg(tx, uid, turn, said.speaker(), &content, &native).await?;
    if let Said::Owner(input) = said
        && let Some(block) = input.outside()
    {
        let mut outside_native = Map::new();
        if !input.forwarded().is_empty() {
            outside_native.insert("forwarded".into(), json!(input.forwarded()));
        }
        if !input.pasted().is_empty() {
            outside_native.insert("pasted".into(), json!(input.pasted()));
        }
        let native = Some(Value::Object(outside_native));
        add_user_msg(
            tx,
            &self::uid(&turn.agent),
            turn,
            "outside",
            &block,
            &native,
        )
        .await?;
    }
    if let Some(id) = next {
        let note = format!(
            "The person's message corrects this goal's result, so the core opened goal {} with it, which follows this \
             goal. This goal stays done.",
            id.0
        );
        insert_note(tx, turn, &note, json!({"note": {"follow_up": id.0}})).await?;
    }
    Ok(content)
}

pub(crate) fn words(content: &str) -> &str {
    content
        .split_once("\n\n")
        .map_or(content, |(_, words)| words)
}

pub(crate) async fn insert_note(
    tx: &Transaction<'_>,
    turn: &Turn,
    content: &str,
    native: Value,
) -> Result<(), StoreError> {
    add_user_msg(
        tx,
        &uid(&turn.agent),
        turn,
        "gateway",
        content,
        &Some(native),
    )
    .await
}

struct CarriedOutside {
    block: String,
    forwarded: Option<Value>,
    pasted: Option<Value>,
}

/// What the model read of an owner's message besides its words: its pictures and its forwarded or pasted text, kept as
/// the quoted outside block with where each piece came from.
#[derive(Default)]
pub(crate) struct Carried {
    pub(crate) images: Vec<String>,
    outside: Option<CarriedOutside>,
}

/// What the owner's message that opened `goal` (its `native.opened`) carried besides its words, while no turn of
/// `conversation` has completed: a goal opened by a correction reads it until a turn of its own has read it (lina#55).
pub(crate) async fn carried(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal: Uuid,
    conversation: Uuid,
) -> Result<Carried, StoreError> {
    let goal = goal.to_string();
    let opened = tx
        .query_opt(OPENED_BY, &[&agent.as_str(), &goal, &conversation])
        .await?;
    let Some(opened) = opened else {
        return Ok(Carried::default());
    };
    let (message, turn): (i64, Uuid) = (opened.get(0), opened.get(1));
    let images = tx.query(OPENED_IMAGES, &[&message]).await?;
    let outside = tx.query_opt(OPENED_OUTSIDE, &[&message, &turn]).await?;
    Ok(Carried {
        images: images.iter().map(|r| r.get(0)).collect(),
        outside: outside.map(|r| CarriedOutside {
            block: r.get(0),
            forwarded: r.get(1),
            pasted: r.get(2),
        }),
    })
}

/// Writes the forwarded or pasted text `carried` holds into `turn` as an `outside` row, as the owner's message had it.
/// The row is a note, so the history of `turn`'s conversation shows only what was said there.
pub(crate) async fn insert_carried(
    tx: &Transaction<'_>,
    turn: &Turn,
    carried: &Carried,
) -> Result<(), StoreError> {
    let Some(outside) = &carried.outside else {
        return Ok(());
    };
    let mut native = Map::new();
    if let Some(forwarded) = &outside.forwarded {
        native.insert("forwarded".into(), forwarded.clone());
    }
    if let Some(pasted) = &outside.pasted {
        native.insert("pasted".into(), pasted.clone());
    }
    native.insert("note".into(), json!({}));
    add_user_msg(
        tx,
        &uid(&turn.agent),
        turn,
        "outside",
        &outside.block,
        &Some(Value::Object(native)),
    )
    .await
}

pub(crate) async fn accepted_goal(
    store: &Store,
    agent: &AgentId,
    id: Uuid,
    goal: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    store.scoped(agent,async |tx| {
        Ok(tx.query_opt("SELECT conversation_id::uuid FROM talk.messages WHERE uid=$1 AND agent_id=$2 AND speaker='owner' AND native#>>'{ref,kind}'='item' AND native#>>'{ref,id}'=$3", &[&opening(agent,id), &agent.as_str(), &goal.to_string()]).await?.map(|row|row.get(0)))
    }).await
}

/// Looks for a client-made id among the agent's rows. A steer that took the id is found in memory until its row commits,
/// so asking memory first leaves no moment in which neither holds it.
pub(crate) async fn seen(store: &Store, agent: &AgentId, id: Uuid) -> Result<Seen, StoreError> {
    store
        .scoped(agent, async |tx| seen_in(tx, agent, id).await)
        .await
}

async fn seen_in(tx: &Transaction<'_>, agent: &AgentId, id: Uuid) -> Result<Seen, StoreError> {
    let row = tx.query_one(SEEN, &[&opening(agent, id), &id]).await?;
    let speaker: Option<&str> = row.get(0);
    Ok(match speaker {
        Some("owner") => Seen::Owner,
        Some(_) => Seen::Other,
        None if row.get(1) => Seen::Other,
        None => Seen::Fresh,
    })
}

/// Admits an owner turn, settling the open questions of its conversation with the words of `input` (crate::talk::questions::heard).
pub(crate) async fn admit(
    store: &Store,
    agent: &AgentId,
    target: Target,
    id: Uuid,
    input: &Input,
    retry_of: Option<Uuid>,
    reply_to: Option<&str>,
) -> Result<Admission, StoreError> {
    admit_with(
        store,
        agent,
        target,
        id,
        input,
        retry_of,
        reply_to,
        briefing::Options::default(),
    )
    .await
}

#[allow(
    clippy::too_many_arguments,
    reason = "matches the store, agent, target, ids, input, and briefing options"
)]
pub(crate) async fn admit_with(
    store: &Store,
    agent: &AgentId,
    target: Target,
    id: Uuid,
    input: &Input,
    retry_of: Option<Uuid>,
    reply_to: Option<&str>,
    briefing: briefing::Options,
) -> Result<Admission, StoreError> {
    let admission = store
        .scoped(agent, async |tx| {
            let Some(row) = self::agent(tx, agent).await? else {
                return Ok(Admission::UnknownAgent);
            };
            let conversation = match target.conversation {
                Some(c) => c,
                None => app_conversation_with(tx, agent, &row, briefing).await?,
            };
            let retried = match retry_of {
                Some(earlier) => {
                    let found = tx
                        .query_opt(
                            RETRIED,
                            &[
                                &agent.as_str(),
                                &opening(agent, earlier),
                                &conversation.to_string(),
                            ],
                        )
                        .await?;
                    match found {
                        Some(row) => Some(row.get::<_, i64>(0)),
                        None => return Ok(Admission::UnknownRetry),
                    }
                }
                None => None,
            };
            let native = match goal::receive_owner_input(
                tx,
                agent,
                &row,
                conversation,
                target.item,
                target.direct_goal,
                id,
                input,
                pointing(target.item),
            )
            .await?
            {
                goal::Received::Admitted(turn) => return Ok(Admission::Admitted(turn)),
                goal::Received::Unavailable => return Ok(Admission::UnavailableGoal),
                goal::Received::Continue(native) => native,
            };
            let mut native = native;
            if let Some(earlier) = retried {
                native.get_or_insert_with(|| json!({}))["retry_of"] = json!(earlier);
            }
            if let Some(replied) = reply_to {
                let found = tx
                    .query_opt(
                        REPLIED,
                        &[&agent.as_str(), &conversation.to_string(), &replied],
                    )
                    .await?
                    .is_some();
                // Null when its target is forgotten or not in this conversation: it is still a reply.
                native.get_or_insert_with(|| json!({}))["reply_to"] =
                    json!(found.then_some(replied));
            }
            if target.clarification
                && let Some(item) = target.item
            {
                let open = crate::goals::todo_lock_reply(
                    tx,
                    crate::goals::TodoId(item),
                    agent,
                    &todo::prefix(conversation),
                )
                .await?;
                match seen_in(tx, agent, id).await? {
                    Seen::Owner => return Ok(Admission::Duplicate),
                    Seen::Other => return Ok(Admission::IdInUse),
                    Seen::Fresh if !open => return Ok(Admission::ClosedQuestion),
                    Seen::Fresh => {}
                }
            }
            let turn = admit_owner_turn(
                tx,
                agent,
                &row,
                conversation,
                target.item,
                id,
                input,
                native,
                reply_to.is_some(),
            )
            .await?;
            Ok(Admission::Admitted(turn))
        })
        .await?;
    if matches!(admission, Admission::Admitted(_)) {
        events::announce(store, agent);
    }
    Ok(admission)
}

/// Settles open clarification cards in `conversation`, queues an owner turn (admitting a
/// fresh goal digest when `conversation` is a goal conversation), and appends a `went_ahead`
/// note if any unanswered card went ahead on its recommendation. `replies` says that the message names another
/// message it replies to, also one that is not found.
#[allow(
    clippy::too_many_arguments,
    reason = "mirrors the transaction, agent, conversation, and input arguments of talk::queue"
)]
pub(crate) async fn admit_owner_turn(
    tx: &Transaction<'_>,
    agent: &AgentId,
    row: &tokio_postgres::Row,
    conversation: Uuid,
    item: Option<Uuid>,
    id: Uuid,
    input: &Input,
    native: Option<Value>,
    replies: bool,
) -> Result<Turn, StoreError> {
    let reply = item.and_then(|_| input.view_reply());
    let plain = input.is_plain_text() && !replies;
    let questions::Heard {
        went,
        answered,
        card,
        held,
    } = questions::heard(
        tx,
        conversation,
        item,
        reply.as_deref().unwrap_or_else(|| input.words()),
        &input.typed(),
        plain,
    )
    .await?;
    let mut native = native;
    if held || !answered.is_empty() {
        native.get_or_insert_with(|| json!({}))["admission_effect"] = json!(true);
    }
    if let Some(card) = card {
        // The turn can be older than the answer when the message joins a running one, so the time is kept with it.
        let at: String = tx
            .query_one("SELECT clock_timestamp()::text", &[])
            .await?
            .get(0);
        native.get_or_insert_with(|| json!({}))["answered_card"] = json!({"id": card, "at": at});
    }
    for (keeper, key, answer) in answered {
        let act = tool_calls::named_act(tx, key.as_ref()).await?;
        crate::permissions::ask::grant::grant_act(tx, &keeper, &answer, act, input.owner_device)
            .await?;
    }
    let applied = match &input.numbered {
        Some(reply) => lists::heard(tx, agent, conversation, reply).await?,
        None => None,
    };
    let turn = match goal::of_conversation(tx, conversation).await? {
        Some(goal) => goal::admit_words(tx, &goal, row, id, input, native).await?,
        None => queue(tx, agent, row, conversation, id, Said::Owner(input), native).await?,
    };
    if let Some(note) = questions::went_ahead_note(&went) {
        let ids: Vec<Uuid> = went.iter().map(|w| w.todo.0).collect();
        insert_note(tx, &turn, &note, json!({"went_ahead": ids})).await?;
    }
    if let Some(note) = applied {
        insert_note(tx, &turn, &note, json!({"note": {"numbered": true}})).await?;
    }
    Ok(turn)
}

pub(crate) async fn kind(tx: &Transaction<'_>, turn: &Turn) -> Result<Kind, StoreError> {
    Ok(
        match tx.query_one(KIND, &[&turn.conversation]).await?.get(0) {
            "goal" => Kind::Goal,
            _ => Kind::App,
        },
    )
}

/// True when `turn` was queued to deliver a routine or monitor's unconditional promised report.
pub(crate) async fn is_promised_report_turn(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            "SELECT EXISTS (
                 SELECT 1 FROM talk.messages
                 WHERE turn_id = $1 AND role = 'user' AND native -> 'promised_report' = 'true'::jsonb
             )",
            &[&turn],
        )
        .await?
        .get(0))
}

pub(crate) async fn pending_routines(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Vec<Turn>, StoreError> {
    kept_turns(tx, agent, "talk.pending_routine(t)", true).await
}

/// The turns the core opened in a chat and had not begun when it stopped, in queue order.
pub(crate) async fn pending_openers(store: &Store) -> Result<Vec<Turn>, StoreError> {
    let agents = store
        .shared(async |tx| crate::goals::agents(tx).await)
        .await?;
    let mut turns = Vec::new();
    for agent in agents {
        let agent = AgentId::new(agent.id);
        turns.extend(
            store
                .scoped(&agent, async |tx| {
                    kept_turns(tx, &agent, "talk.pending_opener(t)", false).await
                })
                .await?,
        );
    }
    Ok(turns)
}

/// The queued turns that `talk.recover_turns()` kept under `rule`.
async fn kept_turns(
    tx: &Transaction<'_>,
    agent: &AgentId,
    rule: &str,
    routine: bool,
) -> Result<Vec<Turn>, StoreError> {
    let sql = format!(
        "SELECT t.turn_id, t.conversation_id, m.uid, m.content FROM talk.turns t
        JOIN talk.messages m ON m.turn_id = t.turn_id
        WHERE t.agent_id = $1 AND t.state = 'queued' AND {rule}
          AND m.uid = 'agent:' || t.agent_id || ':' || replace(t.turn_id::text, '-', '') ORDER BY t.seq"
    );
    Ok(tx
        .query(&sql, &[&agent.as_str()])
        .await?
        .iter()
        .map(|row| Turn {
            agent: agent.clone(),
            id: row.get(0),
            conversation: row.get(1),
            message: row.get(2),
            reset_for: None,
            content: row.get(3),
            routine,
            mode: Mode::App,
        })
        .collect())
}

pub(crate) async fn begin(tx: &Transaction<'_>, turn: &Turn) -> Result<bool, StoreError> {
    if tx.query_opt(LOCK_QUEUED_TURN, &[&turn.id]).await?.is_none() {
        return Ok(false);
    }
    if queued_edit::turn_is_held(tx, turn.id).await? {
        return Ok(false);
    }
    let started = tx.execute(START_TURN, &[&turn.id]).await? == 1;
    if started {
        records::withhold_own(tx, turn.id, true).await?;
        crate::intake::mark_delivery_read(tx, turn.id).await?;
    }
    Ok(started)
}

const PAGE_OPEN_BOUND: &str = "INSERT INTO talk.page_open_bounds
        (conversation_id, turn_id, call_id, agent_id, page_slug, compiled_chars, entry_starts)
    VALUES ($1, $2, $3, $4, $5, $6, $7)
    ON CONFLICT (conversation_id, turn_id, call_id)
    DO UPDATE SET page_slug = EXCLUDED.page_slug, compiled_chars = EXCLUDED.compiled_chars, entry_starts = EXCLUDED.entry_starts";

#[allow(
    clippy::too_many_arguments,
    reason = "maps straight onto the columns of talk.page_open_bounds"
)]
pub(crate) async fn record_page_open_bound(
    tx: &Transaction<'_>,
    conversation: &str,
    turn_id: Uuid,
    call_id: &str,
    agent: &AgentId,
    page_slug: &str,
    compiled_chars: i32,
    entry_starts: &[i32],
) -> Result<(), StoreError> {
    tx.execute(
        PAGE_OPEN_BOUND,
        &[
            &conversation,
            &turn_id,
            &call_id,
            &agent.as_str(),
            &page_slug,
            &compiled_chars,
            &entry_starts,
        ],
    )
    .await?;
    Ok(())
}

pub(crate) async fn set_prompt_rules(
    tx: &Transaction<'_>,
    conversation: Uuid,
    receipts: &[briefing::RuleReceipt],
) -> Result<(), StoreError> {
    let rules_json = serde_json::to_value(receipts).expect("rule receipts serialize");
    tx.execute(SET_PROMPT_RULES, &[&conversation, &rules_json])
        .await?;
    Ok(())
}

/// Refreshes the stored system prompt if the conversation has been idle longer than the prompt cache life
/// or if any card line, compiled section, or rule in the stored briefing is no longer fresh (lina#95).
pub(crate) async fn keep_prompt_with(
    tx: &Transaction<'_>,
    turn: &Turn,
    options: briefing::Options,
) -> Result<(), StoreError> {
    let life = model::CACHE_LIFE.as_secs_f64();
    let Some(stored) = tx.query_opt(PAUSED, &[&turn.conversation, &life]).await? else {
        let timezone = world::read::timezone(tx, &turn.agent).await?;
        let timezone = timezone.as_deref();
        if let Some(row) = tx.query_opt(STORED_PROMPT, &[&turn.conversation]).await? {
            let prompt: String = row.get(0);
            let note = responsibilities::prompt_note(tx, &turn.agent).await?;
            if !briefing::fresh_with(tx, &turn.agent, timezone, &prompt, options).await?
                || !responsibilities::prompt_matches(&prompt, note.as_deref())
            {
                if let Some(agent_row) = agent(tx, &turn.agent).await? {
                    let existing = crate::application::tastes::extract_frozen_block(&prompt);
                    let (new_system, rules) =
                        system_with_tastes(tx, &turn.agent, &agent_row, existing, options).await?;
                    let rules_json = serde_json::to_value(&rules).expect("rule receipts serialize");
                    tx.execute(RENDERED, &[&turn.conversation, &new_system, &rules_json])
                        .await?;
                }
                return Ok(());
            }
        }
        if options.place != briefing::Place::None
            && let Some(row) = tx
                .query_opt(WARM_EMPTY_RULES, &[&turn.conversation])
                .await?
        {
            let prompt: &str = row.get(0);
            let receipts = briefing::prompt_rule_receipts(tx, timezone, prompt).await?;
            if !receipts.is_empty() {
                set_prompt_rules(tx, turn.conversation, &receipts).await?;
            }
        }
        return Ok(());
    };
    let Some(row) = agent(tx, &turn.agent).await? else {
        return Ok(());
    };
    let old_prompt: &str = stored.get(0);
    let existing = crate::application::tastes::extract_frozen_block(old_prompt);
    let (system, rules) = system_with_tastes(tx, &turn.agent, &row, existing, options).await?;
    let rules_json = serde_json::to_value(&rules).expect("rule receipts serialize");
    if system != old_prompt || rules_json != stored.get::<_, Value>(1) {
        tx.execute(RENDERED, &[&turn.conversation, &system, &rules_json])
            .await?;
    }
    Ok(())
}

/// Rechecks `stored` against live memory policy right before dispatch; on stale briefing, re-renders and
/// stores the new system prompt in the same transaction.
pub(crate) async fn refresh_prompt_if_stale_with(
    tx: &Transaction<'_>,
    turn: &Turn,
    stored: &str,
    options: briefing::Options,
) -> Result<Option<(String, Vec<briefing::RuleReceipt>)>, StoreError> {
    let note = responsibilities::prompt_note(tx, &turn.agent).await?;
    let timezone = world::read::timezone(tx, &turn.agent).await?;
    if briefing::fresh_with(tx, &turn.agent, timezone.as_deref(), stored, options).await?
        && responsibilities::prompt_matches(stored, note.as_deref())
    {
        return Ok(None);
    }
    let agent_row = required_agent(tx, &turn.agent).await?;
    let existing = crate::application::tastes::extract_frozen_block(stored);
    let (new_system, rules) =
        system_with_tastes(tx, &turn.agent, &agent_row, existing, options).await?;
    let rules_json = serde_json::to_value(&rules).expect("rule receipts serialize");
    tx.execute(RENDERED, &[&turn.conversation, &new_system, &rules_json])
        .await?;
    Ok(Some((new_system, rules)))
}

pub(crate) async fn complete(
    tx: &Transaction<'_>,
    turn: &Turn,
    usage: &Option<Value>,
) -> Result<bool, StoreError> {
    Ok(tx.execute(COMPLETE, &[&turn.id, usage]).await? == 1)
}
pub(crate) async fn interrupted(tx: &Transaction<'_>, turn: &Turn) -> Result<bool, StoreError> {
    Ok(tx.execute(INTERRUPT, &[&turn.id]).await? == 1)
}
pub(crate) async fn last(tx: &Transaction<'_>, turn: &Turn) -> Result<Option<String>, StoreError> {
    Ok(tx.query_opt(LAST, &[&turn.id]).await?.map(|r| r.get(0)))
}

/// Ends every turn the store still counts as running. Only a caller that holds the core lock may ask for it.
pub(crate) async fn recover_turns(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute("SELECT talk.recover_turns()", &[]).await?;
    Ok(())
}

pub(crate) async fn settle_turn_calls(tx: &Transaction<'_>, turn: Uuid) -> Result<(), StoreError> {
    tool_calls::lock_forgets(tx, turn).await?;
    tx.execute(SETTLE_TURN_CALLS, &[&turn]).await?;
    Ok(())
}

pub(crate) async fn fail(
    store: &Store,
    turn: &Turn,
    failure: &Failure,
    follow_up: bool,
    files: &run::TurnFiles<'_>,
) {
    let res = turn
        .scoped(store, async |tx| {
            // A missing result can add a session line, whose foreign key locks the conversation.
            // With no calls, defer may still need the person's message before the events lock.
            let sent = "SELECT FROM talk.tool_calls WHERE turn_id = $1 AND state = 'staged'
                AND writes AND dispatch <> 'not_sent' LIMIT 1";
            if turn.routine || tx.query_opt(sent, &[&turn.id]).await?.is_some() {
                // Asking whether the end needs the forget lock is not enough here. A forget that commits while this
                // waits for the events lock can withdraw a result of the turn, and the end then takes the forget lock.
                tx.execute(crate::memory::forget::LOCK, &[]).await?;
                tx.execute(events::LOCK, &[]).await?;
            } else {
                records::lock_to_erase(tx, turn.id).await?;
                tool_calls::lock_forgets(tx, turn.id).await?;
            }
            if turn.routine {
                let active = tx
                    .query_opt(
                        "SELECT 1 FROM talk.turns WHERE turn_id = $1 AND state IN ('queued', 'running') FOR UPDATE",
                        &[&turn.id],
                    )
                    .await?
                    .is_some();
                if active {
                    // Record the specific cause before FAIL runs so talk.routine_dispatch() leaves it intact.
                    crate::scheduler::record_turn_failure(
                        tx,
                        &turn.agent,
                        turn.id,
                        failure.cause,
                    )
                    .await?;
                }
            }
            tx.execute(SETTLE_TURN_CALLS, &[&turn.id]).await?;
            if tx
                .execute(
                    FAIL,
                    &[
                        &turn.id,
                        &failure.text,
                        &failure.cause.name(),
                        &failure.cause.resets(),
                    ],
                )
                .await?
                == 1
            {
                files.remove_late(tx, turn).await?;
                if follow_up && !turn.routine {
                    awaiting::defer(tx, turn).await?;
                }
                if let Some(resets) = failure.cause.resets() {
                    goal::limited(tx, turn, resets).await?;
                }
                events::append(tx, &turn.agent).await?;
            }
            Ok(())
        })
        .await;
    if let Err(error) = res {
        report(&error);
    }
}

pub(crate) async fn conversation(
    store: &Store,
    agent: &AgentId,
) -> Result<Option<Uuid>, StoreError> {
    store
        .scoped(agent, async |tx| {
            let Some(row) = self::agent(tx, agent).await? else {
                return Ok(None);
            };
            Ok(Some(app_conversation(tx, agent, &row).await?))
        })
        .await
}

pub(crate) async fn workspace(
    store: &Store,
    agent: &AgentId,
) -> Result<Option<(Option<PathBuf>, usize)>, StoreError> {
    store
        .scoped(agent, async |tx| {
            Ok(self::agent(tx, agent).await?.map(|r| {
                (
                    r.get::<_, Option<String>>("workdir").map(PathBuf::from),
                    usize::try_from(r.get::<_, i32>("context_window")).unwrap_or(0),
                )
            }))
        })
        .await
}

/// Test seam calling the exact `open.system_prompt` assembly used by `talk::run::launch`.
#[cfg(feature = "test-tools")]
#[expect(
    clippy::too_many_arguments,
    reason = "forwards the turn eligibility gates straight to talk::run::assemble_open_prompt"
)]
pub async fn test_assemble_open_prompt(
    store: &Store,
    world_state: &dyn crate::application::context::Provider,
    agent: &AgentId,
    conversation: Uuid,
    turn_id: Uuid,
    message: &str,
    routine: bool,
    stored_prompt: &str,
    is_goal: bool,
    owner_talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
) -> Result<String, String> {
    let (prompt, _) = test_assemble_open_prompt_with_slot(
        store,
        world_state,
        agent,
        conversation,
        turn_id,
        message,
        routine,
        stored_prompt,
        is_goal,
        owner_talk,
        awaiting,
        reset_reply,
        final_record,
    )
    .await?;
    Ok(prompt)
}

/// Test seam returning both the assembled `open.system_prompt` and the redacted World slot recorded on `Setup`.
#[cfg(feature = "test-tools")]
#[expect(
    clippy::too_many_arguments,
    reason = "forwards the turn eligibility gates straight to talk::run::assemble_open_prompt"
)]
pub async fn test_assemble_open_prompt_with_slot(
    store: &Store,
    world_state: &dyn crate::application::context::Provider,
    agent: &AgentId,
    conversation: Uuid,
    turn_id: Uuid,
    message: &str,
    routine: bool,
    stored_prompt: &str,
    is_goal: bool,
    owner_talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
) -> Result<(String, Option<String>), String> {
    let turn = Turn {
        agent: agent.clone(),
        conversation,
        id: turn_id,
        message: message.to_owned(),
        reset_for: None,
        content: String::new(),
        routine,
        mode: Mode::App,
    };
    let kind = if is_goal { Kind::Goal } else { Kind::App };
    run::assemble_open_prompt(
        store,
        world_state,
        &turn,
        stored_prompt,
        kind,
        owner_talk,
        awaiting,
        reset_reply,
        final_record,
    )
    .await
    .map_err(|f| f.text)
}

/// Test seam matching `Conversing::steers` and `Conversing::retry_or_relaunch` slot invalidation checks.
#[cfg(feature = "test-tools")]
#[expect(
    clippy::too_many_arguments,
    reason = "forwards the turn eligibility gates straight to talk::run::world_slot_changed"
)]
pub async fn test_world_slot_changed(
    store: &Store,
    world_state: &dyn crate::application::context::Provider,
    agent: &AgentId,
    conversation: Uuid,
    turn_id: Uuid,
    message: &str,
    routine: bool,
    sent: Option<&str>,
    is_goal: bool,
    owner_talk: bool,
    awaiting: bool,
    reset_reply: bool,
    final_record: bool,
) -> Result<bool, String> {
    let turn = Turn {
        agent: agent.clone(),
        conversation,
        id: turn_id,
        message: message.to_owned(),
        reset_for: None,
        content: String::new(),
        routine,
        mode: Mode::App,
    };
    let kind = if is_goal { Kind::Goal } else { Kind::App };
    run::world_slot_changed(
        store,
        world_state,
        &turn,
        sent,
        kind,
        owner_talk,
        awaiting,
        reset_reply,
        final_record,
    )
    .await
    .map_err(|f| f.text)
}

/// Test seam running compaction placement directly to inspect the stored system prompt and summary.
#[cfg(feature = "test-tools")]
pub async fn test_compact_place(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn_id: Uuid,
) -> Result<Option<String>, StoreError> {
    let turn = Turn {
        agent: agent.clone(),
        conversation,
        id: turn_id,
        message: String::new(),
        reset_for: None,
        content: String::new(),
        routine: false,
        mode: Mode::App,
    };
    Ok(
        compact::place(tx, &turn, false, briefing::Options::default())
            .await?
            .map(|(system, _, _)| system),
    )
}

/// Test seam rendering a goal session prompt through `goals::session` for `agent`.
#[cfg(feature = "test-tools")]
pub async fn test_app_system_prompt(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<String, StoreError> {
    let row = required_agent(tx, agent).await?;
    Ok(system_with(tx, agent, &row, briefing::Options::default())
        .await?
        .0)
}

#[cfg(feature = "test-tools")]
pub async fn test_keep_prompt(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn_id: Uuid,
) -> Result<(), StoreError> {
    let turn = Turn::test_new(
        agent.clone(),
        conversation,
        turn_id,
        String::new(),
        String::new(),
        false,
    );
    keep_prompt_with(tx, &turn, briefing::Options::default()).await
}

#[cfg(feature = "test-tools")]
pub async fn test_refresh_prompt_if_stale(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn_id: Uuid,
    stored: &str,
) -> Result<Option<String>, StoreError> {
    let turn = Turn::test_new(
        agent.clone(),
        conversation,
        turn_id,
        String::new(),
        String::new(),
        false,
    );
    Ok(
        refresh_prompt_if_stale_with(tx, &turn, stored, briefing::Options::default())
            .await?
            .map(|(prompt, _)| prompt),
    )
}

/// Test seam for a goal session's prompt rendered again, or `None` while `stored` is fresh.
#[cfg(feature = "test-tools")]
pub async fn test_refresh_goal_prompt_if_stale(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    turn_id: Uuid,
    stored: &str,
) -> Result<Option<String>, StoreError> {
    let turn = Turn::test_new(
        agent.clone(),
        conversation,
        turn_id,
        String::new(),
        String::new(),
        false,
    );
    let rendered = crate::goals::session::refresh_prompt_if_stale(tx, &turn, stored).await?;
    Ok(rendered.map(|(prompt, _)| prompt))
}

#[cfg(feature = "test-tools")]
pub async fn test_goal_system_prompt(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<String, StoreError> {
    let row = self::agent(tx, agent)
        .await?
        .expect("agent exists for goal render");
    let (system, _) = crate::goals::session::system_prompt(tx, agent, &row).await?;
    Ok(system)
}

#[cfg(feature = "test-tools")]
pub use frames::Frame as TestFrame;

#[cfg(feature = "test-tools")]
pub struct TestServices(pub(crate) std::sync::Arc<crate::services::Services>);

#[cfg(feature = "test-tools")]
impl Clone for TestServices {
    fn clone(&self) -> Self {
        Self(std::sync::Arc::clone(&self.0))
    }
}

#[cfg(feature = "test-tools")]
impl TestServices {
    pub fn new(
        store: Store,
        home: PathBuf,
        presend: std::sync::Arc<dyn presend::Boundary>,
    ) -> Self {
        Self::with_world_state(
            store,
            home,
            presend,
            std::sync::Arc::new(crate::application::context::Disabled),
        )
    }

    pub fn with_world_state(
        store: Store,
        home: PathBuf,
        presend: std::sync::Arc<dyn presend::Boundary>,
        world_state: std::sync::Arc<dyn crate::application::context::Provider>,
    ) -> Self {
        let magpie = model::Magpie::new("http://127.0.0.1:9", "synthetic-key").unwrap();
        Self(std::sync::Arc::new(crate::services::Services {
            app_tools: crate::services::AppTools::All,
            background: background::Background::default(),
            briefing: briefing::Options::default(),
            embed: magpie.embedding(),
            forge: None,
            home,
            learned_findings: false,
            mcp_oauth: None,
            model: magpie,
            presend,
            inner_life: tokio::sync::Notify::new(),
            refine: tokio::sync::Notify::new(),
            running: running::Running::default(),
            secrets: None,
            shells: shells::Shells::default(),
            steers: steer::Steers::default(),
            store,
            summary_claims: crate::memory::refine::summary::Claims::default(),
            tool_limit: std::time::Duration::from_secs(5),
            world_state,
        }))
    }
}

/// Whether the owner sent a message from an owner device targeting `goal` at or after `since` that belongs to or was
/// delivered to `turn`.
pub(crate) async fn owner_spoke_for_goal_turn(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal: Uuid,
    conversation: Uuid,
    turn: Uuid,
    since: std::time::SystemTime,
) -> Result<bool, StoreError> {
    const SQL: &str = "SELECT EXISTS (
            SELECT 1 FROM talk.messages m
            WHERE m.agent_id = $1
              AND m.role = 'user'
              AND m.speaker = 'owner'
              AND m.native -> 'owner_device' = 'true'::jsonb
              AND m.ts >= $5
              AND (m.turn_id = $4::uuid OR m.native ->> 'told' = $4::text)
              AND (m.conversation_id = $3::text OR m.native #>> '{ref,id}' = $2::text)
        )";
    Ok(tx
        .query_one(
            SQL,
            &[
                &agent.as_str(),
                &goal.to_string(),
                &conversation.to_string(),
                &turn,
                &since,
            ],
        )
        .await?
        .get(0))
}

#[cfg(feature = "test-tools")]
pub fn test_engine(program: PathBuf, home: PathBuf) -> run::Engine {
    run::Engine {
        engines: crate::wire::engines::Engines::new(4),
        program,
        home,
    }
}

#[cfg(feature = "test-tools")]
pub async fn test_run_turn(
    services: &TestServices,
    engine: &run::Engine,
    turn: Turn,
    frames: UnboundedSender<Frame>,
    stop: impl std::future::Future<Output = ()>,
) {
    run::run(&services.0, engine, turn, frames, stop, || {}).await;
}

/// Sends `words` about the item `item` into `turn` while it runs, as the person's message to the open conversation does.
/// The message counts as stopped once the returned sender is gone.
#[cfg(feature = "test-tools")]
#[must_use]
pub fn test_steer(
    services: &TestServices,
    turn: &Turn,
    words: &str,
    item: impl Into<Option<Uuid>>,
) -> tokio::sync::broadcast::Sender<AgentId> {
    let (stopping, stopped) = tokio::sync::broadcast::channel(1);
    let stops = steer::Stops {
        agent: stopped,
        conversation: tokio::sync::broadcast::channel(1).1,
    };
    let target = Target {
        conversation: Some(turn.conversation),
        item: item.into(),
        direct_goal: None,
        clarification: false,
    };
    let steer = steer::Steer::new(
        turn.agent.clone(),
        target,
        Uuid::new_v4(),
        Input::from_words(input::Client::Web, words),
        tokio::sync::mpsc::unbounded_channel().0,
        stops,
    );
    services.0.steers.push(turn.conversation, steer);
    stopping
}

/// Withdraws the stored tool result `uid`, as a turn does when memory changed while the tool read.
#[cfg(feature = "test-tools")]
pub async fn test_scrub_tool_result(store: &Store, turn: &Turn, uid: &str) -> Result<(), String> {
    run::scrub_racy_tool_result(store, turn, uid, "", "", false)
        .await
        .map_err(|failure| format!("{failure:?}"))
}

/// Prepares `turn` as its start does.
#[cfg(feature = "test-tools")]
pub async fn test_setup(services: &TestServices, turn: &Turn) -> Result<(), StoreError> {
    run::test_setup(&services.0, turn).await
}

/// Marks the goal of `turn` as out of rounds and tells the app, as the end of such a turn does.
#[cfg(feature = "test-tools")]
pub async fn test_rounds_spent(store: &Store, turn: &Turn) -> Result<(), StoreError> {
    store
        .scoped(&turn.agent, async |tx| {
            crate::goals::session::rounds_spent(tx, turn).await?;
            crate::events::append(tx, &turn.agent).await
        })
        .await
}

#[cfg(feature = "test-tools")]
pub async fn test_begin(tx: &Transaction<'_>, turn: &Turn) -> Result<bool, StoreError> {
    begin(tx, turn).await
}

#[cfg(feature = "test-tools")]
pub async fn test_history_json(
    services: &TestServices,
    agent: &AgentId,
) -> Result<Option<Value>, StoreError> {
    Ok(
        history::history_windowed(&services.0, agent, history::Window::default())
            .await?
            .map(|h| serde_json::to_value(h).expect("history serializes")),
    )
}
