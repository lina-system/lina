//! Narrow, read-only agent consultations, evidence reconciliation, and privacy-scoped direct
//! conversation switches (lina#1258).
//!
//! Uses the existing `#30` message delivery path (`public.agent_deliveries`) and `#1537`
//! first-reply routing (`exchange::destination`). Neither a consultation nor a direct switch
//! transfers goal responsibility, grants approval, sends outside contact, creates a reservation,
//! mutates an agent's persona or permissions, or requires World activity.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio_postgres::Row;
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::goals::{self, GoalId};
use crate::intake::{self, IntakeConfig, IntakeDecision, IntakeError, IntakeRequest, Source};
use crate::permissions::desk;
use crate::store::{Store, StoreError, Transaction};
use crate::talk::routing::panel::{DeduplicatedSource, SourceItem};
use crate::talk::routing::{Participant, RedirectOutcome, redirect_conversation};
use crate::views::{Can, FileRef};

const CONSULT_COLS: &str = "consultation_id, asker_agent, specialist_agent, origin_conversation, \
    origin_goal_id, origin_goal_owner, thread_key, root_decision_id, \
    current_question_decision_id, revision, state, question, criterion, stop_boundary, \
    source_refs, deadline_at, answered_delivery_id, answered_decision_id, answered_at, \
    answer_outcome, closed_at, close_reason, created_at, updated_at";

/// Lifecycle state of one consultation record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsultationState {
    Open,
    Answered,
    Cancelled,
    Exhausted,
}

impl ConsultationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Cancelled => "cancelled",
            Self::Exhausted => "exhausted",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(Self::Open),
            "answered" => Some(Self::Answered),
            "cancelled" => Some(Self::Cancelled),
            "exhausted" => Some(Self::Exhausted),
            _ => None,
        }
    }
}

/// Why a consultation cannot proceed or accept a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsultBlock {
    Cancelled,
    Exhausted,
    AlreadyAnswered,
    Superseded,
    ClosedGoal,
    Transferred,
    RevisionMismatch,
    QuestionMismatch,
    Unknown,
}

impl ConsultBlock {
    pub fn message(self) -> &'static str {
        match self {
            Self::Cancelled => "consultation is cancelled",
            Self::Exhausted => "consultation is exhausted after reaching the round-trip limit",
            Self::AlreadyAnswered => "consultation is already answered",
            Self::Superseded => "consultation question was superseded by a newer revision",
            Self::ClosedGoal => "originating goal is no longer open",
            Self::Transferred => "originating goal was transferred to another agent",
            Self::RevisionMismatch => "consultation revision changed while preparing update",
            Self::QuestionMismatch => "question does not belong to this consultation",
            Self::Unknown => "unknown consultation",
        }
    }
}

/// Errors produced by consultation validation and lifecycle operations.
#[derive(Debug, thiserror::Error)]
pub enum ConsultError {
    #[error("self-verifiable answer requires no extra agent")]
    NoExtraAgentNeeded,
    #[error("consultation requires two distinct agents")]
    SameAgent,
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Blocked(String),
    #[error("reply must cite a source and version or declare what is missing")]
    MissingEvidenceOrGap,
    #[error("condition `{0}` not found")]
    UnknownCondition(String),
    #[error("direct switch failed: {0}")]
    Redirect(#[from] crate::talk::routing::RoutingError),
    #[error("intake error: {0}")]
    Intake(#[from] IntakeError),
    #[error("store error: {0}")]
    Store(#[from] StoreError),
}

/// Reason a distinct colleague is genuinely needed beyond the current agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsultReason {
    DifferentEvidence,
    SpecialistExpertise,
    IndependentCheck,
    SharedConstraint,
}

/// Core gate ensuring short self-verifiable answers do not call an extra agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsultationTrigger {
    SelfVerifiable,
    Consult(ConsultReason),
}

/// Optional live Desk file binding so access can be re-checked against `permissions.desk_grants`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeskPin {
    pub repo: String,
    pub path: String,
    pub born: String,
}

impl DeskPin {
    pub fn file_ref(&self) -> FileRef {
        FileRef {
            repo: self.repo.clone(),
            path: self.path.clone(),
        }
    }
}

/// Evidence item extending [`SourceItem`] with optional original/copy and Desk grant metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsultSource {
    pub item: SourceItem,
    #[serde(default)]
    pub desk: Option<DeskPin>,
    #[serde(default)]
    pub is_original: bool,
}

impl ConsultSource {
    /// Checks static `permitted_agents` plus live `permissions.desk_grants` when `desk` is pinned.
    pub async fn readable_by(&self, store: &Store, agent: &str) -> Result<bool, StoreError> {
        if !self.item.permits(agent) {
            return Ok(false);
        }
        match self.desk.as_ref() {
            Some(pin) => desk::granted(store, agent, &pin.file_ref(), &pin.born, Can::Read).await,
            None => Ok(true),
        }
    }
}

/// Public, non-private reference stored on `public.agent_consultations.source_refs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSourceRef {
    pub source_id: String,
    pub canonical_id: String,
    pub version: String,
    pub title: String,
    #[serde(default)]
    pub desk: Option<DeskPin>,
    #[serde(default)]
    pub is_original: bool,
}

impl StoredSourceRef {
    pub fn from_source(src: &ConsultSource) -> Self {
        Self {
            source_id: src.item.source_id.clone(),
            canonical_id: src.item.canonical_id.clone(),
            version: src.item.version.clone(),
            title: one_line(&src.item.title),
            desk: src.desk.clone(),
            is_original: src.is_original,
        }
    }
}

/// Bounded read-only brief sent to the specialist agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsultationBrief {
    pub question: String,
    pub criterion: String,
    pub stop_boundary: String,
    pub permitted_sources: Vec<SourceItem>,
    pub omitted_source_count: usize,
    pub read_only: bool,
    pub contact_authorized: bool,
    pub approval_granted: bool,
    pub goal_transferred: bool,
    pub reservation_created: bool,
}

impl ConsultationBrief {
    /// Format the narrow brief delivered via `intake::send_from` without any private context.
    pub fn to_message_text(&self) -> String {
        let mut out = format!(
            "Question: {}\nCriterion: {}\nStop: {}\nMode: read-only opinion (no contact, approval, reservation, or goal transfer).",
            one_line(&self.question),
            one_line(&self.criterion),
            one_line(&self.stop_boundary),
        );
        if self.permitted_sources.is_empty() {
            out.push_str("\nPermitted sources: none");
        } else {
            out.push_str("\nPermitted sources:");
            for src in &self.permitted_sources {
                let _ = write!(
                    out,
                    "\n- {} (original={} version={}): {}",
                    one_line(&src.source_id),
                    one_line(&src.canonical_id),
                    one_line(&src.version),
                    one_line(&src.title),
                );
                let redacted = crate::permissions::redact::stored(src.content.trim());
                if !redacted.is_empty() {
                    for line in redacted.lines() {
                        let _ = write!(out, "\n  | {line}");
                    }
                }
            }
        }
        out
    }
}

