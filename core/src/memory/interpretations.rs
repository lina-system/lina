// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Private per-agent interpretations of permitted World observations (`docs/core/world.md`).
//!
//! Stored in `memory.world_interpretations` under strict per-agent RLS so each agent keeps its own
//! interpretation without mutating the shared World event or any sibling observation.

use uuid::Uuid;

use crate::store::{StoreError, Transaction};

/// Input to record a new private interpretation. Carries no `origin` field because origin is
/// always set to `"world"` by the server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewInterpretation {
    pub interpretation_id: Option<Uuid>,
    pub subject_key: String,
    pub observation_ids: Vec<Uuid>,
    pub text: String,
    pub trust_grade: String,
    pub at_rfc3339: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedInterpretation {
    pub interpretation_id: Uuid,
    pub revision: i32,
    pub event_ids: Vec<Uuid>,
    pub source_keys: Vec<String>,
    pub independent_source_count: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldInterpretation {
    pub interpretation_id: Uuid,
    pub agent_id: String,
    pub subject_key: String,
    pub event_ids: Vec<Uuid>,
    pub observation_ids: Vec<Uuid>,
    pub source_keys: Vec<String>,
    pub independent_source_count: i32,
    pub text: String,
    pub revision: i32,
    pub state: String,
    pub origin: String,
    pub trust_grade: String,
}

/// The store refuses a new interpretation while World is off (`0401_world_switch.sql`).
pub async fn record(
    tx: &Transaction<'_>,
    input: &NewInterpretation,
) -> Result<RecordedInterpretation, StoreError> {
    // The switch before the event and observation rows.
    tx.execute("SELECT memory.hold_world_switch()", &[]).await?;
    let row = tx
        .query_one(
            "SELECT interpretation_id, revision, event_ids, source_keys, independent_source_count
             FROM memory.record_world_interpretation($1, $2, $3, $4, $5, $6::text::timestamptz)",
            &[
                &input.interpretation_id,
                &input.subject_key,
                &input.observation_ids,
                &input.text,
                &input.trust_grade,
                &input.at_rfc3339,
            ],
        )
        .await?;
    Ok(RecordedInterpretation {
        interpretation_id: row.get(0),
        revision: row.get(1),
        event_ids: row.get(2),
        source_keys: row.get(3),
        independent_source_count: row.get(4),
    })
}

pub async fn recompute(
    tx: &Transaction<'_>,
    interpretation_id: Uuid,
    expected_revision: i32,
    text: &str,
    at_rfc3339: Option<&str>,
) -> Result<bool, StoreError> {
    let row = tx
        .query_one(
            "SELECT memory.recompute_world_interpretation($1, $2, $3, $4::text::timestamptz)",
            &[&interpretation_id, &expected_revision, &text, &at_rfc3339],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn list_for_agent(tx: &Transaction<'_>) -> Result<Vec<WorldInterpretation>, StoreError> {
    let rows = tx
        .query(
            "SELECT interpretation_id, agent_id, subject_key, event_ids, observation_ids,
                    source_keys, independent_source_count, text, revision, state, origin,
                    trust_grade
             FROM memory.world_interpretations
             ORDER BY created_at, interpretation_id",
            &[],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| WorldInterpretation {
            interpretation_id: row.get(0),
            agent_id: row.get(1),
            subject_key: row.get(2),
            event_ids: row.get(3),
            observation_ids: row.get(4),
            source_keys: row.get(5),
            independent_source_count: row.get(6),
            text: row.get(7),
            revision: row.get(8),
            state: row.get(9),
            origin: row.get(10),
            trust_grade: row.get(11),
        })
        .collect())
}
