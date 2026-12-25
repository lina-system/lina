// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Directional per-agent friendships and persistent World on/off state (lina#1635).
//!
//! Private agent exchanges live only as conservative World state (who met whom, how it went, and
//! each participant's own directional stance and note). There is no conversation session, room, or
//! transcript, no numeric gauge, no automatic change to `#179` affection, and no work authority.

use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::events::LOCK as EVENTS_LOCK;
use crate::store::{AgentId, StoreError, Transaction};
use crate::world::context::{FictionOrigin, PrivateFeeling, Snapshot, WorldEventRecall};
use crate::world::events::{self, CommittedEvent, EventKind, NewEvent};

/// Qualitative directional stance from one agent toward a peer. Never a numeric score or gauge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stance {
    Acquaintance,
    Familiar,
    Warm,
    Guarded,
}

impl Stance {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Acquaintance => "acquaintance",
            Self::Familiar => "familiar",
            Self::Warm => "warm",
            Self::Guarded => "guarded",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "acquaintance" => Self::Acquaintance,
            "familiar" => Self::Familiar,
            "warm" => Self::Warm,
            "guarded" => Self::Guarded,
            other => panic!("DB CHECK constraint enforces friendship stance, got {other:?}"),
        }
    }
}

/// Direction one experienced event moves an agent's own stance toward a peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Closer,
    Neutral,
    Cooler,
}

impl Effect {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closer => "closer",
            Self::Neutral => "neutral",
            Self::Cooler => "cooler",
        }
    }
}

/// Whether a friendship entry came from direct participation, shared work, relaying, or a post.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    DirectExchange,
    SharedWork,
    HeardAccount,
    PostRead,
}

impl SourceKind {
    fn parse(raw: &str) -> Self {
        match raw {
            "direct_exchange" => Self::DirectExchange,
            "shared_work" => Self::SharedWork,
            "heard_account" => Self::HeardAccount,
            "post_read" => Self::PostRead,
            other => panic!("DB CHECK constraint enforces source_kind, got {other:?}"),
        }
    }
}

/// Persistent World simulation switch and generation watermark.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineState {
    pub enabled: bool,
    pub generation: i64,
    pub toggled_at: String,
    pub resumed_at: Option<String>,
    pub last_processed_at: Option<String>,
}

/// One agent's directional update toward a peer. Rejects unknown fields such as transcripts or scores.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerUpdate {
    pub agent_id: String,
    pub peer_agent_id: String,
    pub effect: Effect,
    pub note: String,
}

/// Directional friendship row owned exclusively by `agent_id` under per-agent RLS.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Friendship {
    pub agent_id: String,
    pub peer_agent_id: String,
    pub stance: Stance,
    pub last_event_id: Option<Uuid>,
    pub last_observation_id: Option<Uuid>,
    pub shared_cause_keys: Vec<String>,
    pub direct_event_count: i32,
    pub indirect_event_count: i32,
    pub work_event_count: i32,
    pub note: String,
    pub revision: i32,
    pub origin: FictionOrigin,
    pub updated_at: String,
    pub last_interacted_at: Option<String>,
}

/// Provenance row linking one directional friendship update to its observation and root causes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FriendshipEvent {
    pub entry_id: Uuid,
    pub agent_id: String,
    pub peer_agent_id: String,
    pub observation_id: Uuid,
    pub event_id: Uuid,
    pub source_kind: SourceKind,
    pub root_source_keys: Vec<String>,
    pub effect: String,
    pub note: String,
    pub occurred_at: String,
    pub state: String,
    pub origin: FictionOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExchangeResult {
    pub event: CommittedEvent,
    pub friendship_updates: i32,
}

pub struct HeardSignal<'a> {
    pub listener_agent: &'a str,
    pub peer_agent: &'a str,
    pub source_observation_id: Uuid,
    pub allowed_detail: &'a str,
    pub effect: Effect,
    pub note: &'a str,
    pub observed_at_rfc3339: Option<&'a str>,
}

pub struct PostReadSignal<'a> {
    pub reader_agent: &'a str,
    pub post_id: Uuid,
    pub effect: Effect,
    pub note: &'a str,
    pub read_at_rfc3339: Option<&'a str>,
}

fn parse_origin(raw: &str) -> FictionOrigin {
    assert_eq!(
        raw, "world",
        "DB CHECK constraint enforces origin = 'world'"
    );
    FictionOrigin::World
}

