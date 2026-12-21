//! Independent parallel replies (blind first round), follow-up access filtering,
//! source deduplication, and exception-checked synthesis (lina#673, lina#1260).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Distinguishes original evidence from peer conclusions so peer views cannot leak into round 1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemOrigin {
    Source,
    PeerOpinion { round: u32, author: String },
}

/// Source material available to a panel, tagged with its canonical original and permitted readers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceItem {
    pub source_id: String,
    /// Copies, mirrors, and summaries of the same original share one `canonical_id`.
    pub canonical_id: String,
    pub title: String,
    pub version: String,
    pub content: String,
    pub permitted_agents: BTreeSet<String>,
}

impl SourceItem {
    pub fn permits(&self, agent: &str) -> bool {
        self.permitted_agents.contains(agent)
    }
}

/// Relevant fact shared before round 1 with participants permitted to read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFact {
    pub fact_id: String,
    pub statement: String,
    pub source_id: String,
    pub permitted_agents: BTreeSet<String>,
}

/// Missing condition declared and shared with every participant before round 1.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingCondition {
    pub id: String,
    pub description: String,
}

/// Structured summary entry so core code can strip peer opinions and unpermitted source notes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SummaryEntry {
    pub text: String,
    pub origin: ItemOrigin,
    /// Optional source backing this entry; when present, only permitted readers receive it.
    #[serde(default)]
    pub source_id: Option<String>,
}

/// Retrieval hit passed into round preparation; peer opinions are stripped before any agent sees them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetrievalItem {
    pub source_id: String,
    pub content: String,
    pub origin: ItemOrigin,
    pub permitted_agents: BTreeSet<String>,
}

/// Input to prepare an independent blind first round for two or more participants.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PanelQuestion {
    pub request_id: String,
    pub question: String,
    pub participants: Vec<String>,
    pub sources: Vec<SourceItem>,
    pub shared_facts: Vec<SharedFact>,
    pub missing_conditions: Vec<MissingCondition>,
    #[serde(default)]
    pub summary_entries: Vec<SummaryEntry>,
    #[serde(default)]
    pub retrieval_items: Vec<RetrievalItem>,
}

/// Per-participant initial context built before any reply arrives.
/// Holds no peer opinions in context, summaries, or retrieval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlindContext {
    pub agent: String,
    pub question: String,
    pub permitted_sources: Vec<SourceItem>,
    pub shared_facts: Vec<SharedFact>,
    pub missing_conditions: Vec<MissingCondition>,
    pub summary_entries: Vec<SummaryEntry>,
    pub retrieval: Vec<RetrievalItem>,
}

/// Directional stance recorded in a participant's first-round reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stance {
    Support,
    Oppose,
    Conditional,
    Uncertain,
}

/// Specific exception raised by a participant against a claim or plan, citing an original source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaterialException {
    /// Stable identifier within the raising participant's reply so verifications match one exception.
    pub id: String,
    pub description: String,
    pub cited_source_id: String,
    pub condition: String,
}

/// Initial blind-round reply recorded for one participant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantReply {
    pub agent: String,
    /// Role/title for attribution only; never counts as proof or approval.
    pub title: String,
    pub judgment: String,
    pub stance: Stance,
    pub supporting_sources: Vec<String>,
    pub missing_facts: Vec<String>,
    pub what_would_change_it: String,
    #[serde(default)]
    pub exception: Option<MaterialException>,
    /// Additional sources this reply depends on when checking follow-up permissions.
    #[serde(default)]
    pub required_source_ids: BTreeSet<String>,
    /// Optional explicit allowlist restricting which peers may read this reply in follow-ups.
    #[serde(default)]
    pub restricted_to: Option<BTreeSet<String>>,
}

/// Final outcome recorded for one participant in a blind round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ParticipantOutcome {
    Replied(Box<ParticipantReply>),
    Missing { agent: String, reason: String },
}