/// Build a narrow consultation brief filtered strictly to sources `specialist` may currently read.
#[allow(
    clippy::too_many_arguments,
    reason = "explicitly separates trigger, participants, question, criterion, stop boundary, sources, and live access predicate"
)]
pub fn prepare_brief(
    trigger: ConsultationTrigger,
    asker: &str,
    specialist: &str,
    question: &str,
    criterion: &str,
    stop_boundary: &str,
    sources: &[ConsultSource],
    current_access: impl Fn(&str, &ConsultSource) -> bool,
) -> Result<ConsultationBrief, ConsultError> {
    if trigger == ConsultationTrigger::SelfVerifiable {
        return Err(ConsultError::NoExtraAgentNeeded);
    }
    let asker = asker.trim();
    let specialist = specialist.trim();
    if asker.is_empty() || specialist.is_empty() || asker == specialist {
        return Err(ConsultError::SameAgent);
    }
    if question.trim().is_empty() || criterion.trim().is_empty() || stop_boundary.trim().is_empty()
    {
        return Err(ConsultError::Invalid(
            "question, criterion, and stop_boundary must not be empty".into(),
        ));
    }
    let mut permitted_sources = Vec::new();
    let mut omitted_source_count = 0usize;
    for src in sources {
        if src.item.permits(specialist) && current_access(specialist, src) {
            permitted_sources.push(src.item.clone());
        } else {
            omitted_source_count += 1;
        }
    }
    Ok(ConsultationBrief {
        question: one_line(question),
        criterion: one_line(criterion),
        stop_boundary: one_line(stop_boundary),
        permitted_sources,
        omitted_source_count,
        read_only: true,
        contact_authorized: false,
        approval_granted: false,
        goal_transferred: false,
        reservation_created: false,
    })
}

/// Cited document revision in a specialist or responsible-agent finding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitedSource {
    pub source_id: String,
    pub version: String,
}

/// Outcome class distinguishing missing answers from verified findings, conflicts, or time-slot
/// availability lookups.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReplyOutcome {
    VerifiedFinding,
    VerifiedConflict,
    MissingEvidence,
    AvailabilityOnly {
        duration_minutes: u32,
        slot_label: String,
        /// Availability lookup never reserves a slot.
        reserved: bool,
    },
}

/// Structured reply returned by a consulted specialist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecialistReply {
    pub author: String,
    pub finding: String,
    pub cited_sources: Vec<CitedSource>,
    pub missing_facts: Vec<String>,
    pub limits: Vec<String>,
    pub outcome: ReplyOutcome,
}

impl SpecialistReply {
    pub fn validate(&self) -> Result<(), ConsultError> {
        if self.author.trim().is_empty() || self.finding.trim().is_empty() {
            return Err(ConsultError::Invalid(
                "reply author and finding must not be empty".into(),
            ));
        }
        let has_valid_citation = self
            .cited_sources
            .iter()
            .any(|c| !c.source_id.trim().is_empty() && !c.version.trim().is_empty());
        let has_missing_fact = self.missing_facts.iter().any(|f| !f.trim().is_empty());
        if !has_valid_citation && !has_missing_fact {
            return Err(ConsultError::MissingEvidenceOrGap);
        }
        if matches!(
            self.outcome,
            ReplyOutcome::AvailabilityOnly { reserved: true, .. }
        ) {
            return Err(ConsultError::Invalid(
                "availability lookup cannot reserve a slot".into(),
            ));
        }
        Ok(())
    }

    pub fn to_message_text(&self) -> String {
        let outcome_tag = match self.outcome {
            ReplyOutcome::VerifiedFinding => "verified_finding",
            ReplyOutcome::VerifiedConflict => "verified_conflict",
            ReplyOutcome::MissingEvidence => "missing_evidence",
            ReplyOutcome::AvailabilityOnly { .. } => "availability_only",
        };
        let mut out = format!(
            "Outcome: {outcome_tag}\nFinding: {}",
            one_line(&self.finding)
        );
        if !self.cited_sources.is_empty() {
            let cites: Vec<String> = self
                .cited_sources
                .iter()
                .map(|c| format!("{}@{}", one_line(&c.source_id), one_line(&c.version)))
                .collect();
            let _ = write!(out, "\nSources: {}", cites.join(", "));
        }
        if !self.missing_facts.is_empty() {
            let missing: Vec<String> = self.missing_facts.iter().map(|m| one_line(m)).collect();
            let _ = write!(out, "\nMissing: {}", missing.join("; "));
        }
        if !self.limits.is_empty() {
            let limits: Vec<String> = self.limits.iter().map(|l| one_line(l)).collect();
            let _ = write!(out, "\nLimits: {}", limits.join("; "));
        }
        if let ReplyOutcome::AvailabilityOnly {
            duration_minutes,
            ref slot_label,
            ..
        } = self.outcome
        {
            let _ = write!(
                out,
                "\nAvailability only (not reserved): {} min at {}",
                duration_minutes,
                one_line(slot_label)
            );
        }
        out
    }
}

/// Comparison result between two cited versions of the same original source under the reader's
/// current access.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionComparison {
    pub canonical_id: String,
    pub source_a: String,
    pub version_a: String,
    pub source_b: String,
    pub version_b: String,
    pub status: RevisionStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionStatus {
    SameRevision,
    DivergentAccessible,
    AccessWithheld,
}

/// Category for one condition retained in a reconciled answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionKind {
    Deadline,
    SpecialistFinding,
    FileCheck,
    MissingFact,
    Other,
}

/// Lifecycle state of one condition retained in a reconciled answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConditionState {
    Open,
    Resolved {
        source_id: String,
        version: String,
        note: String,
    },
    Conflict {
        source_id: String,
        version: String,
        note: String,
    },
}

/// One condition that can change the person's decision, tracked independently across corrections.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerCondition {
    pub id: String,
    pub kind: ConditionKind,
    pub summary: String,
    #[serde(default)]
    pub limits: Vec<String>,
    pub state: ConditionState,
}

/// Final reconciled answer produced by the responsible agent without transferring the goal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconciledAnswer {
    pub consultation_id: Uuid,
    pub goal_id: Option<Uuid>,
    pub goal_owner: Option<String>,
    pub raw_citation_count: usize,
    pub independent_source_count: usize,
    pub deduplicated_sources: Vec<DeduplicatedSource>,
    pub revision_comparisons: Vec<RevisionComparison>,
    pub conditions: Vec<AnswerCondition>,
    pub missing_facts: Vec<String>,
    pub specialist_limits: Vec<String>,
    pub answer_delivered_once: bool,
    pub goal_transferred: bool,
    pub approval_granted: bool,
    pub contact_authorized: bool,
    pub reservation_created: bool,
}

impl ReconciledAnswer {
    /// Resolve only the named condition once backed by an explicit source and version.
    /// Leaves every other condition (for example deadline or file check) intact.
    pub fn apply_correction(
        &mut self,
        condition_id: &str,
        source_id: &str,
        version: &str,
        note: &str,
    ) -> Result<(), ConsultError> {
        if source_id.trim().is_empty() || version.trim().is_empty() {
            return Err(ConsultError::MissingEvidenceOrGap);
        }
        let target = self
            .conditions
            .iter_mut()
            .find(|c| c.id == condition_id)
            .ok_or_else(|| ConsultError::UnknownCondition(condition_id.to_owned()))?;
        target.state = ConditionState::Resolved {
            source_id: one_line(source_id),
            version: one_line(version),
            note: one_line(note),
        };
        Ok(())
    }

    pub fn open_condition_ids(&self) -> Vec<&str> {
        self.conditions
            .iter()
            .filter(|c| !matches!(c.state, ConditionState::Resolved { .. }))
            .map(|c| c.id.as_str())
            .collect()
    }
}

