//! Stored one-shot approval grants in `permissions.call_grants`.

use serde_json::Value;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::permissions::ask::Act;
use crate::permissions::ask::todo::{Key, Kind};
use crate::store::{AgentId, StoreError, Transaction};

#[derive(Clone, Copy, Debug)]
pub struct ApprovalRef {
    pub answer_id: i64,
    pub card_id: Uuid,
    pub request_turn: Uuid,
}

// A card can be reopened. Its id and content version alone cannot identify an answer.
pub async fn record(
    tx: &Transaction<'_>,
    conv: Uuid,
    choice: &str,
    evidence: Value,
) -> Result<i64, StoreError> {
    Ok(tx.query_one("INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
        VALUES (public.lina_current_agent(), $1, 'approval_answer', 'card', $2, $3) RETURNING decision_id",
        &[&conv, &choice, &Json(evidence)]).await?.get(0))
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
      AND ((g.answer_id IS NULL AND $4 IS NULL) OR EXISTS (
        SELECT FROM permissions.decisions d WHERE d.decision_id=g.answer_id AND d.kind='approval_answer'
          AND d.agent_id=g.agent_id AND d.conversation_id=g.conversation_id AND d.choice='approve'
          AND d.evidence->>'version'=g.content_version AND (
            (d.evidence->'forget'='false'::jsonb AND $4 IS NULL) OR
            (d.evidence->'forget'='true'::jsonb AND d.decision_id=$4 AND d.evidence->'card'=to_jsonb($5::uuid)
              AND d.evidence->'request_turn'=to_jsonb($6::uuid) AND d.evidence #>> '{by,device}' IS NOT NULL
              AND d.evidence->>'method'='button')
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

pub async fn reopened(
    tx: &Transaction<'_>,
    card: Uuid,
    once_key: &str,
    summary: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE permissions.call_grants g SET revoked_at=clock_timestamp()
        FROM permissions.decisions d WHERE d.decision_id=g.answer_id AND d.kind='approval_answer'
          AND d.evidence->'card'=to_jsonb($1::uuid) AND g.used_at IS NULL AND g.revoked_at IS NULL",
        &[&card],
    )
    .await?;
    // Before 0302 the call and the summary shown on the card were the only grant identity.
    if let Some(Key::Question {
        kind: Kind::Approval,
        conversation,
        content_version,
        ..
    }) = Key::parse(once_key)
    {
        tx.execute(
            "UPDATE permissions.call_grants SET revoked_at=clock_timestamp()
             WHERE conversation_id=$1 AND content_version=$2 AND summary=$3
               AND answer_id IS NULL AND used_at IS NULL AND revoked_at IS NULL",
            &[&conversation, &content_version, &summary],
        )
        .await?;
    }
    Ok(())
}

pub async fn interrupted(
    tx: &Transaction<'_>,
    turn: Uuid,
    answers: &[i64],
) -> Result<(), StoreError> {
    tx.execute("UPDATE permissions.call_grants g SET revoked_at=clock_timestamp()
        FROM permissions.decisions d WHERE d.decision_id=g.answer_id AND d.kind='approval_answer'
          AND g.used_at IS NULL AND g.revoked_at IS NULL AND (d.evidence->'request_turn'=to_jsonb($1::uuid)
          OR g.answer_id=ANY($2))", &[&turn,&answers]).await?;
    Ok(())
}

/// Only an explicit answer that closed a clarification can grant its named act.
pub(crate) async fn grant_act(
    tx: &Transaction<'_>,
    agent: &AgentId,
    key: Option<&Key>,
    answer: &str,
) -> Result<(), StoreError> {
    if let Some(Key::Question {
        kind: Kind::Clarify,
        conversation,
        content_version,
        secret: None,
    }) = key
        && let Some(act) = act_of(tx, *conversation, content_version).await?
        && act.approves(answer)
    {
        grant(tx, agent, *conversation, &act.key, &act.what, None).await?;
    }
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
