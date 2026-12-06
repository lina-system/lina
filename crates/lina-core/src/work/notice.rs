//! A notice: one line an agent tells the person, never a to-do and never a card. The agent's own word holds its
//! sentence; a core event holds its data, and its sentence is owed until one request in the agent's voice is made for
//! it. A notice never touches a goal.

use serde_json::Value;
use uuid::Uuid;

use super::{Kind, NoticeId, event, lock};
use crate::store::{AgentId, StoreError, Transaction};

const ADD: &str = "INSERT INTO work.notices (notice_id, agent, kind, data, sentence, item_id)
    VALUES ($1, $2, $3, $4, $5, $6)";

/// Claims every owed notice of agent `$1` as asked once (`sentence` ''), with what its request needs. A notice about a
/// goal whose conversation has a turn queued or running stays owed: the session's own model requests come first. The
/// language reference is the goal's title, else the person's newest words in the agent's app conversation.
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

/// The language reference of a notice: the goal's title, else the person's newest words. It has to run in that agent's
/// transaction. A shared one sees neither the goal nor the words.
const REFERENCE_OF: &str = "SELECT coalesce(
    (SELECT g.title FROM work.goals g WHERE g.goal_id = $1),
    (SELECT left(m.content, 300) FROM memory.messages m
         JOIN memory.conversations c ON m.conversation_id = c.conversation_id::text
     WHERE c.agent_id = $2 AND c.kind = 'app' AND m.role = 'user' AND m.speaker = 'owner'
     ORDER BY m.message_id DESC LIMIT 1),
    '')";

const READ: &str =
    "UPDATE work.notices SET read_at = now() WHERE notice_id = $1 AND read_at IS NULL";

/// `at` is when the notice was written. A notice with the same `at` was not written after, so it is included. The
/// target is aliased so the subquery is not that table.
const READ_THROUGH: &str = "UPDATE work.notices AS notice SET read_at = now()
    WHERE notice.read_at IS NULL
      AND notice.at <= (SELECT cursor.at FROM work.notices AS cursor WHERE cursor.notice_id = $1)";

const KNOWN: &str = "SELECT FROM work.notices WHERE notice_id = $1";

/// What a notice tells: the agent's own sentence, or the data of a core event, whose sentence comes later.
#[derive(Clone, Copy, Debug)]
pub enum Notice<'a> {
    Word(&'a str),
    /// The data of a secrets write in a goal's session, as the goal's decision holds it.
    SecretWrite(&'a Value),
    /// `{machine, tools: [{tool, kind, exit_code, since}]}`: the tools that were working and stopped on a machine.
    ToolFailing(&'a Value),
    /// `{channel, machine, code}`: a pass of a channel source on a machine that could not read.
    ChannelFailing(&'a Value),
    /// `{channel, since}`: a channel with no good pass for a day, `since` the epoch second its silence began.
    ChannelSilent(&'a Value),
}

impl<'a> Notice<'a> {
    /// The row's `kind`, `data` and `sentence`.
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

/// The reference a notice's sentence is written in. `item` is the goal the notice is about, or none. Empty when the
/// person has said nothing and the notice names no goal. Call it in the notice's agent's transaction.
pub(crate) async fn notice_reference(
    transaction: &Transaction<'_>,
    item: Option<Uuid>,
    agent: &AgentId,
) -> Result<String, StoreError> {
    Ok(transaction
        .query_one(REFERENCE_OF, &[&item, &agent.as_str()])
        .await?
        .get(0))
}

/// What a notice's sentence is written in the language of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reference {
    /// The title of the goal the notice is about.
    Title(String),
    /// The person's newest words to the agent; empty when they have said none.
    Words(String),
}

/// An owed notice of a core event, claimed for its one request.
#[derive(Clone, Debug)]
pub struct NoticeOwed {
    pub notice: NoticeId,
    pub agent: AgentId,
    /// `secret_write`, `tool_failing`, `channel_failing` or `channel_silent`.
    pub kind: String,
    pub data: Value,
    pub reference: Reference,
}

/// What marking a notice read did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeRead {
    Marked,
    /// It was read already; nothing changed.
    Already,
    /// No notice has the id.
    Unknown,
}

/// Writes one notice of `agent`, about `item` when it names one.
pub async fn notice_add(
    transaction: &Transaction<'_>,
    agent: &AgentId,
    notice: Notice<'_>,
    item: Option<Uuid>,
) -> Result<NoticeId, StoreError> {
    let (kind, data, sentence) = notice.row();
    lock(transaction).await?;
    let id = NoticeId(Uuid::new_v4());
    transaction
        .execute(
            ADD,
            &[&id.0, &agent.as_str(), &kind, &data, &sentence, &item],
        )
        .await?;
    event(transaction, Kind::Notice, id.0).await?;
    Ok(id)
}

/// Claims the owed notices of `agent`, each asked once from here on. It appends no event: the read shows '' and NULL
/// alike. It runs in the agent's own transaction, the only one that sees its turns and its messages.
pub async fn notices_owed(
    transaction: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Vec<NoticeOwed>, StoreError> {
    lock(transaction).await?;
    let rows = transaction.query(OWED, &[&agent.as_str()]).await?;
    Ok(rows
        .iter()
        .map(|row| NoticeOwed {
            notice: NoticeId(row.get(0)),
            agent: agent.clone(),
            kind: row.get(1),
            data: row.get(2),
            reference: match row.get::<_, Option<String>>(3) {
                Some(title) => Reference::Title(title),
                None => Reference::Words(row.get::<_, Option<String>>(4).unwrap_or_default()),
            },
        })
        .collect())
}

/// Writes the sentence of a claimed notice; false when it is not one asked with none kept.
pub async fn notice_say(
    transaction: &Transaction<'_>,
    notice: NoticeId,
    sentence: &str,
) -> Result<bool, StoreError> {
    lock(transaction).await?;
    if transaction.execute(SAY, &[&notice.0, &sentence]).await? == 0 {
        return Ok(false);
    }
    event(transaction, Kind::Notice, notice.0).await?;
    Ok(true)
}

/// The person marks a notice read; a second mark changes nothing.
pub async fn notice_read(
    transaction: &Transaction<'_>,
    notice: NoticeId,
) -> Result<NoticeRead, StoreError> {
    lock(transaction).await?;
    if transaction.execute(READ, &[&notice.0]).await? == 0 {
        let known = transaction.query_opt(KNOWN, &[&notice.0]).await?.is_some();
        return Ok(if known {
            NoticeRead::Already
        } else {
            NoticeRead::Unknown
        });
    }
    event(transaction, Kind::Notice, notice.0).await?;
    Ok(NoticeRead::Marked)
}

/// The person marks read every unread notice written at or before this one. A second call, or one that finds none
/// unread, changes nothing and appends no event. One call appends one event, whose id is this notice, however many
/// rows it marks.
pub async fn notices_read_through(
    transaction: &Transaction<'_>,
    notice: NoticeId,
) -> Result<NoticeRead, StoreError> {
    lock(transaction).await?;
    if transaction.execute(READ_THROUGH, &[&notice.0]).await? == 0 {
        let known = transaction.query_opt(KNOWN, &[&notice.0]).await?.is_some();
        return Ok(if known {
            NoticeRead::Already
        } else {
            NoticeRead::Unknown
        });
    }
    event(transaction, Kind::Notice, notice.0).await?;
    Ok(NoticeRead::Marked)
}
