use std::time::SystemTime;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

#[derive(Clone, Debug)]
pub struct Expectation {
    pub keeper: AgentId,
    pub routine_id: Uuid,
    pub revision: i64,
    pub account_id: i64,
    pub zone: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub output: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Missing,
    Held,
    Unrecoverable,
    Complete(i64),
    Backfilled(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gap {
    MissingValue,
    ReadFailed,
    Unrecoverable,
}

async fn binding(tx: &Transaction<'_>, e: &Expectation) -> Result<Option<i64>, StoreError> {
    let sql = "SELECT id FROM memory.routine_bindings
        WHERE routine_id = $1 AND revision = $2 AND agent_id = $3 AND account_id = $4
          AND zone = $5 AND output = $6 AND holder = 'owner'";
    Ok(tx
        .query_opt(
            sql,
            &[
                &e.routine_id,
                &e.revision,
                &e.keeper.as_str(),
                &e.account_id,
                &e.zone,
                &e.output,
            ],
        )
        .await?
        .map(|r| r.get(0)))
}

pub async fn expect(tx: &Transaction<'_>, e: &Expectation) -> Result<Status, StoreError> {
    let Some(id) = binding(tx, e).await? else {
        return Ok(Status::Held);
    };
    if e.end <= e.start || e.output.trim().is_empty() {
        return Ok(Status::Held);
    }
    let sql = "INSERT INTO memory.routine_periods (binding_id, agent_id, starts_at, ends_at)
        SELECT b.id, b.agent_id, $2, $3 FROM memory.routine_bindings b
        WHERE b.id = $1 ON CONFLICT DO NOTHING";
    tx.execute(
        sql,
        &[&id, &SystemTime::from(e.start), &SystemTime::from(e.end)],
    )
    .await?;
    status(tx, e).await
}

async fn period(tx: &Transaction<'_>, e: &Expectation) -> Result<Option<i64>, StoreError> {
    let Some(id) = binding(tx, e).await? else {
        return Ok(None);
    };
    let sql = "SELECT id FROM memory.routine_periods
        WHERE binding_id = $1 AND starts_at = $2 AND ends_at = $3 FOR UPDATE";
    Ok(tx
        .query_opt(
            sql,
            &[&id, &SystemTime::from(e.start), &SystemTime::from(e.end)],
        )
        .await?
        .map(|r| r.get(0)))
}

pub async fn status(tx: &Transaction<'_>, e: &Expectation) -> Result<Status, StoreError> {
    let Some(id) = period(tx, e).await? else {
        return Ok(Status::Held);
    };
    read(tx, id).await
}

async fn read(tx: &Transaction<'_>, id: i64) -> Result<Status, StoreError> {
    let row = tx
        .query_one(
            "SELECT r.id, r.backfilled, p.gap, memory.source_is_live(r.source_id)
        FROM memory.routine_periods p LEFT JOIN memory.routine_records r ON r.period_id = p.id
        WHERE p.id = $1",
            &[&id],
        )
        .await?;
    Ok(match row.get::<_, Option<i64>>(0) {
        Some(_) if !row.get::<_, bool>(3) => Status::Held,
        Some(record) if row.get(1) => Status::Backfilled(record),
        Some(record) => Status::Complete(record),
        None if row.get::<_, Option<&str>>(2) == Some("unrecoverable") => Status::Unrecoverable,
        None => Status::Missing,
    })
}

pub async fn mark_missing(
    tx: &Transaction<'_>,
    e: &Expectation,
    gap: Gap,
) -> Result<Status, StoreError> {
    let Some(id) = period(tx, e).await? else {
        return Ok(Status::Held);
    };
    let state = read(tx, id).await?;
    if state != Status::Missing {
        return Ok(state);
    }
    let reason = match gap {
        Gap::MissingValue => "missing_value",
        Gap::ReadFailed => "read_failed",
        Gap::Unrecoverable => "unrecoverable",
    };
    tx.execute(
        "UPDATE memory.routine_periods SET gap = $2 WHERE id = $1",
        &[&id, &reason],
    )
    .await?;
    read(tx, id).await
}

pub async fn record(
    tx: &Transaction<'_>,
    e: &Expectation,
    turn_id: Uuid,
    source_id: i64,
    value: i64,
) -> Result<Status, StoreError> {
    let Some(id) = period(tx, e).await? else {
        return Ok(Status::Held);
    };
    let sql = "INSERT INTO memory.routine_records (period_id, agent_id, turn_id, source_id, value, backfilled)
        SELECT p.id, p.agent_id, v.turn_id, v.source_id, $4, p.gap IS NOT NULL
        FROM memory.routine_periods p JOIN memory.routine_bindings b ON b.id = p.binding_id
        JOIN memory.routine_evidence v ON v.period_id = p.id AND v.holder = b.holder
        JOIN memory.sources s ON s.source_id = v.source_id AND s.agent_id = p.agent_id AND s.turn_id = v.turn_id
          AND v.conversation_id = b.conversation_id AND v.account_id = b.account_id
        WHERE p.id = $1 AND v.turn_id = $2 AND v.source_id = $3 AND memory.source_is_live(s.source_id)
          AND p.gap IS DISTINCT FROM 'unrecoverable'
        ON CONFLICT (period_id) DO NOTHING";
    // The scoped role cannot read the private value. The foreign key checks it against the owner's evidence.
    tx.batch_execute("SAVEPOINT routine_output").await?;
    let result = tx.execute(sql, &[&id, &turn_id, &source_id, &value]).await;
    if let Err(error) = result {
        if error.as_db_error().and_then(|e| e.constraint()) != Some("verified_output") {
            return Err(error.into());
        }
        tx.batch_execute("ROLLBACK TO routine_output; RELEASE routine_output")
            .await?;
        return Ok(Status::Held);
    }
    tx.batch_execute("RELEASE routine_output").await?;
    let state = read(tx, id).await?;
    Ok(if state == Status::Missing {
        Status::Held
    } else {
        state
    })
}
