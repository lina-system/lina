//! Notices: one-line agent notifications to the person (never a to-do or card, never touching a goal).

use serde_json::Value;
use uuid::Uuid;

use super::{Kind, NoticeId, event, exec, exists, lock, lock_exec_event, query_col, query_map};
use crate::store::{AgentId, StoreError, Transaction};

const ADD: &str = "INSERT INTO work.notices (notice_id, agent, kind, data, sentence, item_id)
    VALUES ($1, $2, $3, $4, $5, $6)";
/// Claims owed notices (`sentence = ''`), skipping goals with queued/running turns so session requests run first.
const OWED: &str = "UPDATE work.notices n SET sentence = ''
    WHERE n.agent = $1 AND n.sentence IS NULL
      AND NOT EXISTS (SELECT FROM work.goals g JOIN memory.turns t ON t.conversation_id = g.conversation_id
                      WHERE g.goal_id = n.item_id AND t.state IN ('queued', 'running'))
    RETURNING n.notice_id, n.kind, n.data,
        (SELECT g.title FROM work.goals g WHERE g.goal_id = n.item_id),
        (SELECT left(m.content, 300) FROM memory.messages m
             JOIN memory.conversations c ON m.conversation_id = c.conversation_id::text
         WHERE c.agent_id = n.agent AND c.kind = 'app' AND m.role = 'user' AND m.speaker = 'owner'
         ORDER BY m.message_id DESC LIMIT 1)";
const SAY: &str = "UPDATE work.notices SET sentence = $2 WHERE notice_id = $1 AND sentence = ''";
const REFERENCE_OF: &str = "SELECT coalesce(
    (SELECT g.title FROM work.goals g WHERE g.goal_id = $1),
    (SELECT left(m.content, 300) FROM memory.messages m
         JOIN memory.conversations c ON m.conversation_id = c.conversation_id::text
     WHERE c.agent_id = $2 AND c.kind = 'app' AND m.role = 'user' AND m.speaker = 'owner'
     ORDER BY m.message_id DESC LIMIT 1), '')";
const READ: &str =
    "UPDATE work.notices SET read_at = now() WHERE notice_id = $1 AND read_at IS NULL";
/// Aliases target so subquery scans the full table, including same-`at` notices.
const READ_THROUGH: &str = "UPDATE work.notices AS notice SET read_at = now()
    WHERE notice.read_at IS NULL
      AND notice.at <= (SELECT cursor.at FROM work.notices AS cursor WHERE cursor.notice_id = $1)";
const KNOWN: &str = "SELECT FROM work.notices WHERE notice_id = $1";

#[derive(Clone, Copy, Debug)]
pub enum Notice<'a> {
    Word(&'a str),
    SecretWrite(&'a Value),
    ToolFailing(&'a Value),
    ChannelFailing(&'a Value),
    ChannelSilent(&'a Value),
}

impl<'a> Notice<'a> {
    fn row(self) -> (&'static str, Option<&'a Value>, Option<&'a str>) {
        match self {
            Notice::Word(sentence) => ("word", None, Some(sentence)),
            Notice::SecretWrite(data) => ("secret_write", Some(data), None),
            Notice::ToolFailing(data) => ("tool_failing", Some(data), None),
            Notice::ChannelFailing(data) => ("channel_failing", Some(data), None),
            Notice::ChannelSilent(data) => ("channel_silent", Some(data), None),
        }
    }
}

/// Must run in the notice's agent's transaction so RLS exposes the goal and owner messages.
pub(crate) async fn notice_reference(
    transaction: &Transaction<'_>,
    item: Option<Uuid>,
    agent: &AgentId,
) -> Result<String, StoreError> {
    query_col(transaction, REFERENCE_OF, &[&item, &agent.as_str()]).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reference {
    Title(String),
    Words(String),
}

#[derive(Clone, Debug)]
pub struct NoticeOwed {
    pub notice: NoticeId,
    pub agent: AgentId,
    pub kind: String,
    pub data: Value,
    pub reference: Reference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeRead {
    Marked,
    Already,
    Unknown,
}

pub async fn notice_add(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    notice: Notice<'_>,
    item: Option<Uuid>,
) -> Result<NoticeId, StoreError> {
    let (kind, data, sentence) = notice.row();
    lock(transaction).await?;
    let id = NoticeId(Uuid::new_v4());
    exec(
        transaction,
        ADD,
        &[&id.0, &agent.as_str(), &kind, &data, &sentence, &item],
    )
    .await?;
    event(transaction, Kind::Notice, id.0).await?;
    Ok(id)
}

/// Claims owed notices without an event (`''` and `NULL` read identically); runs in the agent's transaction.
pub async fn notices_owed(
    transaction: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Vec<NoticeOwed>, StoreError> {
    lock(transaction).await?;
    query_map(transaction, OWED, &[&agent.as_str()], |row| NoticeOwed {
        notice: NoticeId(row.get(0)),
        agent: agent.clone(),
        kind: row.get(1),
        data: row.get(2),
        reference: match row.get::<_, Option<String>>(3) {
            Some(title) => Reference::Title(title),
            None => Reference::Words(row.get::<_, Option<String>>(4).unwrap_or_default()),
        },
    })
    .await
}

pub async fn notice_say(
    transaction: &Transaction<'_>,
    notice: NoticeId,
    sentence: &str,
) -> Result<bool, StoreError> {
    lock_exec_event(
        transaction,
        SAY,
        &[&notice.0, &sentence],
        Kind::Notice,
        notice.0,
    )
    .await
}

async fn mark_read(
    tx: &Transaction<'_>,
    sql: &str,
    notice: NoticeId,
) -> Result<NoticeRead, StoreError> {
    if lock_exec_event(tx, sql, &[&notice.0], Kind::Notice, notice.0).await? {
        return Ok(NoticeRead::Marked);
    }
    Ok(if exists(tx, KNOWN, &[&notice.0]).await? {
        NoticeRead::Already
    } else {
        NoticeRead::Unknown
    })
}

pub async fn notice_read(
    transaction: &Transaction<'_>,
    notice: NoticeId,
) -> Result<NoticeRead, StoreError> {
    mark_read(transaction, READ, notice).await
}

pub async fn notices_read_through(
    transaction: &Transaction<'_>,
    notice: NoticeId,
) -> Result<NoticeRead, StoreError> {
    mark_read(transaction, READ_THROUGH, notice).await
}
