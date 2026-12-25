//! Stored one-shot approval grants in `permissions.call_grants`.

use std::time::SystemTime;

use serde_json::{Value, json};
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::permissions::ask::Act;
use crate::permissions::ask::todo::{Key, Kind};
use crate::permissions::decision;
use crate::permissions::passkey::Method;
use crate::permissions::policy::AllowRule;
use crate::settings;
use crate::store::{AgentId, StoreError, Transaction};

#[derive(Clone, Copy, Debug)]
pub struct ApprovalRef {
    pub answer_id: i64,
    pub card_id: Uuid,
    pub request_turn: Uuid,
}

#[derive(Clone, Debug)]
pub struct GrantCheck<'a> {
    pub agent: &'a AgentId,
    pub conversation: Uuid,
    pub content_version: &'a str,
    pub card_id: Uuid,
    pub summary: &'a str,
    pub answer_id: i64,
    pub action: &'a str,
    pub target: &'a str,
    pub revision: &'a str,
    pub decision_id: Option<i64>,
    pub consume: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrantRefusal {
    Mismatch(&'static str),
    Rejected,
    Unauthenticated(&'static str),
    Stale(&'static str),
    Revoked(&'static str),
    AlreadyUsed,
    Expired,
    DecisionWithdrawn,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedGrant {
    pub consumed: bool,
    pub request_turn: Option<Uuid>,
    pub allowed_decision_id: Option<i64>,
}

/// One use of a grant. A later answer or a later use of the same call has another time.
#[derive(Clone, Debug)]
pub struct Spent {
    pub answer: Option<i64>,
    version: String,
    at: SystemTime,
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

/// Records the owner's answer on an approval card outside a chat, and names it on the grant the answer made, if any.
pub(crate) async fn record_card(
    tx: &Transaction<'_>,
    agent: &AgentId,
    card: Uuid,
    once_key: Option<&str>,
    choice: &str,
    by: Option<&Value>,
    method: &Method,
) -> Result<(), StoreError> {
    let evidence =
        method.record(json!({"card": card, "version": once_key, "by": by, "forget": false}));
    let id: i64 = tx
        .query_one(
            "INSERT INTO permissions.decisions (agent_id, conversation_id, kind, what, choice, evidence)
             VALUES ($1, (SELECT conversation_id FROM permissions.call_grants
                 WHERE content_version = $2 AND used_at IS NULL AND revoked_at IS NULL),
                 'approval_answer', 'card', $3, $4) RETURNING decision_id",
            &[&agent.as_str(), &once_key, &choice, &Json(evidence)],
        )
        .await?
        .get(0);
    tx.execute(
        "UPDATE permissions.call_grants SET answer_id = $2
         WHERE content_version = $1 AND used_at IS NULL AND revoked_at IS NULL",
        &[&once_key, &id],
    )
    .await?;
    Ok(())
}

const GRANT: &str = "INSERT INTO permissions.call_grants (agent_id, conversation_id, content_version, summary, answer_id)
    VALUES ($1, $2, $3, CASE WHEN EXISTS (
        SELECT FROM permissions.decisions d WHERE d.decision_id=$5 AND d.kind='approval_answer'
          AND d.evidence->'forget'='true'::jsonb
    ) THEN encode(sha256(convert_to($4, 'UTF8')), 'hex') ELSE $4 END, $5)
    ON CONFLICT (conversation_id, content_version)
        DO UPDATE SET summary = excluded.summary, granted_at = now(), used_at = NULL,
            answer_id = excluded.answer_id, revoked_at = NULL";

const TAKE_WITH_ANSWER: &str = "UPDATE permissions.call_grants g SET used_at = clock_timestamp()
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
              AND d.evidence->>'method' IN ('button','passkey'))
          )))
    RETURNING g.answer_id, g.used_at";

const GIVE_BACK: &str = "UPDATE permissions.call_grants SET used_at = NULL
    WHERE conversation_id = $1 AND content_version = $2 AND used_at = $3 AND answer_id IS NOT DISTINCT FROM $4";

const STANDS: &str = "SELECT FROM permissions.call_grants
    WHERE conversation_id = $1 AND content_version = $2 AND used_at = $3 AND answer_id IS NOT DISTINCT FROM $4
      AND revoked_at IS NULL";

const ANSWER_ROW: &str = "SELECT d.agent_id, d.conversation_id, d.kind, d.choice, d.evidence
     FROM permissions.decisions d
     WHERE d.decision_id = $1 FOR SHARE";
const GRANT_ROW: &str =
    "SELECT g.summary, g.answer_id, g.used_at IS NOT NULL, g.revoked_at IS NOT NULL,
        NOT (starts_with(g.content_version, 'act:') OR g.granted_at > clock_timestamp() - interval '24 hours'),
        encode(sha256(convert_to($3, 'UTF8')), 'hex')
     FROM permissions.call_grants g
     WHERE g.conversation_id = $1 AND g.content_version = $2 FOR UPDATE";
const CONSUME_EXACT: &str =
    "UPDATE permissions.call_grants g SET used_at = clock_timestamp()
     WHERE g.conversation_id = $1 AND g.content_version = $2 AND g.answer_id = $3
       AND g.used_at IS NULL AND g.revoked_at IS NULL
       AND (starts_with(g.content_version, 'act:') OR g.granted_at > clock_timestamp() - interval '24 hours')";
const HAS_CARD_ANSWER: &str = "SELECT EXISTS (SELECT FROM permissions.decisions
     WHERE decision_id = $1 AND kind = 'approval_answer' AND evidence ->> 'card' = $2::uuid::text)";

const UNSPENT: &str = "SELECT EXISTS (SELECT FROM permissions.call_grants
     WHERE conversation_id = $1 AND content_version = $2 AND used_at IS NULL AND revoked_at IS NULL)";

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
    Ok(tx
        .query_opt(
            TAKE_WITH_ANSWER,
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
        .map(|row| Spent {
            answer: row.get(0),
            version: version.to_owned(),
            at: row.get(1),
        }))
}

