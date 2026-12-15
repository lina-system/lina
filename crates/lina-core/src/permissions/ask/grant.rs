//! Stored one-shot approval grants in `permissions.call_grants`.

use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::goals::TodoId;
use crate::permissions::ask::Act;
use crate::store::{AgentId, StoreError, Transaction};

#[derive(Clone, Copy, Debug)]
pub struct ApprovalRef {
    pub answer_id: i64,
    pub card_id: Uuid,
    pub request_turn: Uuid,
}

// A card can be reopened. Its id and content version alone cannot identify an answer.
const RECORD: &str = "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
    SELECT w.keeper, $2, 'approval_answer', 'card', w.answer,
        jsonb_build_object('card', w.todo_id, 'version', $3::text, 'by', $4::jsonb, 'method', 'button',
            'request_turn', p.native->'asked_in', 'forget', coalesce(w.approval #>> '{data,action}' = 'forget', false)
                OR EXISTS (SELECT FROM talk.tool_calls c WHERE c.conversation_id=$2 AND c.tool_name='forget'
                    AND c.question->>'version'=$3))
    FROM goals.todos w LEFT JOIN talk.messages p ON p.session_id=$2::uuid::text AND p.source='core'
        AND p.native #>> '{ref,kind}'='item' AND p.native #>> '{ref,id}'=w.todo_id::text
    WHERE w.todo_id=$1 AND w.keeper=public.lina_current_agent() AND w.state='done' AND w.ended_by='person'
        AND w.answer IN ('approve','reject') AND w.once_key='question:' || $2::uuid || ':approval:' || $3
    RETURNING decision_id";

pub async fn record(
    tx: &Transaction<'_>,
    card: TodoId,
    conv: Uuid,
    version: &str,
    by: Option<Value>,
) -> Result<i64, StoreError> {
    Ok(tx
        .query_one(RECORD, &[&card.0, &conv, &version, &by.map(Json)])
        .await?
        .get(0))
}

const GRANT: &str = "INSERT INTO permissions.call_grants (agent_id, conversation_id, content_version, summary, answer_id)
    VALUES ($1, $2, $3, CASE WHEN EXISTS (
        SELECT FROM permissions.decisions d WHERE d.decision_id=$5 AND d.kind='approval_answer'
          AND d.evidence->'forget'='true'::jsonb
    ) THEN encode(sha256(convert_to($4, 'UTF8')), 'hex') ELSE $4 END, $5)
    ON CONFLICT (conversation_id, content_version)
        DO UPDATE SET summary = excluded.summary, granted_at = now(), used_at = NULL,
            answer_id = excluded.answer_id, revoked_at = NULL";

const TAKE: &str = "UPDATE permissions.call_grants g SET used_at = clock_timestamp()
    WHERE g.conversation_id=$1 AND g.content_version=$2 AND g.used_at IS NULL AND g.revoked_at IS NULL
      AND g.summary=CASE WHEN $4::bigint IS NULL THEN $3 ELSE encode(sha256(convert_to($3, 'UTF8')), 'hex') END
      AND (starts_with(g.content_version, 'act:') OR g.granted_at > clock_timestamp() - interval '24 hours')
      AND ((g.answer_id IS NULL AND $4 IS NULL AND NOT EXISTS (
        SELECT FROM talk.tool_calls c WHERE c.conversation_id=$1 AND c.tool_name='forget'
          AND c.question->>'version'=$2)) OR EXISTS (
        SELECT FROM permissions.decisions d WHERE d.decision_id=g.answer_id AND d.kind='approval_answer'
          AND d.agent_id=g.agent_id AND d.conversation_id=g.conversation_id AND d.choice='approve'
          AND d.evidence->>'version'=g.content_version AND (
            (d.evidence->'forget'='false'::jsonb AND $4 IS NULL) OR
            (d.evidence->'forget'='true'::jsonb AND d.decision_id=$4 AND d.evidence->'card'=to_jsonb($5::uuid)
              AND d.evidence->'request_turn'=to_jsonb($6::uuid) AND d.evidence #>> '{by,device}' IS NOT NULL
              AND d.evidence->>'method'='button' AND EXISTS (
                SELECT FROM talk.turns t WHERE t.conversation_id=$1 AND t.turn_id=$6 AND t.state='complete'))
          )))";

/// The act a clarification question named, from the question on its call's row (crate::host).
const ACT: &str = "SELECT question -> 'act' FROM talk.tool_calls
    WHERE conversation_id = $1 AND question ->> 'version' = $2 AND question ? 'act'
    ORDER BY asked_at DESC LIMIT 1";

pub async fn grant(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conv: Uuid,
    version: &str,
    summary: &str,
    answer: Option<i64>,
) -> Result<(), StoreError> {
    tx.execute(
        GRANT,
        &[&agent.as_str(), &conv, &version, &summary, &answer],
    )
    .await?;
    Ok(())
}

pub async fn take(
    tx: &Transaction<'_>,
    conv: Uuid,
    version: &str,
    summary: &str,
    expected: Option<ApprovalRef>,
) -> Result<bool, StoreError> {
    Ok(tx
        .execute(
            TAKE,
            &[
                &conv,
                &version,
                &summary,
                &expected.map(|r| r.answer_id),
                &expected.map(|r| r.card_id),
                &expected.map(|r| r.request_turn),
            ],
        )
        .await?
        == 1)
}

pub async fn reopened(tx: &Transaction<'_>, card: TodoId) -> Result<(), StoreError> {
    let row = tx.query_opt("SELECT keeper FROM goals.todos WHERE todo_id=$1 AND once_key LIKE 'question:%:approval:%'", &[&card.0]).await?;
    if let Some(row) = row {
        let agent = AgentId::new(row.get::<_, String>(0));
        crate::store::within(tx, &agent, async || {
            tx.execute("UPDATE permissions.call_grants g SET revoked_at=clock_timestamp()
                FROM permissions.decisions d WHERE d.decision_id=g.answer_id AND d.kind='approval_answer'
                  AND d.evidence->'card'=to_jsonb($1::uuid) AND g.used_at IS NULL AND g.revoked_at IS NULL", &[&card.0]).await?;
            Ok(())
        }).await?;
    }
    Ok(())
}

pub async fn interrupted(tx: &Transaction<'_>, turn: Uuid) -> Result<(), StoreError> {
    tx.execute("UPDATE permissions.call_grants g SET revoked_at=clock_timestamp()
        FROM permissions.decisions d WHERE d.decision_id=g.answer_id AND d.kind='approval_answer'
          AND g.used_at IS NULL AND g.revoked_at IS NULL AND (d.evidence->'request_turn'=to_jsonb($1::uuid)
          OR EXISTS (SELECT FROM talk.messages m WHERE m.turn_id=$1 AND m.session_id=g.conversation_id::text
            AND m.role='user' AND m.native->'approval_answer_id'=to_jsonb(g.answer_id)))", &[&turn]).await?;
    Ok(())
}

pub async fn act_of(
    tx: &Transaction<'_>,
    conv: Uuid,
    version: &str,
) -> Result<Option<Act>, StoreError> {
    let row = tx.query_opt(ACT, &[&conv, &version]).await?;
    Ok(row.and_then(|r| serde_json::from_value(r.get::<_, serde_json::Value>(0)).ok()))
}
