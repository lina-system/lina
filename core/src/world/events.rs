// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Shared World events, per-agent observations, and separate Timeline posts (`docs/core/world.md`).
//!
//! Only the World writer (owner role) commits events, derives observations,
//! and publishes posts. Agents read only their own observations through RLS and other agents'
//! published posts through the Timeline's published-post read interface.

use std::collections::BTreeMap;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};
use crate::world::switch;

/// Server-set marker identifying fictional World records separately from trust grades.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FictionOrigin {
    World,
}

/// Trust grade stored separately from [`FictionOrigin`]. Never marks a World record real.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustGrade {
    Owner,
    Agent,
    External,
}

impl TrustGrade {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
            Self::External => "external",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "owner" => Self::Owner,
            "agent" => Self::Agent,
            "external" => Self::External,
            other => panic!("DB CHECK constraint enforces trust_grade, got {other:?}"),
        }
    }
}

/// Permitted outcome state for a private exchange (#1635). Holds no transcript or room reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrivateExchangeOutcome {
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agreement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mood_shift: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// Input to commit a new shared event. Carries no `origin` field because origin is server-set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewEvent {
    pub event_id: Option<Uuid>,
    pub kind: EventKind,
    pub occurred_at_rfc3339: String,
    pub participants: Vec<String>,
    pub cause: String,
    pub caused_by_event_id: Option<Uuid>,
    pub summary: String,
    pub outcome: Option<PrivateExchangeOutcome>,
    pub made_from: Vec<String>,
    pub trust_grade: TrustGrade,
    pub participant_views: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Event,
    PrivateExchange,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::PrivateExchange => "private_exchange",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommittedEvent {
    pub event_id: Uuid,
    pub revision: i32,
    pub observation_ids: Vec<Uuid>,
    pub origin: FictionOrigin,
}

/// One agent's observation of a shared event (witnessed or heard with its source).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Observation {
    pub observation_id: Uuid,
    pub event_id: Uuid,
    pub event_revision: i32,
    pub agent_id: String,
    pub how: String,
    pub heard_from_agent: Option<String>,
    pub heard_from_post_id: Option<Uuid>,
    pub heard_from_observation_id: Option<Uuid>,
    pub source_ref: String,
    pub detail: String,
    pub state: String,
    pub origin: FictionOrigin,
    pub trust_grade: TrustGrade,
}

/// Publicly readable portion of a published Timeline post (#338).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedPost {
    pub post_id: Uuid,
    pub author_agent_id: String,
    pub event_id: Uuid,
    pub event_revision: i32,
    pub body: String,
    pub origin: FictionOrigin,
    pub trust_grade: TrustGrade,
    pub published_at: String,
}

fn parse_origin(raw: &str) -> FictionOrigin {
    assert_eq!(
        raw, "world",
        "DB CHECK constraint enforces origin = 'world'"
    );
    FictionOrigin::World
}

/// Formats a revision-pinned World event source reference for `made_from`.
pub fn event_source_ref(event_id: Uuid, revision: i32) -> String {
    format!("world:event:{event_id}@{revision}")
}

pub(super) fn outcome_json(outcome: Option<&PrivateExchangeOutcome>) -> Option<Value> {
    outcome.map(|o| {
        let mut map = serde_json::Map::new();
        map.insert("summary".to_owned(), Value::String(o.summary.clone()));
        if let Some(agreement) = &o.agreement {
            map.insert("agreement".to_owned(), Value::String(agreement.clone()));
        }
        if let Some(mood_shift) = &o.mood_shift {
            map.insert("mood_shift".to_owned(), Value::String(mood_shift.clone()));
        }
        if !o.tags.is_empty() {
            map.insert(
                "tags".to_owned(),
                Value::Array(o.tags.iter().cloned().map(Value::String).collect()),
            );
        }
        Value::Object(map)
    })
}

