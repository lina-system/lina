// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Meetings between agents, shared work and what an agent hears or reads of another (lina#1635): the event and each
//! participant's own observation of it. There is no conversation session, room or transcript, and no work authority.
//!
//! What a meeting changes between two agents is not World's to keep. A simulated step only proposes it, and the core
//! hands the proposal to the owner of friendships through [`Friendships`].

use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::store::{StoreError, Transaction};
use crate::world::events::{
    CommittedEvent, EventKind, FictionOrigin, NewEvent, outcome_json, views_json,
};

/// How an encounter left a participant toward a peer, as the step that simulated it proposes.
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

/// One agent's directional update toward a peer. Rejects unknown fields such as transcripts or scores.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerUpdate {
    pub agent_id: String,
    pub peer_agent_id: String,
    pub effect: Effect,
    pub note: String,
}

/// A committed meeting and how many friendships it changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExchangeResult {
    pub event: CommittedEvent,
    pub friendship_updates: i32,
}

/// How an agent stands toward a peer, as a World step may be told it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerStance {
    pub peer_agent_id: String,
    pub stance: &'static str,
    pub note: String,
    pub last_observation_id: Option<Uuid>,
    pub direct_event_count: i32,
    pub indirect_event_count: i32,
    pub work_event_count: i32,
    pub revision: i32,
}

/// One friendship and its revision: the agent, its peer, the revision.
pub type StanceRevision = (String, String, i32);

pub type FriendshipsFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// What a World step asks the owner of friendships. The core fills it in.
pub trait Friendships: Send + Sync {
    /// How `agent` stands toward the peers it knows.
    fn of<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        agent: &'a str,
    ) -> FriendshipsFuture<'a, Vec<PeerStance>>;

    /// The revisions of every friendship of `agents`, only those among them when `within`.
    fn revisions<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        agents: &'a [String],
        within: bool,
    ) -> FriendshipsFuture<'a, Vec<StanceRevision>>;

    /// Records what the committed meeting `event` changed, in the transaction that committed it.
    fn met<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        event: &'a CommittedEvent,
        updates: &'a [PeerUpdate],
        occurred_at_rfc3339: &'a str,
    ) -> FriendshipsFuture<'a, i32>;
}

/// Records a 2-agent or group (3+) private exchange strictly as World state (no session, room, or
/// transcript). Refuses when World is disabled or when `expected_generation` is stale.
pub async fn record_private_exchange(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    event: &NewEvent,
) -> Result<CommittedEvent, StoreError> {
    assert_eq!(
        event.kind,
        EventKind::PrivateExchange,
        "record_private_exchange expects EventKind::PrivateExchange"
    );
    let row = tx
        .query_one(
            "SELECT event_id, revision, observation_ids
             FROM world.record_private_exchange($1, $2, $3::text::timestamptz, $4, $5, $6, $7, $8, $9, $10, $11)",
            &[
                &expected_generation,
                &event.event_id,
                &event.occurred_at_rfc3339,
                &event.participants,
                &event.cause,
                &event.caused_by_event_id,
                &event.summary,
                &outcome_json(event.outcome.as_ref()),
                &event.made_from,
                &event.trust_grade.as_str(),
                &views_json(&event.participant_views),
            ],
        )
        .await?;
    Ok(committed(&row))
}

/// Records only the allowed shared-work event fact; holds no private exchange text, source text, or
/// competence/review evidence.
pub async fn record_shared_work_event(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    event: &NewEvent,
) -> Result<CommittedEvent, StoreError> {
    assert_eq!(
        event.kind,
        EventKind::Event,
        "record_shared_work_event expects EventKind::Event"
    );
    let row = tx
        .query_one(
            "SELECT event_id, revision, observation_ids
             FROM world.record_shared_work_event($1, $2, $3::text::timestamptz, $4, $5, $6, $7, $8, $9, $10)",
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
                &views_json(&event.participant_views),
            ],
        )
        .await?;
    Ok(committed(&row))
}

fn committed(row: &tokio_postgres::Row) -> CommittedEvent {
    CommittedEvent {
        event_id: row.get(0),
        revision: row.get(1),
        observation_ids: row.get(2),
        origin: FictionOrigin::World,
    }
}

/// Records that `listener` heard of an event from another agent's observation, and returns the listener's own.
pub async fn record_heard_account(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    listener: &str,
    source_observation_id: Uuid,
    allowed_detail: &str,
    observed_at_rfc3339: Option<&str>,
) -> Result<Uuid, StoreError> {
    let row = tx
        .query_one(
            "SELECT world.record_heard_account($1, $2, $3, $4, $5::text::timestamptz)",
            &[
                &expected_generation,
                &listener,
                &source_observation_id,
                &allowed_detail,
                &observed_at_rfc3339,
            ],
        )
        .await?;
    Ok(row.get(0))
}

/// Records that `reader` read another agent's post, and returns the reader's observation and the post's author.
pub async fn record_post_read(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    reader: &str,
    post_id: Uuid,
    read_at_rfc3339: Option<&str>,
) -> Result<(Uuid, String), StoreError> {
    let row = tx
        .query_one(
            "SELECT observation_id, author_agent_id
             FROM world.record_post_read($1, $2, $3, $4::text::timestamptz)",
            &[&expected_generation, &reader, &post_id, &read_at_rfc3339],
        )
        .await?;
    Ok((row.get(0), row.get(1)))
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
}
