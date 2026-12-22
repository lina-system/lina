//! Versioned Memory findings, library change proposals, owner custom-skill offers, and Brain
//! knowledge refinements produced by learning reviews (lina#155).

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

const LIST_ACTIVE_SUMMARIES: &str =
    "SELECT f.finding_id, f.finding_key, f.current_version, v.summary,
            coalesce((
                SELECT array_agg(DISTINCT fvs.span_id ORDER BY fvs.span_id)
                FROM memory.finding_version_spans AS fvs
                WHERE fvs.finding_id = f.finding_id
                  AND fvs.agent_id = f.agent_id
                  AND (
                      fvs.version = f.current_version
                      OR (
                          fvs.version = 1
                          AND f.finding_key <> ('withdrawn:' || f.finding_id::text)
                      )
                  )
            ), '{}') AS span_ids
    FROM memory.findings AS f
    JOIN memory.finding_versions AS v
      ON v.finding_id = f.finding_id AND v.version = f.current_version
    WHERE f.status = 'active'
    ORDER BY f.updated_at DESC, f.finding_id
    LIMIT 20";

const SAVE_FINDING: &str = "SELECT outcome, finding_id, version
    FROM memory.save_finding($1, $2, $3, $4, $5)";

const EDIT_PASSAGE: &str = "SELECT outcome, version
    FROM memory.edit_finding_passage($1, $2, $3, $4, $5)";

const REVERT_PASSAGE: &str = "SELECT outcome, version, conflict_passage
    FROM memory.revert_finding_passage($1, $2, $3)";

const READ_VERSION: &str = "SELECT finding_id, version, author, title, summary, previous_summary,
        when_applies, steps, checks, limits, rationale, passages, changed_passages, withdrawn
    FROM memory.read_finding_version($1, $2)";

const DIFF_VERSIONS: &str = "SELECT memory.diff_finding_versions($1, $2, $3)";

const RESTORE_VERSION: &str = "SELECT outcome, version
    FROM memory.restore_finding_version($1, $2)";

const UPSERT_PROPOSAL: &str = "SELECT proposal_id, created, needs_card, state, review_count
    FROM learning.upsert_proposal($1, $2, $3, $4, $5, $6, $7, $8, $9)";

const AGENTS_WITH_PENDING_PROPOSALS: &str =
    "SELECT agent_id FROM learning.agents_with_pending_proposals() AS agent_id";

const PENDING_PUBLIC_PROPOSALS: &str = "SELECT proposal_id, finding_id, target_repo, title, body
    FROM learning.pending_public_proposals()";

const LOCK_PENDING_PUBLIC_PROPOSAL: &str =
    "SELECT proposal_id, finding_id, target_repo, title, body
    FROM learning.lock_pending_public_proposal($1)";

const ATTACH_PROPOSAL_CARD: &str = "SELECT learning.attach_proposal_card($1, $2)";

const OFFER_CUSTOM_SKILL: &str = "SELECT learning.offer_custom_skill($1, $2, $3, $4, $5)";

