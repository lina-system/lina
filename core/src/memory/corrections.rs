//! What a person corrected about how an agent read or did something, one row of `memory.corrections` each. The row
//! policy of the table keeps every agent to its own rows.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::memory::terms::{TermEntry, TermStatus, normalize_term};
use crate::store::{StoreError, Transaction};

pub(crate) async fn declined(
    tx: &Transaction<'_>,
    conversation: Uuid,
    decision: i64,
    approval: Option<&Value>,
    what: &str,
) -> Result<(), StoreError> {
    let card = approval.unwrap_or(&Value::Null);
    let action = card["code"].as_str().unwrap_or("approval");
    let target = card["target"].as_str().unwrap_or(what);
    tx.execute("INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, decision_id, about, detail)
        VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, 'card', $3)",
        &[&conversation, &decision, &Json(serde_json::json!({"action":action,"target":target}))]).await?;
    Ok(())
}

const RESORT: &str = "UPDATE memory.corrections SET detail = jsonb_set(detail, '{to}', $2::jsonb)
    WHERE about = 'sorting' AND message_uid = ANY($1)";

const SORTING: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'sorting', $4)";

const AREA: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'work', $4)
    ON CONFLICT (agent_id, message_uid) WHERE about = 'work'
    DO UPDATE SET detail = memory.corrections.detail || excluded.detail";

