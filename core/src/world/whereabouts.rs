// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Where an agent spends its time and when: places the person states, and places its own episodes bear out
//! (`docs/core/world.md`, lina#96). Only the functions of this domain write them.

use std::time::SystemTime;

use tokio_postgres::Row;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

/// Whether the store takes every one of `words` as a label. Its rule and the two above read a few letters differently,
/// such as an accent written as a character of its own, and a refused write would end the caller's transaction.
pub(crate) async fn takes_words(tx: &Transaction<'_>, words: &[&str]) -> Result<bool, StoreError> {
    let sql = "SELECT world.takes_taste_words($1)";
    Ok(tx.query_one(sql, &[&words]).await?.get(0))
}

/// Input to record a whereabouts place stated directly by the owner (kept as given).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatedWhereaboutsInput {
    pub place: String,
    pub time_of_day: Option<String>,
    pub days: Vec<String>,
    pub observed_on: String,
    pub source_ref: String,
    pub source_revision: String,
    pub message_id: i64,
    pub note: Option<String>,
    pub at_rfc3339: Option<String>,
}

/// One episode that says where the agent was, in the stored words.
pub struct Evidence<'a> {
    pub place: &'a str,
    pub valence: &'a str,
    pub sign: i16,
    pub episode_key: &'a str,
    pub episode_kind: &'a str,
    pub observed_on: &'a str,
    pub source_kind: &'a str,
    pub source_ref: &'a str,
    pub source_revision: &'a str,
    pub message_id: Option<i64>,
    pub goal_id: Option<Uuid>,
    pub world_event_id: Option<Uuid>,
    pub observation_id: Option<Uuid>,
    pub origin_kind: &'a str,
    pub person_asserted: bool,
    pub made_from_keys: &'a [String],
    pub time_of_day: Option<&'a str>,
    pub days: &'a [String],
    pub note: Option<&'a str>,
    pub at_rfc3339: Option<&'a str>,
}

/// Where a record stands after one more episode.
pub struct Recorded {
    pub id: i64,
    pub status: String,
    pub origin_kind: String,
    pub eligible: bool,
    pub support_episodes: i32,
    pub support_days: i32,
    pub contrary_episodes: i32,
}

/// One place of the calling agent.
pub struct Whereabouts {
    pub id: i64,
    pub agent_id: String,
    pub place: String,
    pub valence: String,
    pub status: String,
    pub origin_kind: String,
    pub contested: bool,
    pub topic_stopped: bool,
    pub time_of_day: Option<String>,
    pub days: Vec<String>,
    pub is_person_entry: bool,
    pub adopted_on: Option<String>,
    pub last_evidenced_at: Option<String>,
    /// When it was last borne out.
    pub seen_at: SystemTime,
}

/// Records an episode and decides again whether the place is adopted. The caller holds the World switch: while it is off
/// the store takes a real conversation only (`public.forms_while_off`).
pub async fn record(tx: &Transaction<'_>, seen: &Evidence<'_>) -> Result<Recorded, StoreError> {
    let row = tx
        .query_one(
            "SELECT whereabouts_id, status, origin_kind, eligible, support_episodes, support_days, contrary_episodes
             FROM world.record_whereabouts_evidence(
                 $1, $2, $3, $4, $5, $6::text::date, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, $19,
                 $20::text::timestamptz
             )",
            &[
                &seen.place,
                &seen.valence,
                &seen.sign,
                &seen.episode_key,
                &seen.episode_kind,
                &seen.observed_on,
                &seen.source_kind,
                &seen.source_ref,
                &seen.source_revision,
                &seen.message_id,
                &seen.goal_id,
                &seen.world_event_id,
                &seen.observation_id,
                &seen.origin_kind,
                &seen.person_asserted,
                &seen.made_from_keys,
                &seen.time_of_day,
                &seen.days,
                &seen.note,
                &seen.at_rfc3339,
            ],
        )
        .await?;
    Ok(Recorded {
        id: row.get(0),
        status: row.get(1),
        origin_kind: row.get(2),
        eligible: row.get(3),
        support_episodes: row.get(4),
        support_days: row.get(5),
        contrary_episodes: row.get(6),
    })
}

/// Records a whereabouts place stated directly by the owner (kept as given until forgotten).
pub async fn state_whereabouts(
    tx: &Transaction<'_>,
    input: &StatedWhereaboutsInput,
) -> Result<i64, StoreError> {
    let row = tx
        .query_one(
            "SELECT world.state_whereabouts($1, $2, $3, $4::text::date, $5, $6, $7, $8, $9::text::timestamptz)",
            &[
                &input.place,
                &input.time_of_day,
                &input.days,
                &input.observed_on,
                &input.source_ref,
                &input.source_revision,
                &input.message_id,
                &input.note,
                &input.at_rfc3339,
            ],
        )
        .await?;
    Ok(row.get(0))
}

