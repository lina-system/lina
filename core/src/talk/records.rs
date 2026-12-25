//! Conversation records for memory. The projections join refinement state in the caller's
//! statement so the records and the cursor come from the same snapshot.

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::goals::handoff;
use crate::store::{AgentId, StoreError, Transaction};

pub(crate) use super::said::read as read_said;
use super::said::{own_text, said, typed};
pub(crate) use super::{Turn, agent, words};
pub(crate) use crate::goals::finished_goals;

pub(crate) struct EndedHandoff {
    pub task_id: Uuid,
    pub n: i32,
    pub title: String,
    pub doer: String,
    pub brief: String,
    pub done_when: String,
    pub linked_state: String,
    pub why_line: String,
    pub task_line: String,
    pub parent_conversation: Uuid,
    pub message_id: i64,
    pub date: String,
    pub outcome_text: String,
    pub end_line: String,
}

const HANDOFF_ROW: &str = "SELECT m.message_id, coalesce(m.content, ''),
        to_char(coalesce(m.ts, m.observed_at) AT TIME ZONE $3::text, 'YYYY-MM-DD')
    FROM talk.messages AS m
    WHERE m.agent_id = $1
      AND m.conversation_id = $2
      AND m.role = 'user'
      AND m.speaker = 'gateway'
      AND m.forgotten_at IS NULL
      AND m.native ? 'digest'
      AND strpos(coalesce(m.content, ''), $4) > 0
    ORDER BY m.message_id ASC";

/// Returns the first unmarked ended handed part for `agent` that has a live goal-digest row
/// telling `agent` how it ended, citing the earliest such row.
pub(crate) async fn next_ended_handoff(
    tx: &Transaction<'_>,
    agent: &AgentId,
    timezone: &str,
    marked: impl Fn(Uuid, &str, &str, &str) -> bool,
) -> Result<Option<EndedHandoff>, StoreError> {
    for part in handoff::ended_parts(tx, agent).await? {
        if marked(
            part.task_id,
            &part.linked_state,
            &part.why_line,
            &part.task_line,
        ) {
            continue;
        }
        let conv = part.parent_conversation.to_string();
        let needle = part.end_line();
        let rows = tx
            .query(HANDOFF_ROW, &[&agent.as_str(), &conv, &timezone, &needle])
            .await?;
        for row in rows {
            let content: String = row.get(1);
            if let Some(end_line) = part.matches_row(&content) {
                let outcome_text = part.outcome_text();
                return Ok(Some(EndedHandoff {
                    task_id: part.task_id,
                    n: part.n,
                    title: part.title,
                    doer: part.doer,
                    brief: part.brief,
                    done_when: part.done_when,
                    linked_state: part.linked_state,
                    why_line: part.why_line,
                    task_line: part.task_line,
                    parent_conversation: part.parent_conversation,
                    message_id: row.get(0),
                    date: row.get(2),
                    outcome_text,
                    end_line,
                }));
            }
        }
    }
    Ok(None)
}

/// Returns the current `message_id:xmin` revision for each non-forgotten message visible to the caller's scope.
pub(crate) async fn live_revisions(
    tx: &Transaction<'_>,
    message_ids: &[i64],
) -> Result<HashMap<i64, String>, StoreError> {
    if message_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = tx
        .query(
            "SELECT message_id, message_id::text || ':' || xmin::text
             FROM talk.messages
             WHERE message_id = ANY($1) AND forgotten_at IS NULL",
            &[&message_ids],
        )
        .await?;
    Ok(rows.into_iter().map(|r| (r.get(0), r.get(1))).collect())
}