/// Undoes `spent`, for a call that was never let run. The grant keeps its age, and one revoked meanwhile stays so.
pub(crate) async fn give_back(
    tx: &Transaction<'_>,
    conv: Uuid,
    spent: &Spent,
) -> Result<(), StoreError> {
    tx.execute(
        GIVE_BACK,
        &[&conv, &spent.version, &spent.at, &spent.answer],
    )
    .await?;
    Ok(())
}

/// Whether an approval of `version` was given and neither spent nor revoked.
pub async fn unspent(tx: &Transaction<'_>, conv: Uuid, version: &str) -> Result<bool, StoreError> {
    Ok(tx.query_one(UNSPENT, &[&conv, &version]).await?.get(0))
}

pub async fn has_card_answer(
    tx: &Transaction<'_>,
    answer_id: i64,
    card_id: Uuid,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(HAS_CARD_ANSWER, &[&answer_id, &card_id])
        .await?
        .get(0))
}

/// Checks a specific authenticated approval answer against the active grant for `(conversation, content_version)`.
/// When `consume` is true, atomically marks the grant used and writes an `allowed` decision row in the same tx.
pub async fn check_and_take<F>(
    tx: &Transaction<'_>,
    check: &GrantCheck<'_>,
    owner_admits: impl Fn(&str, &str) -> bool,
    turn_complete: F,
) -> Result<Result<CheckedGrant, GrantRefusal>, StoreError>
where
    F: AsyncFnOnce(&Transaction<'_>, Uuid, Uuid) -> Result<bool, StoreError>,
{
    if let Some(decision_id) = check.decision_id
        && !decision::standing_exists(tx, decision_id).await?
    {
        return Ok(Err(GrantRefusal::DecisionWithdrawn));
    }
    let Some(ans) = tx.query_opt(ANSWER_ROW, &[&check.answer_id]).await? else {
        return Ok(Err(GrantRefusal::Mismatch(
            "the approval answer was not found for this card",
        )));
    };
    let (ans_agent, ans_conv, ans_kind, ans_choice, evidence): (
        String,
        Option<Uuid>,
        String,
        String,
        Value,
    ) = (ans.get(0), ans.get(1), ans.get(2), ans.get(3), ans.get(4));
    if ans_agent != check.agent.as_str()
        || ans_conv != Some(check.conversation)
        || ans_kind != "approval_answer"
        || evidence["card"].as_str() != Some(&check.card_id.to_string())
        || evidence["version"].as_str() != Some(check.content_version)
    {
        return Ok(Err(GrantRefusal::Mismatch(
            "the approval answer does not match this card and revision",
        )));
    }
    if ans_choice == "reject" {
        return Ok(Err(GrantRefusal::Rejected));
    }
    if ans_choice != "approve" {
        return Ok(Err(GrantRefusal::Mismatch(
            "the answer did not approve the request",
        )));
    }
    if !matches!(evidence["method"].as_str(), Some("button" | "passkey")) {
        return Ok(Err(GrantRefusal::Unauthenticated(
            "the approval was not given by an explicit owner action",
        )));
    }
    let (Some(principal), Some(device)) = (
        evidence.pointer("/by/principal").and_then(Value::as_str),
        evidence.pointer("/by/device").and_then(Value::as_str),
    ) else {
        return Ok(Err(GrantRefusal::Unauthenticated(
            "the approval was not recorded from a registered owner device",
        )));
    };
    if !owner_admits(principal, device) {
        return Ok(Err(GrantRefusal::Unauthenticated(
            "the device that answered is not an admitted owner device",
        )));
    }
    let request_turn = evidence["request_turn"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok());
    if let Some(turn) = request_turn
        && !turn_complete(tx, check.conversation, turn).await?
    {
        return Ok(Err(GrantRefusal::Revoked(
            "the turn that requested this approval did not complete",
        )));
    }
    let Some(grant) = tx
        .query_opt(
            GRANT_ROW,
            &[&check.conversation, &check.content_version, &check.summary],
        )
        .await?
    else {
        return Ok(Err(GrantRefusal::Stale(
            "no active grant exists for this approval revision",
        )));
    };
    let (stored_summary, bound_answer, used, revoked, expired, summary_sha): (
        String,
        Option<i64>,
        bool,
        bool,
        bool,
        String,
    ) = (
        grant.get(0),
        grant.get(1),
        grant.get(2),
        grant.get(3),
        grant.get(4),
        grant.get(5),
    );
    if bound_answer != Some(check.answer_id) {
        return Ok(Err(GrantRefusal::Stale(
            "a newer answer replaced this approval",
        )));
    }
    if revoked {
        return Ok(Err(GrantRefusal::Revoked("the approval was revoked")));
    }
    if used {
        return Ok(Err(GrantRefusal::AlreadyUsed));
    }
    if expired {
        return Ok(Err(GrantRefusal::Expired));
    }
    let expected_summary = if evidence["forget"] == Value::Bool(true) {
        summary_sha.as_str()
    } else {
        check.summary
    };
    if stored_summary != expected_summary {
        return Ok(Err(GrantRefusal::Mismatch(
            "the approval summary does not match the current request",
        )));
    }
    if !check.consume {
        return Ok(Ok(CheckedGrant {
            consumed: false,
            request_turn,
            allowed_decision_id: None,
        }));
    }
    if tx
        .execute(
            CONSUME_EXACT,
            &[
                &check.conversation,
                &check.content_version,
                &check.answer_id,
            ],
        )
        .await?
        != 1
    {
        return Ok(Err(GrantRefusal::AlreadyUsed));
    }
    let allowed = decision::allowed(
        tx,
        check.agent,
        Some(check.conversation),
        &format!("{} {}", check.action, check.target),
        AllowRule::ApprovalGrant,
        json!({
            "card": check.card_id,
            "answer_id": check.answer_id,
            "action": check.action,
            "target": check.target,
            "revision": check.revision,
            "decision": check.decision_id,
        }),
        None,
    )
    .await?;
    Ok(Ok(CheckedGrant {
        consumed: true,
        request_turn,
        allowed_decision_id: Some(allowed.id()),
    }))
}

/// Whether this one use was neither revoked nor replaced by a later answer.
pub(crate) async fn stands(
    tx: &Transaction<'_>,
    conv: Uuid,
    spent: &Spent,
) -> Result<bool, StoreError> {
    let found = tx
        .query_opt(STANDS, &[&conv, &spent.version, &spent.at, &spent.answer])
        .await?;
    Ok(found.is_some())
}

pub async fn reopened(
    tx: &Transaction<'_>,
    card: Uuid,
    once_key: &str,
    summary: &str,
) -> Result<(), StoreError> {
    // A used grant is revoked as well: its call may not have been let run yet, and then gives it back.
    tx.execute(
        "UPDATE permissions.call_grants g SET revoked_at=clock_timestamp()
        FROM permissions.decisions d WHERE d.decision_id=g.answer_id AND d.kind='approval_answer'
          AND d.evidence->'card'=to_jsonb($1::uuid) AND g.revoked_at IS NULL",
        &[&card],
    )
    .await?;
    if once_key.starts_with("outward:") {
        tx.execute(
            "UPDATE permissions.call_grants SET revoked_at=clock_timestamp()
             WHERE content_version=$1 AND used_at IS NULL AND revoked_at IS NULL",
            &[&once_key],
        )
        .await?;
    }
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
               AND answer_id IS NULL AND revoked_at IS NULL",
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

/// Takes back a yes to the act of this key: its question is asked again, or the owner now answers otherwise. A used one
/// as well, as in [`reopened`].
pub(crate) async fn revoke_act(
    tx: &Transaction<'_>,
    conversation: Uuid,
    key: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE permissions.call_grants SET revoked_at=clock_timestamp()
         WHERE conversation_id=$1 AND content_version=$2 AND revoked_at IS NULL",
        &[&conversation, &key],
    )
    .await?;
    Ok(())
}

/// Only an explicit answer that closed a clarification can grant its named act, and only from an owner device, as on an
/// approval card. From any other client, and while an approval needs a passkey (lina#84), the answer counts, but the act
/// asks on its own card. Any other answer from an owner device takes a yes to the act back.
pub(crate) async fn grant_act(
    tx: &Transaction<'_>,
    agent: &AgentId,
    answer: &str,
    act: Option<(Uuid, Act)>,
    owner_device: bool,
) -> Result<(), StoreError> {
    let Some((conversation, act)) = act.filter(|_| owner_device) else {
        return Ok(());
    };
    if !act.approves(answer) {
        revoke_act(tx, conversation, &act.key).await
    } else if settings::passkey_approvals(tx).await? {
        Ok(())
    } else {
        grant(tx, agent, conversation, &act.key, &act.what, None).await
    }
}