/// Whether `id` names whereabouts of the calling agent. Tastes and whereabouts never share an id.
pub async fn holds(tx: &Transaction<'_>, id: i64) -> Result<bool, StoreError> {
    let sql = "SELECT EXISTS (SELECT FROM world.whereabouts WHERE id = $1)";
    Ok(tx.query_one(sql, &[&id]).await?.get(0))
}

/// Records the person disagreeing, without removing or barring the place.
pub async fn record_disagreement(
    tx: &Transaction<'_>,
    id: i64,
    source_ref: &str,
    source_revision: &str,
    note: Option<&str>,
    at_rfc3339: Option<&str>,
) -> Result<(), StoreError> {
    tx.execute(
        "SELECT world.record_whereabouts_disagreement($1, $2, $3, $4, $5::text::timestamptz)",
        &[&id, &source_ref, &source_revision, &note, &at_rfc3339],
    )
    .await?;
    Ok(())
}

/// Records a corrected fact, marking the place contested without deleting it.
pub async fn record_fact_correction(
    tx: &Transaction<'_>,
    id: i64,
    source_ref: &str,
    source_revision: &str,
    note: Option<&str>,
    at_rfc3339: Option<&str>,
) -> Result<(), StoreError> {
    tx.execute(
        "SELECT world.record_whereabouts_fact_correction($1, $2, $3, $4, $5::text::timestamptz)",
        &[&id, &source_ref, &source_revision, &note, &at_rfc3339],
    )
    .await?;
    Ok(())
}

/// Pauses or resumes mentioning a place.
pub async fn set_topic_stopped(
    tx: &Transaction<'_>,
    id: i64,
    stopped: bool,
    source_ref: Option<&str>,
    at_rfc3339: Option<&str>,
) -> Result<(), StoreError> {
    tx.execute(
        "SELECT world.set_whereabouts_topic_stopped($1, $2, $3, $4::text::timestamptz)",
        &[&id, &stopped, &source_ref, &at_rfc3339],
    )
    .await?;
    Ok(())
}

/// The places of the calling agent, one of them when `only` names it.
pub async fn list(tx: &Transaction<'_>, only: Option<i64>) -> Result<Vec<Whereabouts>, StoreError> {
    let rows = tx
        .query(
            "SELECT id, agent_id, label, valence::text, status::text, origin_kind, contested,
                    topic_stopped_at IS NOT NULL, whereabouts_time, whereabouts_days, is_person_entry,
                    adopted_on::text, last_evidenced_at::text,
                    coalesce(last_evidenced_at, adopted_at, first_seen::timestamptz)
             FROM world.whereabouts
             WHERE status <> 'forgotten' AND ($1::bigint IS NULL OR id = $1)",
            &[&only],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| Whereabouts {
            id: row.get(0),
            agent_id: row.get(1),
            place: row.get(2),
            valence: row.get(3),
            status: row.get(4),
            origin_kind: row.get(5),
            contested: row.get(6),
            topic_stopped: row.get(7),
            time_of_day: row.get(8),
            days: row.get(9),
            is_person_entry: row.get(10),
            adopted_on: row.get(11),
            last_evidenced_at: row.get(12),
            seen_at: row.get(13),
        })
        .collect())
}

/// The places that came from the agent's World: of World origin, or with nothing but World evidence, whether or not it
/// counts.
pub async fn from_world(tx: &Transaction<'_>) -> Result<Vec<i64>, StoreError> {
    let rows = tx
        .query(
            "SELECT w.id FROM world.whereabouts AS w
             WHERE w.status <> 'forgotten'
               AND (w.origin_kind = 'world' OR (
                   SELECT bool_and(e.origin_kind = 'world') FROM world.whereabouts_evidence AS e
                   WHERE e.agent_id = w.agent_id AND e.whereabouts_id = w.id))",
            &[],
        )
        .await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// The evidence and the history of one place, for the core's inspection read.
pub async fn trail(tx: &Transaction<'_>, id: i64) -> Result<(Vec<Row>, Vec<Row>), StoreError> {
    let evidence = tx
        .query(
            "SELECT whereabouts_id, episode_key, episode_kind, observed_on::text, source_kind,
                    source_ref, source_revision, sign, origin_kind, person_asserted,
                    root_source_keys, made_from_keys, eligible, world_event_id,
                    observation_id, message_id, goal_id, is_visit, visit_reason::text
             FROM world.whereabouts_evidence
             WHERE whereabouts_id = $1
             ORDER BY observed_on, created_at, journal_uid",
            &[&id],
        )
        .await?;
    let history = tx
        .query(
            "SELECT whereabouts_id, event_id, reason, changed_by, from_status::text, to_status::text,
                    source_ref, source_revision, note
             FROM world.whereabouts_events
             WHERE whereabouts_id = $1
             ORDER BY event_id",
            &[&id],
        )
        .await?;
    Ok((evidence, history))
}
