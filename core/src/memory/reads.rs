//! Receipts of what memory a turn or a run brief received (`memory.reads`, docs/core/pages.md).

use std::time::SystemTime;

use uuid::Uuid;

use crate::memory::briefing::RuleReceipt;
use crate::store::{StoreError, Transaction};

const RECORD_BRIEFING: &str = "INSERT INTO memory.reads (turn_id, via, line_id)
    SELECT $1, 'briefing', id
    FROM unnest($2::bigint[]) AS id
    WHERE memory.line_readable(id)
    ON CONFLICT DO NOTHING";

const RECORD_LINES: &str = "INSERT INTO memory.reads (turn_id, run_id, via, line_id)
    SELECT $1, $2, $3, id
    FROM unnest($4::bigint[]) AS id
    WHERE memory.line_readable(id)
    ON CONFLICT DO NOTHING";

const RECORD_SPAN: &str = "INSERT INTO memory.reads (turn_id, run_id, via, span_id)
    SELECT $1, $2, $3, $4
    WHERE memory.span_readable($4)
    ON CONFLICT DO NOTHING";

const RECORD_SKILL: &str = "INSERT INTO memory.reads (turn_id, run_id, via, skill, skill_version)
    VALUES ($1, $2, 'skill', $3, $4)
    ON CONFLICT DO NOTHING";

const RECORD_RULES: &str =
    "INSERT INTO memory.reads (turn_id, run_id, via, rule_id, rule_version, words)
    SELECT $1, $2, 'rule', r.rule_id, r.rule_version, r.words
    FROM unnest($3::uuid[], $4::integer[], $5::text[]) AS r(rule_id, rule_version, words)
    WHERE memory.rule_readable(r.rule_id, r.rule_version)
    ON CONFLICT DO NOTHING";

const RECORD_INNER: &str =
    "INSERT INTO memory.reads (turn_id, via, inner_id, words, source_message_id)
    SELECT $1, 'inner', n.inner_id, n.words, n.source_message_id
    FROM unnest($2::text[], $3::text[], $4::bigint[]) AS n(inner_id, words, source_message_id)
    ON CONFLICT DO NOTHING";

const RECORD_FINDINGS: &str =
    "INSERT INTO memory.reads (turn_id, run_id, via, finding_id, finding_version)
    SELECT $1, $2, $3, f.finding_id, f.finding_version
    FROM unnest($4::uuid[], $5::integer[]) AS f(finding_id, finding_version)
    WHERE memory.finding_readable(f.finding_id, f.finding_version)
    ON CONFLICT DO NOTHING";

const RECORD_SUMMARIES: &str = "INSERT INTO memory.reads (turn_id, run_id, via, summary_id)
    SELECT $1, $2, 'summary', s.summary_id
    FROM memory.summaries AS s
    WHERE s.summary_id = ANY($3::bigint[])
    ON CONFLICT DO NOTHING";

const GOAL_RULES: &str =
    "SELECT goal_id, turn_id, run_id, rule_id, rule_version, words, received_at
    FROM memory.goal_rule_reads
    WHERE goal_id = $1
    ORDER BY received_at, rule_id, rule_version";

const RECEIVED_SPANS: &str = "SELECT via, line_id, span_id, source_id, passage
    FROM memory.received_spans($1)
    ORDER BY via, line_id NULLS FIRST, span_id";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Turn(Uuid),
    Run(Uuid),
}