/// Deduplicate citations of the same `(canonical_id, version)` as one original source and compare
/// independently revised copies only when the reader currently has access to both.
pub fn reconcile_evidence(
    consultation: &Consultation,
    reader: &str,
    responsible_citations: &[(String, CitedSource)],
    specialist_reply: &SpecialistReply,
    sources: &[ConsultSource],
    current_access: impl Fn(&str, &ConsultSource) -> bool,
    mut conditions: Vec<AnswerCondition>,
) -> Result<ReconciledAnswer, ConsultError> {
    specialist_reply.validate()?;
    let source_by_rev: BTreeMap<(&str, &str), &ConsultSource> = sources
        .iter()
        .map(|s| ((s.item.source_id.as_str(), s.item.version.as_str()), s))
        .collect();

    let mut raw_citation_count = 0usize;
    let mut dedup: BTreeMap<(String, String), DeduplicatedSource> = BTreeMap::new();
    let mut by_canonical: BTreeMap<String, Vec<(String, String, bool)>> = BTreeMap::new();
    let mut missing_facts: Vec<String> = specialist_reply.missing_facts.clone();

    let all_cites = responsible_citations
        .iter()
        .map(|(agent, cite)| (agent.as_str(), cite))
        .chain(
            specialist_reply
                .cited_sources
                .iter()
                .map(|cite| (specialist_reply.author.as_str(), cite)),
        );

    for (agent, cite) in all_cites {
        let Some(src) = source_by_rev
            .get(&(cite.source_id.as_str(), cite.version.as_str()))
            .copied()
        else {
            missing_facts.push(format!(
                "missing source {}@{}",
                cite.source_id, cite.version
            ));
            continue;
        };
        raw_citation_count += 1;
        let canonical_id = src.item.canonical_id.clone();
        let version = cite.version.clone();
        let readable = src.item.permits(reader) && current_access(reader, src);
        let entry = dedup
            .entry((canonical_id.clone(), version.clone()))
            .or_insert_with(|| DeduplicatedSource {
                canonical_id: canonical_id.clone(),
                cited_ids: BTreeSet::new(),
                citing_agents: BTreeSet::new(),
            });
        entry.cited_ids.insert(cite.source_id.clone());
        entry.citing_agents.insert(agent.to_owned());
        let seen = by_canonical.entry(canonical_id).or_default();
        if !seen
            .iter()
            .any(|(id, ver, _)| id == &cite.source_id && ver == &version)
        {
            seen.push((cite.source_id.clone(), version, readable));
        }
    }

    let mut revision_comparisons = Vec::new();
    for (canonical_id, versions) in &by_canonical {
        for i in 0..versions.len() {
            for j in (i + 1)..versions.len() {
                let (ref id_a, ref ver_a, read_a) = versions[i];
                let (ref id_b, ref ver_b, read_b) = versions[j];
                let status = if !read_a || !read_b {
                    missing_facts.push(format!(
                        "cannot compare {canonical_id} revisions ({ver_a} vs {ver_b}): reader lacks current access"
                    ));
                    RevisionStatus::AccessWithheld
                } else if ver_a == ver_b {
                    RevisionStatus::SameRevision
                } else {
                    RevisionStatus::DivergentAccessible
                };
                revision_comparisons.push(RevisionComparison {
                    canonical_id: canonical_id.clone(),
                    source_a: id_a.clone(),
                    version_a: ver_a.clone(),
                    source_b: id_b.clone(),
                    version_b: ver_b.clone(),
                    status,
                });
            }
        }
    }

    if !conditions
        .iter()
        .any(|c| c.kind == ConditionKind::SpecialistFinding)
    {
        let state = match specialist_reply.outcome {
            ReplyOutcome::VerifiedConflict => ConditionState::Conflict {
                source_id: specialist_reply
                    .cited_sources
                    .first()
                    .map(|c| c.source_id.clone())
                    .unwrap_or_default(),
                version: specialist_reply
                    .cited_sources
                    .first()
                    .map(|c| c.version.clone())
                    .unwrap_or_default(),
                note: one_line(&specialist_reply.finding),
            },
            ReplyOutcome::MissingEvidence
            | ReplyOutcome::VerifiedFinding
            | ReplyOutcome::AvailabilityOnly { .. } => ConditionState::Open,
        };
        conditions.push(AnswerCondition {
            id: "specialist_finding".into(),
            kind: ConditionKind::SpecialistFinding,
            summary: one_line(&specialist_reply.finding),
            limits: specialist_reply.limits.clone(),
            state,
        });
    }

    let independent_source_count = dedup.len();
    Ok(ReconciledAnswer {
        consultation_id: consultation.consultation_id,
        goal_id: consultation.origin_goal_id,
        goal_owner: consultation.origin_goal_owner.clone(),
        raw_citation_count,
        independent_source_count,
        deduplicated_sources: dedup.into_values().collect(),
        revision_comparisons,
        conditions,
        missing_facts,
        specialist_limits: specialist_reply.limits.clone(),
        answer_delivered_once: consultation.state == ConsultationState::Answered,
        goal_transferred: false,
        approval_granted: false,
        contact_authorized: false,
        reservation_created: false,
    })
}

/// Candidate fact evaluated during a direct switch to a specialist.
/// `private_reason` is stripped structurally and never copied into messages, titles, or records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectSwitchFact {
    pub fact_id: String,
    pub statement: String,
    pub private_reason: Option<String>,
    pub relevant_topics: BTreeSet<String>,
    pub source_id: Option<String>,
    pub permitted_agents: BTreeSet<String>,
}

/// Candidate conversation summary evaluated during a direct switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchSummary {
    pub text: String,
    pub source_ids: Vec<String>,
    pub is_private: bool,
    pub permitted_agents: BTreeSet<String>,
}

/// Shareable fact delivered to the specialist; structurally carries no private reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareableFact {
    pub fact_id: String,
    pub statement: String,
    pub source_id: String,
    pub version: String,
}

/// Sanitized context package handed across when the person chooses to talk directly with a
/// specialist. Leaves any goal with its current owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectSwitchPackage {
    pub recipient: String,
    pub title: String,
    pub shared_facts: Vec<ShareableFact>,
    pub shared_summaries: Vec<String>,
    pub shared_source_ids: Vec<String>,
    pub missing_facts: Vec<String>,
    pub withheld_count: usize,
    pub redirect: RedirectOutcome,
    pub goal_owner: Option<String>,
    pub goal_transferred: bool,
    pub approval_granted: bool,
}

impl DirectSwitchPackage {
    pub fn to_message_text(&self) -> String {
        let mut out = format!("Direct conversation context: {}", one_line(&self.title));
        if self.shared_facts.is_empty() {
            out.push_str("\nFacts: none readable");
        } else {
            out.push_str("\nFacts:");
            for f in &self.shared_facts {
                let _ = write!(
                    out,
                    "\n- [{}] {} (source={} version={})",
                    one_line(&f.fact_id),
                    one_line(&f.statement),
                    one_line(&f.source_id),
                    one_line(&f.version),
                );
            }
        }
        if !self.shared_summaries.is_empty() {
            out.push_str("\nSummaries:");
            for s in &self.shared_summaries {
                let _ = write!(out, "\n- {}", one_line(s));
            }
        }
        if !self.missing_facts.is_empty() {
            out.push_str("\nOpen missing facts:");
            for m in &self.missing_facts {
                let _ = write!(out, "\n- {}", one_line(m));
            }
        }
        let _ = write!(out, "\n{}", self.redirect.marker.line);
        out
    }
}

