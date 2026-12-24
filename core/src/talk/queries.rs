//! Read and write helpers for `talk` tables used outside `core/src/talk`.

use std::time::SystemTime;

use serde_json::Value;
use tokio_postgres::{Client, Row};
use uuid::Uuid;

use crate::quoted;
use crate::store::{StoreError, Transaction};
use crate::talk::Turn;

const FIRST_QUEUED: &str = "SELECT turn_id FROM talk.turns WHERE conversation_id = $1 AND state = 'queued' ORDER BY seq LIMIT 1";

const ROUTINE_MESSAGE: &str = "SELECT message_id,turn_id,agent_id,conversation_id::uuid AS conversation_id,forgotten_at IS NULL AS live
    FROM talk.messages WHERE uid=$1 AND turn_id=$2 AND agent_id=$3 AND conversation_id=$4::uuid::text
    AND source='agent' AND role='user' AND forgotten_at IS NULL FOR SHARE";

const MAIL_REPORT_MESSAGE: &str = "SELECT native -> 'manual_revision' FROM talk.messages WHERE turn_id = $1 AND uid = $2 AND role = 'user'";

const TURN_EXISTS: &str = "SELECT EXISTS (SELECT 1 FROM talk.turns WHERE turn_id = $1)";

const TURN_FAILURE: &str = "SELECT coalesce(cause, 'unknown'), coalesce(error, '') FROM talk.turns WHERE turn_id = $1 AND state = 'failed'";

const READ_BACK_APP_CONVS: &str = "SELECT agent_id, conversation_id FROM talk.conversations WHERE agent_id = ANY($1) AND kind = 'app'";

const READ_BACK_SAID: &str = "SELECT m.uid, m.content, m.forgotten_at IS NOT NULL \
    FROM talk.messages AS m JOIN talk.turns AS t USING (turn_id) \
    WHERE t.conversation_id = $1 AND m.content <> '' \
    AND (m.role = 'user' OR (m.role = 'assistant' AND t.state IN ('complete', 'interrupted'))) \
    ORDER BY t.seq, m.message_id";

const READ_BACK_LINES: &str =
    "SELECT line FROM talk.session_lines WHERE conversation_id = $1 ORDER BY seq";

const OWNS_CONVERSATION: &str = "SELECT 1 FROM talk.conversations
    WHERE conversation_id = $1 AND agent_id = $2 AND kind IN ('app', 'goal')";

const CONVERSATION_KIND: &str =
    "SELECT kind FROM talk.conversations WHERE conversation_id = $1 AND agent_id = $2";

const CORE_ITEM_MESSAGE: &str = "SELECT 1 FROM talk.messages m
    WHERE m.session_id = $1::uuid::text AND m.source = 'core'
      AND m.native #>> '{ref,kind}' = 'item' AND m.native #>> '{ref,id}' = $2::uuid::text
      AND m.native -> 'asked_in' = $3";

const GOAL_TURN_OF_SEQ: &str = "SELECT t.turn_id FROM talk.turns t
    JOIN talk.conversations c USING (conversation_id, agent_id)
    WHERE c.kind = 'goal' AND t.agent_id = public.lina_current_agent()
      AND t.conversation_id = $1 AND t.seq = $2 LIMIT 2";

const SKILLS_TOLD: &str =
    "SELECT content FROM talk.messages WHERE conversation_id = $1 AND native ? 'skills'";

const APP_AFTER_TURN: &str =
    "SELECT after_turn FROM talk.conversations WHERE agent_id = $1 AND kind = 'app'";

