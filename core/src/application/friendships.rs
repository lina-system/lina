// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Joins what happened between agents (`world::encounters`) with what it changed for each of them
//! (`memory::friendships`): both are recorded in one transaction, or neither is.

use serde_json::Value;
use uuid::Uuid;

use crate::application::context::{PrivateFeeling, Snapshot, WorldEventRecall};
use crate::memory::friendships::{self, Signal, SourceKind};
use crate::store::{AgentId, StoreError, Transaction};
use crate::world::encounters::{
    self, Effect, ExchangeResult, Friendships, FriendshipsFuture, PeerStance, PeerUpdate,
    StanceRevision,
};
use crate::world::events::{self, CommittedEvent, NewEvent};
use crate::world::switch;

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

/// Records a private exchange and what it changed between its participants.
pub async fn record_private_exchange(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    event: &NewEvent,
    peer_updates: &[PeerUpdate],
) -> Result<ExchangeResult, StoreError> {
    let committed = encounters::record_private_exchange(tx, expected_generation, event).await?;
    changed(
        tx,
        committed,
        SourceKind::DirectExchange,
        peer_updates,
        &event.occurred_at_rfc3339,
    )
    .await
}

/// Records shared work and what it changed between its participants.
pub async fn record_shared_work_event(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    event: &NewEvent,
    peer_updates: &[PeerUpdate],
) -> Result<ExchangeResult, StoreError> {
    let committed = encounters::record_shared_work_event(tx, expected_generation, event).await?;
    changed(
        tx,
        committed,
        SourceKind::SharedWork,
        peer_updates,
        &event.occurred_at_rfc3339,
    )
    .await
}

async fn changed(
    tx: &Transaction<'_>,
    event: CommittedEvent,
    kind: SourceKind,
    updates: &[PeerUpdate],
    at: &str,
) -> Result<ExchangeResult, StoreError> {
    let friendship_updates =
        friendships::apply_updates(tx, event.event_id, kind, &peer_updates_json(updates), at)
            .await?;
    Ok(ExchangeResult {
        event,
        friendship_updates,
    })
}

pub async fn record_heard_signal(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    signal: &HeardSignal<'_>,
) -> Result<Uuid, StoreError> {
    let observation_id = encounters::record_heard_account(
        tx,
        expected_generation,
        signal.listener_agent,
        signal.source_observation_id,
        signal.allowed_detail,
        signal.observed_at_rfc3339,
    )
    .await?;
    let change = Signal {
        agent: signal.listener_agent,
        peer: signal.peer_agent,
        observation_id,
        source_kind: SourceKind::HeardAccount,
        effect: signal.effect.as_str(),
        note: signal.note,
        at_rfc3339: signal.observed_at_rfc3339,
    };
    friendships::record_signal(tx, &change).await?;
    Ok(observation_id)
}

pub async fn record_post_read_signal(
    tx: &Transaction<'_>,
    expected_generation: Option<i64>,
    signal: &PostReadSignal<'_>,
) -> Result<Uuid, StoreError> {
    let (observation_id, author) = encounters::record_post_read(
        tx,
        expected_generation,
        signal.reader_agent,
        signal.post_id,
        signal.read_at_rfc3339,
    )
    .await?;
    let change = Signal {
        agent: signal.reader_agent,
        peer: &author,
        observation_id,
        source_kind: SourceKind::PostRead,
        effect: signal.effect.as_str(),
        note: signal.note,
        at_rfc3339: signal.read_at_rfc3339,
    };
    friendships::record_signal(tx, &change).await?;
    Ok(observation_id)
}

/// The friendships a World step is told of and may change, as cognition keeps them.
pub struct Kept;

impl Friendships for Kept {
    fn of<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        agent: &'a str,
    ) -> FriendshipsFuture<'a, Vec<PeerStance>> {
        Box::pin(async move {
            Ok(friendships::list_for_agent(tx)
                .await?
                .into_iter()
                .filter(|f| f.agent_id == agent)
                .map(|f| PeerStance {
                    peer_agent_id: f.peer_agent_id,
                    stance: f.stance.as_str(),
                    note: f.note,
                    last_observation_id: f.last_observation_id,
                    direct_event_count: f.direct_event_count,
                    indirect_event_count: f.indirect_event_count,
                    work_event_count: f.work_event_count,
                    revision: f.revision,
                })
                .collect())
        })
    }

    fn revisions<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        agents: &'a [String],
        within: bool,
    ) -> FriendshipsFuture<'a, Vec<StanceRevision>> {
        Box::pin(friendships::revisions(tx, agents, within))
    }

    fn met<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        event: &'a CommittedEvent,
        updates: &'a [PeerUpdate],
        occurred_at_rfc3339: &'a str,
    ) -> FriendshipsFuture<'a, i32> {
        Box::pin(async move {
            let updates = peer_updates_json(updates);
            let kind = SourceKind::DirectExchange;
            friendships::apply_updates(tx, event.event_id, kind, &updates, occurred_at_rfc3339)
                .await
        })
    }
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
    if !switch::is_enabled(tx).await? {
        return Ok(Snapshot::disabled(agent.as_str()));
    }
    let recall = events::list_active_observations(tx)
        .await?
        .into_iter()
        .filter(|obs| obs.agent_id == agent.as_str())
        .filter_map(|obs| {
            let summary = events::recall_line(&obs)?;
            Some(WorldEventRecall {
                id: obs.event_id.to_string(),
                revision: format!("r{}", obs.event_revision),
                summary,
                origin: obs.origin,
                sources: Vec::new(),
            })
        })
        .collect();
    let held_lines = friendships::held_lines(tx, agent.as_str()).await?;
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