/// Errors produced when enforcing blind-round invariants.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PanelError {
    #[error("a single-recipient request needs no panel")]
    SingleRecipient,
    #[error("participant `{0}` is not part of this panel")]
    UnknownParticipant(String),
    #[error("participant `{0}` already has a recorded outcome in this round")]
    DuplicateReply(String),
    #[error("participant `{agent}` reply is incomplete: {reason}")]
    IncompleteReply { agent: String, reason: &'static str },
    #[error("missing reply reason for `{0}` must not be empty")]
    EmptyMissingReason(String),
}

/// Active blind first round collecting independent replies before peer views are revealed.
#[derive(Clone, Debug)]
pub struct BlindRound {
    request_id: String,
    participants: BTreeSet<String>,
    contexts: BTreeMap<String, BlindContext>,
    outcomes: BTreeMap<String, ParticipantOutcome>,
    missing_conditions: Vec<MissingCondition>,
}

/// Immutable snapshot of a completed blind first round.
/// Stored in a `BTreeMap` keyed by participant ID so arrival order cannot change the record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedBlindRound {
    pub request_id: String,
    pub participants: BTreeSet<String>,
    pub missing_conditions: Vec<MissingCondition>,
    pub outcomes: BTreeMap<String, ParticipantOutcome>,
}

/// Follow-up view filtered to only the replies and statuses `viewer` is currently allowed to read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FollowUpView {
    pub viewer: String,
    pub permitted_replies: BTreeMap<String, ParticipantReply>,
    pub missing_replies: BTreeMap<String, String>,
    pub withheld_agents: Vec<String>,
}

/// Canonical source grouping showing how duplicate citations collapse into one independent source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeduplicatedSource {
    pub canonical_id: String,
    pub cited_ids: BTreeSet<String>,
    pub citing_agents: BTreeSet<String>,
}

/// Result of checking one specific raised material exception against its current original source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginalSourceVerification {
    pub exception_from: String,
    pub exception_id: String,
    pub canonical_id: String,
    pub checked_version: String,
    /// `Some(true)` = exception holds; `Some(false)` = refuted against original; `None` = unresolved.
    pub exception_applies: Option<bool>,
    pub note: String,
}

/// Status of one participant-raised exception in the synthesized final answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionCheck {
    pub exception_from: String,
    pub exception_id: String,
    pub description: String,
    pub cited_source_id: String,
    pub canonical_id: Option<String>,
    pub condition: String,
    pub checked_against_original: bool,
    pub holds: Option<bool>,
    pub resolution_note: String,
}

/// Synthesized final-answer record that deduplicates sources and refuses proof by vote or title.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalSynthesis {
    pub raw_citation_count: usize,
    pub independent_source_count: usize,
    pub deduplicated_sources: Vec<DeduplicatedSource>,
    pub agreement_count: usize,
    pub missing_replies: BTreeMap<String, String>,
    pub exceptions: Vec<ExceptionCheck>,
    pub unresolved_conditions: Vec<String>,
    /// True only when at least one backed original citation exists, no replies or conditions remain
    /// unresolved, and at least one raised exception was specifically checked against its current
    /// original and refuted. Exception-free agreement or unrelated verifications never set this.
    pub proof_established: bool,
    /// Always `false`: majority or unanimous agreement never proves a claim.
    pub agreement_counts_as_proof: bool,
    /// Always `false`: participant title or authority never proves a claim or approves an action.
    pub title_counts_as_proof: bool,
    /// Always `false`: a panel never grants approval rights.
    pub approval_granted: bool,
}

