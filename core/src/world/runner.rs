// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Live World engine runner for `pair_exchange` and `day_generation` (lina#1635).
//!
//! Calls `WorldClient` using `world::models::TABLE` routing (`world:pair_exchange` and
//! `world:day_generation`), validates strict `deny_unknown_fields` JSON outputs with no session,
//! room, transcript, or numeric score, and commits only conservative World state inside owner
//! transactions guarded by `world.require_active_generation` so disabling or restarting World
//! discards in-flight turns and never replays missed turns.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::model::world::{WorldCallError, WorldClient, WorldRequest};
use crate::store::{AgentId, OwnerStore, Store, StoreError, Transaction};
use crate::world::events::{
    self, CommittedEvent, EventKind, NewEvent, PrivateExchangeOutcome, TrustGrade,
};
use crate::world::friendships::{self, EngineState, ExchangeResult, Friendship, PeerUpdate};
use crate::world::models::WorldStep;

const PAIR_SYSTEM: &str = "\
You are the LINA World Engine backend simulating a private fictional encounter between the listed agents.
This is NOT a chat session. Output ONLY conservative World state as one JSON object with these exact keys:
- \"summary\": string (one concise sentence describing what happened, no dialogue or quotes)
- \"agreement\": string or null (optional short fictional agreement; never a real calendar booking, task, approval, deadline, or work authority)
- \"mood_shift\": string or null (optional brief qualitative tone)
- \"tags\": array of short strings (optional)
- \"participant_views\": object mapping every participant agent_id (and no other agent) to that agent's own concise remembered view
- \"peer_updates\": array of objects, each with exact keys {\"agent_id\", \"peer_agent_id\", \"effect\", \"note\"}, where effect is \"closer\", \"neutral\", or \"cooler\"

Hard rules:
- NEVER include a transcript, dialogue, messages, room_id, session_id, conversation_id, score, weight, origin, work_authority, or affection_step.
- NEVER mention any agent not listed in participants.
- Each participant reacts independently based on its own character and prior stance; never copy one side's update to the other.
- Fictional agreements never change real calendars, goals, to-dos, approvals, reminders, or #179 affection.
- Output raw JSON only, with no prose before or after.";

const DAY_SYSTEM: &str = "\
You are the LINA World Engine backend generating one conservative later-day fictional event for a single agent.
Ground it in the agent's own character, active observations, and directional friendships.
Output ONLY one JSON object with these exact keys:
- \"cause\": string (short snake_case cause tag)
- \"summary\": string (one concise sentence of the later-day fictional event)
- \"detail\": string (that agent's concise personal observation; reflects its voice and stance without dialogue transcripts or numeric scores)
- \"made_from\": array of exact event_ref strings copied from the provided observations that this entry draws on (empty array if none)

Hard rules:
- NEVER include extra keys such as transcript, messages, room_id, session_id, score, weight, origin, work_authority, or affection_step.
- Preserve provenance: keep \"heard\" or published-post accounts distinct from firsthand \"witnessed\" experience; retellings are not direct experience.
- Fictional events never create real facts, calendar bookings, goals, to-dos, approvals, deadlines, reminders, work authority, or #179 affection changes.
- Only cite event_ref values listed in the input observations.
- Output raw JSON only, with no prose before or after.";

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("world model call failed: {0}")]
    Model(String),
    #[error("invalid world runner input: {0}")]
    InvalidInput(String),
    #[error("invalid world model output: {0}")]
    InvalidOutput(String),
}

