// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Friendship between agents as each one feels it (lina#1635, lina#3069): its own stance and note toward a peer, and
//! the observations they rest on. One direction says nothing of the other. No numeric gauge, no automatic change to
//! `#179` affection, and no work authority.
//!
//! What happened is World's. The core hands over an observation, and the store checks that it is the agent's own and
//! still stands before anything changes here.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::store::{StoreError, Transaction};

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
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectExchange => "direct_exchange",
            Self::SharedWork => "shared_work",
            Self::HeardAccount => "heard_account",
            Self::PostRead => "post_read",
        }
    }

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
    /// Always `world`: what a friendship rests on is fictional.
    pub origin: String,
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
    /// Always `world`: what a friendship rests on is fictional.
    pub origin: String,
}

/// What one observation changed between two agents.
pub struct Signal<'a> {
    pub agent: &'a str,
    pub peer: &'a str,
    pub observation_id: Uuid,
    pub source_kind: SourceKind,
    pub effect: &'a str,
    pub note: &'a str,
    pub at_rfc3339: Option<&'a str>,
}

/// Records what a meeting changed for each agent `updates` names: a list of `agent_id`, `peer_agent_id`, `effect` and
/// `note`. Returns how many friendships changed.
pub async fn apply_updates(
    tx: &Transaction<'_>,
    event_id: Uuid,
    source_kind: SourceKind,
    updates: &Value,
    occurred_at_rfc3339: &str,
) -> Result<i32, StoreError> {
    let row = tx
        .query_one(
            "SELECT memory.apply_peer_updates($1, $2, $3, $4::text::timestamptz)",
            &[
                &event_id,
                &source_kind.as_str(),
                &updates,
                &occurred_at_rfc3339,
            ],
        )
        .await?;
    Ok(row.get(0))
}

pub async fn record_signal(tx: &Transaction<'_>, signal: &Signal<'_>) -> Result<(), StoreError> {
    tx.execute(
        "SELECT memory.record_friendship_signal($1, $2, $3, $4, $5, $6, $7::text::timestamptz)",
        &[
            &signal.agent,
            &signal.peer,
            &signal.observation_id,
            &signal.source_kind.as_str(),
            &signal.effect,
            &signal.note,
            &signal.at_rfc3339,
        ],
    )
    .await?;
    Ok(())
}

/// The agent, its peer and the revision of every friendship of `agents`, only those among them when `within`.
pub async fn revisions(
    tx: &Transaction<'_>,
    agents: &[String],
    within: bool,
) -> Result<Vec<(String, String, i32)>, StoreError> {
    let rows = tx
        .query(
            "SELECT agent_id, peer_agent_id, revision
             FROM memory.friendships
             WHERE agent_id = ANY($1) AND (NOT $2 OR peer_agent_id = ANY($1))
             ORDER BY agent_id, peer_agent_id",
            &[&agents, &within],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect())
}

pub async fn list_for_agent(tx: &Transaction<'_>) -> Result<Vec<Friendship>, StoreError> {
    let rows = tx
        .query(
            "SELECT agent_id, peer_agent_id, stance, last_event_id, last_observation_id,
                    shared_cause_keys, direct_event_count, indirect_event_count, work_event_count,
                    note, revision, origin,
                    to_char(updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'),
                    to_char(last_interacted_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
             FROM memory.friendships
             ORDER BY peer_agent_id",
            &[],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let stance_raw: String = row.get(2);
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
                origin: row.get(11),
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
             FROM memory.friendship_events
             ORDER BY occurred_at, entry_id",
            &[],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let kind_raw: String = row.get(5);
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
                origin: row.get(11),
            }
        })
        .collect())
}

/// How `agent` stands toward each peer it has a note on, in the lines its own social replies may rest on.
pub(crate) async fn held_lines(
    tx: &Transaction<'_>,
    agent: &str,
) -> Result<Vec<String>, StoreError> {
    Ok(list_for_agent(tx)
        .await?
        .into_iter()
        .filter(|f| f.agent_id == agent && !f.note.trim().is_empty())
        .map(|f| {
            format!(
                "With {} ({}): {}",
                f.peer_agent_id,
                f.stance.as_str(),
                f.note.trim()
            )
        })
        .collect())
}