/// Which of `message_ids` are still there, held so that none is forgotten before this transaction ends.
pub(crate) async fn lock_live(
    tx: &Transaction<'_>,
    message_ids: &[i64],
) -> Result<HashSet<i64>, StoreError> {
    if message_ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows = tx
        .query(
            "SELECT message_id FROM talk.messages
             WHERE message_id = ANY($1) AND forgotten_at IS NULL
             ORDER BY message_id FOR SHARE",
            &[&message_ids],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Completed app-conversation message candidate for background inner appraisal (`lina#568`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AppraisalCandidate {
    pub message_id: i64,
    pub uid: String,
    pub revision: String,
    pub conversation_id: Uuid,
    pub turn_id: Uuid,
    pub turn_state: String,
    pub speaker: String,
    pub content: String,
    pub occurred_at: std::time::SystemTime,
    pub native: serde_json::Value,
    pub has_protected_sibling: bool,
}

/// One recent non-forgotten message labelled with its speaker for appraisal context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LabelledMessage {
    pub message_id: i64,
    pub revision: String,
    pub turn_id: Uuid,
    pub speaker: String,
    pub content: String,
}

/// Reads completed owner messages in `app` conversations after `after_message_id`, scoped to the
/// calling agent and holder. Goal conversations, forgotten rows, and non-owner turns are excluded.
pub(crate) async fn eligible_owner_messages_after(
    tx: &Transaction<'_>,
    after_message_id: i64,
    limit: i64,
) -> Result<Vec<AppraisalCandidate>, StoreError> {
    let rows = tx
        .query(
            concat!(
                "SELECT m.message_id, m.uid, m.message_id::text || ':' || m.xmin::text,
                    t.conversation_id, t.turn_id, t.state, m.speaker, ",
                own_text!(),
                ",
                    coalesce(m.ts, m.observed_at), coalesce(m.native, '{}'::jsonb),
                    EXISTS (
                        SELECT 1 FROM talk.messages AS s
                        WHERE s.turn_id = m.turn_id
                          AND s.speaker = 'owner'
                          AND (s.native ?| array['ref', 'answers', 'kind', 'digest', 'card',
                                                 'routine', 'judgement', 'judgment', 'clean_turn',
                                                 'urgent', 'money', 'irreversible'])
                    )
             FROM talk.messages AS m
             JOIN talk.turns AS t ON t.turn_id = m.turn_id
             JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
             WHERE m.message_id > $1
               AND m.agent_id = public.lina_current_agent()
               AND m.holder = public.lina_current_person()
               AND c.holder = public.lina_current_person()
               AND c.kind = 'app'
               AND m.role = 'user'
               AND m.speaker = 'owner'
               AND m.forgotten_at IS NULL
               AND t.state IN ('queued', 'running', 'complete')
             ORDER BY m.message_id ASC
             LIMIT $2"
            ),
            &[&after_message_id, &limit],
        )
        .await?;
    Ok(rows.into_iter().map(row_to_appraisal_candidate).collect())
}

/// Reads owner messages in `app` conversations matching `message_ids`, scoped to the calling
/// agent and holder, so edited revisions behind the durable cursor can be rescanned.
pub(crate) async fn owner_messages_by_ids(
    tx: &Transaction<'_>,
    message_ids: &[i64],
) -> Result<Vec<AppraisalCandidate>, StoreError> {
    let rows = tx
        .query(
            concat!(
                "SELECT m.message_id, m.uid, m.message_id::text || ':' || m.xmin::text,
                    t.conversation_id, t.turn_id, t.state, m.speaker, ",
                own_text!(),
                ",
                    coalesce(m.ts, m.observed_at), coalesce(m.native, '{}'::jsonb),
                    EXISTS (
                        SELECT 1 FROM talk.messages AS s
                        WHERE s.turn_id = m.turn_id
                          AND s.speaker = 'owner'
                          AND (s.native ?| array['ref', 'answers', 'kind', 'digest', 'card',
                                                 'routine', 'judgement', 'judgment', 'clean_turn',
                                                 'urgent', 'money', 'irreversible'])
                    )
             FROM talk.messages AS m
             JOIN talk.turns AS t ON t.turn_id = m.turn_id
             JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
             WHERE m.message_id = ANY($1)
               AND m.agent_id = public.lina_current_agent()
               AND m.holder = public.lina_current_person()
               AND c.holder = public.lina_current_person()
               AND c.kind = 'app'
               AND m.role = 'user'
               AND m.speaker = 'owner'
               AND m.forgotten_at IS NULL
               AND t.state IN ('queued', 'running', 'complete')
             ORDER BY m.message_id ASC"
            ),
            &[&message_ids],
        )
        .await?;
    Ok(rows.into_iter().map(row_to_appraisal_candidate).collect())
}

/// Reads one live, completed `app` conversation message matching `expected_revision` under the
/// calling agent and holder scope.
pub(crate) async fn live_message_for_appraisal(
    tx: &Transaction<'_>,
    message_id: i64,
    expected_revision: &str,
) -> Result<Option<AppraisalCandidate>, StoreError> {
    let row = tx
        .query_opt(
            concat!(
                "SELECT m.message_id, m.uid, m.message_id::text || ':' || m.xmin::text,
                    t.conversation_id, t.turn_id, t.state, m.speaker, ",
                own_text!(),
                ",
                    coalesce(m.ts, m.observed_at), coalesce(m.native, '{}'::jsonb),
                    EXISTS (
                        SELECT 1 FROM talk.messages AS s
                        WHERE s.turn_id = m.turn_id
                          AND s.speaker = 'owner'
                          AND (s.native ?| array['ref', 'answers', 'kind', 'digest', 'card',
                                                 'routine', 'judgement', 'judgment', 'clean_turn',
                                                 'urgent', 'money', 'irreversible'])
                    )
             FROM talk.messages AS m
             JOIN talk.turns AS t ON t.turn_id = m.turn_id
             JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
             WHERE m.message_id = $1
               AND m.agent_id = public.lina_current_agent()
               AND m.holder = public.lina_current_person()
               AND c.holder = public.lina_current_person()
               AND c.kind = 'app'
               AND m.forgotten_at IS NULL
               AND t.state = 'complete'
               AND (m.message_id::text || ':' || m.xmin::text) = btrim($2)"
            ),
            &[&message_id, &expected_revision],
        )
        .await?;
    Ok(row.map(row_to_appraisal_candidate))
}

/// The agent's own stored messages of `turn_id`, oldest first.
pub(crate) async fn replies_of(
    tx: &Transaction<'_>,
    turn_id: Uuid,
) -> Result<Vec<LabelledMessage>, StoreError> {
    let rows = tx
        .query(
            "SELECT message_id, message_id::text || ':' || xmin::text, turn_id, content
             FROM talk.messages
             WHERE turn_id = $1 AND role = 'assistant' AND forgotten_at IS NULL
               AND agent_id = public.lina_current_agent() AND holder = public.lina_current_person()
               AND btrim(coalesce(content, '')) <> ''
             ORDER BY message_id",
            &[&turn_id],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| LabelledMessage {
            message_id: row.get(0),
            revision: row.get(1),
            turn_id: row.get(2),
            speaker: "agent".to_owned(),
            content: row.get(3),
        })
        .collect())
}

/// The person's latest message to the calling agent in conversation, before `before` when it is given.
pub(crate) async fn last_owner_message(
    tx: &Transaction<'_>,
    before: Option<i64>,
) -> Result<Option<(i64, DateTime<Utc>)>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT m.message_id, coalesce(m.ts, m.observed_at)
             FROM talk.messages AS m
             JOIN talk.turns AS t ON t.turn_id = m.turn_id
             JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
             WHERE c.kind = 'app' AND m.role = 'user' AND m.speaker = 'owner'
               AND m.agent_id = public.lina_current_agent() AND m.holder = public.lina_current_person()
               AND NOT talk.routine_turn(t.turn_id)
               AND m.message_id < coalesce($1, 9223372036854775807)
             ORDER BY m.message_id DESC LIMIT 1",
            &[&before],
        )
        .await?;
    Ok(row.map(|row| (row.get(0), row.get::<_, std::time::SystemTime>(1).into())))
}

/// The last message the calling agent holds from before `since`, or 0.
pub(crate) async fn last_message_before(
    tx: &Transaction<'_>,
    since: DateTime<Utc>,
) -> Result<i64, StoreError> {
    let since: std::time::SystemTime = since.into();
    let row = tx
        .query_opt(
            "SELECT message_id FROM talk.messages
             WHERE agent_id = public.lina_current_agent() AND holder = public.lina_current_person()
               AND coalesce(ts, observed_at) < $1
             ORDER BY message_id DESC LIMIT 1",
            &[&since],
        )
        .await?;
    Ok(row.map_or(0, |row| row.get(0)))
}