impl From<tokio_postgres::Error> for RunnerError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Store(error.into())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExchangeSpec {
    pub occurred_at_rfc3339: String,
    pub participants: Vec<String>,
    pub cause: String,
    pub topic: String,
    pub caused_by_event_id: Option<Uuid>,
    pub made_from: Vec<String>,
    pub trust_grade: TrustGrade,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaySpec {
    pub agent: String,
    pub occurred_at_rfc3339: String,
    pub hint: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CyclePlan {
    pub exchanges: Vec<ExchangeSpec>,
    pub days: Vec<DaySpec>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairExchangeDraft {
    pub summary: String,
    #[serde(default)]
    pub agreement: Option<String>,
    #[serde(default)]
    pub mood_shift: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub participant_views: BTreeMap<String, String>,
    pub peer_updates: Vec<PeerUpdate>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DayEntryDraft {
    pub cause: String,
    pub summary: String,
    pub detail: String,
    #[serde(default)]
    pub made_from: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExchangeOutcome {
    Committed {
        activity: Uuid,
        request_id: Uuid,
        model: String,
        result: ExchangeResult,
    },
    Disabled,
    SkippedReplay,
    CancelledDisabled,
    CancelledStaleGeneration,
    CancelledStaleSource,
}

impl ExchangeOutcome {
    fn halted_by_switch(&self) -> bool {
        matches!(
            self,
            Self::Disabled | Self::CancelledDisabled | Self::CancelledStaleGeneration
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DayOutcome {
    Committed {
        activity: Uuid,
        request_id: Uuid,
        model: String,
        event: CommittedEvent,
    },
    Disabled,
    SkippedReplay,
    CancelledDisabled,
    CancelledStaleGeneration,
    CancelledStaleSource,
}

impl DayOutcome {
    fn halted_by_switch(&self) -> bool {
        matches!(
            self,
            Self::Disabled | Self::CancelledDisabled | Self::CancelledStaleGeneration
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CycleOutcome {
    Disabled,
    Completed {
        exchanges: Vec<ExchangeOutcome>,
        days: Vec<DayOutcome>,
        halted_by_switch: bool,
    },
}

/// Supplies the next World simulation cycle when World is enabled.
pub trait ScheduleSource {
    fn next_cycle(
        &mut self,
        now: DateTime<Utc>,
        state: &EngineState,
    ) -> impl Future<Output = Option<CyclePlan>> + Send;
}

pub struct WorldRunner {
    owner_store: OwnerStore,
    app_store: Store,
    client: Arc<WorldClient>,
}

#[derive(Serialize)]
struct AgentProfilePrompt {
    agent_id: String,
    display_name: String,
    specialty: String,
    persona: String,
}

#[derive(Serialize)]
struct FriendshipPrompt {
    peer_agent_id: String,
    stance: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    direct_event_count: i32,
    indirect_event_count: i32,
    work_event_count: i32,
}

#[derive(Serialize)]
struct PairParticipantPrompt {
    agent_id: String,
    display_name: String,
    specialty: String,
    persona: String,
    known_peers: Vec<FriendshipPrompt>,
}

#[derive(Serialize)]
struct PairExchangeInput<'a> {
    occurred_at: &'a str,
    cause: &'a str,
    topic: &'a str,
    participants: Vec<PairParticipantPrompt>,
}

#[derive(Serialize)]
struct ObservationPrompt {
    event_ref: String,
    how: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    heard_from_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    heard_from_post_id: Option<String>,
    source_ref: String,
    detail: String,
}

#[derive(Serialize)]
struct DayGenerationInput<'a> {
    occurred_at: &'a str,
    agent: AgentProfilePrompt,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
    observations: Vec<ObservationPrompt>,
    friendships: Vec<FriendshipPrompt>,
}

struct AgentProfile {
    display_name: String,
    specialty: String,
    persona: String,
}

enum CommitRejection {
    Disabled,
    StaleGeneration,
    Replay,
    StaleSource,
}

impl WorldRunner {
    pub fn new(owner_store: OwnerStore, app_store: Store, client: Arc<WorldClient>) -> Self {
        Self {
            owner_store,
            app_store,
            client,
        }
    }

    /// Reads the current persistent World switch state (`world.engine_state`).
    pub async fn engine_state(&self) -> Result<EngineState, RunnerError> {
        let mut oc = self.owner_store.client().await?;
        let tx = oc.transaction().await?;
        let state = friendships::engine_state(&tx).await?;
        tx.commit().await?;
        Ok(state)
    }

    /// Simulates a 2-agent or group (3+) private encounter strictly as World state (no session,
    /// room, or transcript), validating `pair_exchange` output before committing under the captured
    /// engine `generation`.
    pub async fn run_pair_exchange(
        &self,
        spec: &ExchangeSpec,
    ) -> Result<ExchangeOutcome, RunnerError> {
        self.run_pair_exchange_for(spec, None).await
    }

    async fn run_pair_exchange_for(
        &self,
        spec: &ExchangeSpec,
        expected_generation: Option<i64>,
    ) -> Result<ExchangeOutcome, RunnerError> {
        let ValidatedExchange {
            occurred_at,
            participants,
            cause,
            topic,
        } = validate_exchange_spec(spec)?;
        let state = self.engine_state().await?;
        if !state.enabled {
            return Ok(ExchangeOutcome::Disabled);
        }
        if expected_generation.is_some_and(|g| state.generation != g) {
            return Ok(ExchangeOutcome::CancelledStaleGeneration);
        }
        let generation = expected_generation.unwrap_or(state.generation);
        if precedes_resume(occurred_at, &state) {
            return Ok(ExchangeOutcome::SkippedReplay);
        }

        let allowed_participants: BTreeSet<String> = participants.iter().cloned().collect();
        let explicit_made_from: BTreeSet<String> = spec
            .made_from
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let mut participant_prompts = Vec::with_capacity(participants.len());
        let mut expected_friendships: Vec<(String, String, i32)> = Vec::new();
        for name in &participants {
            let id = AgentId::new(name.clone());
            let (profile, observations, peers) = self
                .app_store
                .scoped(&id, async |tx| {
                    let profile = read_agent_profile(tx, name).await?;
                    let observations = events::list_active_observations(tx).await?;
                    let peers = friendships::list_for_agent(tx).await?;
                    Ok((profile, observations, peers))
                })
                .await?;
            let obs_refs: BTreeMap<Uuid, String> = observations
                .into_iter()
                .filter(|obs| obs.agent_id == *name)
                .map(|obs| {
                    (
                        obs.observation_id,
                        events::event_source_ref(obs.event_id, obs.event_revision),
                    )
                })
                .collect();
            // Absent agents never enter the encounter prompt, even when a participant knows them.
            // Only include a prior friendship note when its backing event is explicitly cited in
            // `spec.made_from`, keeping independent encounters free of untracked note text so
            // `world.root_sources` does not collapse distinct meetings while still cascading any
            // withdrawal of cited prior encounters.
            let known_peers = peers
                .into_iter()
                .filter(|f| f.agent_id == *name && allowed_participants.contains(&f.peer_agent_id))
                .map(|f| {
                    expected_friendships.push((
                        f.agent_id.clone(),
                        f.peer_agent_id.clone(),
                        f.revision,
                    ));
                    let include_note = f
                        .last_observation_id
                        .and_then(|id| obs_refs.get(&id))
                        .is_some_and(|r| explicit_made_from.contains(r));
                    friendship_prompt(f, include_note)
                })
                .collect();
            participant_prompts.push(PairParticipantPrompt {
                agent_id: name.clone(),
                display_name: profile.display_name,
                specialty: profile.specialty,
                persona: profile.persona,
                known_peers,
            });
        }
        expected_friendships.sort();

        let input = serde_json::to_string(&PairExchangeInput {
            occurred_at: spec.occurred_at_rfc3339.trim(),
            cause,
            topic,
            participants: participant_prompts,
        })
        .map_err(|e| RunnerError::InvalidInput(e.to_string()))?;

        let activity = Uuid::new_v4();
        let initiator = AgentId::new(participants[0].clone());
        let answer = self
            .client
            .send(WorldRequest {
                agent: &initiator,
                step: WorldStep::PairExchange,
                activity,
                system: PAIR_SYSTEM,
                input: &input,
            })
            .await;
        let completion = match answer.result {
            Ok(completion) => completion,
            Err(WorldCallError::Off) => return Ok(ExchangeOutcome::Disabled),
            Err(WorldCallError::Store(error)) => return Err(error.into()),
            Err(error @ WorldCallError::Model(_)) => {
                return Err(RunnerError::Model(error.to_string()));
            }
        };
        let draft = parse_pair_exchange_draft(&completion.text, &allowed_participants)?;

        let event = NewEvent {
            event_id: None,
            kind: EventKind::PrivateExchange,
            occurred_at_rfc3339: spec.occurred_at_rfc3339.trim().to_owned(),
            participants,
            cause: cause.to_owned(),
            caused_by_event_id: spec.caused_by_event_id,
            summary: draft.summary.clone(),
            outcome: Some(PrivateExchangeOutcome {
                summary: draft.summary,
                agreement: draft.agreement,
                mood_shift: draft.mood_shift,
                tags: draft.tags,
            }),
            made_from: spec.made_from.clone(),
            trust_grade: spec.trust_grade,
            participant_views: draft.participant_views,
        };

        let mut oc = self.owner_store.client().await?;
        let tx = oc.transaction().await?;
        let committed = commit_exchange_event(
            &tx,
            generation,
            &event,
            &draft.peer_updates,
            &expected_friendships,
        )
        .await;
        match committed {
            Ok(Some(result)) => {
                tx.commit().await?;
                Ok(ExchangeOutcome::Committed {
                    activity,
                    request_id: answer.request_id,
                    model: answer.model,
                    result,
                })
            }
            Ok(None) => Ok(ExchangeOutcome::CancelledStaleSource),
            Err(error) => match classify_commit_rejection(&error) {
                Some(CommitRejection::Disabled) => Ok(ExchangeOutcome::CancelledDisabled),
                Some(CommitRejection::StaleGeneration) => {
                    Ok(ExchangeOutcome::CancelledStaleGeneration)
                }
                Some(CommitRejection::Replay) => Ok(ExchangeOutcome::SkippedReplay),
                Some(CommitRejection::StaleSource) => Ok(ExchangeOutcome::CancelledStaleSource),
                None => Err(RunnerError::Store(error)),
            },
        }
    }

    /// Generates one later-day fictional World event for a single agent using only that agent's
    /// own RLS-scoped observations and directional friendships.
    pub async fn run_day_generation(&self, spec: &DaySpec) -> Result<DayOutcome, RunnerError> {
        self.run_day_generation_for(spec, None).await
    }

    async fn run_day_generation_for(
        &self,
        spec: &DaySpec,
        expected_generation: Option<i64>,
    ) -> Result<DayOutcome, RunnerError> {
        let agent_name = spec.agent.trim();
        if agent_name.is_empty() {
            return Err(RunnerError::InvalidInput("agent must not be blank".into()));
        }
        let occurred_at = parse_rfc3339(spec.occurred_at_rfc3339.trim())?;
        let state = self.engine_state().await?;
        if !state.enabled {
            return Ok(DayOutcome::Disabled);
        }
        if expected_generation.is_some_and(|g| state.generation != g) {
            return Ok(DayOutcome::CancelledStaleGeneration);
        }
        let generation = expected_generation.unwrap_or(state.generation);
        if precedes_resume(occurred_at, &state) {
            return Ok(DayOutcome::SkippedReplay);
        }

        let agent_id = AgentId::new(agent_name.to_owned());
        let (profile, observations, friendships) = self
            .app_store
            .scoped(&agent_id, async |tx| {
                let profile = read_agent_profile(tx, agent_name).await?;
                let observations = events::list_active_observations(tx).await?;
                let friendships = friendships::list_for_agent(tx).await?;
                Ok((profile, observations, friendships))
            })
            .await?;

        let mut allowed_refs = BTreeSet::new();
        let mut obs_refs = BTreeMap::new();
        let mut expected_observations: Vec<(Uuid, i32)> = Vec::new();
        let obs_prompts: Vec<ObservationPrompt> = observations
            .into_iter()
            .filter(|obs| obs.agent_id == agent_name)
            .map(|obs| {
                let event_ref = events::event_source_ref(obs.event_id, obs.event_revision);
                allowed_refs.insert(event_ref.clone());
                obs_refs.insert(obs.observation_id, event_ref.clone());
                expected_observations.push((obs.observation_id, obs.event_revision));
                ObservationPrompt {
                    event_ref,
                    how: obs.how,
                    heard_from_agent: obs.heard_from_agent,
                    heard_from_post_id: obs.heard_from_post_id.map(|id| id.to_string()),
                    source_ref: obs.source_ref,
                    detail: obs.detail,
                }
            })
            .collect();
        expected_observations.sort();
        let mut expected_friendships: Vec<(String, String, i32)> = Vec::new();
        let mut note_refs: BTreeSet<String> = BTreeSet::new();
        let friendship_prompts: Vec<FriendshipPrompt> = friendships
            .into_iter()
            .filter(|f| f.agent_id == agent_name)
            .map(|f| {
                expected_friendships.push((
                    f.agent_id.clone(),
                    f.peer_agent_id.clone(),
                    f.revision,
                ));
                let backing_ref = f.last_observation_id.and_then(|id| obs_refs.get(&id));
                let include_note = backing_ref.is_some() && !f.note.trim().is_empty();
                if include_note && let Some(src) = backing_ref {
                    note_refs.insert(src.clone());
                }
                friendship_prompt(f, include_note)
            })
            .collect();
        expected_friendships.sort();

        let hint = spec
            .hint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let input = serde_json::to_string(&DayGenerationInput {
            occurred_at: spec.occurred_at_rfc3339.trim(),
            agent: AgentProfilePrompt {
                agent_id: agent_name.to_owned(),
                display_name: profile.display_name,
                specialty: profile.specialty,
                persona: profile.persona,
            },
            hint,
            observations: obs_prompts,
            friendships: friendship_prompts,
        })
        .map_err(|e| RunnerError::InvalidInput(e.to_string()))?;

        let activity = Uuid::new_v4();
        let answer = self
            .client
            .send(WorldRequest {
                agent: &agent_id,
                step: WorldStep::DayGeneration,
                activity,
                system: DAY_SYSTEM,
                input: &input,
            })
            .await;
        let completion = match answer.result {
            Ok(completion) => completion,
            Err(WorldCallError::Off) => return Ok(DayOutcome::Disabled),
            Err(WorldCallError::Store(error)) => return Err(error.into()),
            Err(error @ WorldCallError::Model(_)) => {
                return Err(RunnerError::Model(error.to_string()));
            }
        };
        let draft = parse_day_entry_draft(&completion.text, &allowed_refs)?;
        let mut made_from: BTreeSet<String> = draft.made_from.into_iter().collect();
        made_from.extend(note_refs);

        let mut views = BTreeMap::new();
        views.insert(agent_name.to_owned(), draft.detail);
        let event = NewEvent {
            event_id: None,
            kind: EventKind::Event,
            occurred_at_rfc3339: spec.occurred_at_rfc3339.trim().to_owned(),
            participants: vec![agent_name.to_owned()],
            cause: draft.cause,
            caused_by_event_id: None,
            summary: draft.summary,
            outcome: None,
            made_from: made_from.into_iter().collect(),
            trust_grade: TrustGrade::External,
            participant_views: views,
        };

        let mut oc = self.owner_store.client().await?;
        let tx = oc.transaction().await?;
        let committed = commit_day_event(
            &tx,
            generation,
            &event,
            &expected_observations,
            &expected_friendships,
        )
        .await;
        match committed {
            Ok(Some(event)) => {
                tx.commit().await?;
                Ok(DayOutcome::Committed {
                    activity,
                    request_id: answer.request_id,
                    model: answer.model,
                    event,
                })
            }
            Ok(None) => Ok(DayOutcome::CancelledStaleSource),
            Err(error) => match classify_commit_rejection(&error) {
                Some(CommitRejection::Disabled) => Ok(DayOutcome::CancelledDisabled),
                Some(CommitRejection::StaleGeneration) => Ok(DayOutcome::CancelledStaleGeneration),
                Some(CommitRejection::Replay) => Ok(DayOutcome::SkippedReplay),
                Some(CommitRejection::StaleSource) => Ok(DayOutcome::CancelledStaleSource),
                None => Err(RunnerError::Store(error)),
            },
        }
    }

    /// Runs scheduled encounters before later-day entries so day generation reflects completed
    /// exchanges. Captures one engine `generation` for the whole cycle and stops immediately if
    /// World is disabled or restarted.
    pub async fn run_cycle(&self, plan: &CyclePlan) -> Result<CycleOutcome, RunnerError> {
        let state = self.engine_state().await?;
        if !state.enabled {
            return Ok(CycleOutcome::Disabled);
        }
        self.run_cycle_for(plan, state.generation).await
    }

    async fn run_cycle_for(
        &self,
        plan: &CyclePlan,
        expected_generation: i64,
    ) -> Result<CycleOutcome, RunnerError> {
        let mut exchanges = Vec::with_capacity(plan.exchanges.len());
        let mut days = Vec::with_capacity(plan.days.len());
        for spec in &plan.exchanges {
            let outcome = self
                .run_pair_exchange_for(spec, Some(expected_generation))
                .await?;
            let halted = outcome.halted_by_switch();
            exchanges.push(outcome);
            if halted {
                return Ok(CycleOutcome::Completed {
                    exchanges,
                    days,
                    halted_by_switch: true,
                });
            }
        }
        for spec in &plan.days {
            let outcome = self
                .run_day_generation_for(spec, Some(expected_generation))
                .await?;
            let halted = outcome.halted_by_switch();
            days.push(outcome);
            if halted {
                return Ok(CycleOutcome::Completed {
                    exchanges,
                    days,
                    halted_by_switch: true,
                });
            }
        }
        Ok(CycleOutcome::Completed {
            exchanges,
            days,
            halted_by_switch: false,
        })
    }

    /// Periodically checks `world.engine_state`, skips ticks while World is off, runs at most one
    /// cycle per tick without queuing missed ticks, and exits cleanly when `stop` becomes `true`.
    pub async fn run_loop(
        &self,
        mut source: impl ScheduleSource,
        interval: Duration,
        mut stop: watch::Receiver<bool>,
    ) {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if *stop.borrow() {
                return;
            }
            tokio::select! {
                _ = stop.changed() => return,
                _ = ticker.tick() => {}
            }
            let state = match self.engine_state().await {
                Ok(state) => state,
                Err(error) => {
                    eprintln!("lina-core: world runner state check failed: {error}");
                    continue;
                }
            };
            if !state.enabled {
                continue;
            }
            let now = DateTime::<Utc>::from(SystemTime::now());
            let maybe_plan = tokio::select! {
                _ = stop.changed() => return,
                plan = source.next_cycle(now, &state) => plan,
            };
            let Some(plan) = maybe_plan else {
                continue;
            };
            tokio::select! {
                _ = stop.changed() => return,
                result = self.run_cycle_for(&plan, state.generation) => {
                    if let Err(error) = result {
                        eprintln!("lina-core: world runner cycle failed: {error}");
                    }
                }
            }
        }
    }
}

/// Parses and validates a `pair_exchange` JSON payload against `allowed_participants`.
pub fn parse_pair_exchange_draft(
    raw: &str,
    allowed_participants: &BTreeSet<String>,
) -> Result<PairExchangeDraft, RunnerError> {
    let json_text = extract_json_object(raw)?;
    let mut draft: PairExchangeDraft = serde_json::from_str(json_text)
        .map_err(|e| RunnerError::InvalidOutput(format!("pair_exchange JSON rejected: {e}")))?;

    draft.summary = draft.summary.trim().to_owned();
    if draft.summary.is_empty() {
        return Err(RunnerError::InvalidOutput(
            "pair_exchange summary must not be blank".into(),
        ));
    }
    draft.agreement = draft
        .agreement
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    draft.mood_shift = draft
        .mood_shift
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut tags = Vec::with_capacity(draft.tags.len());
    for tag in draft.tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            return Err(RunnerError::InvalidOutput(
                "pair_exchange tags must not contain blank entries".into(),
            ));
        }
        tags.push(trimmed.to_owned());
    }
    draft.tags = tags;

    let mut views = BTreeMap::new();
    for (agent, detail) in draft.participant_views {
        let agent = agent.trim();
        let detail = detail.trim();
        if !allowed_participants.contains(agent) {
            return Err(RunnerError::InvalidOutput(format!(
                "participant_views names non-participant agent {agent:?}"
            )));
        }
        if detail.is_empty() {
            return Err(RunnerError::InvalidOutput(format!(
                "participant_views entry for {agent:?} must not be blank"
            )));
        }
        if views.insert(agent.to_owned(), detail.to_owned()).is_some() {
            return Err(RunnerError::InvalidOutput(format!(
                "duplicate participant_views entry for {agent:?}"
            )));
        }
    }
    if views.len() != allowed_participants.len() {
        return Err(RunnerError::InvalidOutput(
            "participant_views must include every participant exactly once".into(),
        ));
    }
    draft.participant_views = views;

    let mut seen_edges = BTreeSet::new();
    let mut updates = Vec::with_capacity(draft.peer_updates.len());
    for mut update in draft.peer_updates {
        update.agent_id = update.agent_id.trim().to_owned();
        update.peer_agent_id = update.peer_agent_id.trim().to_owned();
        update.note = update.note.trim().to_owned();
        if update.agent_id == update.peer_agent_id {
            return Err(RunnerError::InvalidOutput(
                "peer_updates entry must name two distinct agents".into(),
            ));
        }
        if !allowed_participants.contains(&update.agent_id)
            || !allowed_participants.contains(&update.peer_agent_id)
        {
            return Err(RunnerError::InvalidOutput(format!(
                "peer_updates references non-participant ({:?} -> {:?})",
                update.agent_id, update.peer_agent_id
            )));
        }
        if update.note.is_empty() {
            return Err(RunnerError::InvalidOutput(
                "peer_updates note must not be blank".into(),
            ));
        }
        if !seen_edges.insert((update.agent_id.clone(), update.peer_agent_id.clone())) {
            return Err(RunnerError::InvalidOutput(format!(
                "duplicate peer_updates edge ({:?} -> {:?})",
                update.agent_id, update.peer_agent_id
            )));
        }
        updates.push(update);
    }
    draft.peer_updates = updates;
    Ok(draft)
}

/// Parses and validates a `day_generation` JSON payload against the agent's own active event refs.
pub fn parse_day_entry_draft(
    raw: &str,
    allowed_refs: &BTreeSet<String>,
) -> Result<DayEntryDraft, RunnerError> {
    let json_text = extract_json_object(raw)?;
    let mut draft: DayEntryDraft = serde_json::from_str(json_text)
        .map_err(|e| RunnerError::InvalidOutput(format!("day_generation JSON rejected: {e}")))?;

    draft.cause = draft.cause.trim().to_owned();
    draft.summary = draft.summary.trim().to_owned();
    draft.detail = draft.detail.trim().to_owned();
    if draft.cause.is_empty() || draft.summary.is_empty() || draft.detail.is_empty() {
        return Err(RunnerError::InvalidOutput(
            "day_generation cause, summary, and detail must not be blank".into(),
        ));
    }

    let mut refs = BTreeSet::new();
    for src in draft.made_from {
        let trimmed = src.trim();
        if !allowed_refs.contains(trimmed) {
            return Err(RunnerError::InvalidOutput(format!(
                "day_generation made_from cites unpermitted ref {trimmed:?}"
            )));
        }
        refs.insert(trimmed.to_owned());
    }
    draft.made_from = refs.into_iter().collect();
    Ok(draft)
}

fn extract_json_object(raw: &str) -> Result<&str, RunnerError> {
    let trimmed = raw.trim();
    let body = if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .strip_prefix("json")
            .or_else(|| rest.strip_prefix("JSON"))
            .unwrap_or(rest);
        let after_nl = after_lang
            .strip_prefix("\r\n")
            .or_else(|| after_lang.strip_prefix('\n'))
            .ok_or_else(|| RunnerError::InvalidOutput("malformed fenced JSON response".into()))?;
        after_nl
            .strip_suffix("```")
            .map(str::trim)
            .ok_or_else(|| RunnerError::InvalidOutput("unclosed fenced JSON response".into()))?
    } else {
        trimmed
    };
    if !body.starts_with('{') || !body.ends_with('}') {
        return Err(RunnerError::InvalidOutput(
            "world model response must be a single JSON object".into(),
        ));
    }
    Ok(body)
}

struct ValidatedExchange<'a> {
    occurred_at: DateTime<Utc>,
    participants: Vec<String>,
    cause: &'a str,
    topic: &'a str,
}

fn validate_exchange_spec(spec: &ExchangeSpec) -> Result<ValidatedExchange<'_>, RunnerError> {
    let occurred_at = parse_rfc3339(spec.occurred_at_rfc3339.trim())?;
    let cause = spec.cause.trim();
    let topic = spec.topic.trim();
    if cause.is_empty() || topic.is_empty() {
        return Err(RunnerError::InvalidInput(
            "exchange cause and topic must not be blank".into(),
        ));
    }
    let mut seen = BTreeSet::new();
    for participant in &spec.participants {
        let name = participant.trim();
        if name.is_empty() {
            return Err(RunnerError::InvalidInput(
                "exchange participants must not be blank".into(),
            ));
        }
        if !seen.insert(name.to_owned()) {
            return Err(RunnerError::InvalidInput(format!(
                "duplicate exchange participant {name:?}"
            )));
        }
    }
    if seen.len() < 2 {
        return Err(RunnerError::InvalidInput(
            "exchange requires at least two distinct participants".into(),
        ));
    }
    Ok(ValidatedExchange {
        occurred_at,
        participants: seen.into_iter().collect(),
        cause,
        topic,
    })
}

fn parse_rfc3339(raw: &str) -> Result<DateTime<Utc>, RunnerError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| RunnerError::InvalidInput(format!("invalid RFC3339 timestamp {raw:?}: {e}")))
}

fn precedes_resume(occurred_at: DateTime<Utc>, state: &EngineState) -> bool {
    state
        .resumed_at
        .as_deref()
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .is_some_and(|resumed| occurred_at < resumed.with_timezone(&Utc))
}

async fn read_agent_profile(tx: &Transaction<'_>, agent: &str) -> Result<AgentProfile, StoreError> {
    let row = tx
        .query_opt(
            "SELECT coalesce(display_name, agent_id), coalesce(specialty, ''), coalesce(persona, '')
             FROM world.agents
             WHERE agent_id = $1 AND deleted_at IS NULL",
            &[&agent],
        )
        .await?;
    Ok(match row {
        Some(r) => AgentProfile {
            display_name: r.get(0),
            specialty: r.get(1),
            persona: r.get(2),
        },
        None => AgentProfile {
            display_name: agent.to_owned(),
            specialty: String::new(),
            persona: String::new(),
        },
    })
}

fn friendship_prompt(f: Friendship, include_note: bool) -> FriendshipPrompt {
    let note = include_note
        .then(|| f.note.trim().to_owned())
        .filter(|s| !s.is_empty());
    FriendshipPrompt {
        peer_agent_id: f.peer_agent_id,
        stance: f.stance.as_str(),
        note,
        direct_event_count: f.direct_event_count,
        indirect_event_count: f.indirect_event_count,
        work_event_count: f.work_event_count,
    }
}

async fn friendships_match(
    tx: &Transaction<'_>,
    participants: &[String],
    expected: &[(String, String, i32)],
) -> Result<bool, StoreError> {
    let rows = tx
        .query(
            "SELECT agent_id, peer_agent_id, revision
             FROM world.friendships
             WHERE agent_id = ANY($1) AND peer_agent_id = ANY($1)
             ORDER BY agent_id, peer_agent_id",
            &[&participants],
        )
        .await?;
    let current: Vec<(String, String, i32)> = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    Ok(current == expected)
}

async fn agent_friendships_match(
    tx: &Transaction<'_>,
    agent: &str,
    expected: &[(String, String, i32)],
) -> Result<bool, StoreError> {
    let rows = tx
        .query(
            "SELECT agent_id, peer_agent_id, revision
             FROM world.friendships
             WHERE agent_id = $1
             ORDER BY agent_id, peer_agent_id",
            &[&agent],
        )
        .await?;
    let current: Vec<(String, String, i32)> = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    Ok(current == expected)
}

async fn observations_match(
    tx: &Transaction<'_>,
    agent: &str,
    expected: &[(Uuid, i32)],
) -> Result<bool, StoreError> {
    let rows = tx
        .query(
            "SELECT observation_id, event_revision
             FROM world.observations
             WHERE agent_id = $1 AND state = 'active'
             ORDER BY observation_id, event_revision",
            &[&agent],
        )
        .await?;
    let current: Vec<(Uuid, i32)> = rows
        .into_iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    Ok(current == expected)
}

async fn commit_exchange_event(
    tx: &Transaction<'_>,
    expected_generation: i64,
    event: &NewEvent,
    peer_updates: &[PeerUpdate],
    expected_friendships: &[(String, String, i32)],
) -> Result<Option<ExchangeResult>, StoreError> {
    // Match 0345/0340 lock order (engine_state FOR UPDATE -> shared_events.graph) so no concurrent
    // correction, withdrawal, or friendship write can land between revalidation and commit.
    tx.execute(
        "SELECT world.require_active_generation($1, $2::text::timestamptz)",
        &[&expected_generation, &event.occurred_at_rfc3339],
    )
    .await?;
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended('world.shared_events.graph', 0))",
        &[],
    )
    .await?;
    if !friendships_match(tx, &event.participants, expected_friendships).await? {
        return Ok(None);
    }
    Ok(Some(
        friendships::record_private_exchange(tx, Some(expected_generation), event, peer_updates)
            .await?,
    ))
}