/// Prepare an isolated blind first round. Returns [`PanelError::SingleRecipient`] if fewer than
/// two distinct participants are requested.
pub fn prepare_blind_round(question: &PanelQuestion) -> Result<BlindRound, PanelError> {
    let participants: BTreeSet<String> = question
        .participants
        .iter()
        .map(|p| p.trim())
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    if participants.len() < 2 {
        return Err(PanelError::SingleRecipient);
    }

    let source_by_id: BTreeMap<&str, &SourceItem> = question
        .sources
        .iter()
        .map(|s| (s.source_id.as_str(), s))
        .collect();

    let mut contexts = BTreeMap::new();
    for agent in &participants {
        let permitted_sources: Vec<SourceItem> = question
            .sources
            .iter()
            .filter(|s| s.permits(agent))
            .cloned()
            .collect();
        let shared_facts: Vec<SharedFact> = question
            .shared_facts
            .iter()
            .filter(|f| {
                f.permitted_agents.contains(agent)
                    && source_by_id
                        .get(f.source_id.as_str())
                        .is_none_or(|src| src.permits(agent))
            })
            .cloned()
            .collect();
        let summary_entries: Vec<SummaryEntry> = question
            .summary_entries
            .iter()
            .filter(|entry| {
                matches!(entry.origin, ItemOrigin::Source)
                    && entry.source_id.as_deref().is_none_or(|sid| {
                        source_by_id.get(sid).is_some_and(|src| src.permits(agent))
                    })
            })
            .cloned()
            .collect();
        let retrieval: Vec<RetrievalItem> = question
            .retrieval_items
            .iter()
            .filter(|item| {
                matches!(item.origin, ItemOrigin::Source)
                    && item.permitted_agents.contains(agent)
                    && source_by_id
                        .get(item.source_id.as_str())
                        .is_none_or(|src| src.permits(agent))
            })
            .cloned()
            .collect();
        contexts.insert(
            agent.clone(),
            BlindContext {
                agent: agent.clone(),
                question: question.question.clone(),
                permitted_sources,
                shared_facts,
                missing_conditions: question.missing_conditions.clone(),
                summary_entries,
                retrieval,
            },
        );
    }

    Ok(BlindRound {
        request_id: question.request_id.clone(),
        participants,
        contexts,
        outcomes: BTreeMap::new(),
        missing_conditions: question.missing_conditions.clone(),
    })
}

impl BlindRound {
    /// Immutable initial context prepared before any reply arrived.
    pub fn context_for(&self, agent: &str) -> Option<&BlindContext> {
        self.contexts.get(agent.trim())
    }

    /// Record one participant's initial reply. Order of calls does not affect the finalized round.
    pub fn record_reply(&mut self, mut reply: ParticipantReply) -> Result<(), PanelError> {
        reply.agent = reply.agent.trim().to_owned();
        if !self.participants.contains(&reply.agent) {
            return Err(PanelError::UnknownParticipant(reply.agent));
        }
        if self.outcomes.contains_key(&reply.agent) {
            return Err(PanelError::DuplicateReply(reply.agent));
        }
        if reply.judgment.trim().is_empty() {
            return Err(PanelError::IncompleteReply {
                agent: reply.agent,
                reason: "judgment must not be empty",
            });
        }
        if reply.what_would_change_it.trim().is_empty() {
            return Err(PanelError::IncompleteReply {
                agent: reply.agent,
                reason: "what_would_change_it must not be empty",
            });
        }
        if reply.supporting_sources.is_empty() && reply.missing_facts.is_empty() {
            return Err(PanelError::IncompleteReply {
                agent: reply.agent,
                reason: "at least one supporting source or missing fact is required",
            });
        }
        if let Some(ex) = &reply.exception
            && (ex.id.trim().is_empty()
                || ex.description.trim().is_empty()
                || ex.cited_source_id.trim().is_empty()
                || ex.condition.trim().is_empty())
        {
            return Err(PanelError::IncompleteReply {
                agent: reply.agent,
                reason: "material exception must name id, description, cited source, and condition",
            });
        }
        let key = reply.agent.clone();
        self.outcomes
            .insert(key, ParticipantOutcome::Replied(Box::new(reply)));
        Ok(())
    }

