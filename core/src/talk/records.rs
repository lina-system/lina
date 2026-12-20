//! Conversation records for memory. The projections join refinement state in the caller's
//! statement so the records and the cursor come from the same snapshot.

use tokio_postgres::Row;

use crate::store::{StoreError, Transaction};

pub(crate) use super::{Turn, agent, words};

pub(crate) async fn forget(
    tx: &Transaction<'_>,
    uid: &str,
    (order, person): (i64, &str),
) -> Result<Row, StoreError> {
    Ok(tx
        .query_one(
            "SELECT outcome, affected_pages FROM talk.forget_message($1, $2, $3)",
            &[&uid, &order, &person],
        )
        .await?)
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
const PREV_REPLY: &str = "SELECT left(a.content, 2000)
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

pub(crate) const KEPT: &str =
    "SELECT message_id, uid, content, ts, observed_at, author, conversation_id
    FROM talk.messages WHERE source = 'messages' AND forgotten_at IS NULL";

pub(crate) const MESSAGE_TEXT: &str = "SELECT message_id, content FROM talk.messages";

/// Pick the newest revision before filtering forgotten messages so an old revision cannot return.
pub(crate) const OWNER_MESSAGES: &str = "SELECT DISTINCT ON (split_part(uid, '#', 1))
        message_id, uid, ts, observed_at, content, forgotten_at
    FROM talk.messages
    WHERE agent_id = public.lina_current_agent() AND speaker = 'owner' AND grade = 'owner'
    ORDER BY split_part(uid, '#', 1), message_id DESC";

pub(crate) const OWNER_TURNS: &str = "SELECT t.conversation_id, t.seq, m.message_id, m.content,
        coalesce(m.ts, m.observed_at) AS at, char_length(coalesce(m.content, '')) AS chars
    FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE m.role = 'user' AND m.speaker = 'owner' AND m.forgotten_at IS NULL
        AND (m.native -> 'input' IS NULL OR jsonb_path_exists(m.native, '$.input.parts[*] ? (@.type != \"forwarded\" && @.type != \"pasted\")'))
        AND t.state IN ('complete', 'failed', 'interrupted')
        AND NOT EXISTS (SELECT FROM talk.turns AS running
                        WHERE running.conversation_id = t.conversation_id AND running.seq < t.seq
                            AND running.state NOT IN ('complete', 'failed', 'interrupted'))";

pub(crate) const ACTIVITY: &str = "SELECT conversation_id, coalesce(ts, observed_at) AS at
    FROM talk.messages";

pub(crate) const REPLIES: &str = "SELECT t.conversation_id, t.seq, m.message_id, m.content
    FROM talk.messages AS m JOIN talk.turns AS t ON t.turn_id = m.turn_id
    WHERE m.role = 'assistant' AND m.forgotten_at IS NULL AND coalesce(m.content, '') <> ''";

pub(crate) const EMBEDDABLE: &str =
    "SELECT 'msg' AS kind, message_id AS item_id, content AS body, coalesce(ts, observed_at) AS at
     FROM talk.messages WHERE role IN ('user', 'assistant') AND content <> '' AND forgotten_at IS NULL
     UNION ALL SELECT 'sum', summary_id, text, made_at FROM talk.summaries";

// Summary storage moves to memory in lina#1917. Memory chooses which ranges to summarize.
pub(crate) const UNCOVERED_TURNS: &str = "WITH marked AS (
        SELECT t.turn_id, t.conversation_id, t.seq, t.state,
            EXISTS (SELECT FROM talk.summaries AS s
                    WHERE s.conversation_id = t.conversation_id AND s.depth = 0
                        AND int8range(s.from_turn, s.to_turn, '[]') @> t.seq) AS covered
        FROM talk.turns AS t
    ), placed AS (
        SELECT *, coalesce(lag(covered) OVER (PARTITION BY conversation_id ORDER BY seq), false) AS after_cover FROM marked
    )
    SELECT p.conversation_id, p.seq, p.state IN ('complete', 'failed', 'interrupted'), p.after_cover,
        (SELECT coalesce(sum(coalesce(length(m.content), 0) + coalesce(length(m.tool_calls::text), 0)), 0)
         FROM talk.messages AS m WHERE m.turn_id = p.turn_id)::bigint
    FROM placed AS p WHERE NOT p.covered ORDER BY p.conversation_id, p.seq";

/// A routine prompt or goal digest must keep its speaker in the summary.
pub(crate) const MESSAGES: &str = "SELECT CASE WHEN m.role = 'user' AND m.speaker <> 'owner' THEN m.speaker ELSE m.role END,
        coalesce(m.content, ''), m.tool_calls, m.message_id::text || ':' || m.xmin::text
    FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE t.conversation_id = $1 AND t.seq BETWEEN $2 AND $3 AND m.forgotten_at IS NULL ORDER BY t.seq, m.message_id";

pub(crate) const SUMMARY_NODES: &str = "WITH marked AS (
        SELECT s.conversation_id, s.depth, s.from_turn, s.to_turn, s.text, s.summary_id::text || ':' || s.xmin::text AS revision,
            EXISTS (SELECT FROM talk.summaries AS up
                    WHERE up.conversation_id = s.conversation_id AND up.depth = s.depth + 1
                        AND up.from_turn <= s.from_turn AND up.to_turn >= s.to_turn) AS held
        FROM talk.summaries AS s
    ), placed AS (
        SELECT *,
            coalesce(lag(held) OVER (PARTITION BY conversation_id, depth ORDER BY from_turn), false) AS after_held,
            lag(to_turn) OVER (PARTITION BY conversation_id, depth ORDER BY from_turn) AS prev_to
        FROM marked
    )
    SELECT conversation_id, depth, from_turn, to_turn, text,
        after_held OR EXISTS (
            SELECT FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
            WHERE t.conversation_id = placed.conversation_id AND t.seq > placed.prev_to AND t.seq < placed.from_turn AND m.forgotten_at IS NULL
        ) AS broken, revision
    FROM placed WHERE NOT held ORDER BY conversation_id, depth, from_turn";