/// Filter facts, summaries, and sources for a direct switch so only relevant items currently
/// readable by `recipient` cross over, private reasons never leak, and missing facts stay open.
#[allow(
    clippy::too_many_arguments,
    reason = "direct switch explicitly accepts recipient, topic, candidates, sources, access check, and goal context"
)]
pub fn prepare_direct_switch(
    message_id: impl Into<String>,
    current_recipients: &[String],
    recipient: &str,
    participants: &[Participant],
    topic_label: &str,
    topic_tags: &BTreeSet<String>,
    facts: &[DirectSwitchFact],
    summaries: &[SwitchSummary],
    sources: &[ConsultSource],
    current_access: impl Fn(&str, &ConsultSource) -> bool,
    goal_owner: Option<&str>,
) -> Result<DirectSwitchPackage, ConsultError> {
    let redirect = redirect_conversation(
        message_id,
        current_recipients,
        recipient,
        participants,
        goal_owner,
    )?;
    let recipient = redirect.to.as_str();
    let source_by_id: BTreeMap<&str, &ConsultSource> = sources
        .iter()
        .map(|s| (s.item.source_id.as_str(), s))
        .collect();

    let mut shared_facts = Vec::new();
    let mut shared_source_ids = BTreeSet::new();
    let mut missing_facts = Vec::new();
    let mut withheld_count = 0usize;

    for fact in facts {
        if !topic_tags.is_empty()
            && !fact
                .relevant_topics
                .iter()
                .any(|t| topic_tags.contains(t.as_str()))
        {
            withheld_count += 1;
            continue;
        }
        let Some(ref sid) = fact.source_id else {
            missing_facts.push(format!("missing fact: {}", one_line(&fact.fact_id)));
            continue;
        };
        let Some(src) = source_by_id.get(sid.as_str()).copied() else {
            missing_facts.push(format!(
                "missing source for fact: {}",
                one_line(&fact.fact_id)
            ));
            continue;
        };
        if !fact.permitted_agents.contains(recipient)
            || !src.item.permits(recipient)
            || !current_access(recipient, src)
        {
            withheld_count += 1;
            missing_facts.push(format!(
                "source unavailable for fact: {}",
                one_line(&fact.fact_id)
            ));
            continue;
        }
        shared_source_ids.insert(src.item.source_id.clone());
        // `fact.private_reason` is intentionally never copied into ShareableFact or any output.
        shared_facts.push(ShareableFact {
            fact_id: one_line(&fact.fact_id),
            statement: one_line(&fact.statement),
            source_id: src.item.source_id.clone(),
            version: src.item.version.clone(),
        });
    }

    let mut shared_summaries = Vec::new();
    for summary in summaries {
        let backing_ok = !summary.source_ids.is_empty()
            && summary.source_ids.iter().all(|sid| {
                source_by_id.get(sid.as_str()).is_some_and(|src| {
                    src.item.permits(recipient) && current_access(recipient, src)
                })
            });
        if summary.is_private || !summary.permitted_agents.contains(recipient) || !backing_ok {
            withheld_count += 1;
            continue;
        }
        shared_summaries.push(one_line(&summary.text));
    }

    let title = format!("{} -> {}", one_line(topic_label), one_line(recipient));
    Ok(DirectSwitchPackage {
        recipient: recipient.to_owned(),
        title,
        shared_facts,
        shared_summaries,
        shared_source_ids: shared_source_ids.into_iter().collect(),
        missing_facts,
        withheld_count,
        goal_owner: redirect.goal_owner.clone(),
        redirect,
        goal_transferred: false,
        approval_granted: false,
    })
}

/// Persisted consultation record stored in `public.agent_consultations`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Consultation {
    pub consultation_id: Uuid,
    pub asker_agent: String,
    pub specialist_agent: String,
    pub origin_conversation: Uuid,
    pub origin_goal_id: Option<Uuid>,
    pub origin_goal_owner: Option<String>,
    pub thread_key: String,
    pub root_decision_id: Uuid,
    pub current_question_decision_id: Uuid,
    pub revision: i32,
    pub state: ConsultationState,
    pub question: String,
    pub criterion: String,
    pub stop_boundary: String,
    pub source_refs: Vec<StoredSourceRef>,
    pub deadline_at: Option<i64>,
    pub answered_delivery_id: Option<Uuid>,
    pub answered_decision_id: Option<Uuid>,
    pub answered_at: Option<i64>,
    #[serde(default)]
    pub answer_outcome: Option<ReplyOutcome>,
    pub closed_at: Option<i64>,
    pub close_reason: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Distinguishes a pending or timed-out missing answer from a verified conflict, missing evidence,
/// or finding using the persisted consultation record alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerStatus {
    Pending,
    TimedOutMissing,
    AnsweredFinding,
    AnsweredConflict,
    AnsweredMissingEvidence,
    Cancelled,
    Exhausted,
}

impl Consultation {
    pub fn status_at(&self, now_epoch_secs: i64) -> AnswerStatus {
        match self.state {
            ConsultationState::Answered => match self.answer_outcome {
                Some(ReplyOutcome::VerifiedConflict) => AnswerStatus::AnsweredConflict,
                Some(ReplyOutcome::MissingEvidence) => AnswerStatus::AnsweredMissingEvidence,
                Some(ReplyOutcome::VerifiedFinding)
                | Some(ReplyOutcome::AvailabilityOnly { .. })
                | None => AnswerStatus::AnsweredFinding,
            },
            ConsultationState::Cancelled => AnswerStatus::Cancelled,
            ConsultationState::Exhausted => AnswerStatus::Exhausted,
            ConsultationState::Open => {
                if self.deadline_at.is_some_and(|dl| now_epoch_secs >= dl) {
                    AnswerStatus::TimedOutMissing
                } else {
                    AnswerStatus::Pending
                }
            }
        }
    }
}

/// Result of rechecking a consultation's cited sources for the goal's current owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerRecheck {
    pub consultation_id: Uuid,
    pub goal_id: Option<Uuid>,
    pub former_owner: Option<String>,
    pub current_owner: String,
    pub goal_transferred: bool,
    pub readable_sources: Vec<StoredSourceRef>,
    pub missing_checks: Vec<String>,
}

/// Atomic consultation mutation carried into `intake`'s commit transaction under `events::LOCK`.
#[derive(Clone, Debug)]
pub(crate) enum ConsultOp {
    Open {
        asker_agent: String,
        specialist_agent: String,
        origin_conversation: Uuid,
        thread_key: String,
        question: String,
        criterion: String,
        stop_boundary: String,
        source_refs: Vec<StoredSourceRef>,
        deadline_at: Option<SystemTime>,
    },
    Revise {
        consultation_id: Uuid,
        expected_revision: i32,
        question: String,
        criterion: String,
        stop_boundary: String,
        source_refs: Vec<StoredSourceRef>,
        deadline_at: Option<SystemTime>,
    },
    FollowUp {
        consultation_id: Uuid,
    },
    Answer {
        consultation_id: Uuid,
        question_decision_id: Uuid,
        outcome: ReplyOutcome,
    },
}