pub(super) fn views_json(views: &BTreeMap<String, String>) -> Value {
    let mut map = serde_json::Map::with_capacity(views.len());
    for (agent, detail) in views {
        map.insert(agent.clone(), Value::String(detail.clone()));
    }
    Value::Object(map)
}

/// Takes the World switch before the event rows a writer locks: the lock order of 0345. The store itself refuses the
/// new row while World is off (`0427_world_switch.sql`).
async fn hold_switch(tx: &Transaction<'_>) -> Result<(), StoreError> {
    switch::active_since(tx).await.map(drop)
}

pub async fn commit_event(
    tx: &Transaction<'_>,
    event: &NewEvent,
) -> Result<CommittedEvent, StoreError> {
    hold_switch(tx).await?;
    let outcome = outcome_json(event.outcome.as_ref());
    let views = views_json(&event.participant_views);
    let row = tx
        .query_one(
            "SELECT event_id, revision, observation_ids
             FROM world.commit_event($1, $2, $3::text::timestamptz, $4, $5, $6, $7, $8, $9, $10, $11)",
            &[
                &event.event_id,
                &event.kind.as_str(),
                &event.occurred_at_rfc3339,
                &event.participants,
                &event.cause,
                &event.caused_by_event_id,
                &event.summary,
                &outcome,
                &event.made_from,
                &event.trust_grade.as_str(),
                &views,
            ],
        )
        .await?;
    Ok(CommittedEvent {
        event_id: row.get(0),
        revision: row.get(1),
        observation_ids: row.get(2),
        origin: FictionOrigin::World,
    })
}