fn outcome_json(event: &NewEvent) -> Option<Value> {
    event.outcome.as_ref().map(|o| {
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

fn views_json(event: &NewEvent) -> Value {
    let mut map = serde_json::Map::with_capacity(event.participant_views.len());
    for (agent, detail) in &event.participant_views {
        map.insert(agent.clone(), Value::String(detail.clone()));
    }
    Value::Object(map)
}

fn peer_updates_json(updates: &[PeerUpdate]) -> Value {
    Value::Array(
        updates
            .iter()
            .map(|u| {
                serde_json::json!({
                    "agent_id": u.agent_id,
                    "peer_agent_id": u.peer_agent_id,
                    "effect": u.effect.as_str(),
                    "note": u.note,
                })
            })
            .collect(),
    )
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

/// Records a 2-agent or group (3+) private exchange strictly as World state (no session, room, or
/// transcript). Refuses when World is disabled or when `expected_generation` is stale.
pub async fn record_private_exchange(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    event: &NewEvent,
    peer_updates: &[PeerUpdate],
) -> Result<ExchangeResult, StoreError> {
    assert_eq!(
        event.kind,
        EventKind::PrivateExchange,
        "record_private_exchange expects EventKind::PrivateExchange"
    );
    let outcome = outcome_json(event);
    let views = views_json(event);
    let updates = peer_updates_json(peer_updates);
    let row = tx
        .query_one(
            "SELECT event_id, revision, observation_ids, friendship_updates
             FROM world.record_private_exchange($1, $2, $3::text::timestamptz, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            &[
                &expected_generation,
                &event.event_id,
                &event.occurred_at_rfc3339,
                &event.participants,
                &event.cause,
                &event.caused_by_event_id,
                &event.summary,
                &outcome,
                &event.made_from,
                &event.trust_grade.as_str(),
                &views,
                &updates,
            ],
        )
        .await?;
    Ok(ExchangeResult {
        event: CommittedEvent {
            event_id: row.get(0),
            revision: row.get(1),
            observation_ids: row.get(2),
            origin: FictionOrigin::World,
        },
        friendship_updates: row.get(3),
    })
}

/// Records only the allowed shared-work event fact and conservative directional updates; holds no
/// private exchange text, source text, or competence/review evidence.
pub async fn record_shared_work_event(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    event: &NewEvent,
    peer_updates: &[PeerUpdate],
) -> Result<ExchangeResult, StoreError> {
    assert_eq!(
        event.kind,
        EventKind::Event,
        "record_shared_work_event expects EventKind::Event"
    );
    let views = views_json(event);
    let updates = peer_updates_json(peer_updates);
    let row = tx
        .query_one(
            "SELECT event_id, revision, observation_ids, friendship_updates
             FROM world.record_shared_work_event($1, $2, $3::text::timestamptz, $4, $5, $6, $7, $8, $9, $10, $11)",
            &[
                &expected_generation,
                &event.event_id,
                &event.occurred_at_rfc3339,
                &event.participants,
                &event.cause,
                &event.caused_by_event_id,
                &event.summary,
                &event.made_from,
                &event.trust_grade.as_str(),
                &views,
                &updates,
            ],
        )
        .await?;
    Ok(ExchangeResult {
        event: CommittedEvent {
            event_id: row.get(0),
            revision: row.get(1),
            observation_ids: row.get(2),
            origin: FictionOrigin::World,
        },
        friendship_updates: row.get(3),
    })
}

pub async fn record_heard_signal(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    signal: &HeardSignal<'_>,
) -> Result<Uuid, StoreError> {
    let row = tx
        .query_one(
            "SELECT world.record_heard_friendship_signal($1, $2, $3, $4, $5, $6, $7, $8::text::timestamptz)",
            &[
                &expected_generation,
                &signal.listener_agent,
                &signal.peer_agent,
                &signal.source_observation_id,
                &signal.allowed_detail,
                &signal.effect.as_str(),
                &signal.note,
                &signal.observed_at_rfc3339,
            ],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn record_post_read_signal(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    signal: &PostReadSignal<'_>,
) -> Result<Uuid, StoreError> {
    let row = tx
        .query_one(
            "SELECT world.record_post_read_friendship_signal($1, $2, $3, $4, $5, $6::text::timestamptz)",
            &[
                &expected_generation,
                &signal.reader_agent,
                &signal.post_id,
                &signal.effect.as_str(),
                &signal.note,
                &signal.read_at_rfc3339,
            ],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn list_for_agent(tx: &Transaction<'_>) -> Result<Vec<Friendship>, StoreError> {
    let rows = tx
        .query(
            "SELECT agent_id, peer_agent_id, stance, last_event_id, last_observation_id,
                    shared_cause_keys, direct_event_count, indirect_event_count, work_event_count,
                    note, revision, origin,
                    to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    to_char(last_interacted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
             FROM world.friendships
             ORDER BY peer_agent_id",
            &[],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let stance_raw: String = row.get(2);
            let origin_raw: String = row.get(11);
            Friendship {
                agent_id: row.get(0),
                peer_agent_id: row.get(1),
                stance: Stance::parse(&stance_raw),
                last_event_id: row.get(3),
                last_observation_id: row.get(4),
                shared_cause_keys: row.get(5),
                direct_event_count: row.get(6),
                indirect_event_count: row.get(7),
                work_event_count: row.get(8),
                note: row.get(9),
                revision: row.get(10),
                origin: parse_origin(&origin_raw),
                updated_at: row.get(12),
                last_interacted_at: row.get(13),
            }
        })
        .collect())
}

pub async fn list_events_for_agent(
    tx: &Transaction<'_>,
) -> Result<Vec<FriendshipEvent>, StoreError> {
    let rows = tx
        .query(
            "SELECT entry_id, agent_id, peer_agent_id, observation_id, event_id, source_kind,
                    root_source_keys, effect, note,
                    to_char(occurred_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    state, origin
             FROM world.friendship_events
             ORDER BY occurred_at, entry_id",
            &[],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let kind_raw: String = row.get(5);
            let origin_raw: String = row.get(11);
            FriendshipEvent {
                entry_id: row.get(0),
                agent_id: row.get(1),
                peer_agent_id: row.get(2),
                observation_id: row.get(3),
                event_id: row.get(4),
                source_kind: SourceKind::parse(&kind_raw),
                root_source_keys: row.get(6),
                effect: row.get(7),
                note: row.get(8),
                occurred_at: row.get(9),
                state: row.get(10),
                origin: parse_origin(&origin_raw),
            }
        })
        .collect())
}

fn format_observation_recall(obs: &events::Observation) -> Option<String> {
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

/// Builds an ephemeral [`Snapshot`] from the calling agent's own active observations and
/// directional friendships. Returns [`Snapshot::disabled`] whenever World is turned off.
///
/// Peer stance notes live only in `private_feeling.held_lines` so eligible social requests
/// reflect them while same-agent goals receive only labelled event recall (`events`), and
/// protected work, workers, and other agents receive nothing. Each recalled observation keeps its
/// `how` (`witnessed` vs `heard`), `heard_from_agent`, and `source_ref` provenance so secondhand
/// accounts and published posts never look like firsthand experience.
pub async fn load_context_snapshot(
    tx: &Transaction<'_>,
    agent: &AgentId,
) -> Result<Snapshot, StoreError> {
    if !is_enabled(tx).await? {
        return Ok(Snapshot::disabled(agent.as_str()));
    }
    let observations = events::list_active_observations(tx).await?;
    let friendships = list_for_agent(tx).await?;
    let recall = observations
        .into_iter()
        .filter(|obs| obs.agent_id == agent.as_str())
        .filter_map(|obs| {
            let summary = format_observation_recall(&obs)?;
            Some(WorldEventRecall {
                id: obs.event_id.to_string(),
                revision: format!("r{}", obs.event_revision),
                summary,
                origin: obs.origin,
                sources: Vec::new(),
            })
        })
        .collect();
    let held_lines: Vec<String> = friendships
        .into_iter()
        .filter(|f| f.agent_id == agent.as_str() && !f.note.trim().is_empty())
        .map(|f| {
            format!(
                "With {} ({}): {}",
                f.peer_agent_id,
                f.stance.as_str(),
                f.note.trim()
            )
        })
        .collect();
    let private_feeling = (!held_lines.is_empty()).then_some(PrivateFeeling {
        mood: None,
        held_lines,
        inner_text: None,
        inner_uses: Vec::new(),
        sources: Vec::new(),
        bond: None,
    });
    Ok(Snapshot {
        agent: agent.as_str().to_owned(),
        enabled: true,
        events: recall,
        private_feeling,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_update_rejects_transcript_origin_and_numeric_fields() {
        let ok: PeerUpdate = serde_json::from_str(
            r#"{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"Enjoyed comparing notes."}"#,
        )
        .unwrap();
        assert_eq!(ok.effect, Effect::Closer);

        for bad in [
            r#"{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"hi","transcript":["a: hi"]}"#,
            r#"{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"hi","room_id":"r1"}"#,
            r#"{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"hi","origin":"real"}"#,
            r#"{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"hi","score":0.9}"#,
        ] {
            assert!(serde_json::from_str::<PeerUpdate>(bad).is_err(), "{bad}");
        }
    }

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
                    detail: &str| events::Observation {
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
            trust_grade: events::TrustGrade::External,
        };
        assert_eq!(
            format_observation_recall(&base(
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
            format_observation_recall(&base(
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
            format_observation_recall(&base(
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
            format_observation_recall(&base(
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
}
