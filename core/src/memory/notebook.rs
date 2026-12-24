// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! An agent's predictions and the measurements that still support them.

use crate::permissions::redact;
use crate::store::{StoreError, Transaction};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Search {
        query: String,
    },
    Open {
        idea: String,
        expected: String,
    },
    Try {
        id: Uuid,
        method: String,
        measured: String,
        changed: Option<String>,
    },
    Keep {
        id: Uuid,
    },
    Drop {
        id: Uuid,
    },
    Reopen {
        id: Uuid,
    },
}

pub(crate) async fn list(tx: &Transaction<'_>, query: &str) -> Result<Value, StoreError> {
    let sql = "SELECT coalesce(jsonb_agg(n ORDER BY opened_at DESC, id), '[]')
        FROM memory.notebook_entries n WHERE strpos(memory.fold(idea), memory.fold($1)) > 0";
    let entries: Value = tx.query_one(sql, &[&query]).await?.get(0);
    Ok(json!({"entries": entries}))
}

pub(crate) async fn detail(tx: &Transaction<'_>, id: Uuid) -> Result<Option<Value>, StoreError> {
    let sql = "SELECT jsonb_build_object('entry', to_jsonb(n), 'tries', coalesce((
            SELECT jsonb_agg(jsonb_build_object('turn_id', turn_id, 'method', method,
                'measured', measured, 'span_id', span_id::text, 'source_id', source_id::text,
                'source_kind', source_kind, 'changed', changed, 'tried_at', tried_at)
                ORDER BY tried_at, span_id)
            FROM memory.notebook_evidence WHERE entry_id = n.id), '[]'))
        FROM memory.notebook_entries n WHERE n.id = $1";
    Ok(tx.query_opt(sql, &[&id]).await?.map(|row| row.get(0)))
}

fn safe(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= 500
        && !text.contains(redact::SECRET)
        && redact::stored(text) == text
}

const OPEN: &str = "INSERT INTO memory.notebook (agent_id, idea, expected)
    VALUES (public.lina_current_agent(), $1, $2) ON CONFLICT DO NOTHING RETURNING id";
const EXISTING: &str = "SELECT id, expected FROM memory.notebook WHERE memory.fold(idea) = memory.fold($1) AND holder = public.lina_current_person()";
const LOCK: &str = "SELECT verdict, dropped_at IS NOT NULL FROM memory.notebook WHERE id = $1 AND holder = public.lina_current_person() FOR UPDATE";
const VERDICT: &str =
    "UPDATE memory.notebook AS n SET verdict = $2, verdict_at = clock_timestamp(),
    dropped_at = CASE WHEN $2 = 'dropped' THEN clock_timestamp() ELSE dropped_at END
    WHERE id = $1 AND ($2 <> 'kept' OR EXISTS (
        SELECT FROM memory.notebook_evidence AS e WHERE e.entry_id = n.id AND e.matches))";

const RECORD_EXACT_LINE: &str = r"WITH held AS (
        SELECT s.source_id, coalesce(s.reread_at, s.read_at) AS observed_at,
               coalesce(n.dropped_at, n.opened_at) AS since,
               least(
                   nullif(strpos(E'\n' || s.body || E'\n', E'\n' || $3::text || E'\n'), 0),
                   nullif(strpos(E'\n' || s.body, E'\n' || $3::text || E'\r\n'), 0)
               ) - 1 AS pos
        FROM memory.sources AS s JOIN memory.notebook AS n ON n.agent_id = s.agent_id
        WHERE n.id = $1 AND s.turn_id = $2
          AND n.holder = public.lina_current_person() AND s.holder = public.lina_current_person()
          AND s.body IS NOT NULL AND encode(sha256(convert_to(s.body, 'UTF8')), 'hex') = s.sha256
    )
    INSERT INTO memory.notebook_tries (entry_id, agent_id, turn_id, method, changed, observed_at, span_id)
    SELECT $1, public.lina_current_agent(), $2, $4, $5, observed_at,
        memory.add_span(source_id, pos, pos + char_length($3::text))
    FROM held WHERE observed_at > since AND pos IS NOT NULL
    ORDER BY observed_at DESC, source_id DESC LIMIT 1 ON CONFLICT DO NOTHING";

async fn entry(tx: &Transaction<'_>, id: Uuid) -> Result<Value, StoreError> {
    let sql = "SELECT to_jsonb(n) FROM memory.notebook_entries n WHERE id = $1";
    Ok(tx.query_one(sql, &[&id]).await?.get(0))
}

async fn decide(tx: &Transaction<'_>, id: Uuid, next: &str) -> Result<Value, StoreError> {
    let Some(row) = tx.query_opt(LOCK, &[&id]).await? else {
        return Ok(json!({"error": "No such notebook entry."}));
    };
    let verdict: &str = row.get(0);
    if verdict == "dropped" && next == "kept" {
        return Ok(json!({"error": "Reopen the dropped entry first."}));
    }
    if next != verdict && tx.execute(VERDICT, &[&id, &next]).await? == 0 {
        return Ok(json!({"error": "No verified try matches the prediction."}));
    }
    entry(tx, id).await
}

pub(crate) async fn run(
    tx: &Transaction<'_>,
    turn: Uuid,
    action: Action,
) -> Result<Value, StoreError> {
    let invalid = || json!({"error": "Use short, nonempty text without credentials."});
    match action {
        Action::Keep { id } => decide(tx, id, "kept").await,
        Action::Drop { id } => decide(tx, id, "dropped").await,
        Action::Reopen { id } => decide(tx, id, "open").await,
        Action::Search { query } => {
            let query = query.split_whitespace().collect::<Vec<_>>().join(" ");
            if !safe(&query) {
                return Ok(invalid());
            }
            list(tx, &query).await
        }
        Action::Open { idea, expected } => {
            let idea = idea.split_whitespace().collect::<Vec<_>>().join(" ");
            if !safe(&idea)
                || idea.chars().count() > 300
                || !safe(&expected)
                || expected.contains(['\n', '\r'])
            {
                return Ok(invalid());
            }
            let id = if let Some(row) = tx.query_opt(OPEN, &[&idea, &expected]).await? {
                row.get(0)
            } else {
                let row = tx.query_one(EXISTING, &[&idea]).await?;
                if row.get::<_, &str>(1) != expected {
                    return Ok(
                        json!({"error": "The existing prediction is fixed. Search for the idea."}),
                    );
                }
                row.get(0)
            };
            entry(tx, id).await
        }
        Action::Try {
            id,
            method,
            measured,
            changed,
        } => {
            let Some(row) = tx.query_opt(LOCK, &[&id]).await? else {
                return Ok(json!({"error": "No such notebook entry."}));
            };
            if row.get::<_, &str>(0) != "open" {
                return Ok(json!({"error": "Reopen the entry before another try."}));
            }
            if row.get::<_, bool>(1) && changed.is_none() {
                return Ok(json!({"error": "Say what changed since this idea was dropped."}));
            }
            if !safe(&method)
                || !safe(&measured)
                || measured.contains(['\n', '\r'])
                || changed.as_deref().is_some_and(|s| !safe(s))
            {
                return Ok(invalid());
            }
            if tx
                .execute(
                    RECORD_EXACT_LINE,
                    &[&id, &turn, &measured, &method, &changed],
                )
                .await?
                == 0
            {
                return Ok(
                    json!({"error": "Read fresh evidence in this turn and give one exact result line."}),
                );
            }
            entry(tx, id).await
        }
    }
}