const COMPLETED_TURN_USAGE: &str = "WITH edge AS (
        SELECT $1::timestamptz AS at,
            $2::timestamptz AS day,
            $3::timestamptz AS week,
            $4::timestamptz AS month
    ), spent AS (
        SELECT turns.ended_at AS happened,
            CASE conversations.kind WHEN 'goal' THEN 'goal_turn' ELSE 'turn' END AS purpose,
            turns.usage
        FROM talk.turns JOIN talk.conversations USING (conversation_id)
        WHERE turns.state = 'complete' AND turns.ended_at IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM public.model_calls WHERE model_calls.turn_id = turns.turn_id)
    ), counted AS (
        SELECT happened, purpose, CASE WHEN jsonb_typeof(usage) = 'object' AND EXISTS (
                SELECT FROM unnest(ARRAY['total_tokens', 'prompt_tokens', 'input_tokens', 'completion_tokens',
                    'output_tokens']) AS field WHERE jsonb_typeof(usage -> field) = 'number')
            THEN greatest(0, CASE
            WHEN jsonb_typeof(usage -> 'total_tokens') = 'number'
                THEN (usage ->> 'total_tokens')::numeric::bigint
            ELSE coalesce((CASE
                    WHEN jsonb_typeof(usage -> 'prompt_tokens') = 'number' THEN usage ->> 'prompt_tokens'
                    WHEN jsonb_typeof(usage -> 'input_tokens') = 'number' THEN usage ->> 'input_tokens'
                END)::numeric::bigint, 0)
                + coalesce((CASE
                    WHEN jsonb_typeof(usage -> 'completion_tokens') = 'number' THEN usage ->> 'completion_tokens'
                    WHEN jsonb_typeof(usage -> 'output_tokens') = 'number' THEN usage ->> 'output_tokens'
                END)::numeric::bigint, 0)
            END) END AS tokens
        FROM spent
    )
    SELECT purpose,
        coalesce(sum(tokens) FILTER (WHERE happened >= day AND happened <= at), 0)::bigint,
        coalesce(sum(tokens) FILTER (WHERE happened >= week AND happened <= at), 0)::bigint,
        coalesce(sum(tokens) FILTER (WHERE happened >= month AND happened <= at), 0)::bigint,
        count(*) FILTER (WHERE tokens IS NULL AND happened >= day AND happened <= at),
        count(*) FILTER (WHERE tokens IS NULL AND happened >= week AND happened <= at),
        count(*) FILTER (WHERE tokens IS NULL AND happened >= month AND happened <= at)
    FROM counted CROSS JOIN edge GROUP BY purpose";

const DESK_SOURCE: &str = "SELECT message_id, native -> 'desk_source' FROM talk.messages
    WHERE agent_id = $1 AND conversation_id = $2 AND turn_id = $3 AND role = 'user' AND speaker = 'owner'
      AND native ? 'desk_source'";

const SET_SENT_SOURCE: &str = "UPDATE talk.messages SET native = native || jsonb_build_object('sent_sources',
        CASE WHEN $3::uuid IS NULL THEN coalesce(native -> 'sent_sources', '{}') - $2::uuid::text
             ELSE coalesce(native -> 'sent_sources', '{}') || jsonb_build_object($2::uuid::text, $3::uuid) END)
    WHERE message_id = $1 AND turn_id = $4";

const DESK_SOURCE_ROWS: &str =
    "SELECT m.message_id, m.turn_id, m.native -> 'desk_source', m.native -> 'sent_sources'
    FROM talk.messages m
    WHERE m.agent_id = $1 AND m.conversation_id = $2 AND m.role = 'user' AND m.speaker = 'owner'
      AND m.native ? 'desk_source' AND ($3::uuid IS NULL OR m.turn_id = $3)
    ORDER BY m.message_id";

const OPENED_GOAL: &str = "UPDATE talk.messages SET native = coalesce(native, '{}')
        || jsonb_build_object('opened', coalesce(native -> 'opened', '[]') || to_jsonb($2::text))
    WHERE message_id = (SELECT message_id FROM talk.messages
                        WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
                        ORDER BY message_id DESC LIMIT 1)";

const POINT_GOAL: &str = "UPDATE talk.messages
    SET native = (coalesce(native, '{}') - 'told')
        || jsonb_build_object('ref', jsonb_build_object('kind', 'item', 'id', $2::text))
    WHERE message_id = (SELECT message_id FROM talk.messages
                        WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
                        ORDER BY message_id DESC LIMIT 1)";