/// When the agent first wrote of its own accord after the person's message `last_from_person`, outside work. The turn
/// says so itself, by the `chance` mark on its opening message; a report or a routine carries none. A turn that began
/// before the person wrote is no first message after it.
pub(crate) async fn first_message_after(
    tx: &Transaction<'_>,
    last_from_person: i64,
) -> Result<Option<DateTime<Utc>>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT coalesce(m.ts, m.observed_at)
             FROM talk.messages AS m
             JOIN talk.turns AS t ON t.turn_id = m.turn_id
             JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
             WHERE c.kind = 'app' AND t.state = 'complete' AND NOT talk.routine_turn(t.turn_id)
               AND m.role = 'assistant' AND btrim(coalesce(m.content, '')) <> '' AND m.forgotten_at IS NULL
               AND m.agent_id = public.lina_current_agent() AND m.holder = public.lina_current_person()
               AND m.message_id > $1
               AND EXISTS (
                   SELECT FROM talk.messages AS o
                   WHERE o.turn_id = m.turn_id AND o.role = 'user' AND o.speaker = 'gateway' AND o.message_id > $1
                     AND o.native ? 'chance')
             ORDER BY m.message_id LIMIT 1",
            &[&last_from_person],
        )
        .await?;
    Ok(row.map(|row| row.get::<_, std::time::SystemTime>(0).into()))
}

/// The agent's question that ends its conversation with the person and has no answer yet. The question comes from a
/// finished turn that may be appraised. A chance to speak that the agent let pass does not end it. Any later message of
/// the person answers it, whatever its own turn is.
pub(crate) async fn open_question(
    tx: &Transaction<'_>,
) -> Result<Option<(i64, String, DateTime<Utc>)>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT message_id, revision, at, role, content FROM (
                 SELECT m.message_id, m.message_id::text || ':' || m.xmin::text AS revision,
                        coalesce(m.ts, m.observed_at) AS at, m.role, btrim(coalesce(m.content, '')) AS content
                 FROM talk.messages AS m
                 JOIN talk.turns AS t ON t.turn_id = m.turn_id
                 JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
                 WHERE c.kind = 'app' AND t.state = 'complete' AND m.forgotten_at IS NULL
                   AND m.role IN ('user', 'assistant') AND NOT talk.routine_turn(t.turn_id)
                   AND NOT (m.speaker = 'gateway' AND coalesce(m.native, '{}'::jsonb) ? 'chance')
                   AND m.agent_id = public.lina_current_agent() AND m.holder = public.lina_current_person()
                   AND NOT EXISTS (
                       SELECT FROM talk.messages AS s
                       WHERE s.turn_id = m.turn_id AND s.speaker = 'owner'
                         AND coalesce(s.native, '{}'::jsonb) ?| array['ref', 'answers', 'kind', 'digest', 'card',
                             'routine', 'judgement', 'judgment', 'clean_turn', 'urgent', 'money', 'irreversible'])
                 ORDER BY m.message_id DESC LIMIT 1) AS last
             WHERE role = 'assistant' AND (content LIKE '%?' OR content LIKE '%？')",
            &[],
        )
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let question: i64 = row.get(0);
    if last_owner_message(tx, None)
        .await?
        .is_some_and(|(message, _)| message > question)
    {
        return Ok(None);
    }
    let asked_at = row.get::<_, std::time::SystemTime>(2).into();
    Ok(Some((question, row.get(1), asked_at)))
}

fn row_to_appraisal_candidate(row: Row) -> AppraisalCandidate {
    AppraisalCandidate {
        message_id: row.get(0),
        uid: row.get(1),
        revision: row.get(2),
        conversation_id: row.get(3),
        turn_id: row.get(4),
        turn_state: row.get(5),
        speaker: row.get(6),
        content: row.get(7),
        occurred_at: row.get(8),
        native: row.get(9),
        has_protected_sibling: row.get(10),
    }
}

/// Reads up to `limit` recent non-forgotten user/assistant messages from an `app` conversation,
/// ordered oldest-first and labelled with who wrote each line. Excludes protected/card/digest/
/// routine-marked turns so protected work cannot leak into appraisal context.
pub(crate) async fn recent_labelled_messages(
    tx: &Transaction<'_>,
    conversation_id: Uuid,
    up_to_message_id: i64,
    limit: i64,
) -> Result<Vec<LabelledMessage>, StoreError> {
    let rows = tx
        .query(
            concat!(
                "SELECT message_id, revision, turn_id, speaker, content
             FROM (
                 SELECT m.message_id,
                        m.message_id::text || ':' || m.xmin::text AS revision,
                        m.turn_id,
                        CASE WHEN m.role = 'assistant' THEN 'agent' ELSE m.speaker END AS speaker,
                        CASE WHEN m.role = 'assistant' THEN coalesce(m.content, '') ELSE ",
                own_text!(),
                " END AS content
                 FROM talk.messages AS m
                 JOIN talk.turns AS t ON t.turn_id = m.turn_id
                 JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
                 WHERE t.conversation_id = $1
                   AND c.kind = 'app'
                   AND c.holder = public.lina_current_person()
                   AND m.agent_id = public.lina_current_agent()
                   AND m.holder = public.lina_current_person()
                   AND (
                       (m.role = 'user' AND m.speaker = 'owner')
                       OR (m.role = 'assistant')
                   )
                   AND NOT (coalesce(m.native, '{}'::jsonb) ?| array[
                       'ref', 'answers', 'kind', 'digest', 'card', 'routine',
                       'judgement', 'judgment', 'clean_turn', 'urgent', 'money', 'irreversible'
                   ])
                   AND NOT EXISTS (
                       SELECT 1 FROM talk.messages AS s
                       WHERE s.turn_id = m.turn_id
                         AND s.speaker = 'owner'
                         AND (coalesce(s.native, '{}'::jsonb) ?| array[
                             'ref', 'answers', 'kind', 'digest', 'card', 'routine',
                             'judgement', 'judgment', 'clean_turn', 'urgent', 'money', 'irreversible'
                         ])
                   )
                   AND m.message_id <= $2
                   AND m.forgotten_at IS NULL
                   AND coalesce(m.content, '') <> ''
                 ORDER BY m.message_id DESC
                 LIMIT $3
             ) AS recent
             ORDER BY recent.message_id ASC"
            ),
            &[&conversation_id, &up_to_message_id, &limit],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| LabelledMessage {
            message_id: row.get(0),
            revision: row.get(1),
            turn_id: row.get(2),
            speaker: row.get(3),
            content: row.get(4),
        })
        .collect())
}

