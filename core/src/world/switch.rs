// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! The one World switch and what it means to a writer (lina#1955). Everything that depends on it, on either side of the
//! core, is given the value read here.

use std::time::SystemTime;

use chrono::{DateTime, Utc};

use crate::events::LOCK as EVENTS_LOCK;
use crate::store::{StoreError, Transaction};

/// Persistent World simulation switch and generation watermark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineState {
    pub enabled: bool,
    pub generation: i64,
    pub toggled_at: String,
    pub resumed_at: Option<String>,
    pub last_processed_at: Option<String>,
}

pub async fn is_enabled(tx: &Transaction<'_>) -> Result<bool, StoreError> {
    Ok(tx.query_one("SELECT world.is_enabled()", &[]).await?.get(0))
}

/// When World was last turned on, or `None` while it is off. A World writer takes this before its first
/// write: it holds the switch until the transaction ends, and what happened before that time is never made up for.
pub async fn active_since(tx: &Transaction<'_>) -> Result<Option<DateTime<Utc>>, StoreError> {
    let since: Option<SystemTime> = tx
        .query_one("SELECT world.active_since()", &[])
        .await?
        .get(0);
    Ok(since.map(DateTime::<Utc>::from))
}

pub async fn engine_state(tx: &Transaction<'_>) -> Result<EngineState, StoreError> {
    let row = tx
        .query_one(
            "SELECT enabled, generation,
                    to_char(toggled_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    to_char(resumed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    to_char(last_processed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
             FROM world.engine_snapshot()",
            &[],
        )
        .await?;
    Ok(EngineState {
        enabled: row.get(0),
        generation: row.get(1),
        toggled_at: row.get(2),
        resumed_at: row.get(3),
        last_processed_at: row.get(4),
    })
}

pub async fn set_enabled(
    tx: &Transaction<'_>,
    enabled: bool,
    at_rfc3339: Option<&str>,
) -> Result<EngineState, StoreError> {
    let row = tx
        .query_one(
            "SELECT enabled, generation,
                    to_char(toggled_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    to_char(resumed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    to_char(last_processed_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
             FROM world.set_enabled($1, $2::text::timestamptz)",
            &[&enabled, &at_rfc3339],
        )
        .await?;
    Ok(EngineState {
        enabled: row.get(0),
        generation: row.get(1),
        toggled_at: row.get(2),
        resumed_at: row.get(3),
        last_processed_at: row.get(4),
    })
}

/// The owner's change of the switch: the state it left, or the newer state it did not expect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwitchWrite {
    Written(EngineState),
    Stale(EngineState),
}

/// Turns World on or off for an owner who last read `expected_generation`, and appends one settings
/// event when it changed. The triggers of `0427_world_switch.sql` withdraw the World work still open.
pub async fn switch(
    tx: &Transaction<'_>,
    expected_generation: i64,
    enabled: bool,
) -> Result<SwitchWrite, StoreError> {
    tx.execute("SELECT FROM world.engine_state FOR UPDATE", &[])
        .await?;
    let current = engine_state(tx).await?;
    if current.generation != expected_generation {
        return Ok(SwitchWrite::Stale(current));
    }
    if current.enabled == enabled {
        return Ok(SwitchWrite::Written(current));
    }
    // Before the job and outgoing rows the triggers change: the lock order of 0427.
    tx.execute(EVENTS_LOCK, &[]).await?;
    let written = set_enabled(tx, enabled, None).await?;
    tx.execute(
        "INSERT INTO public.events (source, kind, id) VALUES ('settings', 'revised', 'world')",
        &[],
    )
    .await?;
    Ok(SwitchWrite::Written(written))
}