/// What the owner typed. The words of a card's answer quote the agent's question, so they are not the owner's own.
const OWNER_DEVICE_PARTS: &str = "SELECT native->'input'->'parts' FROM talk.messages
    WHERE uid=$1 AND turn_id=$2 AND conversation_id=$3 AND speaker='owner'
    AND native->'owner_device'='true'::jsonb AND NOT native ? 'answers'";

const OPEN_MESSAGE: &str = "SELECT role, to_char(coalesce(ts, observed_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
        coalesce(grade, 'external'), substr(coalesce(content, ''), $2 + 1, $3) AS text,
        length(coalesce(content, '')) AS length,
        concat(coalesce(author, speaker_ref, speaker),
               CASE WHEN source = 'messages' THEN ' in ' || conversation_id END) AS origin
    FROM talk.messages WHERE uid = $1 AND forgotten_at IS NULL";

const MESSAGE_REFS_BY_IDS: &str = "SELECT 'msg:' || m.uid FROM talk.messages AS m
    WHERE m.message_id = ANY($1) AND m.forgotten_at IS NULL ORDER BY m.message_id";

const TURN_OR_TOLD_OWNER: &str = "SELECT EXISTS (
    SELECT FROM talk.messages WHERE role = 'user' AND speaker = 'owner'
      AND (turn_id = $1 OR (($2::text IS NULL OR agent_id = $2) AND native ->> 'told' = $1::text)))";

const CITED_OWNER_MESSAGE: &str = "SELECT message_id FROM talk.messages
    WHERE agent_id = $1 AND role = 'user' AND speaker = 'owner'
      AND CASE WHEN $2::bigint IS NULL THEN turn_id = $3
          ELSE message_id = $2 AND (conversation_id = $4 OR native #>> '{ref,id}' = $5 OR native -> 'opened' ? $5) END
    ORDER BY message_id DESC LIMIT 1";

const REMEMBER_SOURCE: &str = "SELECT m.message_id,
        to_char(coalesce(m.ts, m.observed_at) AT TIME ZONE $2::text, 'YYYY-MM-DD'), coalesce(m.content, ''),
        CASE WHEN m.native -> 'input' IS NOT NULL THEN (
            SELECT coalesce(string_agg(part ->> 'text', E'\\n\\n' ORDER BY n), '')
            FROM jsonb_array_elements(m.native #> '{input,parts}') WITH ORDINALITY AS p(part, n)
            WHERE part ->> 'type' = 'text') END,
        m.native ->> 'answers', t.created_at
    FROM talk.messages AS m JOIN talk.turns AS t ON t.turn_id = m.turn_id
    WHERE m.turn_id = $1 AND m.role = 'user' AND m.speaker = 'owner' AND m.forgotten_at IS NULL
        AND (m.native -> 'input' IS NULL OR jsonb_path_exists(m.native, '$.input.parts[*] ? (@.type != \"forwarded\" && @.type != \"pasted\")'))
    ORDER BY m.message_id DESC";

/// When the person last wrote message `m`: when the core received it, or saved its last edit. A row can be stored later.
macro_rules! written_at {
    () => {
        "greatest(coalesce((m.native ->> 'received_at')::timestamptz, m.ts, m.observed_at), (SELECT max(e.finished_at)
        FROM talk.queued_edits e
        WHERE e.agent_id = m.agent_id AND e.message_uid = m.uid AND e.state = 'saved'))"
    };
}

// A steer shares the original turn. Cite the message the person wrote last, which a waiting one stored after it is not.
const RULE_SOURCE: &str = concat!(
    "SELECT uid, (SELECT string_agg(part->>'text', E'\\n\\n' ORDER BY n)
    FROM jsonb_array_elements(native #> '{input,parts}') WITH ORDINALITY AS p(part,n)
    WHERE part->>'type'='text'),
    coalesce(nullif(btrim(speaker_ref), ''), speaker)
    FROM talk.messages m
    WHERE turn_id=$1 AND role='user' AND speaker='owner' AND grade='owner' AND forgotten_at IS NULL
      AND NOT native ? 'answers'
      AND (native ?| array['skills','machines','hook','ended','kinds','awaiting','note']) IS NOT TRUE
    ORDER BY ",
    written_at!(),
    " DESC, message_id DESC LIMIT 1 FOR UPDATE"
);