/// Locks `message_ids` in ascending order with `FOR SHARE` under the calling agent and holder,
/// returning `message_id -> Some(revision)` for live rows and `None` for forgotten rows.
/// Rows missing from the map were deleted or moved out of scope.
pub(crate) async fn lock_context_messages(
    tx: &Transaction<'_>,
    message_ids: &[i64],
) -> Result<std::collections::BTreeMap<i64, Option<String>>, StoreError> {
    if message_ids.is_empty() {
        return Ok(std::collections::BTreeMap::new());
    }
    let rows = tx
        .query(
            "SELECT m.message_id,
                    CASE
                        WHEN m.forgotten_at IS NULL
                            THEN m.message_id::text || ':' || m.xmin::text
                        ELSE NULL
                    END
             FROM talk.messages AS m
             WHERE m.message_id = ANY($1)
               AND m.agent_id = public.lina_current_agent()
               AND m.holder = public.lina_current_person()
             ORDER BY m.message_id ASC
             FOR SHARE",
            &[&message_ids],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.get::<_, i64>(0), row.get::<_, Option<String>>(1)))
        .collect())
}

pub(crate) struct AskMessage {
    pub message_id: i64,
    pub uid: String,
    pub revision: String,
    pub date: String,
    pub grade: String,
    pub content: String,
    pub origin: String,
}