pub async fn record_heard_from_observation(
    tx: &Transaction<'_>,
    observation_id: Option<Uuid>,
    listener_agent: &str,
    source_observation_id: Uuid,
    allowed_detail: &str,
    observed_at_rfc3339: Option<&str>,
) -> Result<Uuid, StoreError> {
    hold_switch(tx).await?;
    let row = tx
        .query_one(
            "SELECT world.record_heard_observation_from_obs($1, $2, $3, $4, $5::text::timestamptz)",
            &[
                &observation_id,
                &listener_agent,
                &source_observation_id,
                &allowed_detail,
                &observed_at_rfc3339,
            ],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn publish_post(
    tx: &Transaction<'_>,
    post_id: Option<Uuid>,
    event_id: Uuid,
    expected_event_revision: i32,
    author_agent: &str,
    body: &str,
    published_at_rfc3339: Option<&str>,
) -> Result<Uuid, StoreError> {
    hold_switch(tx).await?;
    let row = tx
        .query_one(
            "SELECT world.publish_post($1, $2, $3, $4, $5, $6::text::timestamptz)",
            &[
                &post_id,
                &event_id,
                &expected_event_revision,
                &author_agent,
                &body,
                &published_at_rfc3339,
            ],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn record_heard_from_post(
    tx: &Transaction<'_>,
    observation_id: Option<Uuid>,
    listener_agent: &str,
    post_id: Uuid,
    observed_at_rfc3339: Option<&str>,
) -> Result<Uuid, StoreError> {
    hold_switch(tx).await?;
    let row = tx
        .query_one(
            "SELECT world.record_heard_observation_from_post($1, $2, $3, $4::text::timestamptz)",
            &[
                &observation_id,
                &listener_agent,
                &post_id,
                &observed_at_rfc3339,
            ],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn list_active_observations(
    tx: &Transaction<'_>,
) -> Result<Vec<Observation>, StoreError> {
    let rows = tx
        .query(
            "SELECT observation_id, event_id, event_revision, agent_id, how,
                    heard_from_agent, heard_from_post_id, heard_from_observation_id,
                    source_ref, detail, state, origin, trust_grade
             FROM world.observations
             WHERE state = 'active'
             ORDER BY observed_at, observation_id",
            &[],
        )
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let origin_raw: String = row.get(11);
        let grade_raw: String = row.get(12);
        out.push(Observation {
            observation_id: row.get(0),
            event_id: row.get(1),
            event_revision: row.get(2),
            agent_id: row.get(3),
            how: row.get(4),
            heard_from_agent: row.get(5),
            heard_from_post_id: row.get(6),
            heard_from_observation_id: row.get(7),
            source_ref: row.get(8),
            detail: row.get(9),
            state: row.get(10),
            origin: parse_origin(&origin_raw),
            trust_grade: TrustGrade::parse(&grade_raw),
        });
    }
    Ok(out)
}

/// One observation as the agent may recall it, with how it knows. `None` when nothing of it is left.
pub(crate) fn recall_line(obs: &Observation) -> Option<String> {
    let detail = obs.detail.trim();
    if detail.is_empty() {
        return None;
    }
    let source = obs.source_ref.trim();
    let provenance = match obs.how.as_str() {
        "witnessed" => format!("[witnessed; source={source}]"),
        "heard" => {
            let from = obs
                .heard_from_agent
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("unknown");
            if obs.heard_from_post_id.is_some() {
                format!("[heard from {from}'s post; source={source}]")
            } else {
                format!("[heard from {from}; source={source}]")
            }
        }
        other => format!("[{other}; source={source}]"),
    };
    Some(format!("{provenance} {detail}"))
}

/// One event the calling agent took part in, in its own remembered view.
pub(crate) struct Witnessed {
    pub(crate) observation: Uuid,
    pub(crate) event: Uuid,
    pub(crate) revision: i32,
    pub(crate) detail: String,
    /// The local day and hour it happened.
    pub(crate) day: String,
    pub(crate) hour: i32,
    /// Whether anyone else took part.
    pub(crate) company: bool,
}

/// The calling agent's oldest witnessed event outside `read`, of those since World was turned on: what happened before
/// is not made up for.
pub(crate) async fn next_witnessed(
    tx: &Transaction<'_>,
    timezone: &str,
    read: &[Uuid],
    since: SystemTime,
) -> Result<Option<Witnessed>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT observation_id, event_id, event_revision, detail,
                    to_char(observed_at AT TIME ZONE $1::text, 'YYYY-MM-DD'),
                    extract(hour FROM observed_at AT TIME ZONE $1::text)::integer,
                    world.had_company(observation_id)
             FROM world.observations
             WHERE agent_id = public.lina_current_agent() AND observed_at >= $3
                 AND state = 'active' AND how = 'witnessed' AND observation_id <> ALL($2)
             ORDER BY observed_at, observation_id LIMIT 1",
            &[&timezone, &read, &since],
        )
        .await?;
    Ok(row.map(|r| Witnessed {
        observation: r.get(0),
        event: r.get(1),
        revision: r.get(2),
        detail: r.get(3),
        day: r.get(4),
        hour: r.get(5),
        company: r.get(6),
    }))
}

/// Whether the calling agent's observation still stands and World has been on since it.
pub(crate) async fn still_witnessed(
    tx: &Transaction<'_>,
    observation: Uuid,
    since: SystemTime,
) -> Result<bool, StoreError> {
    let sql = "SELECT EXISTS (SELECT FROM world.observations
        WHERE observation_id = $1 AND agent_id = public.lina_current_agent() AND state = 'active'
            AND observed_at >= $2)";
    Ok(tx.query_one(sql, &[&observation, &since]).await?.get(0))
}

pub async fn read_published_post(
    tx: &Transaction<'_>,
    post_id: Uuid,
) -> Result<Option<PublishedPost>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT post_id, author_agent_id, event_id, event_revision, body,
                    origin, trust_grade, published_at::text
             FROM world.read_published_post($1)",
            &[&post_id],
        )
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let origin_raw: String = row.get(5);
    let grade_raw: String = row.get(6);
    Ok(Some(PublishedPost {
        post_id: row.get(0),
        author_agent_id: row.get(1),
        event_id: row.get(2),
        event_revision: row.get(3),
        body: row.get(4),
        origin: parse_origin(&origin_raw),
        trust_grade: TrustGrade::parse(&grade_raw),
        published_at: row.get(7),
    }))
}