fn epoch_secs(ts: SystemTime) -> i64 {
    ts.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

fn consultation_from_row(row: &Row) -> Consultation {
    let state_str: &str = row.get(10);
    let Json(source_refs): Json<Vec<StoredSourceRef>> = row.get(14);
    Consultation {
        consultation_id: row.get(0),
        asker_agent: row.get(1),
        specialist_agent: row.get(2),
        origin_conversation: row.get(3),
        origin_goal_id: row.get(4),
        origin_goal_owner: row.get(5),
        thread_key: row.get(6),
        root_decision_id: row.get(7),
        current_question_decision_id: row.get(8),
        revision: row.get(9),
        state: ConsultationState::parse(state_str).unwrap_or(ConsultationState::Cancelled),
        question: row.get(11),
        criterion: row.get(12),
        stop_boundary: row.get(13),
        source_refs,
        deadline_at: row.get::<_, Option<SystemTime>>(15).map(epoch_secs),
        answered_delivery_id: row.get(16),
        answered_decision_id: row.get(17),
        answered_at: row.get::<_, Option<SystemTime>>(18).map(epoch_secs),
        answer_outcome: row
            .get::<_, Option<Json<ReplyOutcome>>>(19)
            .map(|Json(outcome)| outcome),
        closed_at: row.get::<_, Option<SystemTime>>(20).map(epoch_secs),
        close_reason: row.get(21),
        created_at: epoch_secs(row.get::<_, SystemTime>(22)),
        updated_at: epoch_secs(row.get::<_, SystemTime>(23)),
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn verify_origin_goal_live(
    tx: &Transaction<'_>,
    origin_goal_id: Option<Uuid>,
    expected_owner: Option<&str>,
    origin_conversation: Uuid,
) -> Result<Result<(), ConsultBlock>, StoreError> {
    let Some(goal_id) = origin_goal_id else {
        return Ok(Ok(()));
    };
    let Some(goal) = goals::session::of_goal(tx, GoalId(goal_id)).await? else {
        return Ok(Err(ConsultBlock::ClosedGoal));
    };
    if expected_owner.is_some_and(|owner| goal.agent.as_str() != owner)
        || goal.conversation != origin_conversation
    {
        return Ok(Err(ConsultBlock::Transferred));
    }
    if goal.state != "open" {
        return Ok(Err(ConsultBlock::ClosedGoal));
    }
    Ok(Ok(()))
}

/// Lock and validate a consultation row when a reply targets `question` on `thread_key`.
/// Returns `Ok(None)` when `question` does not belong to any tracked consultation.
pub(crate) async fn check_reply_target(
    tx: &Transaction<'_>,
    question: Uuid,
    thread_key: Option<&str>,
) -> Result<Option<Result<Uuid, ConsultBlock>>, StoreError> {
    let Some(tk) = thread_key.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let sql = format!(
        "SELECT {CONSULT_COLS} FROM public.agent_consultations WHERE thread_key = $1 FOR UPDATE"
    );
    let Some(row) = tx.query_opt(&sql, &[&tk]).await? else {
        return Ok(None);
    };
    let consult = consultation_from_row(&row);
    match consult.state {
        ConsultationState::Cancelled => return Ok(Some(Err(ConsultBlock::Cancelled))),
        ConsultationState::Exhausted => return Ok(Some(Err(ConsultBlock::Exhausted))),
        ConsultationState::Answered => return Ok(Some(Err(ConsultBlock::AlreadyAnswered))),
        ConsultationState::Open => {}
    }
    if consult.current_question_decision_id != question {
        return Ok(Some(Err(ConsultBlock::Superseded)));
    }
    if let Err(block) = verify_origin_goal_live(
        tx,
        consult.origin_goal_id,
        consult.origin_goal_owner.as_deref(),
        consult.origin_conversation,
    )
    .await?
    {
        return Ok(Some(Err(block)));
    }
    Ok(Some(Ok(consult.origin_conversation)))
}

/// Validate an open, revise, or follow-up consultation message inside `intake`'s commit tx.
/// Returns `Ok(Some(dest_conv))` when a specialist follow-up must return to `origin_conversation`.
pub(crate) async fn validate_op_in_tx(
    tx: &Transaction<'_>,
    op: &ConsultOp,
    sender: &str,
    target: &str,
) -> Result<Result<Option<Uuid>, ConsultBlock>, StoreError> {
    match op {
        ConsultOp::Open {
            origin_conversation,
            asker_agent,
            thread_key,
            ..
        } => {
            if let Some(existing) = load_by_thread(tx, thread_key).await? {
                let block = match existing.state {
                    ConsultationState::Cancelled => ConsultBlock::Cancelled,
                    ConsultationState::Exhausted => ConsultBlock::Exhausted,
                    ConsultationState::Answered => ConsultBlock::AlreadyAnswered,
                    ConsultationState::Open => ConsultBlock::RevisionMismatch,
                };
                return Ok(Err(block));
            }
            if let Some(goal) = goals::session::of_conversation(tx, *origin_conversation).await? {
                if goal.agent.as_str() != asker_agent {
                    return Ok(Err(ConsultBlock::Transferred));
                }
                if goal.state != "open" {
                    return Ok(Err(ConsultBlock::ClosedGoal));
                }
            }
            Ok(Ok(None))
        }
        ConsultOp::Revise {
            consultation_id,
            expected_revision,
            ..
        } => {
            let sql = format!(
                "SELECT {CONSULT_COLS} FROM public.agent_consultations WHERE consultation_id = $1 FOR UPDATE"
            );
            let Some(row) = tx.query_opt(&sql, &[consultation_id]).await? else {
                return Ok(Err(ConsultBlock::Unknown));
            };
            let consult = consultation_from_row(&row);
            match consult.state {
                ConsultationState::Cancelled => return Ok(Err(ConsultBlock::Cancelled)),
                ConsultationState::Exhausted => return Ok(Err(ConsultBlock::Exhausted)),
                ConsultationState::Answered => return Ok(Err(ConsultBlock::AlreadyAnswered)),
                ConsultationState::Open => {}
            }
            if consult.revision != *expected_revision {
                return Ok(Err(ConsultBlock::RevisionMismatch));
            }
            if let Err(block) = verify_origin_goal_live(
                tx,
                consult.origin_goal_id,
                consult.origin_goal_owner.as_deref(),
                consult.origin_conversation,
            )
            .await?
            {
                return Ok(Err(block));
            }
            Ok(Ok(None))
        }
        ConsultOp::FollowUp { consultation_id } => {
            let sql = format!(
                "SELECT {CONSULT_COLS} FROM public.agent_consultations WHERE consultation_id = $1 FOR UPDATE"
            );
            let Some(row) = tx.query_opt(&sql, &[consultation_id]).await? else {
                return Ok(Err(ConsultBlock::Unknown));
            };
            let consult = consultation_from_row(&row);
            match consult.state {
                ConsultationState::Cancelled => return Ok(Err(ConsultBlock::Cancelled)),
                ConsultationState::Exhausted => return Ok(Err(ConsultBlock::Exhausted)),
                ConsultationState::Answered => return Ok(Err(ConsultBlock::AlreadyAnswered)),
                ConsultationState::Open => {}
            }
            if let Err(block) = verify_origin_goal_live(
                tx,
                consult.origin_goal_id,
                consult.origin_goal_owner.as_deref(),
                consult.origin_conversation,
            )
            .await?
            {
                return Ok(Err(block));
            }
            let dest = if sender == consult.specialist_agent && target == consult.asker_agent {
                Some(consult.origin_conversation)
            } else {
                None
            };
            Ok(Ok(dest))
        }
        ConsultOp::Answer {
            consultation_id,
            question_decision_id,
            ..
        } => {
            let sql = format!(
                "SELECT {CONSULT_COLS} FROM public.agent_consultations WHERE consultation_id = $1 FOR UPDATE"
            );
            let Some(row) = tx.query_opt(&sql, &[consultation_id]).await? else {
                return Ok(Err(ConsultBlock::Unknown));
            };
            let consult = consultation_from_row(&row);
            if consult.specialist_agent != sender || consult.asker_agent != target {
                return Ok(Err(ConsultBlock::Unknown));
            }
            match consult.state {
                ConsultationState::Cancelled => return Ok(Err(ConsultBlock::Cancelled)),
                ConsultationState::Exhausted => return Ok(Err(ConsultBlock::Exhausted)),
                ConsultationState::Answered => {
                    if consult.current_question_decision_id != *question_decision_id {
                        return Ok(Err(ConsultBlock::QuestionMismatch));
                    }
                    // Let `exchange::destination` serve the winning answer as deduplicated.
                    return Ok(Ok(None));
                }
                ConsultationState::Open => {}
            }
            if consult.current_question_decision_id != *question_decision_id {
                let q_thread: Option<String> = tx
                    .query_opt(
                        "SELECT thread_key FROM public.intake_decisions WHERE decision_id = $1",
                        &[question_decision_id],
                    )
                    .await?
                    .and_then(|r| r.get(0));
                if q_thread.as_deref() == Some(consult.thread_key.as_str()) {
                    return Ok(Err(ConsultBlock::Superseded));
                }
                return Ok(Err(ConsultBlock::QuestionMismatch));
            }
            if let Err(block) = verify_origin_goal_live(
                tx,
                consult.origin_goal_id,
                consult.origin_goal_owner.as_deref(),
                consult.origin_conversation,
            )
            .await?
            {
                return Ok(Err(block));
            }
            Ok(Ok(None))
        }
    }
}

/// Re-check `question` against any tracked consultation and its origin goal when called from
/// `intake::send_from` or `intake::receive`.
pub(crate) async fn check_reply_target_if_any(
    tx: &Transaction<'_>,
    question: Uuid,
    thread_key: Option<&str>,
) -> Result<Option<Result<Uuid, ConsultBlock>>, StoreError> {
    if let Some(res) = check_reply_target(tx, question, thread_key).await? {
        return Ok(Some(res));
    }
    let sql = format!(
        "SELECT {CONSULT_COLS} FROM public.agent_consultations
         WHERE thread_key = (SELECT thread_key FROM public.intake_decisions WHERE decision_id = $1)
         FOR UPDATE"
    );
    let Some(row) = tx.query_opt(&sql, &[&question]).await? else {
        return Ok(None);
    };
    let consult = consultation_from_row(&row);
    match consult.state {
        ConsultationState::Cancelled => return Ok(Some(Err(ConsultBlock::Cancelled))),
        ConsultationState::Exhausted => return Ok(Some(Err(ConsultBlock::Exhausted))),
        ConsultationState::Answered => return Ok(Some(Err(ConsultBlock::AlreadyAnswered))),
        ConsultationState::Open => {}
    }
    if consult.current_question_decision_id != question {
        return Ok(Some(Err(ConsultBlock::Superseded)));
    }
    if let Err(block) = verify_origin_goal_live(
        tx,
        consult.origin_goal_id,
        consult.origin_goal_owner.as_deref(),
        consult.origin_conversation,
    )
    .await?
    {
        return Ok(Some(Err(block)));
    }
    Ok(Some(Ok(consult.origin_conversation)))
}

/// Apply the consultation row transition atomically inside `intake`'s commit transaction.
pub(crate) async fn apply_on_commit(
    tx: &Transaction<'_>,
    op: ConsultOp,
    decision_id: Uuid,
    delivery_id: Uuid,
) -> Result<(), StoreError> {
    match op {
        ConsultOp::Open {
            asker_agent,
            specialist_agent,
            origin_conversation,
            thread_key,
            question,
            criterion,
            stop_boundary,
            source_refs,
            deadline_at,
        } => {
            let (origin_goal_id, origin_goal_owner) =
                match goals::session::of_conversation(tx, origin_conversation).await? {
                    Some(goal) => (Some(goal.id.0), Some(goal.agent.as_str().to_owned())),
                    None => (None, None),
                };
            let refs = Json(source_refs);
            tx.execute(
                "INSERT INTO public.agent_consultations (
                    asker_agent, specialist_agent, origin_conversation, origin_goal_id,
                    origin_goal_owner, thread_key, root_decision_id, current_question_decision_id,
                    revision, state, question, criterion, stop_boundary, source_refs, deadline_at
                 ) VALUES (
                    $1, $2, $3, $4,
                    $5, $6, $7, $7,
                    1, 'open', $8, $9, $10, $11, $12
                 )
                 ON CONFLICT (thread_key) DO NOTHING",
                &[
                    &asker_agent,
                    &specialist_agent,
                    &origin_conversation,
                    &origin_goal_id,
                    &origin_goal_owner,
                    &thread_key,
                    &decision_id,
                    &question,
                    &criterion,
                    &stop_boundary,
                    &refs,
                    &deadline_at,
                ],
            )
            .await?;
        }
        ConsultOp::Revise {
            consultation_id,
            question,
            criterion,
            stop_boundary,
            source_refs,
            deadline_at,
            ..
        } => {
            let refs = Json(source_refs);
            tx.execute(
                "UPDATE public.agent_consultations
                 SET current_question_decision_id = $2,
                     revision = revision + 1,
                     question = $3,
                     criterion = $4,
                     stop_boundary = $5,
                     source_refs = $6,
                     deadline_at = $7,
                     updated_at = now()
                 WHERE consultation_id = $1 AND state = 'open'",
                &[
                    &consultation_id,
                    &decision_id,
                    &question,
                    &criterion,
                    &stop_boundary,
                    &refs,
                    &deadline_at,
                ],
            )
            .await?;
        }
        ConsultOp::FollowUp { consultation_id } => {
            tx.execute(
                "UPDATE public.agent_consultations
                 SET updated_at = now()
                 WHERE consultation_id = $1 AND state = 'open'",
                &[&consultation_id],
            )
            .await?;
        }
        ConsultOp::Answer {
            consultation_id,
            question_decision_id,
            outcome,
        } => {
            let outcome_json = Json(outcome);
            tx.execute(
                "UPDATE public.agent_consultations
                 SET state = 'answered',
                     answered_delivery_id = $2,
                     answered_decision_id = $3,
                     answered_at = now(),
                     answer_outcome = $5,
                     closed_at = now(),
                     close_reason = 'answered',
                     updated_at = now()
                 WHERE consultation_id = $1
                   AND current_question_decision_id = $4
                   AND (state = 'open' OR (state = 'answered' AND answered_decision_id = $3))",
                &[
                    &consultation_id,
                    &delivery_id,
                    &decision_id,
                    &question_decision_id,
                    &outcome_json,
                ],
            )
            .await?;
        }
    }
    Ok(())
}

/// Close a consultation as answered when a direct `#1537` reply answers its current question.
pub(crate) async fn mark_answered_by_question(
    tx: &Transaction<'_>,
    question_decision_id: Uuid,
    answer_delivery_id: Uuid,
    answer_decision_id: Uuid,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE public.agent_consultations
         SET state = 'answered',
             answered_delivery_id = $2,
             answered_decision_id = $3,
             answered_at = now(),
             closed_at = now(),
             close_reason = 'answered',
             updated_at = now()
         WHERE current_question_decision_id = $1 AND state = 'open'",
        &[
            &question_decision_id,
            &answer_delivery_id,
            &answer_decision_id,
        ],
    )
    .await?;
    Ok(())
}

/// Close an open consultation as exhausted when `#30`'s 3-round-trip limit holds a message.
pub(crate) async fn mark_exhausted_by_thread(
    tx: &Transaction<'_>,
    thread_key: &str,
    reason: &str,
) -> Result<(), StoreError> {
    tx.execute(
        "UPDATE public.agent_consultations
         SET state = 'exhausted',
             closed_at = now(),
             close_reason = $2,
             updated_at = now()
         WHERE thread_key = $1 AND state = 'open'",
        &[&thread_key, &reason],
    )
    .await?;
    Ok(())
}

/// Load a consultation by ID.
pub async fn load(
    tx: &Transaction<'_>,
    consultation_id: Uuid,
) -> Result<Option<Consultation>, StoreError> {
    let sql =
        format!("SELECT {CONSULT_COLS} FROM public.agent_consultations WHERE consultation_id = $1");
    Ok(tx
        .query_opt(&sql, &[&consultation_id])
        .await?
        .as_ref()
        .map(consultation_from_row))
}

/// Load a consultation by its `#30` `thread_key`.
pub async fn load_by_thread(
    tx: &Transaction<'_>,
    thread_key: &str,
) -> Result<Option<Consultation>, StoreError> {
    let sql =
        format!("SELECT {CONSULT_COLS} FROM public.agent_consultations WHERE thread_key = $1");
    Ok(tx
        .query_opt(&sql, &[&thread_key])
        .await?
        .as_ref()
        .map(consultation_from_row))
}

/// Parameters for opening a durable, narrow, read-only consultation through `#30` / `#1537`.
pub struct OpenRequest<'a> {
    pub trigger: ConsultationTrigger,
    pub request_key: &'a str,
    pub thread_key: &'a str,
    pub asker: &'a str,
    pub specialist: &'a str,
    pub origin_conversation: Uuid,
    pub question: &'a str,
    pub criterion: &'a str,
    pub stop_boundary: &'a str,
    pub sources: &'a [ConsultSource],
    pub deadline_at: Option<SystemTime>,
}