const DATABASE_NOW: &str = "SELECT clock_timestamp()";

const STANDS_ALONE: &str = concat!(
    "SELECT ",
    written_at!(),
    " FROM talk.messages m
    WHERE m.uid = $1 AND (m.native ?| array['ref','reply_to','retry_of']) IS NOT TRUE"
);

const MESSAGE_ORIGINS: &str =
    "SELECT 'msg:' || m.uid, concat(coalesce(m.author, m.speaker_ref, m.speaker),
            CASE WHEN m.source = 'messages' THEN ' in ' || m.conversation_id END)
        FROM talk.messages AS m WHERE m.uid = ANY($1)";

const MESSAGE_IDS_BY_UIDS: &str =
    "SELECT m.uid, m.message_id FROM talk.messages AS m WHERE m.uid = ANY($1)";

const LATEST_OWNER_MESSAGE: &str = "SELECT message_id, content FROM talk.messages
    WHERE turn_id = $1 AND role = 'user' AND speaker = 'owner'
    ORDER BY message_id DESC LIMIT 1";

const OWNER_TEXTS_FOR_REF_CHECK: &str = "SELECT
        m.native -> 'input' IS NULL,
        CASE WHEN jsonb_typeof(m.native #> '{input,parts}') = 'array' THEN
            coalesce((SELECT string_agg(part->>'text', E'\\n\\n' ORDER BY n)
                      FROM jsonb_array_elements(m.native #> '{input,parts}') WITH ORDINALITY AS p(part, n)
                      WHERE part->>'type' = 'text'), '')
             WHEN m.native -> 'input' IS NULL THEN m.content
             ELSE '' END
    FROM talk.messages AS m
    WHERE m.agent_id = $1 AND m.role = 'user' AND m.speaker = 'owner' AND m.forgotten_at IS NULL
      AND (m.conversation_id = $2
           OR ($3::text IS NOT NULL AND (
               m.native #>> '{ref,id}' = $3
               OR m.native -> 'opened' ? $3
               OR m.conversation_id IN (
                   SELECT c.conversation_id::text FROM talk.conversations AS c
                   WHERE c.agent_id = $1 AND c.kind = 'app'
                     AND c.holder = public.lina_current_person()
               ))))
    ORDER BY m.message_id";

pub(crate) async fn first_queued(
    tx: &Transaction<'_>,
    conversation: Uuid,
) -> Result<Option<Uuid>, StoreError> {
    Ok(tx
        .query_opt(FIRST_QUEUED, &[&conversation])
        .await?
        .map(|row| row.get(0)))
}

pub(crate) async fn routine_message(
    tx: &Transaction<'_>,
    turn: &Turn,
) -> Result<Option<Row>, StoreError> {
    Ok(tx
        .query_opt(
            ROUTINE_MESSAGE,
            &[
                &turn.message,
                &turn.id,
                &turn.agent.as_str(),
                &turn.conversation,
            ],
        )
        .await?)
}

pub(crate) async fn mail_report_message(
    tx: &Transaction<'_>,
    turn_id: Uuid,
    uid: &str,
) -> Result<Option<Option<Value>>, StoreError> {
    Ok(tx
        .query_opt(MAIL_REPORT_MESSAGE, &[&turn_id, &uid])
        .await?
        .map(|row| row.get(0)))
}

pub(crate) async fn turn_exists(tx: &Transaction<'_>, turn_id: Uuid) -> Result<bool, StoreError> {
    Ok(tx.query_one(TURN_EXISTS, &[&turn_id]).await?.get(0))
}

/// How many conversation turns are in progress.
pub async fn running_turns(client: &Client) -> Result<i64, tokio_postgres::Error> {
    let sql = "SELECT count(*) FROM talk.turns WHERE state = 'running'";
    Ok(client.query_one(sql, &[]).await?.get(0))
}

pub async fn turn_failure(
    client: &Client,
    turn_id: Uuid,
) -> Result<Option<(String, String)>, tokio_postgres::Error> {
    Ok(client
        .query_opt(TURN_FAILURE, &[&turn_id])
        .await?
        .map(|row| (row.get(0), row.get(1))))
}

pub async fn read_back_app_convs(
    client: &Client,
    agents: &[&str],
) -> Result<std::collections::HashMap<String, Uuid>, tokio_postgres::Error> {
    Ok(client
        .query(READ_BACK_APP_CONVS, &[&agents])
        .await?
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect())
}

pub async fn read_back_said(
    client: &Client,
    conversation: Uuid,
) -> Result<Vec<(String, String, bool)>, tokio_postgres::Error> {
    Ok(client
        .query(READ_BACK_SAID, &[&conversation])
        .await?
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect())
}

pub async fn read_back_lines(
    client: &Client,
    conversation: Uuid,
) -> Result<Vec<String>, tokio_postgres::Error> {
    Ok(client
        .query(READ_BACK_LINES, &[&conversation])
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn owns_conversation(
    tx: &Transaction<'_>,
    conversation: Uuid,
    agent: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(OWNS_CONVERSATION, &[&conversation, &agent])
        .await?
        .is_some())
}

pub(crate) async fn conversation_kind(
    tx: &Transaction<'_>,
    conversation: Uuid,
    agent: &str,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(CONVERSATION_KIND, &[&conversation, &agent])
        .await?
        .map(|r| r.get(0)))
}

pub(crate) async fn core_item_message_exists(
    tx: &Transaction<'_>,
    conversation: Uuid,
    card: Uuid,
    request_turn: &Value,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(CORE_ITEM_MESSAGE, &[&conversation, &card, request_turn])
        .await?
        .is_some())
}

pub(crate) async fn goal_turn_of_seq(
    tx: &Transaction<'_>,
    conversation: Uuid,
    to_turn: i64,
) -> Result<Option<Uuid>, StoreError> {
    let rows = tx
        .query(GOAL_TURN_OF_SEQ, &[&conversation, &to_turn])
        .await?;
    Ok(match rows.as_slice() {
        [turn] => Some(turn.get(0)),
        _ => None,
    })
}

pub(crate) async fn skills_told(
    tx: &Transaction<'_>,
    conversation: &str,
) -> Result<Vec<String>, StoreError> {
    Ok(tx
        .query(SKILLS_TOLD, &[&conversation])
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn app_after_turn(
    client: &Client,
    agent: &str,
) -> Result<Option<i64>, tokio_postgres::Error> {
    Ok(client
        .query_opt(APP_AFTER_TURN, &[&agent])
        .await?
        .and_then(|row| row.get(0)))
}

pub(crate) async fn completed_turn_usage(
    tx: &Transaction<'_>,
    now: SystemTime,
    day: SystemTime,
    week: SystemTime,
    month: SystemTime,
) -> Result<Vec<(String, [i64; 3], [i64; 3])>, StoreError> {
    Ok(tx
        .query(COMPLETED_TURN_USAGE, &[&now, &day, &week, &month])
        .await?
        .into_iter()
        .map(|r| {
            (
                r.get(0),
                [r.get(1), r.get(2), r.get(3)],
                [r.get(4), r.get(5), r.get(6)],
            )
        })
        .collect())
}

pub(crate) async fn desk_source_of_owner_turn(
    tx: &Transaction<'_>,
    agent: &str,
    conversation: &str,
    turn: Uuid,
) -> Result<Option<(i64, Value)>, StoreError> {
    Ok(tx
        .query_opt(DESK_SOURCE, &[&agent, &conversation, &turn])
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

pub(crate) async fn set_sent_source(
    tx: &Transaction<'_>,
    message_id: i64,
    turn_id: Uuid,
    run: Uuid,
    receipt: Option<Uuid>,
) -> Result<u64, StoreError> {
    Ok(tx
        .execute(SET_SENT_SOURCE, &[&message_id, &run, &receipt, &turn_id])
        .await?)
}

pub(crate) async fn desk_source_rows(
    tx: &Transaction<'_>,
    agent: &str,
    conversation: &str,
    turn: Option<Uuid>,
) -> Result<Vec<(Uuid, Value, Option<Value>)>, StoreError> {
    Ok(tx
        .query(DESK_SOURCE_ROWS, &[&agent, &conversation, &turn])
        .await?
        .into_iter()
        .map(|r| (r.get(1), r.get(2), r.get(3)))
        .collect())
}

pub(crate) async fn append_opened_goal(
    tx: &Transaction<'_>,
    turn: Uuid,
    goal: &str,
) -> Result<u64, StoreError> {
    Ok(tx.execute(OPENED_GOAL, &[&turn, &goal]).await?)
}

pub(crate) async fn point_owner_message_at_goal(
    tx: &Transaction<'_>,
    turn: Uuid,
    goal: &str,
) -> Result<u64, StoreError> {
    Ok(tx.execute(POINT_GOAL, &[&turn, &goal]).await?)
}

pub(crate) async fn owner_device_input_parts(
    tx: &Transaction<'_>,
    uid: &str,
    turn: Uuid,
    conversation: &str,
) -> Result<Value, StoreError> {
    Ok(tx
        .query_opt(OWNER_DEVICE_PARTS, &[&uid, &turn, &conversation])
        .await?
        .map_or(Value::Null, |r| r.get(0)))
}

pub(crate) async fn open_message_row(
    tx: &Transaction<'_>,
    uid: &str,
    at: i32,
    page_chars: i32,
) -> Result<Option<Row>, StoreError> {
    Ok(tx
        .query_opt(OPEN_MESSAGE, &[&uid, &at, &page_chars])
        .await?)
}

pub(crate) async fn message_refs_by_ids(
    tx: &Transaction<'_>,
    message_ids: &[i64],
) -> Result<Vec<String>, StoreError> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(tx
        .query(MESSAGE_REFS_BY_IDS, &[&message_ids])
        .await?
        .into_iter()
        .map(|row| row.get(0))
        .collect())
}

pub(crate) async fn turn_or_told_has_owner_message(
    tx: &Transaction<'_>,
    turn: Uuid,
    agent: Option<&str>,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(TURN_OR_TOLD_OWNER, &[&turn, &agent])
        .await?
        .get(0))
}

pub(crate) async fn cited_owner_message(
    tx: &Transaction<'_>,
    agent: &str,
    message: Option<i64>,
    turn: Uuid,
    conversation: &str,
    goal: &str,
) -> Result<Option<i64>, StoreError> {
    Ok(tx
        .query_opt(
            CITED_OWNER_MESSAGE,
            &[&agent, &message, &turn, &conversation, &goal],
        )
        .await?
        .map(|r| r.get(0)))
}

/// The person's newest message of a turn, which a kept line comes from.
pub(crate) struct RememberSource {
    pub message_id: i64,
    pub date: String,
    /// What the model read of it: what the person typed, then what the core put beside that.
    pub content: String,
    /// What the person typed, or their answer alone when the message answers a card.
    pub words: String,
    /// What the agent asked on the cards that messages of the turn answer.
    pub asked: Vec<String>,
    /// The text of files and pages the core put beside the person's messages of the turn.
    pub attached: Vec<String>,
}

pub(crate) async fn remember_source_message(
    tx: &Transaction<'_>,
    turn: Uuid,
    timezone: &str,
) -> Result<Option<RememberSource>, StoreError> {
    let rows = tx.query(REMEMBER_SOURCE, &[&turn, &timezone]).await?;
    let Some(newest) = rows.first() else {
        return Ok(None);
    };
    // The core wrote the text of a message that answers a card, with the agent's question in it.
    let card = |r: &Row| r.get::<_, Option<&str>>(4).map(str::parse::<Uuid>);
    let told: Vec<(Uuid, SystemTime)> = rows
        .iter()
        .filter_map(|r| Some((card(r)?.ok()?, r.get(5))))
        .collect();
    let mut answers = crate::goals::person_answers(tx, &told).await?;
    let mut source = RememberSource {
        message_id: newest.get(0),
        date: newest.get(1),
        content: super::words(newest.get(2)).to_owned(),
        words: String::new(),
        asked: Vec::new(),
        attached: Vec::new(),
    };
    for (n, r) in rows.iter().enumerate() {
        let words = if let Some(todo) = card(r) {
            let brought = todo.ok().and_then(|id| answers.remove(&(id, r.get(5))));
            // Without the answer nothing in the text is known to be the person's.
            let (asked, answer) = brought.map_or_else(
                || (super::words(r.get(2)).to_owned(), String::new()),
                |card| (card.question, card.answer),
            );
            source.asked.push(asked);
            answer
        } else {
            let (words, attached) = typed_and_attached(r.get(2), r.get(3));
            source.attached.push(quoted::quotes(attached));
            words.to_owned()
        };
        if n == 0 {
            source.words = words;
        }
    }
    Ok(Some(source))
}

/// Splits a stored message into what the person typed and what the core put after it. A message without input parts
/// is the person's words alone.
fn typed_and_attached<'a>(content: &'a str, typed: Option<&'a str>) -> (&'a str, &'a str) {
    let content = super::words(content);
    match typed {
        Some(typed) => (typed, content.strip_prefix(typed).unwrap_or(content)),
        None => (content, ""),
    }
}

pub(crate) async fn rule_source_message(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<Option<(String, Option<String>, String)>, StoreError> {
    Ok(tx
        .query_opt(RULE_SOURCE, &[&turn])
        .await?
        .map(|r| (r.get(0), r.get(1), r.get(2))))
}

/// The database's clock, which stamps every stored time.
pub(crate) async fn database_now(tx: &Transaction<'_>) -> Result<SystemTime, StoreError> {
    Ok(tx.query_one(DATABASE_NOW, &[]).await?.get(0))
}

/// When the core received message `uid`, or its last saved edit. `None` when it answers a message or an item, or tries
/// an earlier message again: its words alone do not say what they are about.
pub(crate) async fn stands_alone_since(
    tx: &Transaction<'_>,
    uid: &str,
) -> Result<Option<SystemTime>, StoreError> {
    Ok(tx.query_opt(STANDS_ALONE, &[&uid]).await?.map(|r| r.get(0)))
}

pub(crate) async fn message_origins(
    tx: &Transaction<'_>,
    uids: &[&str],
) -> Result<Vec<(String, String)>, StoreError> {
    Ok(tx
        .query(MESSAGE_ORIGINS, &[&uids])
        .await?
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

pub(crate) async fn message_ids_by_uids(
    tx: &Transaction<'_>,
    uids: &[&str],
) -> Result<Vec<(String, i64)>, StoreError> {
    Ok(tx
        .query(MESSAGE_IDS_BY_UIDS, &[&uids])
        .await?
        .into_iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect())
}

pub(crate) async fn latest_owner_message(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<Option<(i64, Option<String>)>, StoreError> {
    Ok(tx
        .query_opt(LATEST_OWNER_MESSAGE, &[&turn])
        .await?
        .map(|r| (r.get(0), r.get(1))))
}

/// When the owner last said something in any conversation, for the list of sources.
pub(crate) async fn last_owner_message_at(
    client: &tokio_postgres::Client,
) -> Result<Option<chrono::DateTime<chrono::Utc>>, tokio_postgres::Error> {
    let sql = "SELECT coalesce(ts, observed_at) FROM talk.messages
        WHERE source = 'agent' AND role = 'user' AND speaker = 'owner' AND holder = 'owner' AND forgotten_at IS NULL
        ORDER BY message_id DESC LIMIT 1";
    let row = client.query_opt(sql, &[]).await?;
    Ok(row.map(|r| r.get::<_, std::time::SystemTime>(0).into()))
}

pub(crate) async fn has_owner_message_since(
    tx: &Transaction<'_>,
    conversations: &[Uuid],
    since: std::time::SystemTime,
) -> Result<bool, StoreError> {
    if conversations.is_empty() {
        return Ok(false);
    }
    let conv_strs: Vec<String> = conversations.iter().map(ToString::to_string).collect();
    Ok(tx
        .query_one(
            "SELECT EXISTS (
                 SELECT 1 FROM talk.messages
                 WHERE conversation_id = ANY($1)
                   AND role = 'user'
                   AND speaker = 'owner'
                   AND ts > $2
             )",
            &[&conv_strs, &since],
        )
        .await?
        .get(0))
}

pub(crate) async fn message_content_by_uid(
    tx: &Transaction<'_>,
    uid: &str,
) -> Result<Option<String>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT content FROM talk.messages WHERE uid = $1 AND forgotten_at IS NULL",
            &[&uid],
        )
        .await?
        .map(|row| row.get(0)))
}

/// Reload a persisted `queued` turn so startup recovery can reschedule it without duplicating rows.
pub(crate) async fn queued_turn(
    tx: &Transaction<'_>,
    agent: &crate::store::AgentId,
    turn_id: Uuid,
) -> Result<Option<Turn>, StoreError> {
    let Some(turn_row) = tx
        .query_opt(
            "SELECT t.conversation_id, c.kind
             FROM talk.turns t
             JOIN talk.conversations c USING (conversation_id)
             WHERE t.turn_id = $1 AND t.agent_id = $2 AND t.state = 'queued'",
            &[&turn_id, &agent.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let conversation: Uuid = turn_row.get(0);
    let kind: String = turn_row.get(1);
    let msgs = tx
        .query(
            "SELECT uid, content, native ? 'digest'
             FROM talk.messages
             WHERE turn_id = $1 AND role = 'user'
             ORDER BY message_id ASC",
            &[&turn_id],
        )
        .await?;
    let Some(last) = msgs.last() else {
        return Ok(None);
    };
    let mode = if kind == "goal" {
        let digest = msgs
            .iter()
            .find(|row| row.get::<_, bool>(2))
            .map(|row| row.get::<_, String>(1))
            .unwrap_or_default();
        crate::talk::Mode::Goal { digest }
    } else {
        crate::talk::Mode::App
    };
    Ok(Some(Turn {
        agent: agent.clone(),
        conversation,
        id: turn_id,
        message: last.get(0),
        reset_for: None,
        content: last.get(1),
        routine: false,
        mode,
    }))
}

pub(crate) async fn app_conversation_id(
    tx: &Transaction<'_>,
    agent: &str,
) -> Result<Option<Uuid>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT conversation_id FROM talk.conversations
             WHERE agent_id = $1 AND kind = 'app' AND holder = public.lina_current_person()",
            &[&agent],
        )
        .await?
        .map(|row| row.get(0)))
}

pub(crate) async fn latest_owner_ts_in_conversations(
    tx: &Transaction<'_>,
    conversations: &[Uuid],
) -> Result<Option<std::time::SystemTime>, StoreError> {
    if conversations.is_empty() {
        return Ok(None);
    }
    let conv_strs: Vec<String> = conversations.iter().map(ToString::to_string).collect();
    Ok(tx
        .query_one(
            "SELECT max(ts)
             FROM talk.messages
             WHERE conversation_id = ANY($1) AND role = 'user' AND speaker = 'owner'",
            &[&conv_strs],
        )
        .await?
        .get(0))
}

pub(crate) async fn owner_texts_for_ref_check(
    tx: &Transaction<'_>,
    agent: &str,
    conversation: Uuid,
    goal: Option<Uuid>,
) -> Result<Vec<String>, StoreError> {
    let conv_s = conversation.to_string();
    let goal_s = goal.map(|g| g.to_string());
    Ok(tx
        .query(OWNER_TEXTS_FOR_REF_CHECK, &[&agent, &conv_s, &goal_s])
        .await?
        .into_iter()
        .map(|r| {
            let is_raw: bool = r.get(0);
            let text: String = r.get(1);
            if is_raw {
                super::words(&text).to_owned()
            } else {
                text
            }
        })
        .collect())
}