    /// Explicitly record a participant that failed, timed out, or declined to reply.
    pub fn record_missing(
        &mut self,
        agent: &str,
        reason: impl Into<String>,
    ) -> Result<(), PanelError> {
        let agent = agent.trim().to_owned();
        if !self.participants.contains(&agent) {
            return Err(PanelError::UnknownParticipant(agent));
        }
        if self.outcomes.contains_key(&agent) {
            return Err(PanelError::DuplicateReply(agent));
        }
        let reason = reason.into();
        if reason.trim().is_empty() {
            return Err(PanelError::EmptyMissingReason(agent));
        }
        self.outcomes.insert(
            agent.clone(),
            ParticipantOutcome::Missing {
                agent,
                reason: reason.trim().to_owned(),
            },
        );
        Ok(())
    }

    /// Close the blind first round. Unrecorded participants are explicitly marked missing.
    pub fn finalize(mut self) -> RecordedBlindRound {
        for agent in &self.participants {
            self.outcomes
                .entry(agent.clone())
                .or_insert_with(|| ParticipantOutcome::Missing {
                    agent: agent.clone(),
                    reason: "no reply recorded before round closed".to_owned(),
                });
        }
        RecordedBlindRound {
            request_id: self.request_id,
            participants: self.participants,
            missing_conditions: self.missing_conditions,
            outcomes: self.outcomes,
        }
    }
}

impl RecordedBlindRound {
    /// Build a follow-up view containing only the replies `viewer` is currently allowed to read.
    /// Re-checks `can_read_reply`, `restricted_to`, and every cited/required source against `current_sources`.
    pub fn follow_up_for(
        &self,
        viewer: &str,
        current_sources: &[SourceItem],
        can_read_reply: impl Fn(&str, &ParticipantReply) -> bool,
    ) -> FollowUpView {
        let viewer = viewer.trim();
        let source_by_id: BTreeMap<&str, &SourceItem> = current_sources
            .iter()
            .map(|s| (s.source_id.as_str(), s))
            .collect();
        let mut permitted_replies = BTreeMap::new();
        let mut missing_replies = BTreeMap::new();
        let mut withheld_agents = Vec::new();

        for (agent, outcome) in &self.outcomes {
            match outcome {
                ParticipantOutcome::Missing { reason, .. } => {
                    missing_replies.insert(agent.clone(), reason.clone());
                }
                ParticipantOutcome::Replied(reply) => {
                    let allowed_by_recipient = reply
                        .restricted_to
                        .as_ref()
                        .is_none_or(|list| list.contains(viewer));
                    let all_sources_permitted = reply
                        .required_source_ids
                        .iter()
                        .map(String::as_str)
                        .chain(reply.supporting_sources.iter().map(String::as_str))
                        .chain(reply.exception.iter().map(|e| e.cited_source_id.as_str()))
                        .all(|sid| source_by_id.get(sid).is_some_and(|src| src.permits(viewer)));
                    if allowed_by_recipient
                        && all_sources_permitted
                        && can_read_reply(viewer, reply)
                    {
                        permitted_replies.insert(agent.clone(), (**reply).clone());
                    } else {
                        withheld_agents.push(agent.clone());
                    }
                }
            }
        }

        FollowUpView {
            viewer: viewer.to_owned(),
            permitted_replies,
            missing_replies,
            withheld_agents,
        }
    }
}