/// Open a narrow read-only consultation using `#30` delivery without creating any goal or standing
/// pairwise session, and without requiring World activity.
pub async fn open(
    store: &Store,
    config: &IntakeConfig,
    req: &OpenRequest<'_>,
) -> Result<(Consultation, ConsultationBrief, IntakeDecision), ConsultError> {
    if req.thread_key.trim().is_empty() {
        return Err(ConsultError::Invalid("thread_key must not be empty".into()));
    }
    let mut readable_flags = Vec::with_capacity(req.sources.len());
    for src in req.sources {
        readable_flags.push(src.readable_by(store, req.specialist.trim()).await?);
    }
    let allowed: BTreeSet<&str> = req
        .sources
        .iter()
        .zip(readable_flags.iter())
        .filter_map(|(src, ok)| ok.then_some(src.item.source_id.as_str()))
        .collect();
    let brief = prepare_brief(
        req.trigger,
        req.asker,
        req.specialist,
        req.question,
        req.criterion,
        req.stop_boundary,
        req.sources,
        |_agent, src| allowed.contains(src.item.source_id.as_str()),
    )?;
    let source_refs: Vec<StoredSourceRef> = req
        .sources
        .iter()
        .filter(|src| allowed.contains(src.item.source_id.as_str()))
        .map(StoredSourceRef::from_source)
        .collect();
    let intake_req = IntakeRequest {
        request_key: req.request_key.trim().to_owned(),
        agent: req.specialist.trim().to_owned(),
        source: Source::Agent,
        sender: req.asker.trim().to_owned(),
        text: brief.to_message_text(),
        outside: None,
        reply_to: None,
        thread_key: Some(req.thread_key.trim().to_owned()),
        is_bot: false,
        kind: None,
        size: None,
    };
    let op = ConsultOp::Open {
        asker_agent: req.asker.trim().to_owned(),
        specialist_agent: req.specialist.trim().to_owned(),
        origin_conversation: req.origin_conversation,
        thread_key: req.thread_key.trim().to_owned(),
        question: brief.question.clone(),
        criterion: brief.criterion.clone(),
        stop_boundary: brief.stop_boundary.clone(),
        source_refs,
        deadline_at: req.deadline_at,
    };
    let decision =
        intake::send_from_consultation(store, &intake_req, config, req.origin_conversation, op)
            .await?;
    let consultation = store
        .shared(async |tx| load_by_thread(tx, req.thread_key.trim()).await)
        .await?
        .ok_or_else(|| ConsultError::Blocked(decision.reason.clone()))?;
    Ok((consultation, brief, decision))
}