impl Target {
    fn ids(self) -> (Option<Uuid>, Option<Uuid>) {
        match self {
            Self::Turn(id) => (Some(id), None),
            Self::Run(id) => (None, Some(id)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InnerNote {
    pub id: String,
    pub words: String,
    pub source_message: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalRuleRead {
    pub goal_id: Uuid,
    pub turn_id: Option<Uuid>,
    pub run_id: Option<Uuid>,
    pub rule_id: Uuid,
    pub rule_version: i32,
    pub words: String,
    pub received_at: SystemTime,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceivedSpan {
    pub via: String,
    pub line_id: Option<i64>,
    pub span_id: i64,
    pub source_id: i64,
    pub passage: String,
}

pub async fn record_briefing(
    tx: &Transaction<'_>,
    turn: Uuid,
    line_ids: &[i64],
) -> Result<(), StoreError> {
    if line_ids.is_empty() {
        return Ok(());
    }
    tx.execute(RECORD_BRIEFING, &[&turn, &line_ids]).await?;
    Ok(())
}

pub async fn record_lines(
    tx: &Transaction<'_>,
    target: Target,
    via: &str,
    line_ids: &[i64],
) -> Result<(), StoreError> {
    if line_ids.is_empty() {
        return Ok(());
    }
    let (turn_id, run_id) = target.ids();
    tx.execute(RECORD_LINES, &[&turn_id, &run_id, &via, &line_ids])
        .await?;
    Ok(())
}

pub async fn record_span(
    tx: &Transaction<'_>,
    target: Target,
    via: &str,
    span_id: i64,
) -> Result<(), StoreError> {
    let (turn_id, run_id) = target.ids();
    tx.execute(RECORD_SPAN, &[&turn_id, &run_id, &via, &span_id])
        .await?;
    Ok(())
}

pub async fn record_skill(
    tx: &Transaction<'_>,
    target: Target,
    skill: &str,
    version: &str,
) -> Result<(), StoreError> {
    if skill.trim().is_empty() || version.trim().is_empty() {
        return Ok(());
    }
    let (turn_id, run_id) = target.ids();
    tx.execute(RECORD_SKILL, &[&turn_id, &run_id, &skill, &version])
        .await?;
    Ok(())
}

pub async fn record_rules(
    tx: &Transaction<'_>,
    target: Target,
    rules: &[RuleReceipt],
) -> Result<(), StoreError> {
    if rules.is_empty() {
        return Ok(());
    }
    let (turn_id, run_id) = target.ids();
    let rule_ids: Vec<Uuid> = rules.iter().map(|r| r.rule_id).collect();
    let versions: Vec<i32> = rules.iter().map(|r| r.version).collect();
    let words: Vec<&str> = rules.iter().map(|r| r.words.as_str()).collect();
    tx.execute(
        RECORD_RULES,
        &[&turn_id, &run_id, &rule_ids, &versions, &words],
    )
    .await?;
    Ok(())
}

pub async fn record_inner(
    tx: &Transaction<'_>,
    turn: Uuid,
    notes: &[InnerNote],
) -> Result<(), StoreError> {
    if notes.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = notes.iter().map(|n| n.id.as_str()).collect();
    let words: Vec<&str> = notes.iter().map(|n| n.words.as_str()).collect();
    let sources: Vec<Option<i64>> = notes.iter().map(|n| n.source_message).collect();
    tx.execute(RECORD_INNER, &[&turn, &ids, &words, &sources])
        .await?;
    Ok(())
}

pub async fn record_findings(
    tx: &Transaction<'_>,
    target: Target,
    via: &str,
    findings: &[(Uuid, i32)],
) -> Result<(), StoreError> {
    if findings.is_empty() {
        return Ok(());
    }
    let (turn_id, run_id) = target.ids();
    let ids: Vec<Uuid> = findings.iter().map(|(id, _)| *id).collect();
    let versions: Vec<i32> = findings.iter().map(|(_, v)| *v).collect();
    tx.execute(RECORD_FINDINGS, &[&turn_id, &run_id, &via, &ids, &versions])
        .await?;
    Ok(())
}

pub async fn record_summaries(
    tx: &Transaction<'_>,
    target: Target,
    summary_ids: &[i64],
) -> Result<(), StoreError> {
    if summary_ids.is_empty() {
        return Ok(());
    }
    let (turn_id, run_id) = target.ids();
    tx.execute(RECORD_SUMMARIES, &[&turn_id, &run_id, &summary_ids])
        .await?;
    Ok(())
}

pub async fn goal_rules(tx: &Transaction<'_>, goal: Uuid) -> Result<Vec<GoalRuleRead>, StoreError> {
    let rows = tx.query(GOAL_RULES, &[&goal]).await?;
    Ok(rows
        .iter()
        .map(|row| GoalRuleRead {
            goal_id: row.get(0),
            turn_id: row.get(1),
            run_id: row.get(2),
            rule_id: row.get(3),
            rule_version: row.get(4),
            words: row.get(5),
            received_at: row.get(6),
        })
        .collect())
}

pub async fn received_spans(
    tx: &Transaction<'_>,
    turn: Uuid,
) -> Result<Vec<ReceivedSpan>, StoreError> {
    let rows = tx.query(RECEIVED_SPANS, &[&turn]).await?;
    Ok(rows
        .iter()
        .map(|row| ReceivedSpan {
            via: row.get(0),
            line_id: row.get(1),
            span_id: row.get(2),
            source_id: row.get(3),
            passage: row.get(4),
        })
        .collect())
}
