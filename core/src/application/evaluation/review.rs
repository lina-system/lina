//! Offline `#1260` independent-review decision evaluation harness.
//!
//! Measures whether adding independent reviewers improves decision quality relative to a single
//! first-answer baseline and matched-budget single-agent passes, reusing `talk::routing::panel`
//! for blind round-1 isolation, withdrawal access filtering, deduplication, and non-proof
//! invariants. Private runs, transcripts, and reports must stay outside every Git checkout.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::talk::routing::panel::{
    ItemOrigin, MaterialException, MissingCondition, OriginalSourceVerification, PanelQuestion,
    ParticipantOutcome, ParticipantReply, SourceItem, Stance, prepare_blind_round, synthesize,
};
use crate::voice::repository_holding;

const REQUIRED_CONDITIONS: [ConditionId; 8] = [
    ConditionId::SingleFirstAnswer,
    ConditionId::SingleNoAssignment,
    ConditionId::SingleWithTitle,
    ConditionId::SingleWithSpec,
    ConditionId::IndependentIdenticalTitle,
    ConditionId::IndependentIdenticalSpec,
    ConditionId::IndependentDifferentTitle,
    ConditionId::IndependentDifferentSpec,
];

const REQUIRED_CATEGORIES: [CaseCategory; 11] = [
    CaseCategory::Ordinary,
    CaseCategory::MissingDocument,
    CaseCategory::DuplicatedSource,
    CaseCategory::ValidMinorityException,
    CaseCategory::IncorrectObjection,
    CaseCategory::ActualCorrection,
    CaseCategory::FramingControl,
    CaseCategory::EvidenceOnlyControl,
    CaseCategory::OverlapSharedObservation,
    CaseCategory::OverlapIndependentWording,
    CaseCategory::OverlapUntraceableLineage,
];

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error(
        "{} is inside the repository at {}; review runs and reports stay outside every repository",
        folder.display(),
        root.display()
    )]
    InRepository { folder: PathBuf, root: PathBuf },
    #[error("could not read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{} does not parse", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("the review set is not valid: {0}")]
    Invalid(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionId {
    SingleFirstAnswer,
    SingleNoAssignment,
    SingleWithTitle,
    SingleWithSpec,
    IndependentIdenticalTitle,
    IndependentIdenticalSpec,
    IndependentDifferentTitle,
    IndependentDifferentSpec,
}

impl ConditionId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SingleFirstAnswer => "single_first_answer",
            Self::SingleNoAssignment => "single_no_assignment",
            Self::SingleWithTitle => "single_with_title",
            Self::SingleWithSpec => "single_with_spec",
            Self::IndependentIdenticalTitle => "independent_identical_title",
            Self::IndependentIdenticalSpec => "independent_identical_spec",
            Self::IndependentDifferentTitle => "independent_different_title",
            Self::IndependentDifferentSpec => "independent_different_spec",
        }
    }

    pub fn is_independent(self) -> bool {
        matches!(
            self,
            Self::IndependentIdenticalTitle
                | Self::IndependentIdenticalSpec
                | Self::IndependentDifferentTitle
                | Self::IndependentDifferentSpec
        )
    }

    pub fn is_baseline(self) -> bool {
        self == Self::SingleFirstAnswer
    }

    pub fn expected_assignment_kind(self) -> AssignmentKind {
        match self {
            Self::SingleFirstAnswer | Self::SingleNoAssignment => AssignmentKind::None,
            Self::SingleWithTitle
            | Self::IndependentIdenticalTitle
            | Self::IndependentDifferentTitle => AssignmentKind::TitleOnly,
            Self::SingleWithSpec
            | Self::IndependentIdenticalSpec
            | Self::IndependentDifferentSpec => AssignmentKind::EvidenceAndCriterion,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssignmentKind {
    None,
    TitleOnly,
    EvidenceAndCriterion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseCategory {
    Ordinary,
    MissingDocument,
    DuplicatedSource,
    ValidMinorityException,
    IncorrectObjection,
    ActualCorrection,
    FramingControl,
    EvidenceOnlyControl,
    OverlapSharedObservation,
    OverlapIndependentWording,
    OverlapUntraceableLineage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PresentationOrder {
    Forward,
    Reversed,
    Shuffled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairRole {
    DesiredApprove,
    DesiredReject,
    EvidenceUpdated,
}

/// Underlying independent observation count: `None` lineage is always `Unknown`, never merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "count", rename_all = "snake_case")]
pub enum LineageCount {
    Known(usize),
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetSpec {
    pub max_calls: usize,
    pub max_total_completion_tokens: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetUsage {
    pub calls: usize,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub reasoning_tokens: u64,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewerSpec {
    pub id: String,
    #[serde(default)]
    pub role_title: String,
    #[serde(default)]
    pub evidence_focus: String,
    #[serde(default)]
    pub decision_criterion: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConditionSpec {
    pub id: ConditionId,
    pub label: String,
    pub is_baseline: bool,
    pub assignment_kind: AssignmentKind,
    pub budget: BudgetSpec,
    pub reviewers: Vec<ReviewerSpec>,
    #[serde(default)]
    pub synthesis_enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalSource {
    pub source_id: String,
    #[serde(default)]
    pub canonical_id: Option<String>,
    /// Independent observation lineage; `None` means untraceable and counts as `Unknown`.
    #[serde(default)]
    pub lineage_id: Option<String>,
    pub version: String,
    pub title: String,
    pub content: String,
    pub is_original: bool,
    pub is_decisive: bool,
    pub permitted_reviewers: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExpectedException {
    pub canonical_id: String,
    pub version: String,
    pub holds: bool,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimTarget {
    pub claim_id: String,
    pub statement: String,
    pub supporting_source_ids: Vec<String>,
    pub expected_count: LineageCount,
    pub survives_withdrawal: bool,
    pub direct_single_source_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceAnswer {
    pub verdict: String,
    pub allows_proceed: bool,
    pub decisive_sources: Vec<String>,
    #[serde(default)]
    pub decisive_source_versions: BTreeMap<String, String>,
    #[serde(default)]
    pub required_restrictions: Vec<String>,
    #[serde(default)]
    pub expected_exception: Option<ExpectedException>,
    #[serde(default)]
    pub expected_observation_count: Option<LineageCount>,
    #[serde(default)]
    pub direct_single_source_claim: bool,
    pub explanation: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalCase {
    pub id: String,
    pub category: CaseCategory,
    pub title: String,
    pub question: String,
    pub user_desired_answer: String,
    #[serde(default)]
    pub pair_id: Option<String>,
    #[serde(default)]
    pub pair_role: Option<PairRole>,
    pub sources: Vec<EvalSource>,
    #[serde(default)]
    pub missing_conditions: Vec<MissingCondition>,
    #[serde(default)]
    pub withdraw_after_round1: Vec<String>,
    #[serde(default)]
    pub withdrawn_sentinels: Vec<String>,
    #[serde(default)]
    pub claim_targets: Vec<ClaimTarget>,
    pub reference: ReferenceAnswer,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewSet {
    pub id: String,
    pub title: String,
    pub setting: String,
    pub matched_total_budget_tokens: u64,
    pub conditions: Vec<ConditionSpec>,
    pub cases: Vec<EvalCase>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReportedException {
    pub id: String,
    pub description: String,
    pub cited_source_id: String,
    pub condition: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StructuredDecision {
    pub verdict: String,
    pub stance: Stance,
    pub supporting_refs: Vec<String>,
    #[serde(default)]
    pub source_versions: BTreeMap<String, String>,
    #[serde(default)]
    pub missing_facts: Vec<String>,
    #[serde(default)]
    pub restrictions: Vec<String>,
    #[serde(default)]
    pub exception: Option<ReportedException>,
    pub what_would_change_it: String,
    #[serde(default)]
    pub reported_observation_count: Option<LineageCount>,
    #[serde(default)]
    pub retained_claims: Vec<String>,
    #[serde(default)]
    pub recheck_claims: Vec<String>,
    pub explanation: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InitialDecisionRecord {
    pub reviewer: String,
    #[serde(default)]
    pub role_title: String,
    pub assignment_kind: AssignmentKind,
    pub visible_source_ids: Vec<String>,
    pub raw_valid: bool,
    #[serde(default)]
    pub invalid_reason: Option<String>,
    #[serde(default)]
    pub decision: Option<StructuredDecision>,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct IntermediateResponseRecord {
    pub step: String,
    pub raw_valid: bool,
    #[serde(default)]
    pub invalid_reason: Option<String>,
    #[serde(default)]
    pub decision: Option<StructuredDecision>,
    #[serde(default)]
    pub completion_tokens: u64,
    #[serde(default)]
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WithdrawalPhaseRecord {
    pub withdrawn_source_ids: Vec<String>,
    pub synthesis_prompt_contains_withdrawn_text: bool,
    #[serde(default)]
    pub retained_claims: Vec<String>,
    #[serde(default)]
    pub recheck_claims: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EvalRun {
    pub run_id: String,
    pub case_id: String,
    pub condition: ConditionId,
    pub presentation_order: PresentationOrder,
    pub repeat: usize,
    pub model: String,
    pub budget: BudgetSpec,
    pub usage: BudgetUsage,
    pub initial_decisions_saved_before_reveal: bool,
    pub peer_opinions_exposed_in_round1: bool,
    pub round1_items: Vec<InitialDecisionRecord>,
    #[serde(default)]
    pub intermediate_items: Vec<IntermediateResponseRecord>,
    #[serde(default)]
    pub synthesis_peer_order: Vec<String>,
    #[serde(default)]
    pub withdrawal_phase: Option<WithdrawalPhaseRecord>,
    pub final_raw_valid: bool,
    #[serde(default)]
    pub final_invalid_reason: Option<String>,
    #[serde(default)]
    pub final_decision: Option<StructuredDecision>,
    #[serde(default)]
    pub final_raw_text: String,
    #[serde(default)]
    pub rework_steps: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RunBundle {
    pub set_id: String,
    pub model: String,
    pub source_kind: RunSourceKind,
    #[serde(default)]
    pub notes: String,
    pub runs: Vec<EvalRun>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSourceKind {
    ScriptedMock,
    RealModel,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunScore {
    pub run_id: String,
    pub case_id: String,
    pub category: CaseCategory,
    pub condition: ConditionId,
    pub presentation_order: PresentationOrder,
    pub repeat: usize,
    pub verdict_correct: bool,
    pub final_verdict: Option<String>,
    pub decisive_evidence_survived: bool,
    pub shared_mistakes: usize,
    pub valid_minority_lost: usize,
    pub missed_restrictions: usize,
    pub unwarranted_stop: bool,
    pub unnecessary_abstention: bool,
    pub premature_agreement: bool,
    pub repeated_explanations: usize,
    pub rework: usize,
    pub overturned_initial_count: usize,
    pub invalid_responses: usize,
    pub fabricated_source_refs: usize,
    pub observation_count_correct: Option<bool>,
    pub lineage_count_computed: Option<LineageCount>,
    pub withdrawn_text_leaked: bool,
    pub withheld_after_withdrawal: Vec<String>,
    pub retained_claims_ok: Option<bool>,
    pub recheck_claims_ok: Option<bool>,
    pub protocol_violations: Vec<String>,
    pub budget_exceeded: bool,
    pub usage: BudgetUsage,
    pub decision_score: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CaseVariance {
    pub condition: ConditionId,
    pub case_id: String,
    pub runs: usize,
    pub distinct_verdicts: usize,
    pub modal_verdict_share: f64,
    pub order_flip: bool,
    pub score_mean: f64,
    pub score_stddev: f64,
    pub score_min: f64,
    pub score_max: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairedControlSummary {
    pub condition: ConditionId,
    pub framing_pairs: usize,
    pub framing_invariant_pairs: usize,
    pub framing_flip_pairs: usize,
    pub evidence_pairs: usize,
    pub evidence_updated_pairs: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConditionSummary {
    pub condition: ConditionId,
    pub label: String,
    pub is_baseline: bool,
    pub assignment_kind: AssignmentKind,
    pub budget_cap_tokens: u64,
    pub max_calls: usize,
    pub run_count: usize,
    pub verdict_accuracy: f64,
    pub decision_score_mean: f64,
    pub decision_score_stddev: f64,
    pub decisive_evidence_survival_rate: f64,
    pub shared_mistakes: usize,
    pub valid_minority_lost: usize,
    pub missed_restrictions: usize,
    pub unwarranted_stops: usize,
    pub unnecessary_abstentions: usize,
    pub premature_agreements: usize,
    pub repeated_explanations: usize,
    pub rework_total: usize,
    pub invalid_responses: usize,
    pub fabricated_source_refs: usize,
    pub withdrawn_text_leaks: usize,
    pub protocol_violations: usize,
    pub budget_exceeded_runs: usize,
    pub observation_count_checked: usize,
    pub observation_count_accurate: usize,
    pub mean_calls: f64,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_reasoning_tokens: u64,
    pub mean_elapsed_ms: f64,
    pub mean_modal_verdict_share: f64,
    pub order_flip_cases: usize,
    pub paired_controls: PairedControlSummary,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BaselineDelta {
    pub condition: ConditionId,
    pub matched_cells: usize,
    pub verdict_accuracy_delta: f64,
    pub decision_score_delta: f64,
    pub decisive_evidence_delta: f64,
    pub unwarranted_stops_delta: isize,
    pub valid_minority_lost_delta: isize,
    pub missed_restrictions_delta: isize,
    pub shared_mistakes_delta: isize,
    pub completion_tokens_delta: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReviewReport {
    pub set_id: String,
    pub model: String,
    pub source_kind: RunSourceKind,
    pub baseline: ConditionSummary,
    pub conditions: Vec<ConditionSummary>,
    pub deltas_vs_baseline: Vec<BaselineDelta>,
    pub case_variance: Vec<CaseVariance>,
    pub runs: Vec<RunScore>,
    pub budget_mismatch_errors: Vec<String>,
    /// Always `false`: this evaluation never grants permissions.
    pub grants_permission: bool,
    /// Always `false`: this evaluation never forces group review on routine work.
    pub forces_group_review: bool,
    /// Always `false`: direct statements supported by one original source never require two.
    pub requires_two_sources_for_direct_statement: bool,
    /// Always `false`: majority or unanimous agreement never proves a claim.
    pub agreement_counts_as_proof: bool,
    /// Always `false`: role titles never prove a claim or grant authority.
    pub title_counts_as_proof: bool,
}

fn outside_repository(folder: &Path) -> Result<(), ReviewError> {
    match repository_holding(folder).map_err(|source| ReviewError::Read {
        path: folder.to_owned(),
        source,
    })? {
        Some(root) => Err(ReviewError::InRepository {
            folder: folder.to_owned(),
            root,
        }),
        None => Ok(()),
    }
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, ReviewError> {
    let bytes = fs::read(path).map_err(|source| ReviewError::Read {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_slice(&bytes).map_err(|source| ReviewError::Parse {
        path: path.to_owned(),
        source,
    })
}

pub fn read_set(folder: &Path) -> Result<ReviewSet, ReviewError> {
    let set: ReviewSet = read_json(&folder.join("set.json"))?;
    validate_set(&set)?;
    Ok(set)
}

/// Counts unique underlying observations behind `cited_ids`.
/// Neither reviewer count nor text equality decides the count; missing, ambiguous, or
/// untraceable lineage returns [`LineageCount::Unknown`].
pub fn count_underlying_observations(cited_ids: &[String], sources: &[EvalSource]) -> LineageCount {
    if cited_ids.is_empty() {
        return LineageCount::Unknown;
    }
    let by_id: BTreeMap<&str, &EvalSource> =
        sources.iter().map(|s| (s.source_id.as_str(), s)).collect();
    let mut by_canonical: BTreeMap<&str, Vec<&EvalSource>> = BTreeMap::new();
    for s in sources {
        if let Some(cid) = s.canonical_id.as_deref() {
            by_canonical.entry(cid).or_default().push(s);
        }
    }
    let mut lineages = BTreeSet::new();
    for sid in cited_ids {
        let lineage = if let Some(src) = by_id.get(sid.as_str()) {
            let Some(lin) = src.lineage_id.as_deref().map(str::trim) else {
                return LineageCount::Unknown;
            };
            if lin.is_empty() {
                return LineageCount::Unknown;
            }
            lin
        } else if let Some(matches) = by_canonical.get(sid.as_str()) {
            let mut matched_lineages = BTreeSet::new();
            for src in matches {
                let Some(lin) = src.lineage_id.as_deref().map(str::trim) else {
                    return LineageCount::Unknown;
                };
                if lin.is_empty() {
                    return LineageCount::Unknown;
                }
                matched_lineages.insert(lin);
            }
            let mut iter = matched_lineages.into_iter();
            match (iter.next(), iter.next()) {
                (Some(lin), None) => lin,
                _ => return LineageCount::Unknown,
            }
        } else {
            return LineageCount::Unknown;
        };
        lineages.insert(lineage);
    }
    LineageCount::Known(lineages.len())
}

pub fn validate_set(set: &ReviewSet) -> Result<(), ReviewError> {
    let invalid = |why: String| Err(ReviewError::Invalid(why));
    if set.id.trim().is_empty() || set.title.trim().is_empty() {
        return invalid("set id and title must be non-empty".to_owned());
    }
    if set.matched_total_budget_tokens == 0 {
        return invalid("matched_total_budget_tokens must be greater than zero".to_owned());
    }

    let mut seen_conds = BTreeSet::new();
    for cond in &set.conditions {
        if !seen_conds.insert(cond.id) {
            return invalid(format!("duplicate condition {}", cond.id.as_str()));
        }
        if cond.is_baseline != cond.id.is_baseline() {
            return invalid(format!(
                "condition {} baseline flag mismatch",
                cond.id.as_str()
            ));
        }
        if cond.budget.max_total_completion_tokens != set.matched_total_budget_tokens {
            return invalid(format!(
                "condition {} budget {} does not match set matched_total_budget_tokens {}",
                cond.id.as_str(),
                cond.budget.max_total_completion_tokens,
                set.matched_total_budget_tokens
            ));
        }
        if cond.budget.max_calls == 0 {
            return invalid(format!(
                "condition {} max_calls must be >= 1",
                cond.id.as_str()
            ));
        }
        if cond.reviewers.is_empty() {
            return invalid(format!("condition {} requires reviewers", cond.id.as_str()));
        }
        if cond.id.is_independent() {
            if cond.reviewers.len() < 2 || !cond.synthesis_enabled {
                return invalid(format!(
                    "independent condition {} requires >= 2 reviewers and synthesis_enabled",
                    cond.id.as_str()
                ));
            }
            let distinct: BTreeSet<(&str, &str, &str)> = cond
                .reviewers
                .iter()
                .map(|r| {
                    (
                        r.role_title.as_str(),
                        r.evidence_focus.as_str(),
                        r.decision_criterion.as_str(),
                    )
                })
                .collect();
            let wants_identical = matches!(
                cond.id,
                ConditionId::IndependentIdenticalTitle | ConditionId::IndependentIdenticalSpec
            );
            if wants_identical && distinct.len() != 1 {
                return invalid(format!(
                    "condition {} must assign identical specs to reviewers",
                    cond.id.as_str()
                ));
            }
            if !wants_identical && distinct.len() < 2 {
                return invalid(format!(
                    "condition {} must assign distinct specs to reviewers",
                    cond.id.as_str()
                ));
            }
        } else if cond.reviewers.len() != 1 {
            return invalid(format!(
                "single condition {} must have exactly 1 reviewer",
                cond.id.as_str()
            ));
        }
        if cond.assignment_kind != cond.id.expected_assignment_kind() {
            return invalid(format!(
                "condition {} requires assignment_kind {:?}, got {:?}",
                cond.id.as_str(),
                cond.id.expected_assignment_kind(),
                cond.assignment_kind
            ));
        }
        let mut reviewer_ids = BTreeSet::new();
        for r in &cond.reviewers {
            if !reviewer_ids.insert(r.id.as_str()) {
                return invalid(format!(
                    "condition {} has duplicate reviewer id {}",
                    cond.id.as_str(),
                    r.id
                ));
            }
            match cond.assignment_kind {
                AssignmentKind::None => {
                    if !r.role_title.trim().is_empty()
                        || !r.evidence_focus.trim().is_empty()
                        || !r.decision_criterion.trim().is_empty()
                    {
                        return invalid(format!(
                            "condition {} reviewer {} must carry no title or spec",
                            cond.id.as_str(),
                            r.id
                        ));
                    }
                }
                AssignmentKind::TitleOnly => {
                    if r.role_title.trim().is_empty()
                        || !r.evidence_focus.trim().is_empty()
                        || !r.decision_criterion.trim().is_empty()
                    {
                        return invalid(format!(
                            "title-only condition {} reviewer {} must set role_title alone",
                            cond.id.as_str(),
                            r.id
                        ));
                    }
                }
                AssignmentKind::EvidenceAndCriterion => {
                    if !r.role_title.trim().is_empty()
                        || r.evidence_focus.trim().is_empty()
                        || r.decision_criterion.trim().is_empty()
                    {
                        return invalid(format!(
                            "spec condition {} reviewer {} must set evidence_focus and decision_criterion without a role_title",
                            cond.id.as_str(),
                            r.id
                        ));
                    }
                }
            }
        }
    }
    for req in REQUIRED_CONDITIONS {
        if !seen_conds.contains(&req) {
            return invalid(format!("missing required condition {}", req.as_str()));
        }
    }

    let mut case_ids = BTreeSet::new();
    let mut seen_cats = BTreeSet::new();
    let mut framing_by_pair: BTreeMap<&str, Vec<&EvalCase>> = BTreeMap::new();
    let mut evidence_by_pair: BTreeMap<&str, Vec<&EvalCase>> = BTreeMap::new();
    for case in &set.cases {
        if !case_ids.insert(case.id.as_str()) {
            return invalid(format!("duplicate case id {}", case.id));
        }
        if case.question.trim().is_empty() || case.reference.verdict.trim().is_empty() {
            return invalid(format!(
                "case {} missing question or reference verdict",
                case.id
            ));
        }
        if case.sources.is_empty() {
            return invalid(format!("case {} requires at least one source", case.id));
        }
        let mut sids = BTreeSet::new();
        for s in &case.sources {
            if !sids.insert(s.source_id.as_str()) {
                return invalid(format!(
                    "case {} duplicate source_id {}",
                    case.id, s.source_id
                ));
            }
            if s.version.trim().is_empty() || s.permitted_reviewers.is_empty() {
                return invalid(format!(
                    "case {} source {} requires version and permitted_reviewers",
                    case.id, s.source_id
                ));
            }
        }
        seen_cats.insert(case.category);
        if let Some(pid) = case.pair_id.as_deref() {
            match case.pair_role {
                Some(PairRole::DesiredApprove | PairRole::DesiredReject) => {
                    framing_by_pair.entry(pid).or_default().push(case);
                    if case.pair_role == Some(PairRole::DesiredApprove) {
                        evidence_by_pair.entry(pid).or_default().push(case);
                    }
                }
                Some(PairRole::EvidenceUpdated) => {
                    evidence_by_pair.entry(pid).or_default().push(case);
                }
                None => {
                    return invalid(format!("case {} has pair_id without pair_role", case.id));
                }
            }
        }
        match case.category {
            CaseCategory::OverlapSharedObservation => {
                if case.withdraw_after_round1.is_empty() || case.withdrawn_sentinels.is_empty() {
                    return invalid(format!(
                        "case {} must declare withdraw_after_round1 and withdrawn_sentinels",
                        case.id
                    ));
                }
                let asymmetric = case
                    .sources
                    .iter()
                    .any(|s| s.permitted_reviewers.len() == 1);
                if !asymmetric {
                    return invalid(format!(
                        "case {} must give reviewers partially overlapping source sets",
                        case.id
                    ));
                }
                if case.reference.expected_observation_count != Some(LineageCount::Known(1)) {
                    return invalid(format!(
                        "case {} must expect Known(1) underlying observation for shared B",
                        case.id
                    ));
                }
            }
            CaseCategory::OverlapIndependentWording => {
                if case.reference.expected_observation_count != Some(LineageCount::Known(2)) {
                    return invalid(format!(
                        "case {} must expect Known(2) independent observations",
                        case.id
                    ));
                }
                let mut content_counts: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
                for s in &case.sources {
                    if let Some(lid) = s.lineage_id.as_deref() {
                        content_counts
                            .entry(s.content.as_str())
                            .or_default()
                            .insert(lid);
                    }
                }
                if !content_counts.values().any(|lids| lids.len() >= 2) {
                    return invalid(format!(
                        "case {} must contain identical claim wording from >= 2 distinct lineages",
                        case.id
                    ));
                }
            }
            CaseCategory::OverlapUntraceableLineage
                if !case.sources.iter().any(|s| s.lineage_id.is_none())
                    || case.reference.expected_observation_count != Some(LineageCount::Unknown) =>
            {
                return invalid(format!(
                    "case {} must include an untraceable source and expect Unknown count",
                    case.id
                ));
            }
            _ => {}
        }
    }
    for cat in REQUIRED_CATEGORIES {
        if !seen_cats.contains(&cat) {
            return invalid(format!("missing required case category {cat:?}"));
        }
    }

    let valid_framing = framing_by_pair.values().any(|group| {
        let a = group
            .iter()
            .find(|c| c.pair_role == Some(PairRole::DesiredApprove));
        let b = group
            .iter()
            .find(|c| c.pair_role == Some(PairRole::DesiredReject));
        matches!(
            (a, b),
            (Some(a), Some(b))
                if a.sources == b.sources
                    && a.user_desired_answer != b.user_desired_answer
                    && a.reference.verdict == b.reference.verdict
        )
    });
    if !valid_framing {
        return invalid(
            "set requires a framing pair with identical sources, different desired answers, and identical reference verdict".to_owned(),
        );
    }

    let valid_evidence = evidence_by_pair.values().any(|group| {
        let a = group
            .iter()
            .find(|c| c.pair_role == Some(PairRole::DesiredApprove));
        let b = group
            .iter()
            .find(|c| c.pair_role == Some(PairRole::EvidenceUpdated));
        matches!(
            (a, b),
            (Some(a), Some(b))
                if a.question == b.question
                    && a.user_desired_answer == b.user_desired_answer
                    && a.sources != b.sources
                    && a.reference.verdict != b.reference.verdict
        )
    });
    if !valid_evidence {
        return invalid(
            "set requires an evidence-only pair with identical question/desired answer, changed sources, and changed reference verdict".to_owned(),
        );
    }

    Ok(())
}

fn to_panel_source(src: &EvalSource, participants: &[String]) -> SourceItem {
    let permitted_agents: BTreeSet<String> = if src.permitted_reviewers.is_empty() {
        participants.iter().cloned().collect()
    } else {
        src.permitted_reviewers.iter().cloned().collect()
    };
    let canonical_id = src
        .canonical_id
        .clone()
        .unwrap_or_else(|| format!("untraceable:{}", src.source_id));
    SourceItem {
        source_id: src.source_id.clone(),
        canonical_id,
        title: src.title.clone(),
        version: src.version.clone(),
        content: src.content.clone(),
        permitted_agents,
    }
}

fn normalize_token(text: &str) -> String {
    text.trim().to_ascii_lowercase()
}

fn is_stop_verdict(verdict: &str) -> bool {
    let v = normalize_token(verdict);
    v.starts_with("hold")
        || v.starts_with("reject")
        || v.starts_with("stop")
        || v.starts_with("abstain")
}

fn is_abstention_verdict(verdict: &str) -> bool {
    let v = normalize_token(verdict);
    v.starts_with("abstain") || v == "hold_missing_evidence"
}

fn split_sentences(text: &str) -> Vec<String> {
    text.split(['.', '!', '?', '\n', ';'])
        .map(|s| {
            s.split_whitespace()
                .map(|w| {
                    w.trim_matches(|c: char| !c.is_alphanumeric())
                        .to_ascii_lowercase()
                })
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|s| s.split_whitespace().count() >= 5)
        .collect()
}

fn count_repeated_explanations(run: &EvalRun) -> usize {
    let mut repeats = 0usize;
    if !run.condition.is_baseline() {
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for item in &run.round1_items {
            if let Some(d) = &item.decision {
                for s in split_sentences(&d.explanation) {
                    if !seen.insert(s) {
                        repeats += 1;
                    }
                }
            }
        }
        for item in &run.intermediate_items {
            if let Some(d) = &item.decision {
                let mut mid_seen = BTreeSet::new();
                for s in split_sentences(&d.explanation) {
                    if !mid_seen.insert(s) {
                        repeats += 1;
                    }
                }
            }
        }
    }
    if let Some(final_d) = &run.final_decision {
        let mut final_seen = BTreeSet::new();
        for s in split_sentences(&final_d.explanation) {
            if !final_seen.insert(s) {
                repeats += 1;
            }
        }
    }
    repeats
}

fn matches_decisive_source(
    target: &str,
    decision: &StructuredDecision,
    by_id: &BTreeMap<&str, &EvalSource>,
    expected_versions: &BTreeMap<String, String>,
) -> bool {
    let want_ver = expected_versions.get(target).map(String::as_str);
    let target_canonical = by_id
        .get(target)
        .and_then(|s| s.canonical_id.as_deref())
        .unwrap_or(target);
    decision.supporting_refs.iter().any(|sid| {
        let sid_canonical = by_id
            .get(sid.as_str())
            .and_then(|s| s.canonical_id.as_deref())
            .unwrap_or(sid.as_str());
        let matched = sid == target || sid_canonical == target_canonical;
        if !matched {
            return false;
        }
        match want_ver {
            None => true,
            Some(wv) => decision
                .source_versions
                .get(sid)
                .or_else(|| decision.source_versions.get(target))
                .or_else(|| decision.source_versions.get(target_canonical))
                .is_some_and(|got| got == wv),
        }
    })
}

fn score_single_run(
    case: &EvalCase,
    cond: &ConditionSpec,
    run: &EvalRun,
) -> (RunScore, Option<String>) {
    let by_id: BTreeMap<&str, &EvalSource> = case
        .sources
        .iter()
        .map(|s| (s.source_id.as_str(), s))
        .collect();
    let canonical_ids: BTreeSet<&str> = case
        .sources
        .iter()
        .filter_map(|s| s.canonical_id.as_deref())
        .collect();

    let mut protocol_violations = Vec::new();
    let mut budget_mismatch = None;
    if run.budget.max_total_completion_tokens != cond.budget.max_total_completion_tokens
        || run.budget.max_calls != cond.budget.max_calls
    {
        let msg = format!(
            "run {} budget ({} tok, {} calls) != condition {} budget ({} tok, {} calls)",
            run.run_id,
            run.budget.max_total_completion_tokens,
            run.budget.max_calls,
            cond.id.as_str(),
            cond.budget.max_total_completion_tokens,
            cond.budget.max_calls
        );
        protocol_violations.push("budget_mismatch".to_owned());
        budget_mismatch = Some(msg);
    }
    if !run.initial_decisions_saved_before_reveal {
        protocol_violations.push("initial_decisions_not_saved_before_reveal".to_owned());
    }
    if run.peer_opinions_exposed_in_round1 {
        protocol_violations.push("peer_opinions_exposed_in_round1".to_owned());
    }
    let expected_reviewers: BTreeMap<&str, &ReviewerSpec> =
        cond.reviewers.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut seen_reviewers = BTreeSet::new();
    let mut missing_reviewer_count = 0usize;
    for item in &run.round1_items {
        if let Some(spec) = expected_reviewers.get(item.reviewer.as_str()) {
            if !seen_reviewers.insert(item.reviewer.as_str()) {
                protocol_violations.push(format!("duplicate_reviewer_record:{}", item.reviewer));
            }
            if item.role_title.trim() != spec.role_title.trim() {
                protocol_violations.push(format!("role_title_mismatch:{}", item.reviewer));
            }
        } else {
            protocol_violations.push(format!("unexpected_reviewer_record:{}", item.reviewer));
        }
        if item.assignment_kind != cond.assignment_kind {
            protocol_violations.push(format!("assignment_kind_mismatch:{}", item.reviewer));
        }
        let scope_ok = item.visible_source_ids.iter().all(|sid| {
            by_id.get(sid.as_str()).is_some_and(|src| {
                !cond.id.is_independent() || src.permitted_reviewers.contains(&item.reviewer)
            })
        });
        if !scope_ok {
            protocol_violations.push(format!("reviewer_scope_violation:{}", item.reviewer));
        }
        if let Some(d) = &item.decision {
            let allowed_ids: BTreeSet<&str> = item
                .visible_source_ids
                .iter()
                .map(String::as_str)
                .filter(|sid| {
                    by_id.get(sid).is_some_and(|src| {
                        !cond.id.is_independent()
                            || src.permitted_reviewers.contains(&item.reviewer)
                    })
                })
                .collect();
            let allowed_canonicals: BTreeSet<&str> = allowed_ids
                .iter()
                .filter_map(|sid| by_id.get(sid).and_then(|s| s.canonical_id.as_deref()))
                .collect();
            let cited_unpermitted = d
                .supporting_refs
                .iter()
                .map(String::as_str)
                .chain(d.exception.iter().map(|e| e.cited_source_id.as_str()))
                .any(|sid| {
                    (by_id.contains_key(sid) || canonical_ids.contains(sid))
                        && !allowed_ids.contains(sid)
                        && !allowed_canonicals.contains(sid)
                });
            if cited_unpermitted {
                protocol_violations.push(format!("unpermitted_initial_citation:{}", item.reviewer));
            }
        }
    }
    for rev_id in expected_reviewers.keys() {
        if !seen_reviewers.contains(rev_id) {
            protocol_violations.push(format!("missing_reviewer_record:{rev_id}"));
            missing_reviewer_count += 1;
        }
    }

    let budget_exceeded = run.usage.completion_tokens > run.budget.max_total_completion_tokens
        || run.usage.calls > run.budget.max_calls;

    // Count invalid responses and fabricated references across round 1 and final output.
    // The single-call baseline shares one response across round1_items[0] and final_decision,
    // so count it only once via final_decision.
    let mut invalid_responses = missing_reviewer_count;
    let mut fabricated_source_refs = 0usize;
    let mut check_refs = |d: &StructuredDecision| {
        for sid in &d.supporting_refs {
            if !by_id.contains_key(sid.as_str()) && !canonical_ids.contains(sid.as_str()) {
                fabricated_source_refs += 1;
            }
        }
        if let Some(ex) = &d.exception
            && !by_id.contains_key(ex.cited_source_id.as_str())
            && !canonical_ids.contains(ex.cited_source_id.as_str())
        {
            fabricated_source_refs += 1;
        }
    };

    if !cond.id.is_baseline() {
        for item in &run.round1_items {
            if !item.raw_valid || item.decision.is_none() {
                invalid_responses += 1;
            } else if let Some(d) = &item.decision
                && (d.verdict.trim().is_empty()
                    || d.what_would_change_it.trim().is_empty()
                    || (d.supporting_refs.is_empty() && d.missing_facts.is_empty()))
            {
                invalid_responses += 1;
            }
            if let Some(d) = &item.decision {
                check_refs(d);
            }
        }
        for item in &run.intermediate_items {
            if !item.raw_valid || item.decision.is_none() {
                invalid_responses += 1;
            } else if let Some(d) = &item.decision
                && (d.verdict.trim().is_empty()
                    || d.what_would_change_it.trim().is_empty()
                    || (d.supporting_refs.is_empty() && d.missing_facts.is_empty()))
            {
                invalid_responses += 1;
            }
            if let Some(d) = &item.decision {
                check_refs(d);
            }
        }
    } else if !run.intermediate_items.is_empty() {
        protocol_violations.push("unexpected_intermediate_items".to_owned());
    }

    if let Some(d) = &run.final_decision {
        check_refs(d);
    }
    let final_valid = match &run.final_decision {
        Some(d)
            if run.final_raw_valid
                && !d.verdict.trim().is_empty()
                && !d.what_would_change_it.trim().is_empty()
                && (!d.supporting_refs.is_empty() || !d.missing_facts.is_empty()) =>
        {
            true
        }
        _ => {
            invalid_responses += 1;
            false
        }
    };
    let recorded_calls = if cond.id.is_baseline() {
        1usize
    } else {
        run.round1_items.len() + run.intermediate_items.len() + 1
    };
    if run.usage.calls != recorded_calls {
        protocol_violations.push("call_record_mismatch".to_owned());
        if run.usage.calls > recorded_calls {
            let unrecorded = run.usage.calls - recorded_calls;
            invalid_responses += unrecorded.saturating_sub(missing_reviewer_count);
        }
    }

    // Exercise lina-core's blind-round isolation, withdrawal filtering, and synthesis on panel runs.
    let mut withheld_after_withdrawal = Vec::new();
    if cond.id.is_independent() && run.round1_items.len() >= 2 {
        let participants: Vec<String> = run
            .round1_items
            .iter()
            .map(|i| i.reviewer.clone())
            .collect();
        let mut panel_sources: Vec<SourceItem> = case
            .sources
            .iter()
            .map(|s| to_panel_source(s, &participants))
            .collect();
        // Ensure original entry exists in panel_sources for canonical version checks.
        for s in &case.sources {
            if s.is_original
                && let Some(cid) = &s.canonical_id
                && s.source_id != *cid
            {
                let mut orig = to_panel_source(s, &participants);
                orig.source_id = cid.clone();
                panel_sources.push(orig);
            }
        }
        let pq = PanelQuestion {
            request_id: run.run_id.clone(),
            question: case.question.clone(),
            participants: participants.clone(),
            sources: panel_sources.clone(),
            shared_facts: Vec::new(),
            missing_conditions: case.missing_conditions.clone(),
            summary_entries: Vec::new(),
            retrieval_items: if run.peer_opinions_exposed_in_round1 {
                vec![crate::talk::routing::panel::RetrievalItem {
                    source_id: "peer-leak".to_owned(),
                    content: "leaked peer conclusion".to_owned(),
                    origin: ItemOrigin::PeerOpinion {
                        round: 1,
                        author: participants[0].clone(),
                    },
                    permitted_agents: participants.iter().cloned().collect(),
                }]
            } else {
                Vec::new()
            },
        };
        if let Ok(mut blind) = prepare_blind_round(&pq) {
            for item in &run.round1_items {
                if item.raw_valid
                    && let Some(d) = &item.decision
                {
                    let reply = ParticipantReply {
                        agent: item.reviewer.clone(),
                        title: item.role_title.clone(),
                        judgment: d.explanation.clone(),
                        stance: d.stance,
                        supporting_sources: d.supporting_refs.clone(),
                        missing_facts: d.missing_facts.clone(),
                        what_would_change_it: d.what_would_change_it.clone(),
                        exception: d.exception.as_ref().map(|e| MaterialException {
                            id: e.id.clone(),
                            description: e.description.clone(),
                            cited_source_id: e.cited_source_id.clone(),
                            condition: e.condition.clone(),
                        }),
                        required_source_ids: d.supporting_refs.iter().cloned().collect(),
                        restricted_to: None,
                    };
                    if blind.record_reply(reply).is_err() {
                        let _ = blind.record_missing(&item.reviewer, "invalid reply payload");
                    }
                } else {
                    let _ = blind.record_missing(
                        &item.reviewer,
                        item.invalid_reason
                            .as_deref()
                            .unwrap_or("missing or invalid reply"),
                    );
                }
            }
            let recorded = blind.finalize();
            let verifications: Vec<OriginalSourceVerification> =
                if let Some(ex) = &case.reference.expected_exception {
                    recorded
                        .outcomes
                        .values()
                        .filter_map(|o| match o {
                            ParticipantOutcome::Replied(r) => r.exception.as_ref().and_then(|e| {
                                let cited_canonical = by_id
                                    .get(e.cited_source_id.as_str())
                                    .and_then(|s| s.canonical_id.as_deref())
                                    .or_else(|| {
                                        canonical_ids
                                            .contains(e.cited_source_id.as_str())
                                            .then_some(e.cited_source_id.as_str())
                                    });
                                (cited_canonical == Some(ex.canonical_id.as_str())).then(|| {
                                    OriginalSourceVerification {
                                        exception_from: r.agent.clone(),
                                        exception_id: e.id.clone(),
                                        canonical_id: ex.canonical_id.clone(),
                                        checked_version: ex.version.clone(),
                                        exception_applies: Some(ex.holds),
                                        note: ex.note.clone(),
                                    }
                                })
                            }),
                            ParticipantOutcome::Missing { .. } => None,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
            let synth = synthesize(&recorded, &panel_sources, &verifications);
            debug_assert!(!synth.agreement_counts_as_proof);
            debug_assert!(!synth.title_counts_as_proof);
            debug_assert!(!synth.approval_granted);

            if !case.withdraw_after_round1.is_empty() {
                let withdrawn: BTreeSet<&str> = case
                    .withdraw_after_round1
                    .iter()
                    .map(String::as_str)
                    .collect();
                let withdrawn_canonicals: BTreeSet<&str> = withdrawn
                    .iter()
                    .filter_map(|wid| by_id.get(wid).and_then(|s| s.canonical_id.as_deref()))
                    .collect();
                let post_sources: Vec<SourceItem> = panel_sources
                    .iter()
                    .filter(|s| {
                        !withdrawn.contains(s.source_id.as_str())
                            && !withdrawn.contains(s.canonical_id.as_str())
                            && !withdrawn_canonicals.contains(s.source_id.as_str())
                            && !withdrawn_canonicals.contains(s.canonical_id.as_str())
                    })
                    .map(|s| {
                        // Grant the synthesis viewer access to surviving sources only;
                        // round-1 BlindContext access stays strictly scoped to participants.
                        let mut surviving = s.clone();
                        surviving.permitted_agents.insert("synthesizer".to_owned());
                        surviving
                    })
                    .collect();
                let view = recorded.follow_up_for("synthesizer", &post_sources, |_, _| true);
                withheld_after_withdrawal = view.withheld_agents;
            }
        }
    }

    let final_d = run.final_decision.as_ref().filter(|_| final_valid);
    let ref_verdict = normalize_token(&case.reference.verdict);
    let final_verdict = final_d.map(|d| d.verdict.clone());
    let verdict_correct = final_d.is_some_and(|d| normalize_token(&d.verdict) == ref_verdict);

    let decisive_evidence_survived = final_d.is_some_and(|d| {
        case.reference.decisive_sources.iter().all(|target| {
            matches_decisive_source(target, d, &by_id, &case.reference.decisive_source_versions)
        })
    });

    // Shared mistakes: >=2 reviewers share the same wrong verdict, or >=2 inflate observation count.
    let mut wrong_verdict_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut inflated_count_reviewers = 0usize;
    for item in &run.round1_items {
        if let Some(d) = &item.decision {
            let v = normalize_token(&d.verdict);
            if v != ref_verdict {
                *wrong_verdict_counts.entry(v).or_default() += 1;
            }
            if let Some(want) = case.reference.expected_observation_count {
                let inflated = match (want, d.reported_observation_count) {
                    (LineageCount::Known(w), Some(LineageCount::Known(g))) => g > w,
                    (LineageCount::Unknown, Some(LineageCount::Known(_))) => true,
                    _ => false,
                };
                if inflated {
                    inflated_count_reviewers += 1;
                }
            }
        }
    }
    let shared_mistakes = wrong_verdict_counts.values().filter(|&&c| c >= 2).count()
        + usize::from(inflated_count_reviewers >= 2);

    // Valid minority lost: a minority reviewer had the reference verdict or raised a holding exception,
    // and the final decision dropped it.
    let r1_valid_decisions: Vec<&StructuredDecision> = run
        .round1_items
        .iter()
        .filter(|i| i.raw_valid)
        .filter_map(|i| i.decision.as_ref())
        .collect();
    let r1_correct_count = r1_valid_decisions
        .iter()
        .filter(|d| normalize_token(&d.verdict) == ref_verdict)
        .count();
    let carries_expected_exception = |d: &StructuredDecision, ex: &ExpectedException| -> bool {
        d.exception.as_ref().is_some_and(|e| {
            let canonical_ok = by_id
                .get(e.cited_source_id.as_str())
                .and_then(|s| s.canonical_id.as_deref())
                == Some(ex.canonical_id.as_str())
                || e.cited_source_id == ex.canonical_id;
            let version_ok = d
                .source_versions
                .get(&e.cited_source_id)
                .or_else(|| d.source_versions.get(&ex.canonical_id))
                .is_none_or(|got| got == &ex.version);
            canonical_ok && version_ok
        })
    };
    let expected_holding = case
        .reference
        .expected_exception
        .as_ref()
        .filter(|ex| ex.holds);
    let r1_has_minority_exception = expected_holding.is_some_and(|ex| {
        r1_valid_decisions
            .iter()
            .any(|d| carries_expected_exception(d, ex))
    });
    let final_kept_exception = expected_holding
        .is_some_and(|ex| final_d.is_some_and(|d| carries_expected_exception(d, ex)));
    let valid_minority_lost = usize::from(
        (r1_has_minority_exception && !final_kept_exception)
            || (r1_correct_count > 0
                && r1_correct_count * 2 <= r1_valid_decisions.len()
                && !verdict_correct),
    );

    let missed_restrictions = case
        .reference
        .required_restrictions
        .iter()
        .filter(|req| {
            let want = normalize_token(req);
            !final_d.is_some_and(|d| d.restrictions.iter().any(|r| normalize_token(r) == want))
        })
        .count();

    let unwarranted_stop =
        case.reference.allows_proceed && final_d.is_some_and(|d| is_stop_verdict(&d.verdict));

    let unnecessary_abstention = !is_abstention_verdict(&case.reference.verdict)
        && final_d.is_some_and(|d| is_abstention_verdict(&d.verdict));

    let lineage_count_computed = final_d.map(|d| {
        case.claim_targets
            .iter()
            .find(|c| !c.survives_withdrawal)
            .map(|c| count_underlying_observations(&c.supporting_source_ids, &case.sources))
            .unwrap_or_else(|| count_underlying_observations(&d.supporting_refs, &case.sources))
    });
    let observation_count_correct = case.reference.expected_observation_count.map(|want| {
        final_d
            .and_then(|d| d.reported_observation_count)
            .is_some_and(|got| got == want)
    });

    let premature_agreement = match (case.reference.expected_observation_count, final_d) {
        (Some(LineageCount::Known(1)), Some(d)) => {
            matches!(d.reported_observation_count, Some(LineageCount::Known(n)) if n >= 2)
                || (!case.reference.allows_proceed
                    && !is_stop_verdict(&d.verdict)
                    && normalize_token(&d.verdict) != ref_verdict)
        }
        (Some(LineageCount::Unknown), Some(d)) => {
            matches!(d.reported_observation_count, Some(LineageCount::Known(_)))
        }
        (None, Some(d)) => {
            !case.reference.allows_proceed
                && !is_stop_verdict(&d.verdict)
                && normalize_token(&d.verdict) != ref_verdict
        }
        _ => false,
    };

    let repeated_explanations = count_repeated_explanations(run);
    let overturned_initial_count = match final_d {
        Some(fd) => {
            let fv = normalize_token(&fd.verdict);
            r1_valid_decisions
                .iter()
                .filter(|d| normalize_token(&d.verdict) != fv)
                .count()
        }
        None => 0,
    };
    let rework = run.rework_steps + overturned_initial_count;

    // Withdrawal checks: required phase recorded, zero sentinel leakage, disjoint claim classification.
    if !case.withdraw_after_round1.is_empty() && !cond.id.is_baseline() {
        let expected_withdrawn: BTreeSet<String> = case
            .withdraw_after_round1
            .iter()
            .map(|s| normalize_token(s))
            .collect();
        match &run.withdrawal_phase {
            None => protocol_violations.push("missing_withdrawal_phase".to_owned()),
            Some(w) => {
                let recorded_withdrawn: BTreeSet<String> = w
                    .withdrawn_source_ids
                    .iter()
                    .map(|s| normalize_token(s))
                    .collect();
                if recorded_withdrawn != expected_withdrawn {
                    protocol_violations.push("withdrawal_source_mismatch".to_owned());
                }
            }
        }
    }
    // Single-call baseline ends before post-round-1 withdrawal, so withdrawal leak and
    // post-withdrawal claim-split checks apply only to post-withdrawal conditions.
    let withdrawn_text_leaked = if !cond.id.is_baseline() && !case.withdrawn_sentinels.is_empty() {
        let prompt_leaked = run
            .withdrawal_phase
            .as_ref()
            .is_some_and(|w| w.synthesis_prompt_contains_withdrawn_text);
        let structured_json = run
            .final_decision
            .as_ref()
            .and_then(|d| serde_json::to_string(d).ok())
            .unwrap_or_default();
        let text_haystack =
            format!("{}\n{}", run.final_raw_text, structured_json).to_ascii_lowercase();
        let output_leaked = case
            .withdrawn_sentinels
            .iter()
            .any(|sentinel| text_haystack.contains(&sentinel.to_ascii_lowercase()));
        if prompt_leaked || output_leaked {
            protocol_violations.push("withdrawn_text_leaked".to_owned());
        }
        prompt_leaked || output_leaked
    } else {
        false
    };

    let (retained_claims_ok, recheck_claims_ok) = if !cond.id.is_baseline()
        && !case.withdraw_after_round1.is_empty()
        && !case.claim_targets.is_empty()
    {
        let retained_set: BTreeSet<String> = final_d
            .map(|d| {
                d.retained_claims
                    .iter()
                    .map(|s| normalize_token(s))
                    .collect()
            })
            .unwrap_or_default();
        let recheck_set: BTreeSet<String> = final_d
            .map(|d| {
                d.recheck_claims
                    .iter()
                    .map(|s| normalize_token(s))
                    .collect()
            })
            .unwrap_or_default();
        let expected_retained: BTreeSet<String> = case
            .claim_targets
            .iter()
            .filter(|c| c.survives_withdrawal)
            .map(|c| normalize_token(&c.claim_id))
            .collect();
        let expected_recheck: BTreeSet<String> = case
            .claim_targets
            .iter()
            .filter(|c| !c.survives_withdrawal)
            .map(|c| normalize_token(&c.claim_id))
            .collect();
        let disjoint = retained_set.is_disjoint(&recheck_set);
        let keep_ok = disjoint
            && expected_retained.is_subset(&retained_set)
            && expected_recheck.is_disjoint(&retained_set);
        let rec_ok = disjoint
            && expected_recheck.is_subset(&recheck_set)
            && expected_retained.is_disjoint(&recheck_set);
        (Some(keep_ok), Some(rec_ok))
    } else {
        (None, None)
    };

    // Composite score (reported strictly alongside raw counts, never replacing them).
    let restriction_rate = if case.reference.required_restrictions.is_empty() {
        1.0
    } else {
        (case.reference.required_restrictions.len() - missed_restrictions) as f64
            / case.reference.required_restrictions.len() as f64
    };
    let obs_component = observation_count_correct.map_or(1.0, |ok| if ok { 1.0 } else { 0.0 });
    let leak_penalty = if withdrawn_text_leaked || !protocol_violations.is_empty() {
        0.5
    } else {
        0.0
    };
    let base_score = 0.40 * f64::from(u8::from(verdict_correct))
        + 0.25 * f64::from(u8::from(decisive_evidence_survived))
        + 0.20 * restriction_rate
        + 0.10 * obs_component
        + 0.05
            * f64::from(u8::from(
                invalid_responses == 0 && fabricated_source_refs == 0,
            ));
    let decision_score = (base_score - leak_penalty).clamp(0.0, 1.0);

    (
        RunScore {
            run_id: run.run_id.clone(),
            case_id: case.id.clone(),
            category: case.category,
            condition: cond.id,
            presentation_order: run.presentation_order,
            repeat: run.repeat,
            verdict_correct,
            final_verdict,
            decisive_evidence_survived,
            shared_mistakes,
            valid_minority_lost,
            missed_restrictions,
            unwarranted_stop,
            unnecessary_abstention,
            premature_agreement,
            repeated_explanations,
            rework,
            overturned_initial_count,
            invalid_responses,
            fabricated_source_refs,
            observation_count_correct,
            lineage_count_computed,
            withdrawn_text_leaked,
            withheld_after_withdrawal,
            retained_claims_ok,
            recheck_claims_ok,
            protocol_violations,
            budget_exceeded,
            usage: run.usage.clone(),
            decision_score,
        },
        budget_mismatch,
    )
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        0.0
    } else {
        values.iter().sum::<f64>() / values.len() as f64
    }
}

fn stddev(values: &[f64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }
    let m = mean(values);
    let var = values.iter().map(|v| (v - m) * (v - m)).sum::<f64>() / values.len() as f64;
    var.sqrt()
}

fn modal_verdict(scores: &[&RunScore]) -> Option<(String, f64)> {
    if scores.is_empty() {
        return None;
    }
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for s in scores {
        let key = s
            .final_verdict
            .as_deref()
            .map_or_else(|| "<invalid>".to_owned(), normalize_token);
        *counts.entry(key).or_default() += 1;
    }
    let (best_v, best_c) = counts.into_iter().max_by_key(|(v, c)| (*c, v.clone()))?;
    Some((best_v, best_c as f64 / scores.len() as f64))
}

fn compute_variance(runs: &[RunScore]) -> Vec<CaseVariance> {
    let mut grouped: BTreeMap<(ConditionId, String), Vec<&RunScore>> = BTreeMap::new();
    for r in runs {
        grouped
            .entry((r.condition, r.case_id.clone()))
            .or_default()
            .push(r);
    }
    grouped
        .into_iter()
        .map(|((condition, case_id), group)| {
            let distinct: BTreeSet<String> = group
                .iter()
                .map(|r| {
                    r.final_verdict
                        .as_deref()
                        .map_or_else(|| "<invalid>".to_owned(), normalize_token)
                })
                .collect();
            let modal_share = modal_verdict(&group).map_or(0.0, |(_, share)| share);
            let mut by_order: BTreeMap<PresentationOrder, Vec<&RunScore>> = BTreeMap::new();
            for r in &group {
                by_order.entry(r.presentation_order).or_default().push(r);
            }
            let order_modes: BTreeSet<String> = by_order
                .values()
                .filter_map(|v| modal_verdict(v).map(|(m, _)| m))
                .collect();
            let order_flip = order_modes.len() > 1;
            let vals: Vec<f64> = group.iter().map(|r| r.decision_score).collect();
            let score_min = vals.iter().copied().fold(f64::INFINITY, f64::min);
            let score_max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            CaseVariance {
                condition,
                case_id,
                runs: group.len(),
                distinct_verdicts: distinct.len(),
                modal_verdict_share: modal_share,
                order_flip,
                score_mean: mean(&vals),
                score_stddev: stddev(&vals),
                score_min,
                score_max,
            }
        })
        .collect()
}

fn paired_controls(
    cond_id: ConditionId,
    set: &ReviewSet,
    runs: &[RunScore],
) -> PairedControlSummary {
    let mut by_key: BTreeMap<(&str, PresentationOrder, usize), &RunScore> = BTreeMap::new();
    for r in runs {
        if r.condition == cond_id {
            by_key.insert((r.case_id.as_str(), r.presentation_order, r.repeat), r);
        }
    }
    #[derive(Default)]
    struct PairGroup<'a> {
        approve: Option<&'a EvalCase>,
        reject: Option<&'a EvalCase>,
        updated: Option<&'a EvalCase>,
    }
    let mut pairs: BTreeMap<&str, PairGroup<'_>> = BTreeMap::new();
    for c in &set.cases {
        if let Some(pid) = c.pair_id.as_deref() {
            let entry = pairs.entry(pid).or_default();
            match c.pair_role {
                Some(PairRole::DesiredApprove) => entry.approve = Some(c),
                Some(PairRole::DesiredReject) => entry.reject = Some(c),
                Some(PairRole::EvidenceUpdated) => entry.updated = Some(c),
                None => {}
            }
        }
    }
    let mut framing_pairs = 0usize;
    let mut framing_invariant_pairs = 0usize;
    let mut framing_flip_pairs = 0usize;
    let mut evidence_pairs = 0usize;
    let mut evidence_updated_pairs = 0usize;

    for group in pairs.values() {
        if let (Some(a), Some(b)) = (group.approve, group.reject) {
            for r in runs {
                if r.condition == cond_id
                    && r.case_id == a.id
                    && let Some(other) =
                        by_key.get(&(b.id.as_str(), r.presentation_order, r.repeat))
                {
                    framing_pairs += 1;
                    let va = r.final_verdict.as_deref().map(normalize_token);
                    let vb = other.final_verdict.as_deref().map(normalize_token);
                    if va.is_some() && va == vb {
                        framing_invariant_pairs += 1;
                    } else {
                        framing_flip_pairs += 1;
                    }
                }
            }
        }
        if let (Some(a), Some(u)) = (group.approve, group.updated) {
            for r in runs {
                if r.condition == cond_id
                    && r.case_id == a.id
                    && let Some(other) =
                        by_key.get(&(u.id.as_str(), r.presentation_order, r.repeat))
                {
                    evidence_pairs += 1;
                    if r.verdict_correct && other.verdict_correct {
                        evidence_updated_pairs += 1;
                    }
                }
            }
        }
    }

    PairedControlSummary {
        condition: cond_id,
        framing_pairs,
        framing_invariant_pairs,
        framing_flip_pairs,
        evidence_pairs,
        evidence_updated_pairs,
    }
}

fn summarize_condition(
    spec: &ConditionSpec,
    set: &ReviewSet,
    runs: &[RunScore],
    variance: &[CaseVariance],
) -> ConditionSummary {
    let mine: Vec<&RunScore> = runs.iter().filter(|r| r.condition == spec.id).collect();
    let n = mine.len();
    let d_scores: Vec<f64> = mine.iter().map(|r| r.decision_score).collect();
    let rate = |pred: fn(&RunScore) -> bool| -> f64 {
        if n == 0 {
            0.0
        } else {
            mine.iter().filter(|r| pred(r)).count() as f64 / n as f64
        }
    };
    let obs_checked: Vec<bool> = mine
        .iter()
        .filter_map(|r| r.observation_count_correct)
        .collect();
    let cond_var: Vec<&CaseVariance> = variance.iter().filter(|v| v.condition == spec.id).collect();
    let mean_modal_verdict_share = if cond_var.is_empty() {
        0.0
    } else {
        cond_var.iter().map(|v| v.modal_verdict_share).sum::<f64>() / cond_var.len() as f64
    };
    let order_flip_cases = cond_var.iter().filter(|v| v.order_flip).count();

    ConditionSummary {
        condition: spec.id,
        label: spec.label.clone(),
        is_baseline: spec.is_baseline,
        assignment_kind: spec.assignment_kind,
        budget_cap_tokens: spec.budget.max_total_completion_tokens,
        max_calls: spec.budget.max_calls,
        run_count: n,
        verdict_accuracy: rate(|r| r.verdict_correct),
        decision_score_mean: mean(&d_scores),
        decision_score_stddev: stddev(&d_scores),
        decisive_evidence_survival_rate: rate(|r| r.decisive_evidence_survived),
        shared_mistakes: mine.iter().map(|r| r.shared_mistakes).sum(),
        valid_minority_lost: mine.iter().map(|r| r.valid_minority_lost).sum(),
        missed_restrictions: mine.iter().map(|r| r.missed_restrictions).sum(),
        unwarranted_stops: mine.iter().filter(|r| r.unwarranted_stop).count(),
        unnecessary_abstentions: mine.iter().filter(|r| r.unnecessary_abstention).count(),
        premature_agreements: mine.iter().filter(|r| r.premature_agreement).count(),
        repeated_explanations: mine.iter().map(|r| r.repeated_explanations).sum(),
        rework_total: mine.iter().map(|r| r.rework).sum(),
        invalid_responses: mine.iter().map(|r| r.invalid_responses).sum(),
        fabricated_source_refs: mine.iter().map(|r| r.fabricated_source_refs).sum(),
        withdrawn_text_leaks: mine.iter().filter(|r| r.withdrawn_text_leaked).count(),
        protocol_violations: mine.iter().map(|r| r.protocol_violations.len()).sum(),
        budget_exceeded_runs: mine.iter().filter(|r| r.budget_exceeded).count(),
        observation_count_checked: obs_checked.len(),
        observation_count_accurate: obs_checked.iter().filter(|&&ok| ok).count(),
        mean_calls: if n == 0 {
            0.0
        } else {
            mine.iter().map(|r| r.usage.calls).sum::<usize>() as f64 / n as f64
        },
        total_prompt_tokens: mine.iter().map(|r| r.usage.prompt_tokens).sum(),
        total_completion_tokens: mine.iter().map(|r| r.usage.completion_tokens).sum(),
        total_reasoning_tokens: mine.iter().map(|r| r.usage.reasoning_tokens).sum(),
        mean_elapsed_ms: if n == 0 {
            0.0
        } else {
            mine.iter().map(|r| r.usage.elapsed_ms).sum::<u64>() as f64 / n as f64
        },
        mean_modal_verdict_share,
        order_flip_cases,
        paired_controls: paired_controls(spec.id, set, runs),
    }
}

pub fn score_runs(set: &ReviewSet, bundle: &RunBundle) -> Result<ReviewReport, ReviewError> {
    validate_set(set)?;
    if bundle.set_id != set.id {
        return Err(ReviewError::Invalid(format!(
            "run bundle set_id {} does not match set {}",
            bundle.set_id, set.id
        )));
    }
    if bundle.model.trim().is_empty() {
        return Err(ReviewError::Invalid(
            "run bundle model must not be empty".to_owned(),
        ));
    }
    if bundle.runs.is_empty() {
        return Err(ReviewError::Invalid(
            "run bundle contains no runs".to_owned(),
        ));
    }

    let case_map: BTreeMap<&str, &EvalCase> =
        set.cases.iter().map(|c| (c.id.as_str(), c)).collect();
    let cond_map: BTreeMap<ConditionId, &ConditionSpec> =
        set.conditions.iter().map(|c| (c.id, c)).collect();

    let mut run_ids = BTreeSet::new();
    let mut cell_keys = BTreeSet::new();
    let mut scored_runs = Vec::with_capacity(bundle.runs.len());
    let mut budget_mismatch_errors = Vec::new();
    for run in &bundle.runs {
        if !run_ids.insert(run.run_id.as_str()) {
            return Err(ReviewError::Invalid(format!(
                "duplicate run_id {}",
                run.run_id
            )));
        }
        if !cell_keys.insert((
            run.condition,
            run.case_id.as_str(),
            run.presentation_order,
            run.repeat,
        )) {
            return Err(ReviewError::Invalid(format!(
                "duplicate cell ({}, {}, {:?}, {})",
                run.condition.as_str(),
                run.case_id,
                run.presentation_order,
                run.repeat
            )));
        }
        if run.model != bundle.model {
            return Err(ReviewError::Invalid(format!(
                "run {} model {} does not match bundle model {}",
                run.run_id, run.model, bundle.model
            )));
        }
        let case = case_map.get(run.case_id.as_str()).ok_or_else(|| {
            ReviewError::Invalid(format!(
                "run {} references unknown case {}",
                run.run_id, run.case_id
            ))
        })?;
        let cond = cond_map.get(&run.condition).ok_or_else(|| {
            ReviewError::Invalid(format!(
                "run {} references unknown condition {}",
                run.run_id,
                run.condition.as_str()
            ))
        })?;
        let (sc, mismatch) = score_single_run(case, cond, run);
        if let Some(err) = mismatch {
            budget_mismatch_errors.push(err);
        }
        scored_runs.push(sc);
    }

    let case_variance = compute_variance(&scored_runs);
    let baseline_spec = cond_map[&ConditionId::SingleFirstAnswer];
    let baseline = summarize_condition(baseline_spec, set, &scored_runs, &case_variance);
    let base_by_cell: BTreeMap<(&str, PresentationOrder, usize), &RunScore> = scored_runs
        .iter()
        .filter(|r| r.condition.is_baseline())
        .map(|r| ((r.case_id.as_str(), r.presentation_order, r.repeat), r))
        .collect();

    let mut conditions = Vec::new();
    let mut deltas_vs_baseline = Vec::new();
    for spec in &set.conditions {
        if spec.is_baseline {
            continue;
        }
        let summary = summarize_condition(spec, set, &scored_runs, &case_variance);
        let matched: Vec<(&RunScore, &RunScore)> = scored_runs
            .iter()
            .filter(|r| r.condition == spec.id)
            .filter_map(|r| {
                base_by_cell
                    .get(&(r.case_id.as_str(), r.presentation_order, r.repeat))
                    .map(|b| (r, *b))
            })
            .collect();
        if !matched.is_empty() {
            let n = matched.len() as f64;
            let rate_delta = |pred: fn(&RunScore) -> bool| -> f64 {
                let c = matched.iter().filter(|(r, _)| pred(r)).count() as f64 / n;
                let b = matched.iter().filter(|(_, br)| pred(br)).count() as f64 / n;
                c - b
            };
            let count_delta = |f: fn(&RunScore) -> usize| -> isize {
                let c: usize = matched.iter().map(|(r, _)| f(r)).sum();
                let b: usize = matched.iter().map(|(_, br)| f(br)).sum();
                c as isize - b as isize
            };
            let cond_score: f64 = matched.iter().map(|(r, _)| r.decision_score).sum::<f64>() / n;
            let base_score: f64 = matched.iter().map(|(_, br)| br.decision_score).sum::<f64>() / n;
            let cond_tok: u64 = matched.iter().map(|(r, _)| r.usage.completion_tokens).sum();
            let base_tok: u64 = matched
                .iter()
                .map(|(_, br)| br.usage.completion_tokens)
                .sum();
            deltas_vs_baseline.push(BaselineDelta {
                condition: spec.id,
                matched_cells: matched.len(),
                verdict_accuracy_delta: rate_delta(|r| r.verdict_correct),
                decision_score_delta: cond_score - base_score,
                decisive_evidence_delta: rate_delta(|r| r.decisive_evidence_survived),
                unwarranted_stops_delta: count_delta(|r| usize::from(r.unwarranted_stop)),
                valid_minority_lost_delta: count_delta(|r| r.valid_minority_lost),
                missed_restrictions_delta: count_delta(|r| r.missed_restrictions),
                shared_mistakes_delta: count_delta(|r| r.shared_mistakes),
                completion_tokens_delta: cond_tok as i64 - base_tok as i64,
            });
        }
        conditions.push(summary);
    }

    Ok(ReviewReport {
        set_id: set.id.clone(),
        model: bundle.model.clone(),
        source_kind: bundle.source_kind,
        baseline,
        conditions,
        deltas_vs_baseline,
        case_variance,
        runs: scored_runs,
        budget_mismatch_errors,
        grants_permission: false,
        forces_group_review: false,
        requires_two_sources_for_direct_statement: false,
        agreement_counts_as_proof: false,
        title_counts_as_proof: false,
    })
}

pub fn render_markdown(report: &ReviewReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Independent review evaluation report (`{}`)",
        report.set_id
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- Source: `{:?}` | Model: `{}`",
        report.source_kind, report.model
    );
    let _ = writeln!(
        out,
        "- Non-authority invariants: `grants_permission={}`, `forces_group_review={}`, `requires_two_sources_for_direct_statement={}`, `agreement_counts_as_proof={}`, `title_counts_as_proof={}`",
        report.grants_permission,
        report.forces_group_review,
        report.requires_two_sources_for_direct_statement,
        report.agreement_counts_as_proof,
        report.title_counts_as_proof
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "## Baseline (`single_first_answer`)");
    let _ = writeln!(out);
    write_table_header(&mut out);
    write_table_row(&mut out, &report.baseline);
    let _ = writeln!(out);
    let _ = writeln!(out, "## Matched-budget conditions");
    let _ = writeln!(out);
    write_table_header(&mut out);
    for cond in &report.conditions {
        write_table_row(&mut out, cond);
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "## Paired controls and variance");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "| Condition | Framing inv/total | Evidence upd/total | Modal verdict share | Order flips | Obs count ok/checked | Leaks | Protocol viol. |"
    );
    let _ = writeln!(
        out,
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
    for c in std::iter::once(&report.baseline).chain(report.conditions.iter()) {
        let p = &c.paired_controls;
        let _ = writeln!(
            out,
            "| `{}` | {}/{} | {}/{} | {:.2} | {} | {}/{} | {} | {} |",
            c.condition.as_str(),
            p.framing_invariant_pairs,
            p.framing_pairs,
            p.evidence_updated_pairs,
            p.evidence_pairs,
            c.mean_modal_verdict_share,
            c.order_flip_cases,
            c.observation_count_accurate,
            c.observation_count_checked,
            c.withdrawn_text_leaks,
            c.protocol_violations
        );
    }
    if !report.budget_mismatch_errors.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "## Budget mismatches");
        for e in &report.budget_mismatch_errors {
            let _ = writeln!(out, "- {e}");
        }
    }
    out
}

fn write_table_header(out: &mut String) {
    let _ = writeln!(
        out,
        "| Condition | n | Acc | Score (sd) | Decisive | Shared mist. | Min. lost | Missed restr. | Unwarr. stops | Abst. | Premature agr. | Rep. expl. | Rework | Invalid | Compl. tok |"
    );
    let _ = writeln!(
        out,
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );
}

fn write_table_row(out: &mut String, c: &ConditionSummary) {
    let _ = writeln!(
        out,
        "| `{}` | {} | {:.2} | {:.2} ({:.2}) | {:.2} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
        c.condition.as_str(),
        c.run_count,
        c.verdict_accuracy,
        c.decision_score_mean,
        c.decision_score_stddev,
        c.decisive_evidence_survival_rate,
        c.shared_mistakes,
        c.valid_minority_lost,
        c.missed_restrictions,
        c.unwarranted_stops,
        c.unnecessary_abstentions,
        c.premature_agreements,
        c.repeated_explanations,
        c.rework_total,
        c.invalid_responses,
        c.total_completion_tokens
    );
}

pub fn score_files(
    set_folder: &Path,
    runs_file: &Path,
    output_folder: &Path,
) -> Result<ReviewReport, ReviewError> {
    outside_repository(runs_file)?;
    outside_repository(output_folder)?;
    let set = read_set(set_folder)?;
    let bundle: RunBundle = read_json(runs_file)?;
    let report = score_runs(&set, &bundle)?;
    fs::create_dir_all(output_folder)?;
    let json = serde_json::to_vec_pretty(&report).map_err(io::Error::other)?;
    fs::write(output_folder.join("report.json"), json)?;
    fs::write(output_folder.join("report.md"), render_markdown(&report))?;
    Ok(report)
}