/// Synthesize a recorded blind round against original sources and explicit source verifications.
/// Deduplicates copies by `canonical_id`, preserves minority exceptions, reports every unresolved
/// condition, and never treats agreement or titles as proof or approval.
pub fn synthesize(
    round: &RecordedBlindRound,
    original_sources: &[SourceItem],
    verifications: &[OriginalSourceVerification],
) -> FinalSynthesis {
    let source_by_id: BTreeMap<&str, &SourceItem> = original_sources
        .iter()
        .map(|s| (s.source_id.as_str(), s))
        .collect();
    let canonical_version: BTreeMap<&str, &str> = original_sources
        .iter()
        .filter(|s| s.source_id == s.canonical_id)
        .map(|s| (s.canonical_id.as_str(), s.version.as_str()))
        .collect();

    let mut dedup: BTreeMap<String, DeduplicatedSource> = BTreeMap::new();
    let mut raw_citation_count = 0usize;
    let mut agreement_count = 0usize;
    let mut missing_replies = BTreeMap::new();
    let mut exceptions = Vec::new();
    let mut unresolved_conditions: Vec<String> = round
        .missing_conditions
        .iter()
        .map(|c| format!("{}: {}", c.id, c.description))
        .collect();

    for (agent, outcome) in &round.outcomes {
        match outcome {
            ParticipantOutcome::Missing { reason, .. } => {
                missing_replies.insert(agent.clone(), reason.clone());
                unresolved_conditions.push(format!("missing reply from {agent}: {reason}"));
            }
            ParticipantOutcome::Replied(reply) => {
                if reply.stance == Stance::Support {
                    agreement_count += 1;
                }
                for sid in &reply.supporting_sources {
                    raw_citation_count += 1;
                    let canonical = source_by_id
                        .get(sid.as_str())
                        .map_or_else(|| sid.clone(), |s| s.canonical_id.clone());
                    let entry =
                        dedup
                            .entry(canonical.clone())
                            .or_insert_with(|| DeduplicatedSource {
                                canonical_id: canonical,
                                cited_ids: BTreeSet::new(),
                                citing_agents: BTreeSet::new(),
                            });
                    entry.cited_ids.insert(sid.clone());
                    entry.citing_agents.insert(agent.clone());
                }
                for fact in &reply.missing_facts {
                    unresolved_conditions.push(format!("missing fact ({agent}): {fact}"));
                }
                if let Some(ex) = &reply.exception {
                    let canonical = source_by_id
                        .get(ex.cited_source_id.as_str())
                        .map(|s| s.canonical_id.clone());
                    let expected_version = canonical
                        .as_deref()
                        .and_then(|cid| canonical_version.get(cid).copied());
                    let matched_check = canonical.as_deref().and_then(|cid| {
                        verifications.iter().find(|v| {
                            v.exception_from == *agent
                                && v.exception_id == ex.id
                                && v.canonical_id == cid
                                && expected_version.is_some_and(|ver| v.checked_version == ver)
                        })
                    });
                    let (checked, holds, note) = match matched_check {
                        Some(v) => (true, v.exception_applies, v.note.clone()),
                        None if expected_version.is_none() => (
                            false,
                            None,
                            "original source is missing; only copies were provided".to_owned(),
                        ),
                        None => (
                            false,
                            None,
                            "exception has not been checked against the current original source"
                                .to_owned(),
                        ),
                    };
                    if !checked || holds != Some(false) {
                        unresolved_conditions.push(format!(
                            "exception ({agent}:{}) on {}: {}",
                            ex.id, ex.cited_source_id, ex.condition
                        ));
                    }
                    exceptions.push(ExceptionCheck {
                        exception_from: agent.clone(),
                        exception_id: ex.id.clone(),
                        description: ex.description.clone(),
                        cited_source_id: ex.cited_source_id.clone(),
                        canonical_id: canonical,
                        condition: ex.condition.clone(),
                        checked_against_original: checked,
                        holds,
                        resolution_note: note,
                    });
                }
            }
        }
    }

    let independent_source_count = dedup.len();
    let all_citations_backed = dedup
        .keys()
        .all(|cid| canonical_version.contains_key(cid.as_str()));
    let proof_established = independent_source_count > 0
        && all_citations_backed
        && unresolved_conditions.is_empty()
        && !exceptions.is_empty()
        && exceptions
            .iter()
            .all(|e| e.checked_against_original && e.holds == Some(false));

    FinalSynthesis {
        raw_citation_count,
        independent_source_count,
        deduplicated_sources: dedup.into_values().collect(),
        agreement_count,
        missing_replies,
        exceptions,
        unresolved_conditions,
        proof_established,
        agreement_counts_as_proof: false,
        title_counts_as_proof: false,
        approval_granted: false,
    }
}
