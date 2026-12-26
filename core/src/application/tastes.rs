// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Joins what an agent likes (`memory::tastes`) with where it spends its time (`world::whereabouts`): one block in a
//! prompt, one reading of an episode, one number space of ids.

use std::cmp::Reverse;

use crate::memory::tastes::{self, FROZEN_INTRO, NOTHING_UNLISTED, names, render_block};
pub use crate::memory::tastes::{
    EpisodeEvidenceInput, EpisodeKind, FROZEN_BLOCK_CAP, OriginKind, RecordKind, RecordedEvidence,
    SourceKind, TasteDetail, TasteEventRow, TasteEvidenceRow, TasteKind, TasteRecord, TasteStatus,
    Valence, Visit, VisitReason, extract_frozen_block, format_summary, goal_block,
    is_protected_ground, validate_label, without_world_tastes, work_tie_break_tastes,
};
use crate::permissions::redact;
use crate::store::{StoreError, Transaction};
use crate::world::whereabouts::{self, Whereabouts};
pub use crate::world::whereabouts::{StatedWhereaboutsInput, state_whereabouts};
use crate::world::{agent, switch};

/// Records one episode with the owner of what it bears out, after taking the switch: it comes before the message, event
/// and record rows.
pub async fn record_evidence(
    tx: &Transaction<'_>,
    input: &EpisodeEvidenceInput,
) -> Result<RecordedEvidence, StoreError> {
    switch::active_since(tx).await?;
    match input.record_kind {
        RecordKind::Taste => tastes::record(tx, input).await,
        RecordKind::Whereabouts => {
            let seen = whereabouts::Evidence {
                place: &input.label,
                valence: input.valence.as_str(),
                sign: input.reaction_valence.sign(),
                episode_key: &input.episode_key,
                episode_kind: input.episode_kind.as_str(),
                observed_on: &input.observed_on,
                source_kind: input.source_kind.as_str(),
                source_ref: &input.source_ref,
                source_revision: &input.source_revision,
                message_id: input.message_id,
                goal_id: input.goal_id,
                world_event_id: input.world_event_id,
                observation_id: input.observation_id,
                origin_kind: input.origin_kind.as_str(),
                person_asserted: input.person_asserted,
                made_from_keys: &input.made_from_keys,
                time_of_day: input.whereabouts_time.as_deref(),
                days: &input.whereabouts_days,
                note: input.note.as_deref(),
                at_rfc3339: input.at_rfc3339.as_deref(),
            };
            let recorded = whereabouts::record(tx, &seen).await?;
            Ok(RecordedEvidence {
                taste_id: recorded.id,
                status: TasteStatus::parse(&recorded.status),
                origin_kind: OriginKind::parse(&recorded.origin_kind),
                eligible: recorded.eligible,
                support_episodes: recorded.support_episodes,
                support_days: recorded.support_days,
                contrary_episodes: recorded.contrary_episodes,
            })
        }
    }
}

/// Records the person disagreeing with a taste or whereabouts without removing or barring it.
pub async fn record_disagreement(
    tx: &Transaction<'_>,
    id: i64,
    source_ref: &str,
    source_revision: &str,
    note: Option<&str>,
    at_rfc3339: Option<&str>,
) -> Result<(), StoreError> {
    if whereabouts::holds(tx, id).await? {
        whereabouts::record_disagreement(tx, id, source_ref, source_revision, note, at_rfc3339)
            .await
    } else {
        tastes::record_disagreement(tx, id, source_ref, source_revision, note, at_rfc3339).await
    }
}

/// Records an owner-grade fact correction, marking the record contested without deleting it.
pub async fn record_fact_correction(
    tx: &Transaction<'_>,
    id: i64,
    source_ref: &str,
    source_revision: &str,
    note: Option<&str>,
    at_rfc3339: Option<&str>,
) -> Result<(), StoreError> {
    if whereabouts::holds(tx, id).await? {
        whereabouts::record_fact_correction(tx, id, source_ref, source_revision, note, at_rfc3339)
            .await
    } else {
        tastes::record_fact_correction(tx, id, source_ref, source_revision, note, at_rfc3339).await
    }
}

/// Pauses or resumes mentioning a topic without treating it as contrary evidence.
pub async fn set_topic_stopped(
    tx: &Transaction<'_>,
    id: i64,
    stopped: bool,
    source_ref: Option<&str>,
    at_rfc3339: Option<&str>,
) -> Result<(), StoreError> {
    if whereabouts::holds(tx, id).await? {
        whereabouts::set_topic_stopped(tx, id, stopped, source_ref, at_rfc3339).await
    } else {
        tastes::set_topic_stopped(tx, id, stopped, source_ref, at_rfc3339).await
    }
}

