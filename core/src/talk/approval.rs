//! The conversation evidence for an approval card and its follow-up.

use uuid::Uuid;

use crate::permissions::ask::grant::{self, ApprovalRef, Spent};
use crate::store::{StoreError, Transaction};

async fn forget(tx: &Transaction<'_>, conv: Uuid, version: &str) -> Result<bool, StoreError> {
    Ok(tx.query_one("SELECT EXISTS(SELECT FROM talk.tool_calls WHERE conversation_id=$1 AND tool_name='forget'
        AND question->>'version'=$2)", &[&conv,&version]).await?.get(0))
}

pub(crate) async fn origin(
    tx: &Transaction<'_>,
    conv: Uuid,
    card: Uuid,
    version: &str,
) -> Result<(Option<Uuid>, bool), StoreError> {
    let row = tx
        .query_opt(
            "SELECT (native->>'asked_in')::uuid FROM talk.messages
        WHERE session_id=$1::uuid::text AND source='core' AND native #>> '{ref,kind}'='item'
        AND native #>> '{ref,id}'=$2::uuid::text",
            &[&conv, &card],
        )
        .await?;
    Ok((row.and_then(|r| r.get(0)), forget(tx, conv, version).await?))
}

pub async fn turn_complete(
    tx: &Transaction<'_>,
    conv: Uuid,
    turn: Uuid,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT 1 FROM talk.turns WHERE conversation_id=$1 AND turn_id=$2 AND state='complete'",
            &[&conv, &turn],
        )
        .await?
        .is_some())
}

pub async fn take(
    tx: &Transaction<'_>,
    conv: Uuid,
    version: &str,
    summary: &str,
    expected: Option<ApprovalRef>,
) -> Result<bool, StoreError> {
    Ok(take_with_answer(tx, conv, version, summary, expected)
        .await?
        .is_some())
}

pub async fn take_with_answer(
    tx: &Transaction<'_>,
    conv: Uuid,
    version: &str,
    summary: &str,
    expected: Option<ApprovalRef>,
) -> Result<Option<Spent>, StoreError> {
    if let Some(answer) = expected {
        if !turn_complete(tx, conv, answer.request_turn).await? {
            return Ok(None);
        }
    } else if forget(tx, conv, version).await? {
        return Ok(None);
    }
    grant::take_with_answer(tx, conv, version, summary, expected).await
}

pub async fn interrupted(tx: &Transaction<'_>, turn: Uuid) -> Result<(), StoreError> {
    let rows = tx
        .query(
            "SELECT (native->>'approval_answer_id')::bigint FROM talk.messages
        WHERE turn_id=$1 AND role='user' AND jsonb_typeof(native->'approval_answer_id')='number'",
            &[&turn],
        )
        .await?;
    let answers: Vec<i64> = rows.iter().map(|r| r.get(0)).collect();
    grant::interrupted(tx, turn, &answers).await
}