/// Parameters for revising an in-flight consultation (for example 2 hours -> 1 hour).
pub struct ReviseRequest<'a> {
    pub consultation_id: Uuid,
    pub expected_revision: i32,
    pub request_key: &'a str,
    pub question: &'a str,
    pub criterion: &'a str,
    pub stop_boundary: &'a str,
    pub sources: &'a [ConsultSource],
    pub deadline_at: Option<SystemTime>,
}

/// Supersede the current in-flight question with a new revision on the same `thread_key`.
/// Replies targeting earlier revisions are rejected as obsolete.
pub async fn revise(
    store: &Store,
    config: &IntakeConfig,
    req: &ReviseRequest<'_>,
) -> Result<(Consultation, ConsultationBrief, IntakeDecision), ConsultError> {
    let existing = store
        .shared(async |tx| load(tx, req.consultation_id).await)
        .await?
        .ok_or_else(|| ConsultError::Blocked(ConsultBlock::Unknown.message().into()))?;
    if existing.state != ConsultationState::Open {
        let block = match existing.state {
            ConsultationState::Cancelled => ConsultBlock::Cancelled,
            ConsultationState::Exhausted => ConsultBlock::Exhausted,
            ConsultationState::Answered => ConsultBlock::AlreadyAnswered,
            ConsultationState::Open => unreachable!(),
        };
        return Err(ConsultError::Blocked(block.message().into()));
    }
    let mut readable_flags = Vec::with_capacity(req.sources.len());
    for src in req.sources {
        readable_flags.push(src.readable_by(store, &existing.specialist_agent).await?);
    }
    let allowed: BTreeSet<&str> = req
        .sources
        .iter()
        .zip(readable_flags.iter())
        .filter_map(|(src, ok)| ok.then_some(src.item.source_id.as_str()))
        .collect();
    let brief = prepare_brief(
        ConsultationTrigger::Consult(ConsultReason::SharedConstraint),
        &existing.asker_agent,
        &existing.specialist_agent,
        req.question,
        req.criterion,
        req.stop_boundary,
        req.sources,
        |_agent, src| allowed.contains(src.item.source_id.as_str()),
    )?;
    let source_refs: Vec<StoredSourceRef> = req
        .sources
        .iter()
        .filter(|src| allowed.contains(src.item.source_id.as_str()))
        .map(StoredSourceRef::from_source)
        .collect();
    let intake_req = IntakeRequest {
        request_key: req.request_key.trim().to_owned(),
        agent: existing.specialist_agent.clone(),
        source: Source::Agent,
        sender: existing.asker_agent.clone(),
        text: brief.to_message_text(),
        outside: None,
        reply_to: None,
        thread_key: Some(existing.thread_key.clone()),
        is_bot: false,
        kind: None,
        size: None,
    };
    let op = ConsultOp::Revise {
        consultation_id: existing.consultation_id,
        expected_revision: req.expected_revision,
        question: brief.question.clone(),
        criterion: brief.criterion.clone(),
        stop_boundary: brief.stop_boundary.clone(),
        source_refs,
        deadline_at: req.deadline_at,
    };
    let decision = intake::send_from_consultation(
        store,
        &intake_req,
        config,
        existing.origin_conversation,
        op,
    )
    .await?;
    let updated = store
        .shared(async |tx| load(tx, req.consultation_id).await)
        .await?
        .ok_or_else(|| ConsultError::Blocked(ConsultBlock::Unknown.message().into()))?;
    Ok((updated, brief, decision))
}