fn record_of(place: Whereabouts) -> TasteRecord {
    TasteRecord {
        id: place.id,
        agent_id: place.agent_id,
        record_kind: RecordKind::Whereabouts,
        target_kind: TasteKind::Whereabouts,
        label: place.place,
        valence: Valence::parse(&place.valence),
        status: TasteStatus::parse(&place.status),
        origin_kind: OriginKind::parse(&place.origin_kind),
        contested: place.contested,
        topic_stopped: place.topic_stopped,
        whereabouts_time: place.time_of_day,
        whereabouts_days: place.days,
        is_person_entry: place.is_person_entry,
        adopted_on: place.adopted_on,
        last_evidenced_at: place.last_evidenced_at,
        turned: false,
    }
}

/// Lists the calling agent's tastes and whereabouts, the one borne out last first. One night stores all it found at one
/// time. Whereabouts then come first, because the ids of the two kinds do not say which was found first.
pub async fn list_for_agent(tx: &Transaction<'_>) -> Result<Vec<TasteRecord>, StoreError> {
    let mut records = tastes::list(tx).await?;
    let places = whereabouts::list(tx, None).await?;
    records.extend(
        places
            .into_iter()
            .map(|place| (place.seen_at, record_of(place))),
    );
    records.sort_by_key(|(at, record)| {
        Reverse((
            *at,
            record.record_kind == RecordKind::Whereabouts,
            record.id,
        ))
    });
    Ok(records.into_iter().map(|(_, record)| record).collect())
}

/// The records that came from the agent's World: of World origin, or with nothing but World evidence, whether or not it
/// counts. A record whose World evidence does not count has no World origin yet.
pub(crate) async fn from_world(tx: &Transaction<'_>) -> Result<Vec<i64>, StoreError> {
    let mut ids = tastes::from_world(tx).await?;
    ids.extend(whereabouts::from_world(tx).await?);
    Ok(ids)
}

/// Internal inspection read showing the record, source/revision evidence, and event history.
pub async fn inspect_internal(
    tx: &Transaction<'_>,
    id: i64,
) -> Result<Option<TasteDetail>, StoreError> {
    let Some(place) = whereabouts::list(tx, Some(id)).await?.pop() else {
        return tastes::inspect(tx, id).await;
    };
    let (evidence, events) = whereabouts::trail(tx, id).await?;
    Ok(Some(TasteDetail {
        record: record_of(place),
        evidence: evidence.iter().map(TasteEvidenceRow::decode).collect(),
        events: events.iter().map(TasteEventRow::decode).collect(),
    }))
}

/// Renders the frozen taste and whereabouts block for conversation creation and compaction. `lately` is what the agent
/// has said to the person in the last days.
pub async fn frozen_block(
    tx: &Transaction<'_>,
    lately: &[String],
) -> Result<Option<String>, StoreError> {
    let records = list_for_agent(tx).await?;
    Ok(render_block(&records, FROZEN_INTRO, |t| {
        names(lately, &t.label).then_some("spoken of lately")
    }))
}

/// The fixed text that keeps an agent from claiming a liking it has not come to, or `None` while its self refiner is off.
pub(crate) async fn nothing_unlisted(
    tx: &Transaction<'_>,
) -> Result<Option<&'static str>, StoreError> {
    let on = agent::self_refining(tx).await?;
    Ok(on.then_some(NOTHING_UNLISTED))
}

/// The one rule for tastes of World origin while World is off: a request names none of them. Their rows and the stored
/// prompt keep them, so a request names them again once World is on.
/// The text is masked again here, because the mask can have learned a form of key since the prompt was stored.
pub async fn prompt_for_request(tx: &Transaction<'_>, stored: &str) -> Result<String, StoreError> {
    Ok(match without_world_tastes(stored) {
        Some(without) if !switch::is_enabled(tx).await? => redact::stored(&without),
        _ => redact::stored(stored),
    })
}

/// Formats the short owner-facing character-profile summary without IDs, counts, scores, or
/// private evidence. Returns `None` when no eligible adopted taste exists.
pub async fn summary(tx: &Transaction<'_>) -> Result<Option<String>, StoreError> {
    let records = list_for_agent(tx).await?;
    Ok(format_summary(&records))
}