// A second call for the same message changes what it says of the reach and keeps the rest. Once the correction is a
// source of a habit, a call can only narrow the habit: it can name a recipient that no source names differently, and say
// that a correction of unknown reach depends on the recipient while no source is general. The last column says whether
// something other than what this call told was kept.
const WORK: &str = "INSERT INTO memory.corrections AS c (correction_id, agent_id, conversation_id, message_uid, said, about, detail, reason)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'work', jsonb_build_object('reach', $4::jsonb), $5)
    ON CONFLICT (agent_id, message_uid) WHERE about = 'work'
    DO UPDATE SET detail = c.detail || jsonb_build_object('reach', CASE
        WHEN NOT EXISTS (SELECT FROM memory.habit_sources AS s WHERE s.correction_id = c.correction_id)
        THEN coalesce(c.detail -> 'reach', '{}') || (excluded.detail -> 'reach')
        ELSE (SELECT CASE WHEN bool_or(memory.name_key(source.detail #>> '{reach,recipient}')
                                       <> memory.name_key(excluded.detail #>> '{reach,recipient}'))
                     THEN '{}' ELSE jsonb_strip_nulls(jsonb_build_object('recipient', excluded.detail #> '{reach,recipient}')) END
                  || (c.detail -> 'reach')
                  || CASE WHEN excluded.detail #>> '{reach,kind}' = 'recipient'
                              AND coalesce(c.detail #>> '{reach,kind}', 'unknown') = 'unknown'
                              AND NOT bool_or(source.detail #>> '{reach,kind}' IS NOT DISTINCT FROM 'general')
                     THEN jsonb_build_object('kind', 'recipient') ELSE '{}' END
              FROM memory.habit_sources AS s JOIN memory.habit_sources AS other USING (habit_id)
                  JOIN memory.corrections AS source ON source.correction_id = other.correction_id
              WHERE s.correction_id = c.correction_id) END)
    RETURNING c.correction_id,
        coalesce(($4::jsonb ->> 'kind') <> coalesce(c.detail #>> '{reach,kind}', 'unknown'), false)
        OR ($4::jsonb ? 'recipient' AND memory.name_key($4::jsonb ->> 'recipient')
            IS DISTINCT FROM memory.name_key(c.detail #>> '{reach,recipient}'))";

const STYLE: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail, reason)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'style', $4, $5)
    ON CONFLICT (agent_id, message_uid) WHERE about = 'style'
    DO UPDATE SET detail = memory.corrections.detail || excluded.detail,
                  reason = CASE WHEN btrim(excluded.reason) <> '' THEN excluded.reason ELSE memory.corrections.reason END
    RETURNING correction_id";

const RECENT: &str = "SELECT correction_id::text, said, detail FROM memory.corrections
    WHERE about = 'sorting' ORDER BY at DESC, correction_id DESC LIMIT 5";

/// A correction of how a request was sorted.
pub(crate) struct Sorting {
    pub id: String,
    pub said: String,
    pub detail: Value,
}

/// Changes what the person meant in the correction one of `messages` holds. False when none holds one.
pub(crate) async fn resort(
    tx: &Transaction<'_>,
    messages: &[String],
    to: &Value,
) -> Result<bool, StoreError> {
    Ok(tx.execute(RESORT, &[&messages, &Json(to)]).await? > 0)
}

pub(crate) async fn add_sorting(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message: &str,
    said: &str,
    detail: &Value,
) -> Result<(), StoreError> {
    tx.execute(SORTING, &[&conversation, &message, &said, &Json(detail)])
        .await?;
    Ok(())
}

/// Records an intent correction written to an area's Brain page under `about = 'work'`, merging
/// area metadata into any existing row for the same owner message.
pub(crate) async fn add_area(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message: &str,
    said: &str,
    detail: &Value,
) -> Result<(), StoreError> {
    tx.execute(AREA, &[&conversation, &message, &said, &Json(detail)])
        .await?;
    Ok(())
}

/// How far the agent says a work correction reaches.
#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ReachKind {
    /// It is about how the person works, whoever the work is for.
    General,
    /// It depends on the recipient of the work.
    Recipient,
    /// The agent cannot tell. A correction that says nothing counts the same.
    Unknown,
}

/// `detail.reach` of a work correction, as far as it is known. `memory.correction_reach` reads it back.
#[derive(Debug, Serialize)]
pub(crate) struct Reach {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<ReachKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<Uuid>,
}

/// Records a correction of how the agent just worked. Returns its id, and whether an earlier reach or recipient stands
/// instead of the one told because a habit rests on it.
pub(crate) async fn add_work(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message: &str,
    said: &str,
    reason: &str,
    reach: &Reach,
) -> Result<(Uuid, bool), StoreError> {
    let row = tx
        .query_one(
            WORK,
            &[&conversation, &message, &said, &Json(reach), &reason],
        )
        .await?;
    Ok((row.get(0), row.get(1)))
}

/// Records a correction of how the agent talked under `about = 'style'` and returns its id.
pub(crate) async fn add_style(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message: &str,
    said: &str,
    detail: &Value,
    reason: &str,
) -> Result<Uuid, StoreError> {
    let row = tx
        .query_one(
            STYLE,
            &[&conversation, &message, &said, &Json(detail), &reason],
        )
        .await?;
    Ok(row.get(0))
}

/// The agent's five newest corrections of sorting, newest first.
pub(crate) async fn recent_sorting(tx: &Transaction<'_>) -> Result<Vec<Sorting>, StoreError> {
    let rows = tx.query(RECENT, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let Json(detail) = row.get(2);
            Sorting {
                id: row.get(0),
                said: row.get(1),
                detail,
            }
        })
        .collect())
}

const EXISTING_TERMS: &str = "SELECT detail -> 'terms' FROM memory.corrections
    WHERE agent_id = public.lina_current_agent() AND message_uid = $1 AND about = 'work'";

const UPSERT_TERM: &str = "INSERT INTO memory.corrections (correction_id, agent_id, conversation_id, message_uid, said, about, detail, reason)
    VALUES (gen_random_uuid(), public.lina_current_agent(), $1, $2, $3, 'work',
            jsonb_build_object('terms', jsonb_build_array($4::jsonb)), $5)
    ON CONFLICT (agent_id, message_uid) WHERE about = 'work'
    DO UPDATE SET detail = jsonb_set(
        memory.corrections.detail,
        '{terms}',
        coalesce(memory.corrections.detail -> 'terms', '[]'::jsonb) || jsonb_build_array($4::jsonb),
        true
    )";

const LIST_TERM_ROWS: &str = "SELECT detail -> 'terms' FROM memory.corrections
    WHERE about = 'work' AND detail ? 'terms'
    ORDER BY at DESC, correction_id DESC";

const END_TERM: &str = "UPDATE memory.corrections c
    SET detail = jsonb_set(
        c.detail,
        '{terms}',
        (
            SELECT jsonb_agg(
                CASE
                    WHEN item->>'id' = $1::text
                         AND item->>'person' = $2
                         AND item->>'status' = 'active'
                    THEN item || jsonb_build_object(
                        'status', 'ended',
                        'ended_at', to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                        'ended_by_uid', $3::text
                    )
                    ELSE item
                END
                ORDER BY ord
            )
            FROM jsonb_array_elements(c.detail -> 'terms') WITH ORDINALITY AS t(item, ord)
        ),
        false
    )
    WHERE c.about = 'work'
      AND c.detail ? 'terms'
      AND EXISTS (
          SELECT 1
          FROM jsonb_array_elements(c.detail -> 'terms') AS item
          WHERE item->>'id' = $1::text
            AND item->>'person' = $2
            AND item->>'status' = 'active'
      )";

/// Appends one scoped term correction to the message's `about = 'work'` row without replacing
/// other `detail` keys (such as `area_page` metadata). Reuses the existing id on duplicate retry.
pub(crate) async fn add_term(
    tx: &Transaction<'_>,
    conversation: Uuid,
    message_uid: &str,
    said: &str,
    reason: &str,
    entry: &TermEntry,
) -> Result<Uuid, StoreError> {
    if let Some(row) = tx.query_opt(EXISTING_TERMS, &[&message_uid]).await?
        && let Some(Json(terms)) = row.get::<_, Option<Json<Value>>>(0)
        && let Ok(existing) = serde_json::from_value::<Vec<TermEntry>>(terms)
        && let Some(found) = existing.iter().find(|e| {
            e.status == TermStatus::Active
                && e.person == entry.person
                && normalize_term(&e.subject) == normalize_term(&entry.subject)
                && normalize_term(&e.use_term) == normalize_term(&entry.use_term)
                && e.avoid.as_deref().map(normalize_term)
                    == entry.avoid.as_deref().map(normalize_term)
        })
    {
        return Ok(found.id);
    }
    let payload = serde_json::to_value(entry).expect("TermEntry serializes");
    tx.execute(
        UPSERT_TERM,
        &[&conversation, &message_uid, &said, &Json(payload), &reason],
    )
    .await?;
    Ok(entry.id)
}

/// Returns stored term correction entries newest-first (including entries added later on the same
/// message row). Callers must verify `source_uid` and `person` against live `talk.messages`.
pub(crate) async fn list_term_rows(tx: &Transaction<'_>) -> Result<Vec<TermEntry>, StoreError> {
    let rows = tx.query(LIST_TERM_ROWS, &[]).await?;
    let mut out = Vec::new();
    for row in rows {
        let Json(terms): Json<Value> = row.get(0);
        if let Ok(mut list) = serde_json::from_value::<Vec<TermEntry>>(terms) {
            list.reverse();
            out.extend(list);
        }
    }
    Ok(out)
}

/// Marks one active term correction `ended` only when owned by `person`.
pub(crate) async fn end_term(
    tx: &Transaction<'_>,
    term_id: Uuid,
    person: &str,
    ended_by_uid: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .execute(END_TERM, &[&term_id.to_string(), &person, &ended_by_uid])
        .await?
        > 0)
}