pub async fn list_published_posts(
    tx: &Transaction<'_>,
    limit: i32,
) -> Result<Vec<PublishedPost>, StoreError> {
    let rows = tx
        .query(
            "SELECT post_id, author_agent_id, event_id, event_revision, body,
                    origin, trust_grade, published_at::text
             FROM world.list_published_posts($1)",
            &[&limit],
        )
        .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let origin_raw: String = row.get(5);
        let grade_raw: String = row.get(6);
        out.push(PublishedPost {
            post_id: row.get(0),
            author_agent_id: row.get(1),
            event_id: row.get(2),
            event_revision: row.get(3),
            body: row.get(4),
            origin: parse_origin(&origin_raw),
            trust_grade: TrustGrade::parse(&grade_raw),
            published_at: row.get(7),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_preserves_witnessed_relayed_and_post_provenance() {
        let ev = Uuid::nil();
        let src_obs = Uuid::from_u128(1);
        let src_post = Uuid::from_u128(2);
        let base = |how: &str,
                    from: Option<&str>,
                    post: Option<Uuid>,
                    obs: Option<Uuid>,
                    source_ref: &str,
                    detail: &str| Observation {
            observation_id: Uuid::from_u128(9),
            event_id: ev,
            event_revision: 1,
            agent_id: "gamma".to_owned(),
            how: how.to_owned(),
            heard_from_agent: from.map(str::to_owned),
            heard_from_post_id: post,
            heard_from_observation_id: obs,
            source_ref: source_ref.to_owned(),
            detail: detail.to_owned(),
            state: "active".to_owned(),
            origin: FictionOrigin::World,
            trust_grade: TrustGrade::External,
        };
        assert_eq!(
            recall_line(&base(
                "witnessed",
                None,
                None,
                None,
                &format!("world:event:{ev}@1"),
                "Walked past the shop.",
            ))
            .as_deref(),
            Some(
                "[witnessed; source=world:event:00000000-0000-0000-0000-000000000000@1] Walked past the shop."
            )
        );
        assert_eq!(
            recall_line(&base(
                "heard",
                Some("alpha"),
                None,
                Some(src_obs),
                &format!("obs:{src_obs}"),
                "The shop sells cedar pencils.",
            ))
            .as_deref(),
            Some(
                "[heard from alpha; source=obs:00000000-0000-0000-0000-000000000001] The shop sells cedar pencils."
            )
        );
        assert_eq!(
            recall_line(&base(
                "heard",
                Some("alpha"),
                Some(src_post),
                None,
                &format!("post:{src_post}"),
                "The shop sells cedar pencils.",
            ))
            .as_deref(),
            Some(
                "[heard from alpha's post; source=post:00000000-0000-0000-0000-000000000002] The shop sells cedar pencils."
            )
        );
        assert_eq!(
            recall_line(&base(
                "heard",
                Some("alpha"),
                None,
                Some(src_obs),
                "obs:1",
                "   "
            )),
            None
        );
    }

    #[test]
    fn private_exchange_outcome_rejects_transcript_and_origin_fields() {
        let ok: PrivateExchangeOutcome = serde_json::from_str(
            r#"{"summary":"Agreed to check the cafe next week.","agreement":"meet later","tags":["plan"]}"#,
        )
        .unwrap();
        assert_eq!(ok.summary, "Agreed to check the cafe next week.");

        assert!(
            serde_json::from_str::<PrivateExchangeOutcome>(
                r#"{"summary":"hi","transcript":["alpha: hello"]}"#,
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<PrivateExchangeOutcome>(r#"{"summary":"hi","origin":"real"}"#,)
                .is_err()
        );
    }
}