/// Reads non-forgotten, non-tool messages matching `uids` under the same agent and holder scope as `memory.search`.
pub(crate) async fn ask_messages(
    tx: &Transaction<'_>,
    uids: &[&str],
) -> Result<Vec<AskMessage>, StoreError> {
    if uids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = tx
        .query(
            "SELECT m.message_id, m.uid, m.message_id::text || ':' || m.xmin::text,
                    to_char(coalesce(m.ts, m.observed_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    coalesce(m.grade, 'external'),
                    m.content,
                    concat(coalesce(m.author, m.speaker_ref, m.speaker),
                           CASE WHEN m.source = 'messages' THEN ' in ' || m.conversation_id END)
             FROM talk.messages AS m
             WHERE m.uid = ANY($1)
                 AND m.role IS DISTINCT FROM 'tool'
                 AND m.forgotten_at IS NULL
                 AND (m.agent_id = public.lina_current_agent() OR m.scope = 'agents')
                 AND m.holder = ANY (public.lina_current_holders())",
            &[&uids],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| AskMessage {
            message_id: r.get(0),
            uid: r.get(1),
            revision: r.get(2),
            date: r.get(3),
            grade: r.get(4),
            content: r.get(5),
            origin: r.get(6),
        })
        .collect())
}

pub(crate) struct SummaryOriginal {
    pub uid: String,
    pub role: Option<String>,
    pub date: String,
    pub grade: String,
    pub content: String,
    pub origin: String,
    pub image_count: usize,
    pub calls: String,
}

const SUMMARY_ORIGINAL: &str = "SELECT m.uid,
        m.role,
        to_char(coalesce(m.ts, m.observed_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        coalesce(m.grade, 'external'),
        coalesce(m.content, ''),
        concat(coalesce(m.author, m.speaker_ref, m.speaker),
               CASE WHEN m.source = 'messages' THEN ' in ' || m.conversation_id END),
        coalesce((
            SELECT count(*)::int
            FROM jsonb_array_elements(
                CASE WHEN jsonb_typeof(m.native -> 'parts') = 'array'
                     THEN m.native -> 'parts' ELSE '[]'::jsonb END
            ) AS p(part)
            WHERE p.part ->> 'type' = 'image_url'
        ), 0),
        {calls}
    FROM talk.messages AS m
    WHERE m.message_id = $1 AND m.forgotten_at IS NULL";

/// The rows [`summary_original_by_id`] can read for the summary input `i`.
pub(crate) const LIVE_ORIGINAL: &str = "SELECT FROM talk.messages AS m
    WHERE m.message_id = i.source_id::bigint AND m.forgotten_at IS NULL";

/// Reads one live original message referenced by `memory.summary_inputs` under the caller's RLS scope.
pub(crate) async fn summary_original_by_id(
    tx: &Transaction<'_>,
    message_id: i64,
) -> Result<Option<SummaryOriginal>, StoreError> {
    let sql = SUMMARY_ORIGINAL.replace("{calls}", CALLS);
    let Some(row) = tx.query_opt(&sql, &[&message_id]).await? else {
        return Ok(None);
    };
    let images: i32 = row.get(6);
    Ok(Some(SummaryOriginal {
        uid: row.get(0),
        role: row.get(1),
        date: row.get(2),
        grade: row.get(3),
        content: row.get(4),
        origin: row.get(5),
        image_count: usize::try_from(images).unwrap_or(0),
        calls: row.get(7),
    }))
}

/// Takes no lock, so a list may leave these out without holding up a forget.
pub(crate) async fn forgotten_messages(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Vec<i64>, StoreError> {
    let sql =
        "SELECT message_id FROM talk.messages WHERE agent_id = $1 AND forgotten_at IS NOT NULL";
    let rows = tx.query(sql, &[&agent.as_str()]).await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Locks the messages `uids` in ascending id order, the order of [`lock_context_messages`]. `FOR UPDATE`, because
/// [`forget`] rewrites the row and would otherwise upgrade a shared lock. Gives the first one of another agent instead and
/// locks none, because [`forget`] would refuse it. [`forget`] answers for a missing one, and for a locked one of another
/// holder.
pub(crate) async fn lock_to_forget(
    tx: &Transaction<'_>,
    uids: &[&str],
) -> Result<Option<String>, StoreError> {
    if uids.is_empty() {
        return Ok(None);
    }
    Ok(tx
        .query_one("SELECT talk.lock_named_messages($1)", &[&uids])
        .await?
        .get(0))
}

pub(crate) async fn forget(
    tx: &Transaction<'_>,
    uid: &str,
    (order, person): (Option<i64>, &str),
) -> Result<Row, StoreError> {
    Ok(tx
        .query_one(
            "SELECT outcome, affected_pages FROM talk.forget_message($1, $2, $3)",
            &[&uid, &order, &person],
        )
        .await?)
}

/// Empties the calls that made or changed a rule that the caller forgets next in `tx`.
pub(crate) async fn forget_rule_calls(tx: &Transaction<'_>, rule: Uuid) -> Result<(), StoreError> {
    tx.execute("SELECT talk.forget_rule_calls($1)", &[&rule])
        .await?;
    Ok(())
}

const OUTSIDE: &str = "SELECT part ->> 'text'
    FROM talk.messages AS m,
        LATERAL jsonb_array_elements(
            coalesce(m.native -> 'forwarded', '[]'::jsonb)
            || coalesce(m.native -> 'pasted', '[]'::jsonb)
        ) AS part
    WHERE m.turn_id = $1 AND m.role = 'user' AND m.speaker = 'outside'
        AND m.forgotten_at IS NULL
        AND part ->> 'text' IS NOT NULL";
// Whole, because a bare answer belongs to the question that closes the reply. No model reads it.
const PREV_REPLY: &str = "SELECT a.content
    FROM talk.messages AS a
    JOIN talk.turns AS at ON at.turn_id = a.turn_id
    JOIN talk.messages AS s ON s.message_id = $1
    JOIN talk.turns AS st ON st.turn_id = s.turn_id
    WHERE at.conversation_id = st.conversation_id
        AND a.role = 'assistant' AND a.forgotten_at IS NULL
        AND coalesce(a.content, '') <> ''
        AND (at.seq, a.message_id) < (st.seq, s.message_id)
    ORDER BY at.seq DESC, a.message_id DESC LIMIT 1";

pub(crate) async fn outside_texts(
    tx: &Transaction<'_>,
    turn: uuid::Uuid,
) -> Result<Vec<String>, StoreError> {
    Ok(tx
        .query(OUTSIDE, &[&turn])
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn prev_reply(
    tx: &Transaction<'_>,
    message_id: i64,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(PREV_REPLY, &[&message_id])
        .await?
        .map(|row| row.get(0)))
}

// The collector still stores its spool in the message table until lina#1912.
pub(crate) const BASE_DIGEST: &str =
    "SELECT native->>'payload_sha256' FROM talk.messages WHERE uid = $1";
pub(crate) const PUT_KEPT: &str = "INSERT INTO talk.messages
         (uid, source, agent_id, scope, role, content, author, conversation_id, ts, native, content_sha256)
     VALUES ($1, 'messages', NULL, 'agents', 'user', $2, $3, $4, $5::text::timestamptz, $6, $7)
     ON CONFLICT (uid) DO NOTHING";

/// Every message the collector stored that is not forgotten, with the collector's own fields in `native`.
pub(crate) const STORED: &str = "SELECT message_id, uid, content, ts, native
    FROM talk.messages WHERE source = 'messages' AND forgotten_at IS NULL";
pub(crate) const NEWEST_ID: &str = "SELECT coalesce(max(message_id), 0) FROM talk.messages";

pub(crate) const KEPT: &str =
    "SELECT message_id, uid, content, ts, observed_at, author, conversation_id
    FROM talk.messages WHERE source = 'messages' AND forgotten_at IS NULL
        AND holder = public.lina_current_person()";

pub(crate) struct OwnerMessage {
    pub uid: String,
    pub conversation_id: String,
    pub words: Option<String>,
    pub date: String,
    pub ref_item: Option<String>,
}

// In a goal session, a message told from the app conversation carries `native->>'told'`.
const TURN_OWNER_MESSAGE: &str = "SELECT m.uid, m.conversation_id,
        (SELECT string_agg(part->>'text', E'\\n\\n' ORDER BY n)
         FROM jsonb_array_elements(m.native #> '{input,parts}') WITH ORDINALITY AS p(part, n)
         WHERE part->>'type' = 'text'),
        to_char(coalesce(m.ts, m.observed_at) AT TIME ZONE $4::text, 'YYYY-MM-DD'),
        CASE WHEN m.native #>> '{ref,kind}' = 'item' THEN m.native #>> '{ref,id}' END
    FROM talk.messages AS m
    WHERE m.agent_id = $2
      AND (m.turn_id = $1 OR ($3::text IS NOT NULL AND m.native ->> 'told' = $1::text AND m.native #>> '{ref,id}' = $3))
      AND m.role = 'user' AND m.speaker = 'owner' AND m.grade = 'owner' AND m.forgotten_at IS NULL
      AND NOT m.native ? 'answers'
    ORDER BY (m.turn_id = $1) DESC, m.message_id DESC
    LIMIT 1
    FOR UPDATE OF m";

const MESSAGE_WORDS: &str = "SELECT CASE WHEN m.native -> 'input' IS NULL THEN m.content ELSE
        (SELECT string_agg(part->>'text', E'\\n\\n' ORDER BY n)
         FROM jsonb_array_elements(m.native #> '{input,parts}') WITH ORDINALITY AS p(part, n)
         WHERE part->>'type' = 'text') END
    FROM talk.messages AS m
    WHERE m.uid = $1 AND m.agent_id = public.lina_current_agent()
      AND m.role = 'user' AND m.speaker = 'owner' AND m.forgotten_at IS NULL
      AND NOT coalesce(m.native ? 'answers', false)";

const MESSAGE_LIVE: &str = "SELECT EXISTS (
    SELECT FROM talk.messages
    WHERE agent_id = $1 AND uid = $2 AND forgotten_at IS NULL
)";

pub(crate) async fn turn_owner_message(
    tx: &Transaction<'_>,
    turn: uuid::Uuid,
    agent: &str,
    told_goal: Option<&str>,
    timezone: &str,
) -> Result<Option<OwnerMessage>, StoreError> {
    Ok(tx
        .query_opt(TURN_OWNER_MESSAGE, &[&turn, &agent, &told_goal, &timezone])
        .await?
        .map(|row| OwnerMessage {
            uid: row.get(0),
            conversation_id: row.get(1),
            words: row.get(2),
            date: row.get(3),
            ref_item: row.get(4),
        }))
}

/// How many sentences and how many values the open `turn` withholds of `detail`.
pub(crate) async fn count_withheld(
    tx: &Transaction<'_>,
    turn: Uuid,
    detail: &str,
) -> Result<(i64, i64), StoreError> {
    let row = tx
        .query_one(
            "SELECT count(DISTINCT value) FILTER (WHERE reach = 'statement'),
                count(DISTINCT value) FILTER (WHERE reach <> 'statement')
             FROM talk.withheld_values($1) WHERE lower(normalize(scope, NFC)) = lower(normalize($2::text, NFC))",
            &[&turn, &detail],
        )
        .await?;
    Ok((row.get(0), row.get(1)))
}

/// Whether `text` holds a value the open `turn` withholds from everything it writes.
pub(crate) async fn withholds(
    tx: &Transaction<'_>,
    turn: Uuid,
    text: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one("SELECT talk.withholds($1, $2)", &[&turn, &text])
        .await?
        .get(0))
}

/// The values the open `turn` withholds from everything it writes.
pub(crate) async fn withheld_wide(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<Vec<String>, StoreError> {
    let rows = tx
        .query(
            "SELECT DISTINCT value FROM talk.withheld_values($1) WHERE reach = 'wide'",
            &[&turn],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Withholds `values` for `detail` and returns those that no message of the turn holds as a whole.
pub(crate) async fn withhold_named(
    tx: &Transaction<'_>,
    turn: Uuid,
    detail: &str,
    values: &[&str],
) -> Result<Vec<String>, StoreError> {
    Ok(tx
        .query_one(
            "SELECT talk.withhold_named($1, $2, $3)",
            &[&turn, &detail, &values],
        )
        .await?
        .get(0))
}

pub(crate) const WITHHELD_TURNS: &str =
    "SELECT turn, conversation, since, ended, gone FROM talk.withheld_turns()";

/// A turn that withholds something of an excluded detail.
pub(crate) struct Withholding {
    pub(crate) turn: Uuid,
    pub(crate) conversation: Uuid,
    pub(crate) since: SystemTime,
    pub(crate) ended: bool,
    pub(crate) values: Vec<String>,
}

impl From<Row> for Withholding {
    fn from(row: Row) -> Self {
        Self {
            turn: row.get(0),
            conversation: row.get(1),
            since: row.get(2),
            ended: row.get(3),
            values: row.get(4),
        }
    }
}

/// Withholds what the open `turn`'s own messages state of a detail that was excluded while they were being stored. A turn
/// that `begins` also withholds what an earlier, ended turn of its conversation still does.
pub(crate) async fn withhold_own(
    tx: &Transaction<'_>,
    turn: Uuid,
    begins: bool,
) -> Result<(), StoreError> {
    tx.execute("SELECT talk.withhold_own($1, $2)", &[&turn, &begins])
        .await?;
    Ok(())
}

/// Lets one open turn that came after the ended `turn` in its conversation withhold the same. `None` when none is left.
pub(crate) async fn withhold_later(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    let row = tx
        .query_one("SELECT talk.withhold_later($1)", &[&turn])
        .await?;
    Ok(row.get(0))
}

pub(crate) async fn withholding(tx: &Transaction<'_>) -> Result<Vec<Withholding>, StoreError> {
    let rows = tx.query(WITHHELD_TURNS, &[]).await?;
    Ok(rows.into_iter().map(Withholding::from).collect())
}

/// Taken first by a transaction that ends `turn`, when the turn withholds something: `talk.erase_withheld` then rewrites
/// the turn's messages at the commit, with the events' lock held, while a forget holds this lock and such a message when it
/// asks for the events' lock.
pub(crate) async fn lock_to_erase(tx: &Transaction<'_>, turn: Uuid) -> Result<(), StoreError> {
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended('talk.forget_quoted_results', 0))
         WHERE EXISTS (SELECT FROM talk.withheld_values($1))",
        &[&turn],
    )
    .await?;
    Ok(())
}

/// The person's own words in a live message of the caller. The answer to a card quotes the agent's title, so it is none.
pub(crate) async fn message_words(
    tx: &Transaction<'_>,
    uid: &str,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(MESSAGE_WORDS, &[&uid])
        .await?
        .and_then(|row| row.get(0)))
}

/// The `uid` of each of `messages` that is still kept and readable by the caller.
pub(crate) async fn live_uids(
    tx: &Transaction<'_>,
    messages: &[i64],
) -> Result<Vec<String>, StoreError> {
    let rows = tx
        .query(
            "SELECT uid FROM talk.messages WHERE message_id = ANY($1) AND forgotten_at IS NULL
             ORDER BY message_id",
            &[&messages],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

pub(crate) async fn message_live(
    tx: &Transaction<'_>,
    agent: &str,
    uid: &str,
) -> Result<bool, StoreError> {
    Ok(tx.query_one(MESSAGE_LIVE, &[&agent, &uid]).await?.get(0))
}

/// Verified owner message context for the current turn, excluding core notes, card answers, and
/// forwarded or pasted content.
pub(crate) struct OwnerTurnContext {
    pub person: String,
    pub words: String,
}

const TURN_OWNER_CONTEXT: &str = "SELECT coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker),
        (SELECT string_agg(part->>'text', E'\\n\\n' ORDER BY n)
         FROM jsonb_array_elements(m.native #> '{input,parts}') WITH ORDINALITY AS p(part, n)
         WHERE part->>'type' = 'text'),
        CASE WHEN m.native -> 'input' IS NULL THEN coalesce(m.content, '') END
    FROM talk.messages AS m
    WHERE m.turn_id = $1 AND m.agent_id = public.lina_current_agent()
      AND m.role = 'user' AND m.speaker = 'owner' AND m.grade = 'owner' AND m.forgotten_at IS NULL
      AND NOT m.native ? 'answers'
      AND (m.native ?| array['skills','machines','hook','ended','kinds','awaiting','note']) IS NOT TRUE
    ORDER BY m.message_id DESC
    LIMIT 1";

const LIVE_OWNER_SPEAKERS: &str = "SELECT m.uid, coalesce(nullif(btrim(m.speaker_ref), ''), m.speaker)
    FROM talk.messages AS m
    WHERE m.agent_id = public.lina_current_agent()
      AND m.uid = ANY($1)
      AND m.role = 'user' AND m.speaker = 'owner' AND m.grade = 'owner' AND m.forgotten_at IS NULL
      AND NOT m.native ? 'answers'
      AND (m.native ?| array['skills','machines','hook','ended','kinds','awaiting','note']) IS NOT TRUE";

pub(crate) async fn turn_owner_context(
    tx: &Transaction<'_>,
    turn: uuid::Uuid,
) -> Result<Option<OwnerTurnContext>, StoreError> {
    let Some(row) = tx.query_opt(TURN_OWNER_CONTEXT, &[&turn]).await? else {
        return Ok(None);
    };
    let words: Option<String> = row
        .get::<_, Option<String>>(1)
        .or_else(|| row.get::<_, Option<String>>(2));
    let Some(words) = words.filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    Ok(Some(OwnerTurnContext {
        person: row.get(0),
        words,
    }))
}

pub(crate) async fn live_owner_speakers(
    tx: &Transaction<'_>,
    uids: &[String],
) -> Result<HashMap<String, String>, StoreError> {
    if uids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = tx.query(LIVE_OWNER_SPEAKERS, &[&uids]).await?;
    Ok(rows.into_iter().map(|r| (r.get(0), r.get(1))).collect())
}

pub(crate) const MESSAGE_TEXT: &str = "SELECT message_id, content FROM talk.messages";

/// Pick the newest revision before filtering forgotten messages so an old revision cannot return.
pub(crate) const OWNER_MESSAGES: &str = "SELECT DISTINCT ON (split_part(uid, '#', 1))
        message_id, uid, ts, observed_at, content, forgotten_at, native, turn_id
    FROM talk.messages
    WHERE agent_id = public.lina_current_agent() AND speaker = 'owner' AND grade = 'owner'
        AND holder = public.lina_current_person()
    ORDER BY split_part(uid, '#', 1), message_id DESC";
/// The columns [`read_said`] takes of a row `m` of [`OWNER_MESSAGES`], and what the person typed in it. Both open the
/// stored parts, which can hold whole files.
pub(crate) const SAID: &str = said!();
pub(crate) const TYPED: &str = typed!();

/// The person's messages in ended turns, for [`read_said`]. One in which they typed nothing, such as a
/// file alone, is left out.
pub(crate) const OWNER_TURNS: &str = concat!(
    "SELECT t.conversation_id, t.seq, m.message_id, ",
    said!(),
    ", coalesce(m.ts, m.observed_at) AS at, char_length(coalesce(m.content, '')) AS chars
    FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE m.role = 'user' AND m.speaker = 'owner' AND m.forgotten_at IS NULL
        AND m.holder = public.lina_current_person()
        AND (m.native -> 'input' IS NULL OR jsonb_path_exists(m.native, '$.input.parts[*] ? (@.type != \"forwarded\" && @.type != \"pasted\")'))
        AND btrim(",
    typed!(),
    ") IS DISTINCT FROM ''
        AND t.state IN ('complete', 'failed', 'interrupted')
        AND NOT EXISTS (SELECT FROM talk.turns AS running
                        WHERE running.conversation_id = t.conversation_id AND running.seq < t.seq
                            AND running.state NOT IN ('complete', 'failed', 'interrupted'))"
);

pub(crate) const ACTIVITY: &str = "SELECT conversation_id, coalesce(ts, observed_at) AS at
    FROM talk.messages";

pub(crate) const REPLIES: &str = "SELECT t.conversation_id, t.seq, m.message_id, m.content
    FROM talk.messages AS m JOIN talk.turns AS t ON t.turn_id = m.turn_id
    WHERE m.role = 'assistant' AND m.forgotten_at IS NULL AND coalesce(m.content, '') <> ''";

/// The turns an agent's own episodes are made of (lina#96): what the person typed and what the agent said in its app
/// conversation and in its goal sessions. Notes, digests, card answers, forwarded or pasted text and other agents'
/// words are no part of one. `began` is when the turn's first line was said.
pub(crate) const EPISODE_LINES: &str = "SELECT t.conversation_id, c.kind, c.system_prompt, t.seq, m.message_id, m.uid,
        m.message_id::text || ':' || m.xmin::text AS revision, m.role = 'assistant' AS own, said.text,
        coalesce(m.ts, m.observed_at) AS at,
        min(coalesce(m.ts, m.observed_at)) OVER (PARTITION BY t.conversation_id, t.seq) AS began
    FROM talk.turns AS t
    JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
    JOIN talk.messages AS m ON m.turn_id = t.turn_id
    CROSS JOIN LATERAL (SELECT CASE WHEN m.role = 'user' AND m.native -> 'input' IS NOT NULL THEN
            (SELECT string_agg(part ->> 'text', E'\\n\\n' ORDER BY n)
             FROM jsonb_array_elements(m.native #> '{input,parts}') WITH ORDINALITY AS p(part, n)
             WHERE part ->> 'type' = 'text')
        ELSE m.content END AS text) AS said
    WHERE t.agent_id = public.lina_current_agent() AND c.kind IN ('app', 'goal')
        AND c.holder = public.lina_current_person() AND m.holder = public.lina_current_person()
        AND m.agent_id = public.lina_current_agent() AND m.forgotten_at IS NULL
        AND (m.role = 'assistant' OR (m.role = 'user' AND m.speaker = 'owner' AND m.grade = 'owner'
            AND (m.native ?| array['answers','skills','machines','hook','ended','kinds','awaiting','note']) IS NOT TRUE))
        AND coalesce(btrim(said.text), '') <> ''
        AND t.state IN ('complete', 'failed', 'interrupted')
        AND NOT EXISTS (SELECT FROM talk.turns AS running
                        WHERE running.conversation_id = t.conversation_id AND running.seq < t.seq
                            AND running.state NOT IN ('complete', 'failed', 'interrupted'))";

pub(crate) const EMBEDDABLE: &str =
    "SELECT 'msg' AS kind, message_id AS item_id, content AS body, coalesce(ts, observed_at) AS at
     FROM talk.messages WHERE role IN ('user', 'assistant') AND content <> '' AND forgotten_at IS NULL
         AND holder = public.lina_current_person()";

/// The messages a summary is built from. A goal wake's digest restates the goal's own rows, so it is never one of them;
/// `talk.summary_inputs` leaves out the same rows (lina#1931).
macro_rules! summary_input {
    () => {
        "m.forgotten_at IS NULL AND (m.native ? 'digest') IS NOT TRUE"
    };
}

pub(crate) const TURNS: &str = "SELECT t.turn_id, t.conversation_id, t.seq, t.state
    FROM talk.turns AS t JOIN talk.conversations AS c ON c.conversation_id = t.conversation_id
    WHERE c.holder = public.lina_current_person()";
pub(crate) const LIVE_TURNS: &str = "SELECT t.conversation_id, t.seq
    FROM talk.turns AS t
    WHERE EXISTS (SELECT FROM talk.messages AS m
                  WHERE m.turn_id = t.turn_id AND m.forgotten_at IS NULL)";
pub(crate) const LAST_PROMPT_TOKENS: &str = "SELECT c.conversation_id,
        (SELECT (last.usage ->> 'prompt_tokens')::numeric::bigint
         FROM talk.turns AS last
         WHERE last.conversation_id = c.conversation_id
             AND jsonb_typeof(last.usage -> 'prompt_tokens') = 'number'
         ORDER BY last.seq DESC LIMIT 1)
    FROM talk.conversations AS c
    WHERE c.kind = 'app' AND c.holder = public.lina_current_person()";
pub(crate) const TURN_SIZE: &str = concat!(
    "SELECT coalesce(sum(coalesce(length(m.content), 0) + coalesce(length(m.tool_calls::text), 0)), 0)::bigint
         FROM talk.messages AS m WHERE m.turn_id = p.turn_id AND ",
    summary_input!()
);
pub(crate) const GAP: &str = "SELECT FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
            WHERE t.conversation_id = placed.conversation_id AND t.seq > placed.prev_to AND t.seq < placed.from_turn AND m.forgotten_at IS NULL";
pub(crate) const DATES: &str = "SELECT to_char(min(t.created_at), 'YYYY-MM-DD') || ' to ' || to_char(max(t.created_at), 'YYYY-MM-DD')
         FROM talk.turns AS t
         WHERE t.conversation_id = s.conversation_id AND t.seq BETWEEN s.from_turn AND s.to_turn";
/// The tool calls of the message `m`, one line each, as they follow its text.
pub(crate) const CALLS: &str =
    "coalesce((SELECT string_agg(E'\\ncall ' || (c.call -> 'function' ->> 'name') || ' '
                                || (c.call -> 'function' ->> 'arguments'), '')
              FROM jsonb_array_elements(m.tool_calls) AS c (call)), '')";
pub(crate) const SUMMARY_MESSAGES: &str = concat!(
    "SELECT string_agg('[msg:' || m.uid || '] ' || coalesce(m.role, '') || E'\\n' || coalesce(m.content, '')
                    || {calls},
                    E'\\n\\n' ORDER BY t.seq, m.message_id)
             FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
             WHERE t.conversation_id = s.conversation_id AND t.turn_id = ANY(s.turn_ids) AND ",
    summary_input!()
);

/// A routine prompt must keep its speaker in the summary.
pub(crate) const MESSAGES: &str = concat!(
    "SELECT CASE WHEN m.role = 'user' AND m.speaker <> 'owner' THEN m.speaker ELSE m.role END,
        coalesce(m.content, ''), m.tool_calls, m.message_id::text || ':' || m.xmin::text
    FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE t.conversation_id = $1 AND t.seq BETWEEN $2 AND $3 AND ",
    summary_input!(),
    " ORDER BY t.seq, m.message_id"
);

pub(crate) const DIGESTS: &str = "SELECT m.message_id
    FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE t.conversation_id = $1 AND m.native ? 'digest'";

/// A turn with something to summarise, and the message to open it at: what was said in it before a note of the core.
pub(crate) struct SummaryTurn {
    pub seq: i64,
    pub day: String,
    pub uid: String,
}

const SUMMARY_TURNS: &str = concat!(
    "SELECT t.seq, to_char(t.created_at, 'YYYY-MM-DD'), said.uid
    FROM talk.turns AS t CROSS JOIN LATERAL (
        SELECT m.uid FROM talk.messages AS m WHERE m.turn_id = t.turn_id AND ",
    summary_input!(),
    " ORDER BY m.speaker = 'gateway', m.message_id LIMIT 1) AS said
    WHERE t.conversation_id = $1 AND t.seq <= $2 ORDER BY t.seq"
);

pub(crate) async fn summary_turns(
    tx: &Transaction<'_>,
    conversation: Uuid,
    through: i64,
) -> Result<Vec<SummaryTurn>, StoreError> {
    Ok(tx
        .query(SUMMARY_TURNS, &[&conversation, &through])
        .await?
        .into_iter()
        .map(|row| SummaryTurn {
            seq: row.get(0),
            day: row.get(1),
            uid: row.get(2),
        })
        .collect())
}
