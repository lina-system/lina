//! Conversation records for memory. The projections join refinement state in the caller's
//! statement so the records and the cursor come from the same snapshot.

use std::collections::HashMap;

use tokio_postgres::Row;

use crate::store::{StoreError, Transaction};

pub(crate) use super::{Turn, agent, words};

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

pub(crate) async fn message_live(
    tx: &Transaction<'_>,
    agent: &str,
    uid: &str,
) -> Result<bool, StoreError> {
    Ok(tx.query_one(MESSAGE_LIVE, &[&agent, &uid]).await?.get(0))
}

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
     FROM talk.messages WHERE role IN ('user', 'assistant') AND content <> '' AND forgotten_at IS NULL";

pub(crate) const TURNS: &str = "SELECT turn_id, conversation_id, seq, state FROM talk.turns";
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
    WHERE c.kind = 'app'";
pub(crate) const TURN_SIZE: &str = "SELECT coalesce(sum(coalesce(length(m.content), 0) + coalesce(length(m.tool_calls::text), 0)), 0)::bigint
         FROM talk.messages AS m WHERE m.turn_id = p.turn_id";
pub(crate) const GAP: &str = "SELECT FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
            WHERE t.conversation_id = placed.conversation_id AND t.seq > placed.prev_to AND t.seq < placed.from_turn AND m.forgotten_at IS NULL";
pub(crate) const DATES: &str = "SELECT to_char(min(t.created_at), 'YYYY-MM-DD') || ' to ' || to_char(max(t.created_at), 'YYYY-MM-DD')
         FROM talk.turns AS t
         WHERE t.conversation_id = s.conversation_id AND t.seq BETWEEN s.from_turn AND s.to_turn";
pub(crate) const SUMMARY_MESSAGES: &str = "SELECT string_agg('[msg:' || m.uid || '] ' || coalesce(m.role, '') || E'\\n' || coalesce(m.content, '')
                    || coalesce((SELECT string_agg(E'\\ncall ' || (c.call -> 'function' ->> 'name') || ' '
                                                   || (c.call -> 'function' ->> 'arguments'), '')
                                 FROM jsonb_array_elements(m.tool_calls) AS c (call)), ''),
                    E'\\n\\n' ORDER BY t.seq, m.message_id)
             FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
             WHERE t.conversation_id = s.conversation_id AND t.turn_id = ANY(s.turn_ids)
                 AND m.forgotten_at IS NULL";

/// A routine prompt or goal digest must keep its speaker in the summary.
pub(crate) const MESSAGES: &str = "SELECT CASE WHEN m.role = 'user' AND m.speaker <> 'owner' THEN m.speaker ELSE m.role END,
        coalesce(m.content, ''), m.tool_calls, m.message_id::text || ':' || m.xmin::text
    FROM talk.turns AS t JOIN talk.messages AS m ON m.turn_id = t.turn_id
    WHERE t.conversation_id = $1 AND t.seq BETWEEN $2 AND $3 AND m.forgotten_at IS NULL ORDER BY t.seq, m.message_id";