const APPLY_KNOWLEDGE: &str = "SELECT outcome, line_id
    FROM memory.apply_learned_knowledge($1, $2::text::date, $3, $4, $5, $6)";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingSummary {
    pub finding_id: Uuid,
    pub finding_key: String,
    pub version: i32,
    pub summary: String,
    #[serde(default)]
    pub span_ids: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingRef {
    pub finding_id: Uuid,
    pub base_version: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PassageInput {
    pub id: String,
    pub field: String,
    pub text: String,
    #[serde(default)]
    pub spans: Vec<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalOutput {
    pub kind: String,
    pub repo: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub public: bool,
    pub title: String,
    #[serde(default)]
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomSkillOfferOutput {
    pub name: String,
    pub summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnowledgeOutput {
    pub page_slug: String,
    pub at: String,
    pub text: String,
    #[serde(default)]
    pub replaces: Option<i64>,
    #[serde(default)]
    pub compiled: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingOutput {
    #[serde(default)]
    pub finding_key: Option<String>,
    pub title: String,
    pub summary: String,
    #[serde(default)]
    pub when_applies: String,
    #[serde(default)]
    pub steps: Vec<String>,
    #[serde(default)]
    pub checks: Vec<String>,
    #[serde(default)]
    pub limits: Vec<String>,
    #[serde(default)]
    pub spans: Vec<i64>,
    #[serde(default)]
    pub evidence_ids: Vec<i64>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub notebook_ids: Vec<Uuid>,
    #[serde(default)]
    pub passages: Vec<PassageInput>,
    #[serde(default)]
    pub refines: Option<FindingRef>,
    #[serde(default)]
    pub proposal: Option<ProposalOutput>,
    #[serde(default)]
    pub custom_skill: Option<CustomSkillOfferOutput>,
    #[serde(default)]
    pub knowledge: Option<KnowledgeOutput>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindingVersion {
    pub finding_id: Uuid,
    pub version: i32,
    pub author: String,
    pub title: String,
    pub summary: String,
    pub previous_summary: Option<String>,
    pub when_applies: String,
    pub steps: Vec<String>,
    pub checks: Vec<String>,
    pub limits: Vec<String>,
    pub rationale: String,
    pub passages: Value,
    pub changed_passages: Vec<String>,
    pub withdrawn: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved { finding_id: Uuid, version: i32 },
    Refined { finding_id: Uuid, version: i32 },
    InsufficientSpans,
    MissingSpan,
    MissingFinding,
    StaleVersion,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditOutcome {
    Edited { version: i32 },
    MissingFinding,
    StaleVersion,
    Invalid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RevertOutcome {
    Reverted { version: i32 },
    Conflict { version: i32, passage: String },
    NoChange { version: i32 },
    MissingFinding,
    MissingVersion,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    Restored { version: i32 },
    MissingFinding,
    MissingVersion,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProposalOutcome {
    pub proposal_id: Uuid,
    pub created: bool,
    pub needs_card: bool,
    pub state: String,
    pub review_count: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPublicProposal {
    pub proposal_id: Uuid,
    pub finding_id: Uuid,
    pub target_repo: String,
    pub title: String,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KnowledgeOutcome {
    pub outcome: String,
    pub line_id: Option<i64>,
}

/// Canonical finding key derived from an explicit key or a normalized title.
pub fn normalize_key(explicit: Option<&str>, title: &str) -> String {
    let raw = explicit.filter(|s| !s.trim().is_empty()).unwrap_or(title);
    let mut out = String::new();
    let mut last_dash = false;
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() {
            for low in ch.to_lowercase() {
                out.push(low);
            }
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() {
        "finding".to_owned()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// Builds the structured `passages` JSONB array for `memory.save_finding`.
pub(super) fn build_passages(finding: &FindingOutput, rationale: &str) -> Value {
    let mut items = Vec::new();
    if !finding.passages.is_empty() {
        for p in &finding.passages {
            let span_ids = if p.spans.is_empty() {
                &finding.spans
            } else {
                &p.spans
            };
            items.push(json!({
                "id": p.id.trim(),
                "field": p.field.trim(),
                "text": p.text.trim(),
                "by": "review",
                "span_ids": span_ids,
            }));
        }
    } else {
        items.push(json!({
            "id": "summary",
            "field": "summary",
            "text": finding.summary.trim(),
            "by": "review",
            "span_ids": finding.spans,
        }));
        if !finding.when_applies.trim().is_empty() {
            items.push(json!({
                "id": "when_applies",
                "field": "when_applies",
                "text": finding.when_applies.trim(),
                "by": "review",
                "span_ids": finding.spans,
            }));
        }
        for (idx, step) in finding.steps.iter().enumerate() {
            let text = step.trim();
            if !text.is_empty() {
                items.push(json!({
                    "id": format!("step:{}", idx + 1),
                    "field": "step",
                    "text": text,
                    "by": "review",
                    "span_ids": finding.spans,
                }));
            }
        }
        for (idx, check) in finding.checks.iter().enumerate() {
            let text = check.trim();
            if !text.is_empty() {
                items.push(json!({
                    "id": format!("check:{}", idx + 1),
                    "field": "check",
                    "text": text,
                    "by": "review",
                    "span_ids": finding.spans,
                }));
            }
        }
        for (idx, limit) in finding.limits.iter().enumerate() {
            let text = limit.trim();
            if !text.is_empty() {
                items.push(json!({
                    "id": format!("limit:{}", idx + 1),
                    "field": "limit",
                    "text": text,
                    "by": "review",
                    "span_ids": finding.spans,
                }));
            }
        }
    }
    if !rationale.trim().is_empty()
        && !items
            .iter()
            .any(|v| v.get("field").and_then(Value::as_str) == Some("rationale"))
    {
        items.push(json!({
            "id": "rationale",
            "field": "rationale",
            "text": rationale.trim(),
            "by": "review",
            "span_ids": finding.spans,
        }));
    }
    Value::Array(items)
}

pub(super) async fn list_active_summaries(
    tx: &Transaction<'_>,
) -> Result<Vec<FindingSummary>, StoreError> {
    let rows = tx.query(LIST_ACTIVE_SUMMARIES, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| FindingSummary {
            finding_id: row.get(0),
            finding_key: row.get(1),
            version: row.get(2),
            summary: row.get(3),
            span_ids: row.get(4),
        })
        .collect())
}

pub(super) async fn save_finding(
    tx: &Transaction<'_>,
    key: &str,
    review_id: Option<Uuid>,
    title: &str,
    passages: &Value,
    base_version: Option<i32>,
) -> Result<SaveOutcome, StoreError> {
    let row = tx
        .query_one(
            SAVE_FINDING,
            &[&key, &review_id, &title, passages, &base_version],
        )
        .await?;
    let outcome: &str = row.get(0);
    let finding_id: Option<Uuid> = row.get(1);
    let version: Option<i32> = row.get(2);
    Ok(match (outcome, finding_id, version) {
        ("saved", Some(finding_id), Some(version)) => SaveOutcome::Saved {
            finding_id,
            version,
        },
        ("refined", Some(finding_id), Some(version)) => SaveOutcome::Refined {
            finding_id,
            version,
        },
        ("insufficient_spans", _, _) => SaveOutcome::InsufficientSpans,
        ("missing_span", _, _) => SaveOutcome::MissingSpan,
        ("missing_finding", _, _) => SaveOutcome::MissingFinding,
        ("stale_version", _, _) => SaveOutcome::StaleVersion,
        _ => SaveOutcome::Invalid,
    })
}

pub async fn edit_passage(
    tx: &Transaction<'_>,
    finding_id: Uuid,
    base_version: i32,
    passage_id: &str,
    field: &str,
    new_text: &str,
) -> Result<EditOutcome, StoreError> {
    let row = tx
        .query_one(
            EDIT_PASSAGE,
            &[&finding_id, &base_version, &passage_id, &field, &new_text],
        )
        .await?;
    let outcome: &str = row.get(0);
    let version: Option<i32> = row.get(1);
    Ok(match (outcome, version) {
        ("edited", Some(version)) => EditOutcome::Edited { version },
        ("missing_finding", _) => EditOutcome::MissingFinding,
        ("stale_version", _) => EditOutcome::StaleVersion,
        _ => EditOutcome::Invalid,
    })
}

pub async fn revert_passage(
    tx: &Transaction<'_>,
    finding_id: Uuid,
    from_version: i32,
    passage_id: &str,
) -> Result<RevertOutcome, StoreError> {
    let row = tx
        .query_one(REVERT_PASSAGE, &[&finding_id, &from_version, &passage_id])
        .await?;
    let outcome: &str = row.get(0);
    let version: Option<i32> = row.get(1);
    let conflict: Option<String> = row.get(2);
    Ok(match (outcome, version, conflict) {
        ("reverted", Some(version), _) => RevertOutcome::Reverted { version },
        ("conflict", Some(version), Some(passage)) => RevertOutcome::Conflict { version, passage },
        ("no_change", Some(version), _) => RevertOutcome::NoChange { version },
        ("missing_finding", _, _) => RevertOutcome::MissingFinding,
        _ => RevertOutcome::MissingVersion,
    })
}

pub async fn read_version(
    tx: &Transaction<'_>,
    finding_id: Uuid,
    version: i32,
) -> Result<Option<FindingVersion>, StoreError> {
    let Some(row) = tx.query_opt(READ_VERSION, &[&finding_id, &version]).await? else {
        return Ok(None);
    };
    Ok(Some(FindingVersion {
        finding_id: row.get(0),
        version: row.get(1),
        author: row.get(2),
        title: row.get(3),
        summary: row.get(4),
        previous_summary: row.get(5),
        when_applies: row.get(6),
        steps: row.get(7),
        checks: row.get(8),
        limits: row.get(9),
        rationale: row.get(10),
        passages: row.get(11),
        changed_passages: row.get(12),
        withdrawn: row.get(13),
    }))
}

pub async fn diff_versions(
    tx: &Transaction<'_>,
    finding_id: Uuid,
    from_version: i32,
    to_version: i32,
) -> Result<Option<Value>, StoreError> {
    let row = tx
        .query_one(DIFF_VERSIONS, &[&finding_id, &from_version, &to_version])
        .await?;
    Ok(row.get(0))
}

pub async fn restore_version(
    tx: &Transaction<'_>,
    finding_id: Uuid,
    target_version: i32,
) -> Result<RestoreOutcome, StoreError> {
    let row = tx
        .query_one(RESTORE_VERSION, &[&finding_id, &target_version])
        .await?;
    let outcome: &str = row.get(0);
    let version: Option<i32> = row.get(1);
    Ok(match (outcome, version) {
        ("restored", Some(version)) => RestoreOutcome::Restored { version },
        ("missing_finding", _) => RestoreOutcome::MissingFinding,
        _ => RestoreOutcome::MissingVersion,
    })
}

pub(super) async fn upsert_proposal(
    tx: &Transaction<'_>,
    finding_id: Uuid,
    proposal: &ProposalOutput,
    review_id: Uuid,
    span_ids: &[i64],
) -> Result<ProposalOutcome, StoreError> {
    let row = tx
        .query_one(
            UPSERT_PROPOSAL,
            &[
                &finding_id,
                &proposal.kind.trim(),
                &proposal.repo.trim(),
                &proposal.path.as_deref(),
                &proposal.public,
                &proposal.title.trim(),
                &proposal.body,
                &review_id,
                &span_ids,
            ],
        )
        .await?;
    Ok(ProposalOutcome {
        proposal_id: row.get(0),
        created: row.get(1),
        needs_card: row.get(2),
        state: row.get(3),
        review_count: row.get(4),
    })
}

pub async fn agents_with_pending_proposals(
    tx: &Transaction<'_>,
) -> Result<Vec<crate::store::AgentId>, StoreError> {
    let rows = tx.query(AGENTS_WITH_PENDING_PROPOSALS, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| crate::store::AgentId::new(row.get::<_, String>(0)))
        .collect())
}

pub async fn pending_public_proposals(
    tx: &Transaction<'_>,
) -> Result<Vec<PendingPublicProposal>, StoreError> {
    let rows = tx.query(PENDING_PUBLIC_PROPOSALS, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| PendingPublicProposal {
            proposal_id: row.get(0),
            finding_id: row.get(1),
            target_repo: row.get(2),
            title: row.get(3),
            body: row.get(4),
        })
        .collect())
}

pub async fn lock_pending_public_proposal(
    tx: &Transaction<'_>,
    proposal_id: Uuid,
) -> Result<Option<PendingPublicProposal>, StoreError> {
    let Some(row) = tx
        .query_opt(LOCK_PENDING_PUBLIC_PROPOSAL, &[&proposal_id])
        .await?
    else {
        return Ok(None);
    };
    Ok(Some(PendingPublicProposal {
        proposal_id: row.get(0),
        finding_id: row.get(1),
        target_repo: row.get(2),
        title: row.get(3),
        body: row.get(4),
    }))
}

pub async fn attach_proposal_card(
    tx: &Transaction<'_>,
    proposal_id: Uuid,
    todo_id: Uuid,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(ATTACH_PROPOSAL_CARD, &[&proposal_id, &todo_id])
        .await?
        .get(0))
}

pub(super) async fn offer_custom_skill(
    tx: &Transaction<'_>,
    finding_id: Uuid,
    finding_version: i32,
    review_id: Uuid,
    offer: &CustomSkillOfferOutput,
) -> Result<Uuid, StoreError> {
    Ok(tx
        .query_one(
            OFFER_CUSTOM_SKILL,
            &[
                &finding_id,
                &finding_version,
                &review_id,
                &offer.name.trim(),
                &offer.summary.trim(),
            ],
        )
        .await?
        .get(0))
}

pub(super) async fn apply_knowledge(
    tx: &Transaction<'_>,
    knowledge: &KnowledgeOutput,
    spans: &[i64],
) -> Result<KnowledgeOutcome, StoreError> {
    let Ok(date) = NaiveDate::parse_from_str(knowledge.at.trim(), "%Y-%m-%d") else {
        return Ok(KnowledgeOutcome {
            outcome: "invalid_date".to_owned(),
            line_id: None,
        });
    };
    let date_str = date.format("%Y-%m-%d").to_string();
    let row = tx
        .query_one(
            APPLY_KNOWLEDGE,
            &[
                &knowledge.page_slug.trim(),
                &date_str,
                &knowledge.text.trim(),
                &spans,
                &knowledge.replaces,
                &knowledge.compiled.as_deref(),
            ],
        )
        .await?;
    Ok(KnowledgeOutcome {
        outcome: row.get(0),
        line_id: row.get(1),
    })
}
