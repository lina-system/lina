//! Project milestones and their surviving evidence, under the transaction's agent scope.

use std::time::SystemTime;

use crate::store::{StoreError, Transaction};
use tokio_postgres::Row;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MilestoneId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimId(pub Uuid);

pub struct Milestone<'a> {
    pub project_page_id: i64,
    pub deliverable: &'a str,
    pub kind: &'a str,
    pub occurrence: i32,
}

#[derive(Debug)]
pub struct Candidate {
    pub id: MilestoneId,
    pub deliverable: String,
    pub kind: String,
    pub occurrence: i32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Due {
    Time {
        at: SystemTime,
        zone: String,
    },
    /// ISO calendar date, with no assumed time of day.
    Date(String),
    Unknown,
}

pub struct Correction<'a> {
    pub due: Due,
    pub line_id: i64,
    pub origin_key: &'a str,
    pub source_key: &'a str,
}

#[derive(Debug)]
pub struct Change {
    /// The scope's event that recorded this claim. Absent when replaying one replaced before events were kept.
    pub seq: Option<i64>,
    pub claim: ClaimId,
    pub replayed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Claim {
    pub id: ClaimId,
    pub due: Due,
    pub state: String,
}

/// Match the complete project key, optionally creating it on a visible page.
pub async fn milestone_for(
    tx: &Transaction<'_>,
    key: Milestone<'_>,
    make: bool,
) -> Result<Option<MilestoneId>, StoreError> {
    let row = tx
        .query_one(
            "SELECT memory.milestone_for($1,$2,$3,$4,$5)",
            &[
                &key.project_page_id,
                &key.deliverable,
                &key.kind,
                &key.occurrence,
                &make,
            ],
        )
        .await?;
    Ok(row.get::<_, Option<Uuid>>(0).map(MilestoneId))
}

/// Leave missing fields unconstrained so callers can detect ambiguous references.
pub async fn candidates(
    tx: &Transaction<'_>,
    page_slug: &str,
    deliverable: Option<&str>,
    kind: Option<&str>,
) -> Result<Vec<Candidate>, StoreError> {
    let rows = tx
        .query(
            "SELECT milestone_id, deliverable, kind, occurrence FROM memory.milestone_candidates($1,$2,$3)",
            &[&page_slug, &deliverable, &kind],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Candidate {
            id: MilestoneId(r.get(0)),
            deliverable: r.get(1),
            kind: r.get(2),
            occurrence: r.get(3),
        })
        .collect())
}

/// Replace only this milestone's value, or recover a previous write by source key.
pub async fn correct(
    tx: &Transaction<'_>,
    id: MilestoneId,
    correction: Correction<'_>,
) -> Result<Change, StoreError> {
    let (at, date, zone) = match correction.due {
        Due::Time { at, zone } => (Some(at), None, Some(zone)),
        Due::Date(date) => (None, Some(date), None),
        Due::Unknown => (None, None, None),
    };
    let row = tx.query_one(
        "SELECT seq, claim, replayed FROM memory.correct_milestone($1,$2,$3::text::date,$4,$5,$6,$7)",
        &[&id.0, &at, &date, &zone, &correction.line_id, &correction.origin_key, &correction.source_key],
    ).await?;
    Ok(Change {
        seq: row.get(0),
        claim: ClaimId(row.get(1)),
        replayed: row.get(2),
    })
}

/// Attach a new line to the exact current claim. Stale, hidden and duplicate inputs add nothing.
pub async fn support(
    tx: &Transaction<'_>,
    claim: ClaimId,
    line_id: i64,
    origin_key: &str,
) -> Result<bool, StoreError> {
    Ok(tx
        .query_one(
            "SELECT memory.support_claim($1,$2,$3)",
            &[&claim.0, &line_id, &origin_key],
        )
        .await?
        .get(0))
}

fn claim(row: Row) -> Claim {
    let due = match row.get::<_, Option<SystemTime>>(1) {
        Some(at) => Due::Time {
            at,
            zone: row.get(3),
        },
        None => row
            .get::<_, Option<String>>(2)
            .map_or(Due::Unknown, Due::Date),
    };
    Claim {
        id: ClaimId(row.get(0)),
        due,
        state: row.get(4),
    }
}

/// Read the surviving claim as known at the cutoff, without locking it.
pub async fn due_at(
    tx: &Transaction<'_>,
    id: MilestoneId,
    known_at: SystemTime,
) -> Result<Option<Claim>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT claim_id, due_at, to_char(due_date,'YYYY-MM-DD'), zone, state
         FROM memory.milestone_due($1,$2)",
            &[&id.0, &known_at],
        )
        .await?
        .map(claim))
}

/// Keep the current claim, and its scope, locked for the remainder of the caller's transaction.
pub async fn current(tx: &Transaction<'_>, id: MilestoneId) -> Result<Option<Claim>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT claim_id, due_at, to_char(due_date,'YYYY-MM-DD'), zone, state
         FROM memory.current_milestone($1)",
            &[&id.0],
        )
        .await?
        .map(claim))
}