/// Send a clarifying follow-up within the same open consultation, subject to `#30`'s 3-round-trip
/// limit. Does not close the consultation unless `#30` exhausts the round-trip budget.
pub async fn follow_up(
    store: &Store,
    config: &IntakeConfig,
    consultation_id: Uuid,
    request_key: &str,
    sender: &str,
    sender_conversation: Uuid,
    text: &str,
) -> Result<(Consultation, IntakeDecision), ConsultError> {
    let existing = store
        .shared(async |tx| load(tx, consultation_id).await)
        .await?
        .ok_or_else(|| ConsultError::Blocked(ConsultBlock::Unknown.message().into()))?;
    let recipient = if sender.trim() == existing.asker_agent {
        existing.specialist_agent.clone()
    } else if sender.trim() == existing.specialist_agent {
        existing.asker_agent.clone()
    } else {
        return Err(ConsultError::Invalid(
            "sender is not a participant of this consultation".into(),
        ));
    };
    let intake_req = IntakeRequest {
        request_key: request_key.trim().to_owned(),
        agent: recipient,
        source: Source::Agent,
        sender: sender.trim().to_owned(),
        text: text.to_owned(),
        outside: None,
        reply_to: None,
        thread_key: Some(existing.thread_key.clone()),
        is_bot: false,
        kind: None,
        size: None,
    };
    let decision = intake::send_from_consultation(
        store,
        &intake_req,
        config,
        sender_conversation,
        ConsultOp::FollowUp { consultation_id },
    )
    .await?;
    let updated = store
        .shared(async |tx| load(tx, consultation_id).await)
        .await?
        .ok_or_else(|| ConsultError::Blocked(ConsultBlock::Unknown.message().into()))?;
    Ok((updated, decision))
}

/// Commit the specialist's final answer to the current question revision via `#1537`
/// (`exchange::destination`). Closes the consultation on the first winning reply.
pub async fn answer(
    store: &Store,
    config: &IntakeConfig,
    consultation_id: Uuid,
    question_decision_id: Uuid,
    request_key: &str,
    specialist_conversation: Uuid,
    reply: &SpecialistReply,
) -> Result<(Consultation, IntakeDecision), ConsultError> {
    reply.validate()?;
    let existing = store
        .shared(async |tx| load(tx, consultation_id).await)
        .await?
        .ok_or_else(|| ConsultError::Blocked(ConsultBlock::Unknown.message().into()))?;
    if reply.author.trim() != existing.specialist_agent {
        return Err(ConsultError::Invalid(
            "reply author must match the consulted specialist".into(),
        ));
    }
    let intake_req = IntakeRequest {
        request_key: request_key.trim().to_owned(),
        agent: existing.asker_agent.clone(),
        source: Source::Agent,
        sender: existing.specialist_agent.clone(),
        text: reply.to_message_text(),
        outside: None,
        reply_to: Some(question_decision_id),
        thread_key: Some(existing.thread_key.clone()),
        is_bot: false,
        kind: None,
        size: None,
    };
    let decision = intake::send_from_consultation(
        store,
        &intake_req,
        config,
        specialist_conversation,
        ConsultOp::Answer {
            consultation_id,
            question_decision_id,
            outcome: reply.outcome.clone(),
        },
    )
    .await?;
    let updated = store
        .shared(async |tx| load(tx, consultation_id).await)
        .await?
        .ok_or_else(|| ConsultError::Blocked(ConsultBlock::Unknown.message().into()))?;
    Ok((updated, decision))
}

/// Cancel an open consultation so late replies cannot wake the origin or reopen work.
pub async fn cancel(
    store: &Store,
    consultation_id: Uuid,
    reason: &str,
) -> Result<Option<Consultation>, ConsultError> {
    let clean = one_line(reason);
    if clean.is_empty() {
        return Err(ConsultError::Invalid(
            "cancel reason must not be empty".into(),
        ));
    }
    let sql = format!(
        "UPDATE public.agent_consultations
         SET state = 'cancelled',
             closed_at = now(),
             close_reason = $2,
             updated_at = now()
         WHERE consultation_id = $1 AND state = 'open'
         RETURNING {CONSULT_COLS}"
    );
    Ok(store
        .shared(async |tx| {
            Ok(tx
                .query_opt(&sql, &[&consultation_id, &clean])
                .await?
                .as_ref()
                .map(consultation_from_row))
        })
        .await?)
}

/// Deliver a sanitized direct-switch package via `#30` without moving any goal or exposing private
/// reasons anywhere in the recipient's messages, titles, or records.
pub async fn deliver_direct_switch(
    store: &Store,
    config: &IntakeConfig,
    request_key: &str,
    from_agent: &str,
    from_conversation: Uuid,
    package: &DirectSwitchPackage,
) -> Result<IntakeDecision, ConsultError> {
    if from_agent.trim() == package.recipient {
        return Err(ConsultError::SameAgent);
    }
    let intake_req = IntakeRequest {
        request_key: request_key.trim().to_owned(),
        agent: package.recipient.clone(),
        source: Source::Agent,
        sender: from_agent.trim().to_owned(),
        text: package.to_message_text(),
        outside: None,
        reply_to: None,
        thread_key: None,
        is_bot: false,
        kind: None,
        size: None,
    };
    Ok(intake::send_from(store, &intake_req, config, from_conversation).await?)
}

/// Recheck every cited source of a consultation against the **current** goal owner's live access
/// (never trusting a former owner's snapshot after transfer or revocation).
pub async fn recheck_for_current_owner(
    store: &Store,
    consultation_id: Uuid,
    source_access: impl Fn(&str, &StoredSourceRef) -> bool,
) -> Result<OwnerRecheck, ConsultError> {
    let consult = store
        .shared(async |tx| load(tx, consultation_id).await)
        .await?
        .ok_or_else(|| ConsultError::Blocked(ConsultBlock::Unknown.message().into()))?;
    let (current_owner, goal_transferred) = match consult.origin_goal_id {
        Some(gid) => {
            let goal = store
                .shared(async |tx| goals::session::of_goal(tx, GoalId(gid)).await)
                .await?
                .ok_or_else(|| ConsultError::Blocked(ConsultBlock::ClosedGoal.message().into()))?;
            let moved = consult
                .origin_goal_owner
                .as_deref()
                .is_some_and(|owner| owner != goal.agent.as_str());
            (goal.agent.as_str().to_owned(), moved)
        }
        None => (consult.asker_agent.clone(), false),
    };
    let mut readable_sources = Vec::new();
    let mut missing_checks = Vec::new();
    for src in &consult.source_refs {
        let desk_ok = match src.desk.as_ref() {
            Some(pin) => {
                desk::granted(store, &current_owner, &pin.file_ref(), &pin.born, Can::Read).await?
            }
            None => true,
        };
        if desk_ok && source_access(&current_owner, src) {
            readable_sources.push(src.clone());
        } else {
            missing_checks.push(format!(
                "recheck source {}@{} for {}",
                src.source_id, src.version, current_owner
            ));
        }
    }
    Ok(OwnerRecheck {
        consultation_id,
        goal_id: consult.origin_goal_id,
        former_owner: consult.origin_goal_owner,
        current_owner,
        goal_transferred,
        readable_sources,
        missing_checks,
    })
}