async fn commit_day_event(
    tx: &Transaction<'_>,
    expected_generation: i64,
    event: &NewEvent,
    expected_observations: &[(Uuid, i32)],
    expected_friendships: &[(String, String, i32)],
) -> Result<Option<CommittedEvent>, StoreError> {
    // Follow the 0345/0340 lock order: engine_state FOR UPDATE -> shared_events.graph -> events ->
    // advance_processed_at.
    tx.execute(
        "SELECT world.require_active_generation($1, $2::text::timestamptz)",
        &[&expected_generation, &event.occurred_at_rfc3339],
    )
    .await?;
    tx.execute(
        "SELECT pg_advisory_xact_lock(hashtextextended('world.shared_events.graph', 0))",
        &[],
    )
    .await?;
    let agent = &event.participants[0];
    if !observations_match(tx, agent, expected_observations).await?
        || !agent_friendships_match(tx, agent, expected_friendships).await?
    {
        return Ok(None);
    }
    let committed = events::commit_event(tx, event).await?;
    tx.execute(
        "SELECT world.advance_processed_at($1::text::timestamptz)",
        &[&event.occurred_at_rfc3339],
    )
    .await?;
    Ok(Some(committed))
}

fn classify_commit_rejection(error: &StoreError) -> Option<CommitRejection> {
    let StoreError::Postgres(pg) = error else {
        return None;
    };
    let db = pg.as_db_error()?;
    let msg = db.message();
    if db.code() == &SqlState::T_R_SERIALIZATION_FAILURE && msg.contains("stale world generation") {
        Some(CommitRejection::StaleGeneration)
    } else if db.code() == &SqlState::CHECK_VIOLATION
        && msg.contains("world simulation is disabled")
    {
        Some(CommitRejection::Disabled)
    } else if db.code() == &SqlState::CHECK_VIOLATION
        && msg.contains("cannot replay world event from before reactivation")
    {
        Some(CommitRejection::Replay)
    } else if db.code() == &SqlState::CHECK_VIOLATION
        && msg.contains("made_from references a missing, withdrawn, or stale world event revision")
    {
        Some(CommitRejection::StaleSource)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::friendships::Effect;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn pair_exchange_parser_accepts_strict_json_and_rejects_transcripts_scores_and_absent_agents() {
        let allowed = set(&["alpha", "beta"]);
        let ok = parse_pair_exchange_draft(
            r#"```json
{"summary":"Compared field-guide sketches over tea.","agreement":null,"mood_shift":"calm","tags":["sketching"],"participant_views":{"alpha":"Warm talk about botanical ink.","beta":"Brief polite catch-up."},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"Easy conversation."}]}
```"#,
            &allowed,
        )
        .unwrap();
        assert_eq!(ok.peer_updates.len(), 1);
        assert_eq!(ok.peer_updates[0].effect, Effect::Closer);
        assert_eq!(ok.agreement, None);

        for bad in [
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[],"transcript":["a: hi"]}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[],"room_id":"r1"}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[],"origin":"real"}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"x","score":0.8}]}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b","gamma":"leaked"},"peer_updates":[]}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a"},"peer_updates":[]}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"gamma","effect":"closer","note":"x"}]}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"beta","effect":"closer","note":"one"},{"agent_id":"alpha","peer_agent_id":"beta","effect":"cooler","note":"dup"}]}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[{"agent_id":"alpha","peer_agent_id":"alpha","effect":"closer","note":"self"}]}"#,
            r#"{"summary":"ok","participant_views":{"alpha":"a","beta":"b"},"peer_updates":[],"work_authority":"approve"}"#,
            "plain text instead of json",
        ] {
            assert!(
                parse_pair_exchange_draft(bad, &allowed).is_err(),
                "expected rejection for: {bad}"
            );
        }
    }

    #[test]
    fn day_entry_parser_enforces_schema_and_observed_refs() {
        let ev = Uuid::from_u128(7);
        let ref_ok = events::event_source_ref(ev, 1);
        let allowed = set(&[&ref_ok]);
        let ok = parse_day_entry_draft(
            &format!(
                r#"{{"cause":"next_day_walk","summary":"Sketched by the canal.","detail":"Still recalling the quiet chat.","made_from":["{ref_ok}","{ref_ok}"]}}"#
            ),
            &allowed,
        )
        .unwrap();
        assert_eq!(ok.made_from, vec![ref_ok]);

        for bad in [
            r#"{"cause":"c","summary":"s","detail":"d","made_from":["world:event:00000000-0000-0000-0000-000000000099@1"]}"#,
            r#"{"cause":"c","summary":"s","detail":"d","origin":"real"}"#,
            r#"{"cause":"c","summary":"s","detail":"d","affection_step":2}"#,
            r#"{"cause":" ","summary":"s","detail":"d"}"#,
        ] {
            assert!(
                parse_day_entry_draft(bad, &allowed).is_err(),
                "expected rejection for: {bad}"
            );
        }
    }
}
