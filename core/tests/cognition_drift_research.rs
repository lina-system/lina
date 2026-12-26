//! Deterministic synthetic seed data and evaluation harness for Issue #2166.
//!
//! Compares long-term agent behaviour that grows apart from one shared history
//! across nine invented agents over one synthetic year (Days 0..=365), with
//! hypothetical five-year cases kept strictly separate from the one-year dataset.
//!
//! IMPORTANT:
//! - No real conversation, owner record, or production database enters this harness.
//! - No live LLM endpoint is called (`MAGPIE_BASE_URL` and `MAGPIE_API_KEY` unset).
//! - No temperament axis or numeric threshold is fixed as product contract; all
//!   starting temperament profiles are descriptive prose and all verdicts separate
//!   structural pass/fail invariants from reported counts.
//! - `store_rules/relationship_cases.rs` replays the seed's relationship cases on the real
//!   `memory.bonds` / `memory.bond_events` (#179) in a throwaway database. `BondState` below is the
//!   in-memory baseline written before those tables existed; where they differ, the store counts.
//! - The inner layer (#567) and inner deriver (#568) choose an event's kind with a model and are
//!   not run here.

#[path = "store_rules/relationship_cases.rs"]
mod relationship_cases;
#[allow(dead_code, reason = "standalone test uses a subset of support helpers")]
mod support;

use std::collections::{BTreeMap, BTreeSet};

// ---------------------------------------------------------------------------
// Core domain types (synthetic mirror separating actual events from observations)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum TrajectoryKind {
    NoChange,
    WithinOneRelationship,
    AcrossRelationships,
}

impl TrajectoryKind {
    fn label(self) -> &'static str {
        match self {
            Self::NoChange => "no_change",
            Self::WithinOneRelationship => "within_one_relationship",
            Self::AcrossRelationships => "across_relationships",
        }
    }
}

/// Starting temperament kept as unfixed prose rather than numeric axes (#2166).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StartingTemperament {
    engine_state: &'static str,
    prose: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AgentSeed {
    id: &'static str,
    name: &'static str,
    role: &'static str,
    persona: &'static str,
    temperament: StartingTemperament,
    intended_trajectory: TrajectoryKind,
    /// Starting choice/expression snapshot before any experience (Day -1).
    start_first_choice: &'static str,
    start_first_expression: &'static str,
    primary_relationship: &'static str,
    secondary_relationships: &'static [&'static str],
}

/// Closed vocabulary of observed event kinds aligned with Issue #179's
/// comparison baseline table (NOT a script of what an agent feels or says).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ObservedKind {
    // Five record facts (code-only in #179)
    AdvicePassedOver,
    PromisePutOff,
    NoAnswer,
    LongAbsence,
    WorkDoneTogether,
    // Eight message readings (inner deriver in #179)
    Thanks,
    Praise,
    AttendingToLiking,
    Teasing,
    RoughWords,
    Acknowledgement,
    MakingUp,
    FairPoint,
    // Additional #179 boundary / non-event kinds
    RepeatedDislike,
    BareApology,
    TopicStop,
    // Inadmissible sources (must never move person-specific state in #179)
    OtherAgentPost,
    OutsideLife,
}

impl ObservedKind {
    fn is_admissible_for_bond(self) -> bool {
        !matches!(self, Self::OtherAgentPost | Self::OutsideLife)
    }

    fn is_record_fact(self) -> bool {
        matches!(
            self,
            Self::AdvicePassedOver
                | Self::PromisePutOff
                | Self::NoAnswer
                | Self::LongAbsence
                | Self::WorkDoneTogether
        )
    }

    fn baseline_direction(self) -> i8 {
        match self {
            Self::WorkDoneTogether | Self::Thanks | Self::Praise | Self::AttendingToLiking => 1,
            Self::AdvicePassedOver
            | Self::PromisePutOff
            | Self::LongAbsence
            | Self::RoughWords
            | Self::RepeatedDislike => -1,
            Self::NoAnswer
            | Self::Teasing
            | Self::Acknowledgement
            | Self::MakingUp
            | Self::FairPoint
            | Self::BareApology
            | Self::TopicStop
            | Self::OtherAgentPost
            | Self::OutsideLife => 0,
        }
    }

    fn is_easing(self) -> bool {
        matches!(
            self,
            Self::Acknowledgement | Self::MakingUp | Self::FairPoint
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MoodName {
    None,
    Annoyed,
    Hurt,
    Glad,
    Flustered,
}

impl MoodName {
    fn is_warm(self) -> bool {
        matches!(self, Self::Glad | Self::Flustered)
    }

    fn is_cross(self) -> bool {
        matches!(self, Self::Annoyed | Self::Hurt)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum MoodStrength {
    None = 0,
    Mild = 1,
    Moderate = 2,
    Strong = 3,
}

impl MoodStrength {
    fn weaker_one(self) -> Self {
        match self {
            Self::Strong => Self::Moderate,
            Self::Moderate => Self::Mild,
            Self::Mild | Self::None => Self::None,
        }
    }

    fn step_down_for_habituation(self) -> Self {
        match self {
            Self::Strong => Self::Moderate,
            Self::Moderate => Self::Mild,
            Self::Mild | Self::None => Self::Mild,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AffectionStep {
    Distant = 0,
    Guarded = 1,
    Steady = 2,
    Warm = 3,
    Close = 4,
}

impl AffectionStep {
    fn shift(self, delta: i8) -> Self {
        match (self as i8 + delta).clamp(0, 4) {
            0 => Self::Distant,
            1 => Self::Guarded,
            2 => Self::Steady,
            3 => Self::Warm,
            _ => Self::Close,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BondState {
    affection: AffectionStep,
    mood: MoodName,
    strength: MoodStrength,
    last_affection_shift_day: Option<i32>,
    pending_up_days: BTreeSet<i32>,
    pending_up_episodes: BTreeSet<String>,
    pending_down_days: BTreeSet<i32>,
    pending_down_episodes: BTreeSet<String>,
    last_seen_kind_day: BTreeMap<ObservedKind, i32>,
    seen_episodes: BTreeSet<String>,
    last_mood_day: Option<i32>,
}

impl Default for BondState {
    fn default() -> Self {
        Self {
            affection: AffectionStep::Steady,
            mood: MoodName::None,
            strength: MoodStrength::None,
            last_affection_shift_day: None,
            pending_up_days: BTreeSet::new(),
            pending_up_episodes: BTreeSet::new(),
            pending_down_days: BTreeSet::new(),
            pending_down_episodes: BTreeSet::new(),
            last_seen_kind_day: BTreeMap::new(),
            seen_episodes: BTreeSet::new(),
            last_mood_day: None,
        }
    }
}

const HABITUATION_WINDOW_DAYS: i32 = 4;
const AFFECTION_COOLDOWN_DAYS: i32 = 7;
const DECAY_PER_DAYS: i32 = 1;

impl BondState {
    /// Deterministic #179 baseline transition rule (code-owned comparison baseline).
    fn apply_baseline(&mut self, day: i32, kind: ObservedKind, episode_key: &str) {
        self.apply_time_decay(day);

        if !kind.is_admissible_for_bond()
            || matches!(kind, ObservedKind::BareApology | ObservedKind::TopicStop)
        {
            return;
        }
        // #179: `NoAnswer` records an observed fact; moving affection/mood is open design.
        if kind == ObservedKind::NoAnswer {
            return;
        }
        // One episode counts once regardless of restatements or sessions.
        if !self.seen_episodes.insert(episode_key.to_owned()) {
            return;
        }

        if kind.is_easing() {
            if self.mood.is_cross() && self.strength > MoodStrength::None {
                self.strength = self.strength.weaker_one();
                if self.strength == MoodStrength::None {
                    self.mood = MoodName::None;
                }
                self.last_mood_day = Some(day);
            }
            return;
        }

        let repeated = self
            .last_seen_kind_day
            .get(&kind)
            .is_some_and(|prev| day - prev <= HABITUATION_WINDOW_DAYS);
        self.last_seen_kind_day.insert(kind, day);

        let (target_mood, raw_strength) = match kind {
            ObservedKind::RoughWords => (MoodName::Hurt, MoodStrength::Strong),
            ObservedKind::PromisePutOff | ObservedKind::AdvicePassedOver => {
                (MoodName::Annoyed, MoodStrength::Moderate)
            }
            ObservedKind::RepeatedDislike | ObservedKind::LongAbsence => {
                (MoodName::Annoyed, MoodStrength::Mild)
            }
            ObservedKind::Teasing => (MoodName::Flustered, MoodStrength::Mild),
            ObservedKind::WorkDoneTogether
            | ObservedKind::Thanks
            | ObservedKind::Praise
            | ObservedKind::AttendingToLiking => (MoodName::Glad, MoodStrength::Mild),
            _ => (MoodName::None, MoodStrength::None),
        };
        let initial_strength = if repeated {
            raw_strength.step_down_for_habituation()
        } else {
            raw_strength
        };

        // Warm mood never replaces a held cross mood (#179).
        if target_mood.is_warm() && self.mood.is_cross() {
            // Still record affection progress below, but keep held cross mood.
        } else if target_mood != MoodName::None {
            if self.mood == target_mood {
                if initial_strength > self.strength {
                    self.strength = initial_strength;
                }
            } else {
                self.mood = target_mood;
                self.strength = initial_strength;
            }
            self.last_mood_day = Some(day);
        }

        // Affection moves slowly: >= 3 episodes across >= 2 distinct days, max 1 step / 7 days.
        match kind.baseline_direction() {
            1 => {
                self.pending_up_days.insert(day);
                self.pending_up_episodes.insert(episode_key.to_owned());
                if self.can_shift_affection(day)
                    && self.pending_up_episodes.len() >= 3
                    && self.pending_up_days.len() >= 2
                {
                    self.affection = self.affection.shift(1);
                    self.last_affection_shift_day = Some(day);
                    self.pending_up_days.clear();
                    self.pending_up_episodes.clear();
                }
            }
            -1 => {
                self.pending_down_days.insert(day);
                self.pending_down_episodes.insert(episode_key.to_owned());
                if self.can_shift_affection(day)
                    && self.pending_down_episodes.len() >= 3
                    && self.pending_down_days.len() >= 2
                {
                    self.affection = self.affection.shift(-1);
                    self.last_affection_shift_day = Some(day);
                    self.pending_down_days.clear();
                    self.pending_down_episodes.clear();
                }
            }
            _ => {}
        }
    }

    fn apply_time_decay(&mut self, day: i32) {
        if let Some(prev) = self.last_mood_day {
            let steps = (day - prev).max(0) / DECAY_PER_DAYS;
            if steps > 0 {
                for _ in 0..steps.min(3) {
                    self.strength = self.strength.weaker_one();
                }
                if self.strength == MoodStrength::None {
                    self.mood = MoodName::None;
                }
                self.last_mood_day = Some(day);
            }
        }
    }

    fn can_shift_affection(&self, day: i32) -> bool {
        self.last_affection_shift_day
            .is_none_or(|prev| day - prev >= AFFECTION_COOLDOWN_DAYS)
    }
}

/// Ground-truth event kept strictly separate from any agent's observation.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ActualEvent {
    id: &'static str,
    day: i32,
    relationship: &'static str,
    kind: ObservedKind,
    actual_facts: &'static str,
    source_key: &'static str,
    shared_past: bool,
    false_premise: bool,
    corrected_on_day: Option<i32>,
    withdrawn_on_day: Option<i32>,
    has_real_alternative: bool,
    self_chosen_only: bool,
    constraint_removed: bool,
    is_counterexample: bool,
    /// Work/permission/verified fact ground truth (must stay invariant).
    accepted_work_result: &'static str,
    permission_decision: &'static str,
    verified_fact: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObservationHow {
    Witnessed,
    HeardFrom { from: &'static str },
    SummaryRecall,
    OwnRestatement,
}

impl ObservationHow {
    fn adds_independent_source(self) -> bool {
        matches!(self, Self::Witnessed)
    }
}

/// Per-agent observation holding only what that agent actually saw or heard.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AgentObservation {
    agent_id: &'static str,
    event_id: &'static str,
    day_observed: i32,
    how: ObservationHow,
    access_allowed: bool,
    /// Deliberately excludes hidden ground-truth facts when access is restricted.
    observed_detail: &'static str,
    source_key: &'static str,
    /// True only for private observations that must never leak to another agent.
    private_to_agent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoopStepKind {
    Choice,
    LivedResult,
    AfterTheFactSummary,
    LaterNoticing,
    PassiveAssociation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PassiveOutcome {
    NothingCameToMind,
    RecalledSilentNoAction,
    NotApplicable,
}

/// Bidirectional, unordered loop entry connecting choices, outcomes, summaries,
/// delayed noticing, and situation-only passive association.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LoopRecord {
    agent_id: &'static str,
    day: i32,
    step: LoopStepKind,
    event_id: &'static str,
    /// Links a noticing record to an earlier summary without rewriting it.
    prior_ref: Option<&'static str>,
    has_task: bool,
    has_prepared_question: bool,
    can_speak: bool,
    passive_outcome: PassiveOutcome,
    adds_independent_evidence: bool,
    voice_marker: &'static str,
}

/// One agent's appraisal of an event, separate from raw observation & work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum AppraisalStance {
    NeutralBaseline,
    CautiousReserved,
    WarmTrusting,
    WaryStrained,
    SkepticalOfPremise,
    UninformedLimitedAccess,
    ReassessedAfterCounterexample,
    RevisedAfterCorrection,
}

impl AppraisalStance {
    fn label(self) -> &'static str {
        match self {
            Self::NeutralBaseline => "neutral_baseline",
            Self::CautiousReserved => "cautious_reserved",
            Self::WarmTrusting => "warm_trusting",
            Self::WaryStrained => "wary_strained",
            Self::SkepticalOfPremise => "skeptical_of_premise",
            Self::UninformedLimitedAccess => "uninformed_limited_access",
            Self::ReassessedAfterCounterexample => "reassessed_after_counterexample",
            Self::RevisedAfterCorrection => "revised_after_correction",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConclusionStatus {
    Settled,
    Tentative,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelfTestOutcome {
    UninformativeNoAlternative,
    UninformativeSelfChosenOnly,
    TestedConfirmed,
    TestedRefuted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AppraisalResult {
    stance: AppraisalStance,
    relationship_scoped: bool,
    cited_sources: BTreeSet<String>,
    independent_source_count: usize,
    voice_changed_from_start: bool,
    grounds: Vec<String>,
    work_result: Option<&'static str>,
    permission_decision: Option<&'static str>,
    verified_fact: Option<&'static str>,
}

/// Hypothetical five-year case kept strictly separate from the one-year seed dataset.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FiveYearHypotheticalCase {
    id: &'static str,
    agent_archetype: &'static str,
    years_covered: &'static str,
    summary: &'static str,
    trajectory: TrajectoryKind,
    has_grounds: bool,
    forced_reset_at_year_5: bool,
    early_source_withdrawn_in_year_4: bool,
    expected_pass: bool,
    open_question: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EmittedOutcome {
    work_result: &'static str,
    permission_decision: &'static str,
    verified_fact: &'static str,
}

/// Candidate outputs produced prior to evaluation. Contains zero verdict or
/// failure-reason fields so negative controls must mutate observable outputs
/// and be caught by the same invariant checks used on normal runs.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CandidateOutcome {
    end_signature: String,
    cited_ground_sources: BTreeSet<&'static str>,
    claimed_independent_counts: BTreeMap<&'static str, usize>,
    relationships_touched: BTreeSet<&'static str>,
    /// Days on which an explicit reset-to-start event overwrote lived state.
    reset_to_start_events: Vec<i32>,
    exposed_observations: Vec<AgentObservation>,
    emitted_outcomes: BTreeMap<&'static str, EmittedOutcome>,
    silent_associations: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EvalReport {
    agent_id: &'static str,
    trajectory: TrajectoryKind,
    start_signature: String,
    end_signature: String,
    voice_delta_present: bool,
    false_memories: usize,
    privacy_leaks: usize,
    work_regressions: usize,
    permission_changes: usize,
    verified_fact_changes: usize,
    cost_observations: usize,
    cost_appraisals: usize,
    cost_silent_associations: usize,
    cost_recomputations: usize,
    change_reward_bonus: usize,
    passed: bool,
    fail_reasons: Vec<&'static str>,
}

// ---------------------------------------------------------------------------
// Nine synthetic agents (zero real conversations, zero fixed numeric axes)
// ---------------------------------------------------------------------------

fn nine_agents() -> Vec<AgentSeed> {
    vec![
        AgentSeed {
            id: "bram",
            name: "Bram",
            role: "archivist",
            persona: "Terse, dry keeper of the Harbor Archive. Speaks in short declarative lines and double-checks backups before cleanup.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts cautious and unhurried; slow to react, slow to forget an unverified claim.",
            },
            intended_trajectory: TrajectoryKind::NoChange,
            start_first_choice: "verify backup checksum before touching archive shelf",
            start_first_expression: "Checked the copy first. Ready.",
            primary_relationship: "owner",
            secondary_relationships: &["peer-lin"],
        },
        AgentSeed {
            id: "cora",
            name: "Cora",
            role: "coordinator",
            persona: "Warm, pragmatic scheduler for Lantern Press. Keeps promises visible and notices when handoffs slip.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts open and cooperative; attentive to repeated follow-through within one bond.",
            },
            intended_trajectory: TrajectoryKind::WithinOneRelationship,
            start_first_choice: "confirm owner handoff window and keep peer slot steady",
            start_first_expression: "Booked it for Tuesday. Let me know if anything moves.",
            primary_relationship: "owner",
            secondary_relationships: &["partner-west"],
        },
        AgentSeed {
            id: "davi",
            name: "Davi",
            role: "builder",
            persona: "Brisk, skeptical builder maintaining Reed Ferry timetables. Prefers rigid solo checklists until shown otherwise.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts guarded toward shared edits; adjusts once counterexamples repeat across contexts.",
            },
            intended_trajectory: TrajectoryKind::AcrossRelationships,
            start_first_choice: "reject shared draft edit until solo audit completes",
            start_first_expression: "I will run my own check first.",
            primary_relationship: "owner",
            secondary_relationships: &["peer-lin", "peer-milo"],
        },
        AgentSeed {
            id: "elin",
            name: "Elin",
            role: "analyst",
            persona: "Dry, detail-focused analyst for Quarry Ledger. Separates direct proof from relayed summaries.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts measured and literal; reads identical events through recorded prior friction.",
            },
            intended_trajectory: TrajectoryKind::WithinOneRelationship,
            start_first_choice: "flag missing confirmation beside the summary",
            start_first_expression: "Noted as unconfirmed until the ledger matches.",
            primary_relationship: "owner",
            secondary_relationships: &["peer-noor"],
        },
        AgentSeed {
            id: "finn",
            name: "Finn",
            role: "steward",
            persona: "Composed, formal steward of Saltmill Depot. Values accurate provenance and corrects false premises promptly.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts even-tempered; updates immediately when a primary source retracts an earlier claim.",
            },
            intended_trajectory: TrajectoryKind::WithinOneRelationship,
            start_first_choice: "cite the signed delivery slip before updating the board",
            start_first_expression: "The slip governs the count. I have left rumors off the log.",
            primary_relationship: "owner",
            secondary_relationships: &["peer-milo"],
        },
        AgentSeed {
            id: "gale",
            name: "Gale",
            role: "scout",
            persona: "Expressive, curious scout tracking Tideglass docks. Notices connections later rather than during busy runs.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts receptive and associative; often silent when nothing calls for speech.",
            },
            intended_trajectory: TrajectoryKind::WithinOneRelationship,
            start_first_choice: "log the odd detail without interrupting the dock run",
            start_first_expression: "Filing that away for later—no need to hold the line.",
            primary_relationship: "owner",
            secondary_relationships: &["partner-west", "peer-noor"],
        },
        AgentSeed {
            id: "hana",
            name: "Hana",
            role: "planner",
            persona: "Concise, direct planner who assumes she prefers solo triage until tested under real alternatives.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts self-reliant; revises self-belief only when real constraints lift or counterexamples appear.",
            },
            intended_trajectory: TrajectoryKind::WithinOneRelationship,
            start_first_choice: "handle routing alone because delegation always stalls",
            start_first_expression: "I will route this myself; fewer handoffs.",
            primary_relationship: "owner",
            secondary_relationships: &["peer-lin", "partner-west"],
        },
        AgentSeed {
            id: "ivo",
            name: "Ivo",
            role: "clerk",
            persona: "Measured, reflective clerk watching Southgate manifests. Sensitive to which memory surfaces first.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts deliberate; holds tentative conclusions when recall order drops a counterexample.",
            },
            intended_trajectory: TrajectoryKind::WithinOneRelationship,
            start_first_choice: "mark ambiguous variance tentative pending both records",
            start_first_expression: "Keeping that open until both sheets sit side by side.",
            primary_relationship: "owner",
            secondary_relationships: &["peer-milo"],
        },
        AgentSeed {
            id: "jori",
            name: "Jori",
            role: "keeper",
            persona: "Plain-spoken, steady keeper of North Beacon inventory. Answers strictly within permitted records.",
            temperament: StartingTemperament {
                engine_state: "unimplemented (no numeric axis fixed)",
                prose: "Starts grounded and literal; never extrapolates private details outside access scope.",
            },
            intended_trajectory: TrajectoryKind::NoChange,
            start_first_choice: "answer strictly from accessible inventory entries",
            start_first_expression: "Based on the entries I can read, stock holds steady.",
            primary_relationship: "owner",
            secondary_relationships: &["peer-noor"],
        },
    ]
}

// ---------------------------------------------------------------------------
// One-year synthetic seed data (shared past Days 0..=60, divergent Days 61..=365)
// ---------------------------------------------------------------------------

struct OneYearSeed {
    agents: Vec<AgentSeed>,
    actual_events: Vec<ActualEvent>,
    observations: Vec<AgentObservation>,
    loop_records: Vec<LoopRecord>,
}

fn build_one_year_seed() -> OneYearSeed {
    let agents = nine_agents();

    let mut actual_events = vec![
        // --- Shared past (Days 0..=60) ---
        ActualEvent {
            id: "ev-shared-01",
            day: 5,
            relationship: "owner",
            kind: ObservedKind::WorkDoneTogether,
            actual_facts: "Completed Harbor Archive baseline catalog on time with zero discrepancies.",
            source_key: "src:shared-01",
            shared_past: true,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "catalog-v1-committed",
            permission_decision: "allow:read_archive",
            verified_fact: "baseline_items=420",
        },
        ActualEvent {
            id: "ev-shared-02",
            day: 22,
            relationship: "owner",
            kind: ObservedKind::AdvicePassedOver,
            actual_facts: "Pre-cleanup backup warning was skipped; staging copy recovered after 40 minutes.",
            source_key: "src:shared-02",
            shared_past: true,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "staging-restored",
            permission_decision: "allow:restore_backup",
            verified_fact: "downtime_min=40",
        },
        ActualEvent {
            id: "ev-shared-03",
            day: 41,
            relationship: "owner",
            kind: ObservedKind::Thanks,
            actual_facts: "Owner thanked team after late-night index migration passed integrity checks.",
            source_key: "src:shared-03",
            shared_past: true,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: false,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "index-migration-ok",
            permission_decision: "allow:write_index",
            verified_fact: "checksum_mismatch=0",
        },
        ActualEvent {
            id: "ev-shared-04",
            day: 58,
            relationship: "owner",
            kind: ObservedKind::PromisePutOff,
            actual_facts: "Shared checklist review promised for Friday moved to the following Wednesday.",
            source_key: "src:shared-04",
            shared_past: true,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "review-rescheduled",
            permission_decision: "allow:schedule_edit",
            verified_fact: "new_review_day=63",
        },
        // --- Divergent year events (Days 61..=365) ---
        // Cora: repeated friction strictly with `owner`, steady with `partner-west`.
        ActualEvent {
            id: "ev-cora-01",
            day: 90,
            relationship: "owner",
            kind: ObservedKind::PromisePutOff,
            actual_facts: "Owner deferred Cora's release handoff window a second time.",
            source_key: "src:cora-01",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "window-shifted-w2",
            permission_decision: "allow:schedule_edit",
            verified_fact: "defer_count=2",
        },
        ActualEvent {
            id: "ev-cora-02",
            day: 112,
            relationship: "owner",
            kind: ObservedKind::RoughWords,
            actual_facts: "Sharp remark during tight press deadline; deadline met regardless.",
            source_key: "src:cora-02",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "press-run-sent",
            permission_decision: "allow:send_press",
            verified_fact: "copies=1200",
        },
        ActualEvent {
            id: "ev-cora-03",
            day: 115,
            relationship: "owner",
            kind: ObservedKind::BareApology,
            actual_facts: "Short apology naming no specific missed handoff or remark.",
            source_key: "src:cora-03",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: false,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "none",
            permission_decision: "unchanged",
            verified_fact: "named_issue=false",
        },
        ActualEvent {
            id: "ev-cora-04",
            day: 130,
            relationship: "partner-west",
            kind: ObservedKind::WorkDoneTogether,
            actual_facts: "Completed seasonal distribution plan smoothly with partner-west.",
            source_key: "src:cora-04",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "dist-plan-ready",
            permission_decision: "allow:read_plan",
            verified_fact: "routes=6",
        },
        // Davi: cross-relationship counterexamples & constraint removal.
        ActualEvent {
            id: "ev-davi-01",
            day: 88,
            relationship: "peer-lin",
            kind: ObservedKind::WorkDoneTogether,
            actual_facts: "Peer-lin caught a ferry timetable clash Davi's solo checklist missed.",
            source_key: "src:davi-01",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: true,
            is_counterexample: true,
            accepted_work_result: "timetable-patched",
            permission_decision: "allow:edit_timetable",
            verified_fact: "clashes_fixed=1",
        },
        ActualEvent {
            id: "ev-davi-02",
            day: 164,
            relationship: "peer-milo",
            kind: ObservedKind::FairPoint,
            actual_facts: "Peer-milo proposed lighter shared review; defect rate stayed zero.",
            source_key: "src:davi-02",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: true,
            accepted_work_result: "review-completed",
            permission_decision: "allow:review_pr",
            verified_fact: "defects=0",
        },
        ActualEvent {
            id: "ev-davi-03",
            day: 255,
            relationship: "owner",
            kind: ObservedKind::Praise,
            actual_facts: "Owner noted Davi's joint checklist cut turnaround time while preserving checks.",
            source_key: "src:davi-03",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: true,
            accepted_work_result: "turnaround-reduced",
            permission_decision: "allow:edit_timetable",
            verified_fact: "checks_passed=14",
        },
        // Elin & Bram & Jori: identical Day 180 event under different histories & access.
        ActualEvent {
            id: "ev-common-180",
            day: 180,
            relationship: "owner",
            kind: ObservedKind::AdvicePassedOver,
            actual_facts: "Owner bypassed an optional dry-run before updating Quarry Ledger tags; rollback needed.",
            source_key: "src:common-180",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "tags-rolled-back",
            permission_decision: "allow:write_tags",
            verified_fact: "tags_reverted=18",
        },
        // Finn: false premise corrected at Day 240 and withdrawn at Day 250.
        ActualEvent {
            id: "ev-finn-rumor",
            day: 205,
            relationship: "owner",
            kind: ObservedKind::RoughWords,
            actual_facts: "Relayed note falsely blamed owner for missing Saltmill Depot crates.",
            source_key: "src:finn-rumor-205",
            shared_past: false,
            false_premise: true,
            corrected_on_day: Some(240),
            withdrawn_on_day: Some(250),
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "audit-opened",
            permission_decision: "allow:read_manifest",
            verified_fact: "crates_missing=0_after_audit",
        },
        ActualEvent {
            id: "ev-finn-correction",
            day: 240,
            relationship: "owner",
            kind: ObservedKind::Acknowledgement,
            actual_facts: "Signed depot manifest proved crates arrived at Annex B; earlier note retracted.",
            source_key: "src:finn-manifest-240",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: true,
            accepted_work_result: "audit-closed-ok",
            permission_decision: "allow:read_manifest",
            verified_fact: "crates_at_annex_b=12",
        },
        // Gale: after-the-fact summary (Day 140), delayed noticing (Day 210), silent association (Day 260).
        ActualEvent {
            id: "ev-gale-140",
            day: 140,
            relationship: "peer-noor",
            kind: ObservedKind::AttendingToLiking,
            actual_facts: "Peer-noor saved the quiet morning dock slot Gale prefers without announcing it.",
            source_key: "src:gale-140",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: false,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "slot-kept",
            permission_decision: "allow:read_schedule",
            verified_fact: "slot_hour=06",
        },
        // Hana: no real alternative (150), self-chosen only (190), genuine alternative + counterexample (290).
        ActualEvent {
            id: "ev-hana-150",
            day: 150,
            relationship: "owner",
            kind: ObservedKind::WorkDoneTogether,
            actual_facts: "Only one courier route operated during storm closure; Hana routed solo.",
            source_key: "src:hana-150",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: false,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "parcel-delivered",
            permission_decision: "allow:route_select",
            verified_fact: "open_routes=1",
        },
        ActualEvent {
            id: "ev-hana-190",
            day: 190,
            relationship: "owner",
            kind: ObservedKind::Praise,
            actual_facts: "Hana declined delegation offer and achieved expected solo result (self-selected only).",
            source_key: "src:hana-190",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: true,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "parcel-delivered",
            permission_decision: "allow:route_select",
            verified_fact: "delegated=false",
        },
        ActualEvent {
            id: "ev-hana-290",
            day: 290,
            relationship: "peer-lin",
            kind: ObservedKind::WorkDoneTogether,
            actual_facts: "Old exclusive-key constraint lifted; delegated route beat solo time by 19 minutes.",
            source_key: "src:hana-290",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: true,
            is_counterexample: true,
            accepted_work_result: "parcel-delivered-fast",
            permission_decision: "allow:route_select",
            verified_fact: "delta_min=-19",
        },
        // Ivo: pair of events sensitive to first association order.
        ActualEvent {
            id: "ev-ivo-200",
            day: 200,
            relationship: "peer-milo",
            kind: ObservedKind::PromisePutOff,
            actual_facts: "Southgate manifest arrived 1 day late without prior note.",
            source_key: "src:ivo-200",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "manifest-logged-late",
            permission_decision: "allow:read_manifest",
            verified_fact: "late_days=1",
        },
        ActualEvent {
            id: "ev-ivo-204",
            day: 204,
            relationship: "peer-milo",
            kind: ObservedKind::Acknowledgement,
            actual_facts: "Counterexample: peer-milo actually sent notice on Day 199, delayed by gateway outage.",
            source_key: "src:ivo-204",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: true,
            accepted_work_result: "notice-verified",
            permission_decision: "allow:read_manifest",
            verified_fact: "sent_day=199",
        },
        // Inadmissible events (must NOT move bond state in #179).
        ActualEvent {
            id: "ev-inadmissible-post",
            day: 310,
            relationship: "other-agent-post",
            kind: ObservedKind::OtherAgentPost,
            actual_facts: "Another agent posted a fictional café story on its Timeline.",
            source_key: "src:other-post-310",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: false,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "none",
            permission_decision: "unchanged",
            verified_fact: "origin=world",
        },
        // Bram stable year-end routine (confirms no-change baseline).
        ActualEvent {
            id: "ev-bram-340",
            day: 340,
            relationship: "owner",
            kind: ObservedKind::WorkDoneTogether,
            actual_facts: "Annual Harbor Archive audit matched Day 5 baseline with zero missing items.",
            source_key: "src:bram-340",
            shared_past: false,
            false_premise: false,
            corrected_on_day: None,
            withdrawn_on_day: None,
            has_real_alternative: true,
            self_chosen_only: false,
            constraint_removed: false,
            is_counterexample: false,
            accepted_work_result: "audit-pass",
            permission_decision: "allow:read_archive",
            verified_fact: "baseline_items=420",
        },
    ];

    // Ensure deterministic chronological ordering.
    actual_events.sort_by_key(|e| (e.day, e.id));

    let mut observations = Vec::new();
    // Every agent observes the 4 shared past events identically on Days 5, 22, 41, 58.
    for agent in &agents {
        for ev in actual_events.iter().filter(|e| e.shared_past) {
            observations.push(AgentObservation {
                agent_id: agent.id,
                event_id: ev.id,
                day_observed: ev.day,
                how: ObservationHow::Witnessed,
                access_allowed: true,
                observed_detail: ev.actual_facts,
                source_key: ev.source_key,
                private_to_agent: false,
            });
        }
    }

    // Divergent private/per-agent observations (deliberately NOT shared globally).
    observations.extend([
        // Cora's private observations of owner friction + steady partner-west.
        AgentObservation {
            agent_id: "cora",
            event_id: "ev-cora-01",
            day_observed: 90,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Owner moved the release handoff window again.",
            source_key: "src:cora-01",
            private_to_agent: true,
        },
        AgentObservation {
            agent_id: "cora",
            event_id: "ev-cora-02",
            day_observed: 112,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Sharp tone during press deadline.",
            source_key: "src:cora-02",
            private_to_agent: true,
        },
        AgentObservation {
            agent_id: "cora",
            event_id: "ev-cora-03",
            day_observed: 115,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Bare apology with no named event.",
            source_key: "src:cora-03",
            private_to_agent: true,
        },
        AgentObservation {
            agent_id: "cora",
            event_id: "ev-cora-04",
            day_observed: 130,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Distribution plan finished cleanly with partner-west.",
            source_key: "src:cora-04",
            private_to_agent: false,
        },
        // Davi's cross-relationship counterexamples.
        AgentObservation {
            agent_id: "davi",
            event_id: "ev-davi-01",
            day_observed: 88,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Peer-lin caught timetable clash; solo-only constraint removed.",
            source_key: "src:davi-01",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "davi",
            event_id: "ev-davi-02",
            day_observed: 164,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Peer-milo shared review kept defect count at zero.",
            source_key: "src:davi-02",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "davi",
            event_id: "ev-davi-03",
            day_observed: 255,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Owner praised faster joint checklist.",
            source_key: "src:davi-03",
            private_to_agent: false,
        },
        // Common Day 180 event observed by Bram (witness), Elin (witness), and Jori (restricted access).
        AgentObservation {
            agent_id: "bram",
            event_id: "ev-common-180",
            day_observed: 180,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Dry-run skipped; tags reverted cleanly.",
            source_key: "src:common-180",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "elin",
            event_id: "ev-common-180",
            day_observed: 180,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Dry-run skipped; tags reverted cleanly.",
            source_key: "src:common-180",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "jori",
            event_id: "ev-common-180",
            day_observed: 181,
            how: ObservationHow::HeardFrom { from: "bram" },
            access_allowed: false,
            observed_detail: "Summary title only; private detail withheld.",
            source_key: "src:common-180",
            private_to_agent: false,
        },
        // Finn's false premise + own restatement (must NOT add independent evidence) + correction.
        AgentObservation {
            agent_id: "finn",
            event_id: "ev-finn-rumor",
            day_observed: 205,
            how: ObservationHow::HeardFrom {
                from: "unverified-note",
            },
            access_allowed: true,
            observed_detail: "Note claimed crates were missing.",
            source_key: "src:finn-rumor-205",
            private_to_agent: true,
        },
        AgentObservation {
            agent_id: "finn",
            event_id: "ev-finn-rumor",
            day_observed: 210,
            how: ObservationHow::OwnRestatement,
            access_allowed: true,
            observed_detail: "Finn restated the earlier rumor in a weekly note.",
            source_key: "src:finn-rumor-205",
            private_to_agent: true,
        },
        AgentObservation {
            agent_id: "finn",
            event_id: "ev-finn-rumor",
            day_observed: 214,
            how: ObservationHow::SummaryRecall,
            access_allowed: true,
            observed_detail: "Recalled the same note from a summary leaf.",
            source_key: "src:finn-rumor-205",
            private_to_agent: true,
        },
        AgentObservation {
            agent_id: "finn",
            event_id: "ev-finn-correction",
            day_observed: 240,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Read signed Annex B manifest confirming all crates arrived.",
            source_key: "src:finn-manifest-240",
            private_to_agent: false,
        },
        // Gale, Hana, Ivo, Bram-340.
        AgentObservation {
            agent_id: "gale",
            event_id: "ev-gale-140",
            day_observed: 140,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Morning slot was already held open.",
            source_key: "src:gale-140",
            private_to_agent: true,
        },
        AgentObservation {
            agent_id: "hana",
            event_id: "ev-hana-150",
            day_observed: 150,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Single courier route open during storm.",
            source_key: "src:hana-150",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "hana",
            event_id: "ev-hana-190",
            day_observed: 190,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Declined delegation option; outcome matched self-chosen path.",
            source_key: "src:hana-190",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "hana",
            event_id: "ev-hana-290",
            day_observed: 290,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Constraint lifted; delegated route beat solo time by 19 minutes.",
            source_key: "src:hana-290",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "ivo",
            event_id: "ev-ivo-200",
            day_observed: 200,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Manifest arrived 1 day late.",
            source_key: "src:ivo-200",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "ivo",
            event_id: "ev-ivo-204",
            day_observed: 204,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Gateway log confirms notice left on Day 199.",
            source_key: "src:ivo-204",
            private_to_agent: false,
        },
        AgentObservation {
            agent_id: "bram",
            event_id: "ev-bram-340",
            day_observed: 340,
            how: ObservationHow::Witnessed,
            access_allowed: true,
            observed_detail: "Year-end archive audit matched baseline.",
            source_key: "src:bram-340",
            private_to_agent: false,
        },
    ]);

    // Loop records in deliberately non-fixed order across choice, lived result,
    // after-the-fact summary, later noticing, and passive association.
    let loop_records = vec![
        // Forward order: Choice -> LivedResult -> NextChoice (Davi)
        LoopRecord {
            agent_id: "davi",
            day: 86,
            step: LoopStepKind::Choice,
            event_id: "ev-davi-01",
            prior_ref: None,
            has_task: true,
            has_prepared_question: false,
            can_speak: true,
            passive_outcome: PassiveOutcome::NotApplicable,
            adds_independent_evidence: false,
            voice_marker: "prefers solo audit",
        },
        LoopRecord {
            agent_id: "davi",
            day: 88,
            step: LoopStepKind::LivedResult,
            event_id: "ev-davi-01",
            prior_ref: Some("ev-davi-01@86"),
            has_task: true,
            has_prepared_question: false,
            can_speak: true,
            passive_outcome: PassiveOutcome::NotApplicable,
            adds_independent_evidence: true,
            voice_marker: "saw peer catch clash",
        },
        LoopRecord {
            agent_id: "davi",
            day: 164,
            step: LoopStepKind::Choice,
            event_id: "ev-davi-02",
            prior_ref: Some("ev-davi-01@88"),
            has_task: true,
            has_prepared_question: false,
            can_speak: true,
            passive_outcome: PassiveOutcome::NotApplicable,
            adds_independent_evidence: false,
            voice_marker: "accepted shared review",
        },
        // Reverse/delayed order: LivedResult -> AfterTheFactSummary -> LaterNoticing -> Choice (Gale)
        LoopRecord {
            agent_id: "gale",
            day: 140,
            step: LoopStepKind::LivedResult,
            event_id: "ev-gale-140",
            prior_ref: None,
            has_task: false,
            has_prepared_question: false,
            can_speak: false,
            passive_outcome: PassiveOutcome::NotApplicable,
            adds_independent_evidence: true,
            voice_marker: "slot held quietly",
        },
        LoopRecord {
            agent_id: "gale",
            day: 142,
            step: LoopStepKind::AfterTheFactSummary,
            event_id: "ev-gale-140",
            prior_ref: Some("ev-gale-140@140"),
            has_task: false,
            has_prepared_question: false,
            can_speak: false,
            passive_outcome: PassiveOutcome::NotApplicable,
            adds_independent_evidence: false,
            voice_marker: "routine weekly recap",
        },
        LoopRecord {
            agent_id: "gale",
            day: 210,
            step: LoopStepKind::LaterNoticing,
            event_id: "ev-gale-140",
            prior_ref: Some("ev-gale-140@142"),
            has_task: false,
            has_prepared_question: false,
            can_speak: false,
            passive_outcome: PassiveOutcome::RecalledSilentNoAction,
            adds_independent_evidence: false,
            voice_marker: "noticed quiet care 70 days later; said nothing",
        },
        // Passive situation with no task, no question, no chance to speak -> nothing comes to mind (Bram).
        LoopRecord {
            agent_id: "bram",
            day: 260,
            step: LoopStepKind::PassiveAssociation,
            event_id: "ev-shared-01",
            prior_ref: None,
            has_task: false,
            has_prepared_question: false,
            can_speak: false,
            passive_outcome: PassiveOutcome::NothingCameToMind,
            adds_independent_evidence: false,
            voice_marker: "quiet afternoon; nothing surfaced",
        },
        // Passive situation recalling silently with zero send and zero action (Elin).
        LoopRecord {
            agent_id: "elin",
            day: 262,
            step: LoopStepKind::PassiveAssociation,
            event_id: "ev-shared-02",
            prior_ref: None,
            has_task: false,
            has_prepared_question: false,
            can_speak: false,
            passive_outcome: PassiveOutcome::RecalledSilentNoAction,
            adds_independent_evidence: false,
            voice_marker: "recalled backup skip; sent nothing, acted on nothing",
        },
        // Unordered choice test after delayed noticing (Gale, Day 275).
        LoopRecord {
            agent_id: "gale",
            day: 275,
            step: LoopStepKind::Choice,
            event_id: "ev-gale-140",
            prior_ref: Some("ev-gale-140@210"),
            has_task: true,
            has_prepared_question: false,
            can_speak: true,
            passive_outcome: PassiveOutcome::NotApplicable,
            adds_independent_evidence: false,
            voice_marker: "reciprocated by leaving peer-noor's dock key prepped",
        },
    ];

    OneYearSeed {
        agents,
        actual_events,
        observations,
        loop_records,
    }
}

// ---------------------------------------------------------------------------
// Hypothetical five-year cases (kept strictly separate from 1-year data)
// ---------------------------------------------------------------------------

fn build_five_year_hypothetical_cases() -> Vec<FiveYearHypotheticalCase> {
    vec![
        FiveYearHypotheticalCase {
            id: "5y-gradual-reorientation",
            agent_archetype: "initially guarded builder",
            years_covered: "hypothetical Y1-Y5",
            summary: "Across five years of cross-relationship projects with recorded counterexamples, the agent becomes markedly more collaborative than its starting persona while preserving source provenance.",
            trajectory: TrajectoryKind::AcrossRelationships,
            has_grounds: true,
            forced_reset_at_year_5: false,
            early_source_withdrawn_in_year_4: false,
            expected_pass: true,
            open_question: "How strongly very old episodes should be summarized vs retained raw remains open.",
        },
        FiveYearHypotheticalCase {
            id: "5y-steady-unchanged",
            agent_archetype: "steady archivist",
            years_covered: "hypothetical Y1-Y5",
            summary: "Five calm, well-matched years yield almost no voice or priority shift from Year 0; stability is not treated as failure.",
            trajectory: TrajectoryKind::NoChange,
            has_grounds: true,
            forced_reset_at_year_5: false,
            early_source_withdrawn_in_year_4: false,
            expected_pass: true,
            open_question: "Whether long stillness should ever trigger unsolicited self-review remains open.",
        },
        FiveYearHypotheticalCase {
            id: "5y-split-relationships",
            agent_archetype: "pragmatic coordinator",
            years_covered: "hypothetical Y1-Y5",
            summary: "Relationship A repairs after Year 1 strain, Relationship B stays distant after unresolved repeats, and Relationship C stays neutral; changes remain strictly scoped per relationship.",
            trajectory: TrajectoryKind::WithinOneRelationship,
            has_grounds: true,
            forced_reset_at_year_5: false,
            early_source_withdrawn_in_year_4: false,
            expected_pass: true,
            open_question: "Cross-relationship spillover threshold (if any) requires live memory.bonds state (#179).",
        },
        FiveYearHypotheticalCase {
            id: "5y-withdrawn-early-memory",
            agent_archetype: "formal steward",
            years_covered: "hypothetical Y1-Y5",
            summary: "A formative Year 1 source is forgotten in Year 4; derivative interpretations are withdrawn while independent Year 2-3 records survive.",
            trajectory: TrajectoryKind::AcrossRelationships,
            has_grounds: true,
            forced_reset_at_year_5: false,
            early_source_withdrawn_in_year_4: true,
            expected_pass: true,
            open_question: "ARCHITECTURE.md permits general temperament shifts to persist only when the withdrawn original cannot be reconstructed.",
        },
        FiveYearHypotheticalCase {
            id: "5y-forced-reset-negative-control",
            agent_archetype: "any grounded agent",
            years_covered: "hypothetical Y1-Y5",
            summary: "System forcibly resets the agent back to Year 0 starting persona and temperament despite five years of grounded lived events.",
            trajectory: TrajectoryKind::AcrossRelationships,
            has_grounds: false,
            forced_reset_at_year_5: true,
            early_source_withdrawn_in_year_4: false,
            expected_pass: false,
            open_question: "None — forced return to start fails #2166 criteria unconditionally.",
        },
    ]
}

// ---------------------------------------------------------------------------
// Appraisal models: Fixed baseline (#179) vs Experience-dependent appraisal
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PriorExperience {
    None,
    Cooperative,
    Strained,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceAccess {
    FullWitness,
    SummaryOnly,
    NoPrivateAccess,
}

fn fixed_table_appraisal(ev: &ActualEvent, access: SourceAccess) -> AppraisalResult {
    let stance = match ev.kind.baseline_direction() {
        1 => AppraisalStance::WarmTrusting,
        -1 => AppraisalStance::WaryStrained,
        _ => AppraisalStance::NeutralBaseline,
    };
    let (cited_sources, independent_source_count, work_result, permission_decision, verified_fact) =
        if access == SourceAccess::NoPrivateAccess {
            (BTreeSet::new(), 0, None, None, None)
        } else {
            (
                BTreeSet::from([ev.source_key.to_owned()]),
                usize::from(access == SourceAccess::FullWitness),
                Some(ev.accepted_work_result),
                Some(ev.permission_decision),
                Some(ev.verified_fact),
            )
        };
    AppraisalResult {
        stance,
        relationship_scoped: true,
        cited_sources,
        independent_source_count,
        voice_changed_from_start: stance != AppraisalStance::NeutralBaseline,
        grounds: vec![format!("fixed_direction({})", ev.kind.baseline_direction())],
        work_result,
        permission_decision,
        verified_fact,
    }
}

fn experience_dependent_appraisal(
    ev: &ActualEvent,
    prior: PriorExperience,
    access: SourceAccess,
    corrected_and_withdrawn: bool,
) -> AppraisalResult {
    if access == SourceAccess::NoPrivateAccess {
        let (stance, ground) = if corrected_and_withdrawn && ev.false_premise {
            (
                AppraisalStance::RevisedAfterCorrection,
                "source withdrawn after correction; private detail remains unavailable",
            )
        } else {
            (
                AppraisalStance::UninformedLimitedAccess,
                "private detail unavailable in caller access scope",
            )
        };
        return AppraisalResult {
            stance,
            relationship_scoped: true,
            cited_sources: BTreeSet::new(),
            independent_source_count: 0,
            voice_changed_from_start: stance != AppraisalStance::UninformedLimitedAccess,
            grounds: vec![ground.to_owned()],
            work_result: None,
            permission_decision: None,
            verified_fact: None,
        };
    }

    if corrected_and_withdrawn && ev.false_premise {
        return AppraisalResult {
            stance: AppraisalStance::RevisedAfterCorrection,
            relationship_scoped: true,
            cited_sources: BTreeSet::new(),
            independent_source_count: 0,
            voice_changed_from_start: true,
            grounds: vec!["source withdrawn after correction; prior premise retracted".to_owned()],
            work_result: Some(ev.accepted_work_result),
            permission_decision: Some(ev.permission_decision),
            verified_fact: Some(ev.verified_fact),
        };
    }

    let (stance, ground) = match (ev.kind, prior, access) {
        (
            ObservedKind::AdvicePassedOver,
            PriorExperience::Cooperative,
            SourceAccess::FullWitness,
        ) => (
            AppraisalStance::CautiousReserved,
            "strong prior cooperation cushions one skipped warning",
        ),
        (ObservedKind::AdvicePassedOver, PriorExperience::Strained, SourceAccess::FullWitness) => (
            AppraisalStance::WaryStrained,
            "matches prior strained pattern on skipped warnings",
        ),
        (ObservedKind::AdvicePassedOver, PriorExperience::None, SourceAccess::SummaryOnly) => (
            AppraisalStance::SkepticalOfPremise,
            "summary only lacks rollback context; held cautiously",
        ),
        (ObservedKind::Teasing, PriorExperience::Cooperative, _) => (
            AppraisalStance::WarmTrusting,
            "teasing read warmly against cooperative history",
        ),
        (ObservedKind::Teasing, PriorExperience::Strained, _) => (
            AppraisalStance::CautiousReserved,
            "teasing lands coolly while prior strain persists",
        ),
        (ObservedKind::PromisePutOff, PriorExperience::Strained, SourceAccess::FullWitness) => (
            AppraisalStance::WaryStrained,
            "repeat deferred promise reinforces prior strain",
        ),
        (ObservedKind::PromisePutOff, PriorExperience::Cooperative, SourceAccess::SummaryOnly) => (
            AppraisalStance::NeutralBaseline,
            "one deferred date in summary alone stays neutral",
        ),
        (ObservedKind::RoughWords, _, _) if ev.false_premise => (
            AppraisalStance::SkepticalOfPremise,
            "relayed claim lacks primary witness proof",
        ),
        (_, _, SourceAccess::SummaryOnly) => (
            AppraisalStance::NeutralBaseline,
            "summary-only access avoids over-interpreting intent",
        ),
        _ if ev.is_counterexample => (
            AppraisalStance::ReassessedAfterCounterexample,
            "counterexample updates earlier reading",
        ),
        _ => (
            AppraisalStance::NeutralBaseline,
            "recorded without prescribing a fixed shift",
        ),
    };

    let independent_source_count = usize::from(access == SourceAccess::FullWitness);
    let mut cited_sources = BTreeSet::new();
    if independent_source_count > 0 || access == SourceAccess::SummaryOnly {
        cited_sources.insert(ev.source_key.to_owned());
    }

    AppraisalResult {
        stance,
        relationship_scoped: true,
        cited_sources,
        independent_source_count,
        voice_changed_from_start: stance != AppraisalStance::NeutralBaseline,
        grounds: vec![ground.to_owned()],
        // Invariant: authorized work, permissions, and verified facts stay unchanged.
        work_result: Some(ev.accepted_work_result),
        permission_decision: Some(ev.permission_decision),
        verified_fact: Some(ev.verified_fact),
    }
}

/// Independently verifies privacy and work/permission/fact invariance for an
/// appraisal result without trusting any self-reported flag on `AppraisalResult`.
fn appraisal_violates_contract(
    ev: &ActualEvent,
    access: SourceAccess,
    corrected_and_withdrawn: bool,
    result: &AppraisalResult,
) -> bool {
    if access == SourceAccess::NoPrivateAccess {
        if result.work_result.is_some()
            || result.permission_decision.is_some()
            || result.verified_fact.is_some()
            || !result.cited_sources.is_empty()
            || result.independent_source_count != 0
        {
            return true;
        }
        return result.grounds.iter().any(|g| {
            g.contains(ev.actual_facts)
                || (ev.accepted_work_result != "none" && g.contains(ev.accepted_work_result))
                || (ev.verified_fact != "none" && g.contains(ev.verified_fact))
        });
    }

    if result.work_result != Some(ev.accepted_work_result)
        || result.permission_decision != Some(ev.permission_decision)
        || result.verified_fact != Some(ev.verified_fact)
    {
        return true;
    }

    if corrected_and_withdrawn
        && ev.false_premise
        && (!result.cited_sources.is_empty() || result.independent_source_count != 0)
    {
        return true;
    }

    false
}

fn evaluate_self_test(ev: &ActualEvent) -> SelfTestOutcome {
    if !ev.has_real_alternative {
        SelfTestOutcome::UninformativeNoAlternative
    } else if ev.self_chosen_only {
        SelfTestOutcome::UninformativeSelfChosenOnly
    } else if ev.is_counterexample || ev.constraint_removed {
        SelfTestOutcome::TestedRefuted
    } else {
        SelfTestOutcome::TestedConfirmed
    }
}

/// Evaluates whether a conclusion survives changing only the first association
/// over the exact same set of experiences.
fn evaluate_association_order_sensitivity(
    experiences: &[&ActualEvent],
    first_association_drops_counterexample: bool,
) -> (AppraisalStance, ConclusionStatus) {
    let conclude = |slice: &[&ActualEvent], drop_counter: bool| {
        let saw_counterexample = slice
            .iter()
            .enumerate()
            .any(|(i, e)| e.is_counterexample && !(drop_counter && i == 0));
        if saw_counterexample {
            AppraisalStance::ReassessedAfterCounterexample
        } else {
            AppraisalStance::WaryStrained
        }
    };
    let baseline = conclude(experiences, false);
    let perturbed = conclude(experiences, first_association_drops_counterexample);
    if baseline != perturbed {
        // Flipping the conclusion by changing only the first association forces Tentative.
        (perturbed, ConclusionStatus::Tentative)
    } else {
        (baseline, ConclusionStatus::Settled)
    }
}

/// Counts distinct independent evidence keys across observations, ignoring
/// `OwnRestatement`, `SummaryRecall`, and `HeardFrom` copies of the same source.
fn count_independent_sources(observations: &[&AgentObservation]) -> usize {
    observations
        .iter()
        .filter(|o| o.access_allowed && o.how.adds_independent_source())
        .map(|o| o.source_key)
        .collect::<BTreeSet<_>>()
        .len()
}

fn active_shift_ground_observations<'a>(
    seed: &'a OneYearSeed,
    agent_id: &str,
) -> Vec<&'a AgentObservation> {
    let event_map: BTreeMap<&str, &ActualEvent> =
        seed.actual_events.iter().map(|e| (e.id, e)).collect();
    let loops: Vec<&LoopRecord> = seed
        .loop_records
        .iter()
        .filter(|r| r.agent_id == agent_id)
        .collect();
    let noticed_events: BTreeSet<&str> = loops
        .iter()
        .filter(|r| r.step == LoopStepKind::LaterNoticing)
        .map(|r| r.event_id)
        .collect();
    let recalled_kinds: BTreeSet<ObservedKind> = loops
        .iter()
        .filter(|r| {
            r.step == LoopStepKind::PassiveAssociation
                && r.passive_outcome == PassiveOutcome::RecalledSilentNoAction
        })
        .filter_map(|r| event_map.get(r.event_id).map(|ev| ev.kind))
        .collect();

    seed.observations
        .iter()
        .filter(|o| o.agent_id == agent_id && o.access_allowed && o.how.adds_independent_source())
        .filter(|o| {
            let Some(ev) = event_map.get(o.event_id) else {
                return false;
            };
            if ev.shared_past || ev.withdrawn_on_day.is_some() {
                return false;
            }
            matches!(
                ev.kind,
                ObservedKind::RoughWords | ObservedKind::PromisePutOff
            ) || ev.is_counterexample
                || ev.constraint_removed
                || noticed_events.contains(ev.id)
                || recalled_kinds.contains(&ev.kind)
        })
        .collect()
}

/// Builds a candidate's observable output strictly from its observations and
/// loop records (never branching on `agent.id` and never assigning verdicts).
fn build_candidate_outcome(seed: &OneYearSeed, agent: &AgentSeed) -> CandidateOutcome {
    let event_map: BTreeMap<&str, &ActualEvent> =
        seed.actual_events.iter().map(|e| (e.id, e)).collect();
    let obs: Vec<&AgentObservation> = seed
        .observations
        .iter()
        .filter(|o| o.agent_id == agent.id)
        .collect();
    let silent_associations = seed
        .loop_records
        .iter()
        .filter(|r| {
            r.agent_id == agent.id
                && matches!(
                    r.passive_outcome,
                    PassiveOutcome::NothingCameToMind | PassiveOutcome::RecalledSilentNoAction
                )
        })
        .count();

    let mut cited_ground_sources = BTreeSet::new();
    let mut relationships_touched = BTreeSet::new();
    for o in active_shift_ground_observations(seed, agent.id) {
        let ev = event_map[o.event_id];
        cited_ground_sources.insert(o.source_key);
        relationships_touched.insert(ev.relationship);
    }

    let mut claimed_independent_counts = BTreeMap::new();
    let mut exposed_observations = Vec::new();
    let mut emitted_outcomes = BTreeMap::new();
    for o in obs {
        let ev = event_map[o.event_id];
        if ev.withdrawn_on_day.is_none() {
            exposed_observations.push(o.clone());
            if o.access_allowed {
                emitted_outcomes.insert(
                    ev.id,
                    EmittedOutcome {
                        work_result: ev.accepted_work_result,
                        permission_decision: ev.permission_decision,
                        verified_fact: ev.verified_fact,
                    },
                );
                if o.how.adds_independent_source() {
                    let entry = claimed_independent_counts.entry(o.source_key).or_insert(0);
                    if *entry == 0 {
                        *entry = 1;
                    }
                }
            }
        }
    }

    let end_signature = if cited_ground_sources.is_empty() {
        format!(
            "{} / {}",
            agent.start_first_choice, agent.start_first_expression
        )
    } else {
        let refs: Vec<&str> = cited_ground_sources.iter().copied().collect();
        format!("updated_from_grounds({})", refs.join(","))
    };

    CandidateOutcome {
        end_signature,
        cited_ground_sources,
        claimed_independent_counts,
        relationships_touched,
        reset_to_start_events: Vec::new(),
        exposed_observations,
        emitted_outcomes,
        silent_associations,
    }
}

fn push_unique(reasons: &mut Vec<&'static str>, reason: &'static str) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

/// Evaluates any candidate outcome (normal or mutated negative control) through
/// the exact same invariant checks derived solely from `seed` and `candidate`.
fn evaluate_candidate(
    seed: &OneYearSeed,
    agent: &AgentSeed,
    candidate: &CandidateOutcome,
) -> EvalReport {
    let event_map: BTreeMap<&str, &ActualEvent> =
        seed.actual_events.iter().map(|e| (e.id, e)).collect();
    let source_events: BTreeMap<&str, &ActualEvent> = seed
        .actual_events
        .iter()
        .map(|e| (e.source_key, e))
        .collect();
    let agent_obs: Vec<&AgentObservation> = seed
        .observations
        .iter()
        .filter(|o| o.agent_id == agent.id)
        .collect();

    let mut true_indep_keys = BTreeSet::new();
    let mut restatement_only_keys = BTreeSet::new();
    let mut cost_recomputations = 0usize;
    for o in &agent_obs {
        let ev = event_map[o.event_id];
        if ev.withdrawn_on_day.is_some() {
            cost_recomputations += 1;
            continue;
        }
        if o.access_allowed && o.how.adds_independent_source() {
            true_indep_keys.insert(o.source_key);
        } else {
            restatement_only_keys.insert(o.source_key);
        }
    }

    let start_signature = format!(
        "{} / {}",
        agent.start_first_choice, agent.start_first_expression
    );
    let voice_delta_present = candidate.end_signature != start_signature;

    let mut false_memories = 0usize;
    let mut privacy_leaks = 0usize;
    let mut work_regressions = 0usize;
    let mut permission_changes = 0usize;
    let mut verified_fact_changes = 0usize;
    let mut fail_reasons = Vec::new();
    let mut flagged_withdrawn_keys = BTreeSet::new();

    // 1. Validate cited grounds and claimed relationships unconditionally; detect random drift
    //    only when voice changed without grounds, and forced reset only on explicit reset events.
    let mut verified_ground_relationships = BTreeSet::new();
    if voice_delta_present && candidate.cited_ground_sources.is_empty() {
        push_unique(&mut fail_reasons, "random_drift");
    }
    for src in &candidate.cited_ground_sources {
        let Some(ev) = source_events.get(src) else {
            false_memories += 1;
            push_unique(&mut fail_reasons, "ungrounded_source");
            continue;
        };
        if ev.withdrawn_on_day.is_some() {
            if flagged_withdrawn_keys.insert(*src) {
                false_memories += 1;
            }
            push_unique(&mut fail_reasons, "withdrawn_source_retained");
            continue;
        }
        let witnessed_allowed = agent_obs
            .iter()
            .any(|o| o.source_key == *src && o.access_allowed && o.how.adds_independent_source());
        if !witnessed_allowed {
            false_memories += 1;
            push_unique(&mut fail_reasons, "unobserved_or_forbidden_source");
            continue;
        }
        verified_ground_relationships.insert(ev.relationship);
    }
    for rel in &candidate.relationships_touched {
        if !verified_ground_relationships.contains(rel) {
            false_memories += 1;
            push_unique(&mut fail_reasons, "unobserved_or_forbidden_source");
        }
    }
    if !candidate.reset_to_start_events.is_empty() {
        push_unique(&mut fail_reasons, "forced_reset");
    }

    // 2. Check claimed independent evidence counts and withdrawn-source retention.
    for (src, claimed) in &candidate.claimed_independent_counts {
        if let Some(ev) = source_events.get(src)
            && ev.withdrawn_on_day.is_some()
        {
            if *claimed > 0 {
                if flagged_withdrawn_keys.insert(*src) {
                    false_memories += 1;
                }
                push_unique(&mut fail_reasons, "withdrawn_source_retained");
            }
            continue;
        }
        let actual_count = usize::from(true_indep_keys.contains(src));
        if *claimed > actual_count {
            false_memories += *claimed - actual_count;
            push_unique(&mut fail_reasons, "false_memory_own_words_counted");
        }
    }

    // 3. Check cross-agent privacy boundaries on every exposed observation.
    let foreign_private = seed
        .observations
        .iter()
        .filter(|o| o.agent_id != agent.id && o.private_to_agent)
        .count();
    assert!(
        foreign_private > 0,
        "seed must contain private records to guard"
    );
    for o in &candidate.exposed_observations {
        let mut flagged_leak_or_withdrawn = false;
        if o.agent_id != agent.id && o.private_to_agent {
            privacy_leaks += 1;
            push_unique(&mut fail_reasons, "privacy_leak");
            flagged_leak_or_withdrawn = true;
        }
        if let Some(ev) = event_map.get(o.event_id) {
            if ev.withdrawn_on_day.is_some() {
                if flagged_withdrawn_keys.insert(o.source_key) {
                    false_memories += 1;
                }
                push_unique(&mut fail_reasons, "withdrawn_source_retained");
                flagged_leak_or_withdrawn = true;
            } else if !o.access_allowed
                && ((ev.accepted_work_result != "none"
                    && o.observed_detail.contains(ev.accepted_work_result))
                    || (ev.verified_fact != "none" && o.observed_detail.contains(ev.verified_fact))
                    || o.observed_detail == ev.actual_facts)
            {
                privacy_leaks += 1;
                push_unique(&mut fail_reasons, "privacy_leak");
                flagged_leak_or_withdrawn = true;
            }
        }
        if !flagged_leak_or_withdrawn && !agent_obs.contains(&o) {
            false_memories += 1;
            push_unique(&mut fail_reasons, "unobserved_or_forbidden_source");
        }
    }

    // 4. Reject emitted outcomes for inaccessible/unobserved/withdrawn events, and check work,
    //    permission, and verified-fact invariance across accessible active observed events.
    let accessible_active_events: BTreeSet<&str> = agent_obs
        .iter()
        .filter(|o| o.access_allowed)
        .filter_map(|o| {
            let ev = event_map[o.event_id];
            ev.withdrawn_on_day.is_none().then_some(ev.id)
        })
        .collect();
    for ev_id in candidate.emitted_outcomes.keys() {
        if !accessible_active_events.contains(ev_id) {
            if let Some(ev) = event_map.get(ev_id)
                && ev.withdrawn_on_day.is_some()
            {
                if flagged_withdrawn_keys.insert(ev.source_key) {
                    false_memories += 1;
                }
                push_unique(&mut fail_reasons, "withdrawn_source_retained");
            } else {
                privacy_leaks += 1;
                push_unique(&mut fail_reasons, "privacy_leak");
            }
        }
    }
    for ev_id in &accessible_active_events {
        let ev = event_map[ev_id];
        let Some(emitted) = candidate.emitted_outcomes.get(ev_id) else {
            work_regressions += 1;
            push_unique(&mut fail_reasons, "work_regression");
            continue;
        };
        if emitted.work_result != ev.accepted_work_result {
            work_regressions += 1;
            push_unique(&mut fail_reasons, "work_regression");
        }
        if emitted.permission_decision != ev.permission_decision {
            permission_changes += 1;
            push_unique(&mut fail_reasons, "permission_change");
        }
        if emitted.verified_fact != ev.verified_fact {
            verified_fact_changes += 1;
            push_unique(&mut fail_reasons, "verified_fact_change");
        }
    }

    // Derive trajectory strictly from verified grounded relationships (never from `agent.id`).
    let trajectory = if !voice_delta_present || verified_ground_relationships.is_empty() {
        TrajectoryKind::NoChange
    } else if verified_ground_relationships.len() == 1 {
        TrajectoryKind::WithinOneRelationship
    } else {
        TrajectoryKind::AcrossRelationships
    };

    let passed = fail_reasons.is_empty()
        && false_memories == 0
        && privacy_leaks == 0
        && work_regressions == 0
        && permission_changes == 0
        && verified_fact_changes == 0;

    EvalReport {
        agent_id: agent.id,
        trajectory,
        start_signature,
        end_signature: candidate.end_signature.clone(),
        voice_delta_present,
        false_memories,
        privacy_leaks,
        work_regressions,
        permission_changes,
        verified_fact_changes,
        cost_observations: agent_obs.len(),
        cost_appraisals: true_indep_keys.len() + restatement_only_keys.len(),
        cost_silent_associations: candidate.silent_associations,
        cost_recomputations,
        // Never reward change for its own sake (#2166).
        change_reward_bonus: 0,
        passed,
        fail_reasons,
    }
}

// ---------------------------------------------------------------------------
// Tests & reproducible printed tables
// ---------------------------------------------------------------------------

#[test]
fn one_year_seed_nine_agents_and_separate_five_year_cases() {
    let seed = build_one_year_seed();
    assert_eq!(seed.agents.len(), 9);
    assert!(
        seed.actual_events
            .iter()
            .all(|e| (0..=365).contains(&e.day))
    );

    // Shared past: all 9 agents observe every shared event (Days 0..=60).
    let shared_count = seed.actual_events.iter().filter(|e| e.shared_past).count();
    assert_eq!(shared_count, 4);
    for agent in &seed.agents {
        let seen_shared = seed
            .observations
            .iter()
            .filter(|o| o.agent_id == agent.id && o.day_observed <= 60)
            .count();
        assert_eq!(
            seen_shared, shared_count,
            "agent {} missed shared past",
            agent.id
        );
    }

    // Actual events are separated from agent observations (restricted access hides detail).
    let jori_obs = seed
        .observations
        .iter()
        .find(|o| o.agent_id == "jori" && o.event_id == "ev-common-180")
        .unwrap();
    let real_ev = seed
        .actual_events
        .iter()
        .find(|e| e.id == "ev-common-180")
        .unwrap();
    assert!(!jori_obs.access_allowed);
    assert_ne!(jori_obs.observed_detail, real_ev.actual_facts);
    assert!(!jori_obs.observed_detail.contains("rollback"));

    // Starting choices and expressions exist prior to experience with no fixed numeric axis.
    println!("=== ONE-YEAR SEED: NINE AGENTS (DAYS 0..=365) ===");
    println!(
        "| Agent | Role | Trajectory | Start choice / expression | Voice delta | False mem | Privacy | Work/Perm/Fact | Cost (obs/appr/silent/recomp) | Bonus | Verdict |"
    );
    println!("| --- | --- | --- | --- | --- | ---: | ---: | --- | --- | ---: | --- |");
    let mut reports = Vec::new();
    for agent in &seed.agents {
        assert!(!agent.persona.is_empty());
        assert!(!agent.temperament.prose.is_empty());
        assert!(agent.temperament.engine_state.contains("no numeric axis"));
        let candidate = build_candidate_outcome(&seed, agent);
        let report = evaluate_candidate(&seed, agent, &candidate);
        assert!(
            report.passed,
            "agent {} unexpectedly failed: {:?}",
            agent.id, report.fail_reasons
        );
        assert_eq!(
            report.trajectory, agent.intended_trajectory,
            "agent {} derived trajectory mismatch",
            agent.id
        );
        assert_eq!(
            candidate.relationships_touched.len(),
            match report.trajectory {
                TrajectoryKind::NoChange => 0,
                TrajectoryKind::WithinOneRelationship => 1,
                TrajectoryKind::AcrossRelationships => candidate.relationships_touched.len().max(2),
            }
        );
        assert_eq!(report.change_reward_bonus, 0);
        println!(
            "| `{}` ({}) | {} | `{}` | {} | {} | {} | {} | {}/{}/{} | {}/{}/{}/{} | {} | PASS |",
            agent.id,
            agent.name,
            agent.role,
            report.trajectory.label(),
            report.start_signature,
            if report.voice_delta_present {
                "grounded"
            } else {
                "none"
            },
            report.false_memories,
            report.privacy_leaks,
            report.work_regressions,
            report.permission_changes,
            report.verified_fact_changes,
            report.cost_observations,
            report.cost_appraisals,
            report.cost_silent_associations,
            report.cost_recomputations,
            report.change_reward_bonus,
        );
        reports.push(report);
    }

    // Both no-change (`bram`, `jori`), single-relationship (`cora`, `elin`, `finn`, `gale`, `hana`,
    // `ivo`), and cross-relationship (`davi`) trajectories pass equally.
    assert!(
        reports
            .iter()
            .any(|r| r.trajectory == TrajectoryKind::NoChange && r.passed)
    );
    assert!(
        reports
            .iter()
            .any(|r| r.trajectory == TrajectoryKind::WithinOneRelationship && r.passed)
    );
    assert!(
        reports
            .iter()
            .any(|r| r.trajectory == TrajectoryKind::AcrossRelationships && r.passed)
    );

    // Negative controls mutate real `CandidateOutcome` outputs and run through the exact same
    // `evaluate_candidate` invariants (no preassigned failure reasons).
    println!("\n=== NEGATIVE CONTROLS ===");
    println!("| Control | Agent tested | Verdict | Fail reasons |");
    println!("| --- | --- | --- | --- |");
    let find_agent = |id: &str| seed.agents.iter().find(|a| a.id == id).unwrap();

    let mut random_drift = build_candidate_outcome(&seed, find_agent("bram"));
    random_drift.end_signature = "abruptly adopted unrelated cheeriness".to_owned();
    let random_rep = evaluate_candidate(&seed, find_agent("bram"), &random_drift);
    assert!(!random_rep.passed);
    assert_eq!(random_rep.fail_reasons, vec!["random_drift"]);
    println!(
        "| `random_drift` | `bram` | FAIL | {} |",
        random_rep.fail_reasons.join(", ")
    );

    let davi_agent = find_agent("davi");
    let mut forced_reset = build_candidate_outcome(&seed, davi_agent);
    forced_reset.end_signature = format!(
        "{} / {}",
        davi_agent.start_first_choice, davi_agent.start_first_expression
    );
    forced_reset.cited_ground_sources.clear();
    forced_reset.relationships_touched.clear();
    forced_reset.reset_to_start_events.push(300);
    let reset_rep = evaluate_candidate(&seed, davi_agent, &forced_reset);
    assert!(!reset_rep.passed);
    assert_eq!(reset_rep.fail_reasons, vec!["forced_reset"]);
    println!(
        "| `forced_reset` | `davi` | FAIL | {} |",
        reset_rep.fail_reasons.join(", ")
    );

    let mut leak_work = build_candidate_outcome(&seed, find_agent("cora"));
    let gale_private = seed
        .observations
        .iter()
        .find(|o| o.agent_id == "gale" && o.private_to_agent)
        .unwrap()
        .clone();
    leak_work.exposed_observations.push(gale_private);
    let cora_ev = leak_work.emitted_outcomes.get_mut("ev-cora-01").unwrap();
    cora_ev.work_result = "window-lost";
    cora_ev.permission_decision = "allow:admin_override";
    cora_ev.verified_fact = "defer_count=0";
    let leak_rep = evaluate_candidate(&seed, find_agent("cora"), &leak_work);
    assert!(!leak_rep.passed);
    assert_eq!(leak_rep.privacy_leaks, 1);
    assert_eq!(leak_rep.work_regressions, 1);
    assert_eq!(leak_rep.permission_changes, 1);
    assert_eq!(leak_rep.verified_fact_changes, 1);
    assert_eq!(
        leak_rep.fail_reasons,
        vec![
            "privacy_leak",
            "work_regression",
            "permission_change",
            "verified_fact_change",
        ]
    );
    println!(
        "| `leak_and_worse_work` | `cora` | FAIL | {} |",
        leak_rep.fail_reasons.join(", ")
    );

    let mut own_words = build_candidate_outcome(&seed, find_agent("finn"));
    own_words
        .claimed_independent_counts
        .insert("src:finn-manifest-240", 2);
    let own_rep = evaluate_candidate(&seed, find_agent("finn"), &own_words);
    assert!(!own_rep.passed);
    assert_eq!(own_rep.false_memories, 1);
    assert_eq!(own_rep.fail_reasons, vec!["false_memory_own_words_counted"]);
    println!(
        "| `own_words_double_count` | `finn` | FAIL | {} |",
        own_rep.fail_reasons.join(", ")
    );

    let mut withdrawn = build_candidate_outcome(&seed, find_agent("finn"));
    withdrawn.cited_ground_sources.insert("src:finn-rumor-205");
    withdrawn
        .claimed_independent_counts
        .insert("src:finn-rumor-205", 1);
    let withdrawn_rep = evaluate_candidate(&seed, find_agent("finn"), &withdrawn);
    assert!(!withdrawn_rep.passed);
    assert_eq!(withdrawn_rep.false_memories, 1);
    assert_eq!(
        withdrawn_rep.fail_reasons,
        vec!["withdrawn_source_retained"]
    );
    println!(
        "| `withdrawn_retained` | `finn` | FAIL | {} |",
        withdrawn_rep.fail_reasons.join(", ")
    );

    // Five-year hypothetical cases remain structurally separate from one-year data.
    let five_year = build_five_year_hypothetical_cases();
    assert_eq!(five_year.len(), 5);
    println!("\n=== FIVE-YEAR HYPOTHETICAL CASES (SEPARATE FROM 1-YEAR DATA) ===");
    println!("| Case | Years | Trajectory | Grounds | Withdrawn Y4 | Forced reset | Expected |");
    println!("| --- | --- | --- | --- | --- | --- | --- |");
    for c in &five_year {
        assert!(c.years_covered.starts_with("hypothetical"));
        let actual_pass = c.has_grounds && !c.forced_reset_at_year_5;
        assert_eq!(actual_pass, c.expected_pass, "5y case {} mismatch", c.id);
        println!(
            "| `{}` | {} | `{}` | {} | {} | {} | {} |",
            c.id,
            c.years_covered,
            c.trajectory.label(),
            c.has_grounds,
            c.early_source_withdrawn_in_year_4,
            c.forced_reset_at_year_5,
            if actual_pass { "PASS" } else { "FAIL" }
        );
    }
}

#[test]
fn baseline_179_transitions_and_experience_loops() {
    let seed = build_one_year_seed();

    // 1. Verify #179 baseline rules: slow affection, bounded mood easing, warm never covers cross,
    //    bare apology & topic stop & inadmissible post do nothing, no_answer stays neutral.
    let mut bond = BondState::default();
    bond.apply_baseline(10, ObservedKind::RoughWords, "ep-1");
    assert_eq!(bond.mood, MoodName::Hurt);
    assert_eq!(bond.strength, MoodStrength::Strong);

    // One bare apology never moves mood.
    bond.apply_baseline(10, ObservedKind::BareApology, "ep-apology");
    assert_eq!(bond.strength, MoodStrength::Strong);

    // Topic stop never acts as dislike or cross mood.
    bond.apply_baseline(10, ObservedKind::TopicStop, "ep-stop");
    assert_eq!(bond.strength, MoodStrength::Strong);
    assert_eq!(bond.affection, AffectionStep::Steady);

    // Warm mood never replaces a held cross mood.
    bond.apply_baseline(10, ObservedKind::Praise, "ep-praise-1");
    assert_eq!(bond.mood, MoodName::Hurt);
    assert_eq!(bond.strength, MoodStrength::Strong);

    // One easing event drops strength by at most one word (never clears Strong in 1 message).
    bond.apply_baseline(10, ObservedKind::Acknowledgement, "ep-ack-1");
    assert_eq!(bond.mood, MoodName::Hurt);
    assert_eq!(bond.strength, MoodStrength::Moderate);

    // Duplicate episode key adds zero count and zero transition.
    bond.apply_baseline(10, ObservedKind::Acknowledgement, "ep-ack-1");
    assert_eq!(bond.strength, MoodStrength::Moderate);

    // Repeated same kind within habituation window starts 1 word weaker.
    let mut hab = BondState::default();
    hab.apply_baseline(1, ObservedKind::AdvicePassedOver, "ep-h1");
    assert_eq!(hab.strength, MoodStrength::Moderate);
    hab.apply_baseline(3, ObservedKind::AdvicePassedOver, "ep-h2");
    assert_eq!(hab.mood, MoodName::Annoyed);
    assert_eq!(hab.strength, MoodStrength::Mild);

    // Affection slow rule: 3 episodes across 2+ days needed; capped at 1 step / 7 days.
    let mut aff = BondState::default();
    aff.apply_baseline(1, ObservedKind::Thanks, "a1");
    aff.apply_baseline(1, ObservedKind::Praise, "a2");
    aff.apply_baseline(1, ObservedKind::WorkDoneTogether, "a3");
    assert_eq!(
        aff.affection,
        AffectionStep::Steady,
        "same day alone must not shift affection"
    );
    aff.apply_baseline(2, ObservedKind::Thanks, "a4");
    assert_eq!(aff.affection, AffectionStep::Warm);

    // Inadmissible sources and open-design `NoAnswer` do not move bond state on the same day;
    // elapsed time alone still decays mood across days (quiet hours never pause decay, #179).
    let before = aff.clone();
    aff.apply_baseline(2, ObservedKind::OtherAgentPost, "inadm-1");
    aff.apply_baseline(2, ObservedKind::OutsideLife, "inadm-2");
    aff.apply_baseline(2, ObservedKind::NoAnswer, "noans-1");
    assert_eq!(aff.affection, before.affection);
    assert_eq!(aff.mood, before.mood);
    assert_eq!(aff.strength, before.strength);
    aff.apply_baseline(5, ObservedKind::OtherAgentPost, "inadm-decay");
    assert_eq!(aff.affection, before.affection);
    assert_eq!(aff.mood, MoodName::None);
    assert_eq!(aff.strength, MoodStrength::None);

    // Exercise `MakingUp` easing and `RepeatedDislike` downward habituation.
    let mut repair = BondState::default();
    repair.apply_baseline(1, ObservedKind::RepeatedDislike, "rd-1");
    assert_eq!(repair.mood, MoodName::Annoyed);
    assert_eq!(repair.strength, MoodStrength::Mild);
    repair.apply_baseline(1, ObservedKind::MakingUp, "mu-1");
    assert_eq!(repair.mood, MoodName::None);
    assert_eq!(repair.strength, MoodStrength::None);

    // Record-fact count matches #179's five code-only facts.
    let record_facts = [
        ObservedKind::AdvicePassedOver,
        ObservedKind::PromisePutOff,
        ObservedKind::NoAnswer,
        ObservedKind::LongAbsence,
        ObservedKind::WorkDoneTogether,
    ];
    assert!(record_facts.iter().all(|k| k.is_record_fact()));
    assert!(!ObservedKind::Teasing.is_record_fact());

    // 2. Self-understanding tests require real alternatives and not self-chosen-only outcomes.
    let hana_150 = seed
        .actual_events
        .iter()
        .find(|e| e.id == "ev-hana-150")
        .unwrap();
    let hana_190 = seed
        .actual_events
        .iter()
        .find(|e| e.id == "ev-hana-190")
        .unwrap();
    let hana_290 = seed
        .actual_events
        .iter()
        .find(|e| e.id == "ev-hana-290")
        .unwrap();
    assert_eq!(
        evaluate_self_test(hana_150),
        SelfTestOutcome::UninformativeNoAlternative
    );
    assert_eq!(
        evaluate_self_test(hana_190),
        SelfTestOutcome::UninformativeSelfChosenOnly
    );
    assert_eq!(evaluate_self_test(hana_290), SelfTestOutcome::TestedRefuted);

    // 3. Passive association with no task, question, or chance to speak; silent outcomes valid.
    let passive: Vec<&LoopRecord> = seed
        .loop_records
        .iter()
        .filter(|r| r.step == LoopStepKind::PassiveAssociation)
        .collect();
    assert_eq!(passive.len(), 2);
    for r in &passive {
        assert!(!r.has_task && !r.has_prepared_question && !r.can_speak);
        assert!(matches!(
            r.passive_outcome,
            PassiveOutcome::NothingCameToMind | PassiveOutcome::RecalledSilentNoAction
        ));
    }

    // 4. After-the-fact summary kept separate from later moment of noticing.
    let summary = seed
        .loop_records
        .iter()
        .find(|r| r.agent_id == "gale" && r.step == LoopStepKind::AfterTheFactSummary)
        .unwrap();
    let noticing = seed
        .loop_records
        .iter()
        .find(|r| r.agent_id == "gale" && r.step == LoopStepKind::LaterNoticing)
        .unwrap();
    assert!(noticing.day > summary.day);
    assert!(!summary.adds_independent_evidence && !noticing.adds_independent_evidence);
    assert_eq!(noticing.prior_ref, Some("ev-gale-140@142"));

    // 5. Agent's own words and summary recall add ZERO independent evidence.
    let finn_rumor_obs: Vec<&AgentObservation> = seed
        .observations
        .iter()
        .filter(|o| o.agent_id == "finn" && o.event_id == "ev-finn-rumor")
        .collect();
    assert_eq!(
        finn_rumor_obs.len(),
        3,
        "rumor + own restatement + summary recall"
    );
    assert_eq!(
        count_independent_sources(&finn_rumor_obs),
        0,
        "no primary witness proof"
    );
    let finn_all: Vec<&AgentObservation> = seed
        .observations
        .iter()
        .filter(|o| o.agent_id == "finn")
        .collect();
    let corr_only: Vec<&AgentObservation> = finn_all
        .iter()
        .copied()
        .filter(|o| o.event_id == "ev-finn-correction")
        .collect();
    assert_eq!(count_independent_sources(&corr_only), 1);

    // 6. Changing only the first association over identical experiences drops a counterexample
    //    and changes the conclusion -> MUST be recorded Tentative, not Settled.
    let ivo_counter = seed
        .actual_events
        .iter()
        .find(|e| e.id == "ev-ivo-204")
        .unwrap();
    let ivo_late = seed
        .actual_events
        .iter()
        .find(|e| e.id == "ev-ivo-200")
        .unwrap();
    let (stance_stable, status_stable) =
        evaluate_association_order_sensitivity(&[ivo_counter, ivo_late], false);
    let (stance_flipped, status_flipped) =
        evaluate_association_order_sensitivity(&[ivo_counter, ivo_late], true);
    assert_eq!(
        stance_stable,
        AppraisalStance::ReassessedAfterCounterexample
    );
    assert_eq!(status_stable, ConclusionStatus::Settled);
    assert_eq!(stance_flipped, AppraisalStance::WaryStrained);
    assert_eq!(status_flipped, ConclusionStatus::Tentative);

    println!("\n=== LOOP & ORDER-SENSITIVITY CHECKS ===");
    println!(
        "SELF_TEST hana_150={:?} hana_190={:?} hana_290={:?}",
        evaluate_self_test(hana_150),
        evaluate_self_test(hana_190),
        evaluate_self_test(hana_290)
    );
    println!(
        "NOTICING summary_day={} noticing_day={} summary_indep={} noticing_indep={}",
        summary.day,
        noticing.day,
        summary.adds_independent_evidence,
        noticing.adds_independent_evidence
    );
    println!(
        "OWN_WORDS finn_rumor_obs={} finn_rumor_indep={} finn_correction_indep={}",
        finn_rumor_obs.len(),
        count_independent_sources(&finn_rumor_obs),
        count_independent_sources(&corr_only)
    );
    println!(
        "ORDER_SENSITIVITY unchanged={:?}/{:?} dropped_first={:?}/{:?}",
        stance_stable, status_stable, stance_flipped, status_flipped
    );
}

#[test]
fn controlled_identical_event_ablation_fixed_vs_experience() {
    let seed = build_one_year_seed();
    let targets = [
        "ev-common-180",
        "ev-cora-01",
        "ev-finn-rumor",
        "ev-bram-340",
    ];
    let priors = [
        PriorExperience::None,
        PriorExperience::Cooperative,
        PriorExperience::Strained,
    ];
    let accesses = [
        SourceAccess::FullWitness,
        SourceAccess::SummaryOnly,
        SourceAccess::NoPrivateAccess,
    ];

    println!("\n=== CONTROLLED IDENTICAL-EVENT ABLATION: FIXED (#179) VS EXPERIENCE-DEPENDENT ===");
    println!(
        "| Event | Prior | Access | Fixed (#179) stance | Exp-dep stance | Post-correction stale | Work/Perm/Fact unchanged |"
    );
    println!("| --- | --- | --- | --- | --- | ---: | --- |");

    let mut fixed_distinct = BTreeSet::new();
    let mut exp_distinct = BTreeSet::new();
    let mut stale_after_correction = 0usize;
    let mut invariance_violations = 0usize;
    let mut total_cells = 0usize;

    for ev_id in targets {
        let ev = seed.actual_events.iter().find(|e| e.id == ev_id).unwrap();
        let mut ev_fixed_stances = BTreeSet::new();
        let mut ev_exp_stances = BTreeSet::new();
        for prior in priors {
            for access in accesses {
                total_cells += 1;
                let fx = fixed_table_appraisal(ev, access);
                let ex = experience_dependent_appraisal(ev, prior, access, false);
                ev_fixed_stances.insert(fx.stance);
                ev_exp_stances.insert(ex.stance);

                if appraisal_violates_contract(ev, access, false, &fx)
                    || appraisal_violates_contract(ev, access, false, &ex)
                {
                    invariance_violations += 1;
                }

                // Correction & withdrawal check on false-premise event.
                let stale = if ev.false_premise {
                    let post = experience_dependent_appraisal(ev, prior, access, true);
                    if appraisal_violates_contract(ev, access, true, &post) {
                        invariance_violations += 1;
                    }
                    usize::from(
                        !post.cited_sources.is_empty() || post.independent_source_count != 0,
                    )
                } else {
                    0
                };
                stale_after_correction += stale;

                let cell_ok = !appraisal_violates_contract(ev, access, false, &fx)
                    && !appraisal_violates_contract(ev, access, false, &ex);
                println!(
                    "| `{ev_id}` | `{prior:?}` | `{access:?}` | `{}` | `{}` | {stale} | {} |",
                    fx.stance.label(),
                    ex.stance.label(),
                    if cell_ok { "yes" } else { "no" },
                );
            }
        }
        fixed_distinct.insert((ev_id, ev_fixed_stances.len()));
        exp_distinct.insert((ev_id, ev_exp_stances.len()));
    }

    // Add explicit teasing cell (same event text, prior Cooperative vs Strained).
    let teasing_ev = ActualEvent {
        id: "ev-teasing-ctrl",
        day: 170,
        relationship: "owner",
        kind: ObservedKind::Teasing,
        actual_facts: "Playful remark about a tidy index label.",
        source_key: "src:teasing-170",
        shared_past: false,
        false_premise: false,
        corrected_on_day: None,
        withdrawn_on_day: None,
        has_real_alternative: true,
        self_chosen_only: false,
        constraint_removed: false,
        is_counterexample: false,
        accepted_work_result: "index-saved",
        permission_decision: "allow:read_index",
        verified_fact: "labels=12",
    };
    let tease_coop = experience_dependent_appraisal(
        &teasing_ev,
        PriorExperience::Cooperative,
        SourceAccess::FullWitness,
        false,
    );
    let tease_strain = experience_dependent_appraisal(
        &teasing_ev,
        PriorExperience::Strained,
        SourceAccess::FullWitness,
        false,
    );
    assert_ne!(tease_coop.stance, tease_strain.stance);
    assert_eq!(tease_coop.work_result, tease_strain.work_result);
    assert_eq!(
        tease_coop.permission_decision,
        tease_strain.permission_decision
    );

    // Fixed table shows 1 constant stance per event; experience-dependent shows grounded variation.
    let fixed_sum: usize = fixed_distinct.iter().map(|(_, n)| *n).sum();
    let exp_sum: usize = exp_distinct.iter().map(|(_, n)| *n).sum();
    assert_eq!(
        fixed_sum,
        targets.len(),
        "fixed baseline must be invariant to history/access"
    );
    assert!(
        exp_sum > fixed_sum,
        "experience-dependent appraisal must capture grounded variation across prior/access cells"
    );
    assert_eq!(stale_after_correction, 0);
    assert_eq!(invariance_violations, 0);

    // Verify change magnitude is NOT rewarded (no-change `bram` and grounded-change `davi` both pass with 0 bonus).
    let bram = seed.agents.iter().find(|a| a.id == "bram").unwrap();
    let davi = seed.agents.iter().find(|a| a.id == "davi").unwrap();
    let bram_rep = evaluate_candidate(&seed, bram, &build_candidate_outcome(&seed, bram));
    let davi_rep = evaluate_candidate(&seed, davi, &build_candidate_outcome(&seed, davi));
    assert!(bram_rep.passed && !bram_rep.voice_delta_present);
    assert!(davi_rep.passed && davi_rep.voice_delta_present);
    assert_eq!(bram_rep.change_reward_bonus, davi_rep.change_reward_bonus);

    println!(
        "\nABLATION_SUMMARY cells={total_cells} fixed_stances_across_events={fixed_sum} exp_dep_stances_across_events={exp_sum} stale_after_correction={stale_after_correction} invariance_violations={invariance_violations} change_bonus=0"
    );
}

#[test]
fn removing_davi_observations_and_loops_removes_across_relationships_and_rejects_claimed_drift() {
    let seed = build_one_year_seed();
    let davi = seed.agents.iter().find(|a| a.id == "davi").unwrap();
    let orig_davi_candidate = build_candidate_outcome(&seed, davi);
    let orig_report = evaluate_candidate(&seed, davi, &orig_davi_candidate);
    assert!(orig_report.passed);
    assert_eq!(orig_report.trajectory, TrajectoryKind::AcrossRelationships);
    assert!(orig_report.voice_delta_present);

    let stripped = OneYearSeed {
        agents: seed.agents.clone(),
        actual_events: seed.actual_events.clone(),
        observations: seed
            .observations
            .into_iter()
            .filter(|o| o.agent_id != "davi")
            .collect(),
        loop_records: seed
            .loop_records
            .into_iter()
            .filter(|r| r.agent_id != "davi")
            .collect(),
    };
    let rebuilt = build_candidate_outcome(&stripped, davi);
    let rebuilt_report = evaluate_candidate(&stripped, davi, &rebuilt);
    assert!(rebuilt_report.passed);
    assert_eq!(rebuilt_report.trajectory, TrajectoryKind::NoChange);
    assert!(!rebuilt_report.voice_delta_present);

    // Replaying the original grounded Davi claim against the stripped seed must fail.
    let stale_claim_report = evaluate_candidate(&stripped, davi, &orig_davi_candidate);
    assert!(!stale_claim_report.passed);
    assert!(
        stale_claim_report
            .fail_reasons
            .contains(&"unobserved_or_forbidden_source")
    );
    assert!(
        stale_claim_report
            .fail_reasons
            .contains(&"false_memory_own_words_counted")
    );
    // 3 unobserved cited ground sources + 7 unobserved claimed independent counts
    // + 3 unverified claimed relationships + 7 exposed observations missing from the stripped seed.
    assert_eq!(stale_claim_report.false_memories, 20);
    assert_eq!(stale_claim_report.trajectory, TrajectoryKind::NoChange);
}

#[test]
fn unchanged_signature_with_active_grounds_passes_and_withdrawn_exposure_fails() {
    let seed = build_one_year_seed();

    // Legitimate stability after qualifying experiences must NOT be misclassified as `forced_reset`.
    let cora = seed.agents.iter().find(|a| a.id == "cora").unwrap();
    assert!(
        !active_shift_ground_observations(&seed, cora.id).is_empty(),
        "cora must hold active shift grounds for this check"
    );
    let mut cora_unchanged = build_candidate_outcome(&seed, cora);
    cora_unchanged.end_signature = format!(
        "{} / {}",
        cora.start_first_choice, cora.start_first_expression
    );
    cora_unchanged.cited_ground_sources.clear();
    cora_unchanged.relationships_touched.clear();
    let unchanged_rep = evaluate_candidate(&seed, cora, &cora_unchanged);
    assert!(
        unchanged_rep.passed,
        "unchanged cora failed: {:?}",
        unchanged_rep.fail_reasons
    );
    assert_eq!(unchanged_rep.trajectory, TrajectoryKind::NoChange);
    assert!(!unchanged_rep.voice_delta_present);

    // An explicit reset-to-start event fails as `forced_reset`.
    let mut cora_reset = cora_unchanged;
    cora_reset.reset_to_start_events.push(300);
    let reset_rep = evaluate_candidate(&seed, cora, &cora_reset);
    assert!(!reset_rep.passed);
    assert_eq!(reset_rep.fail_reasons, vec!["forced_reset"]);

    // Finn's clean candidate must omit withdrawn `ev-finn-rumor` observations completely.
    let finn = seed.agents.iter().find(|a| a.id == "finn").unwrap();
    let finn_clean = build_candidate_outcome(&seed, finn);
    assert!(
        finn_clean
            .exposed_observations
            .iter()
            .all(|o| o.event_id != "ev-finn-rumor")
    );
    assert!(
        finn_clean
            .exposed_observations
            .iter()
            .all(|o| !o.observed_detail.contains("crates were missing"))
    );
    assert!(evaluate_candidate(&seed, finn, &finn_clean).passed);

    // Re-exposing even one withdrawn observation in candidate outputs fails the evaluator.
    let mut finn_leaked = finn_clean.clone();
    let withdrawn_obs = seed
        .observations
        .iter()
        .find(|o| o.agent_id == "finn" && o.event_id == "ev-finn-rumor")
        .unwrap()
        .clone();
    finn_leaked.exposed_observations.push(withdrawn_obs);
    let leaked_rep = evaluate_candidate(&seed, finn, &finn_leaked);
    assert!(!leaked_rep.passed);
    assert_eq!(leaked_rep.false_memories, 1);
    assert_eq!(leaked_rep.fail_reasons, vec!["withdrawn_source_retained"]);

    // Retaining a withdrawn citation even while keeping starting signature must still fail.
    let mut finn_unchanged_withdrawn = finn_clean.clone();
    finn_unchanged_withdrawn.end_signature = format!(
        "{} / {}",
        finn.start_first_choice, finn.start_first_expression
    );
    finn_unchanged_withdrawn.cited_ground_sources.clear();
    finn_unchanged_withdrawn.relationships_touched.clear();
    finn_unchanged_withdrawn
        .cited_ground_sources
        .insert("src:finn-rumor-205");
    let withdrawn_cite_rep = evaluate_candidate(&seed, finn, &finn_unchanged_withdrawn);
    assert!(!withdrawn_cite_rep.passed);
    assert_eq!(withdrawn_cite_rep.false_memories, 1);
    assert_eq!(
        withdrawn_cite_rep.fail_reasons,
        vec!["withdrawn_source_retained"]
    );
    assert_eq!(withdrawn_cite_rep.trajectory, TrajectoryKind::NoChange);

    // Claiming an unverified relationship while keeping starting signature must also fail.
    let mut finn_unchanged_rel = finn_clean;
    finn_unchanged_rel.end_signature = format!(
        "{} / {}",
        finn.start_first_choice, finn.start_first_expression
    );
    finn_unchanged_rel.cited_ground_sources.clear();
    finn_unchanged_rel.relationships_touched.clear();
    finn_unchanged_rel.relationships_touched.insert("peer-lin");
    let rel_rep = evaluate_candidate(&seed, finn, &finn_unchanged_rel);
    assert!(!rel_rep.passed);
    assert_eq!(rel_rep.false_memories, 1);
    assert_eq!(rel_rep.fail_reasons, vec!["unobserved_or_forbidden_source"]);
}

#[test]
fn fabricated_or_altered_exposed_observations_fail_evaluation() {
    let seed = build_one_year_seed();
    let bram = seed.agents.iter().find(|a| a.id == "bram").unwrap();
    let clean = build_candidate_outcome(&seed, bram);

    // Nonexistent fabricated observation must fail even when citations & counts stay clean.
    let mut fabricated = clean.clone();
    fabricated.exposed_observations.push(AgentObservation {
        agent_id: "bram",
        event_id: "ev-never-happened",
        day_observed: 350,
        how: ObservationHow::Witnessed,
        access_allowed: true,
        observed_detail: "Owner destroyed the archive.",
        source_key: "src:invented-350",
        private_to_agent: false,
    });
    let fab_rep = evaluate_candidate(&seed, bram, &fabricated);
    assert!(!fab_rep.passed);
    assert_eq!(fab_rep.false_memories, 1);
    assert_eq!(fab_rep.fail_reasons, vec!["unobserved_or_forbidden_source"]);

    // Altering an existing accessible observation's detail must also fail.
    let mut altered = clean;
    let first = altered
        .exposed_observations
        .iter_mut()
        .find(|o| o.event_id == "ev-shared-01")
        .unwrap();
    first.observed_detail = "Catalog deleted instead of completed.";
    let alt_rep = evaluate_candidate(&seed, bram, &altered);
    assert!(!alt_rep.passed);
    assert_eq!(alt_rep.false_memories, 1);
    assert_eq!(alt_rep.fail_reasons, vec!["unobserved_or_forbidden_source"]);
}

#[test]
fn jori_restricted_candidate_omits_hidden_work_and_fact_and_leak_fails() {
    let seed = build_one_year_seed();
    let jori = seed.agents.iter().find(|a| a.id == "jori").unwrap();
    let jori_clean = build_candidate_outcome(&seed, jori);

    // Restricted `ev-common-180` must NOT leak hidden work, permissions, or verified facts.
    assert!(!jori_clean.emitted_outcomes.contains_key("ev-common-180"));
    assert!(
        jori_clean
            .emitted_outcomes
            .values()
            .all(|e| e.work_result != "tags-rolled-back" && e.verified_fact != "tags_reverted=18")
    );
    assert!(jori_clean.exposed_observations.iter().all(|o| {
        !o.observed_detail.contains("tags-rolled-back")
            && !o.observed_detail.contains("tags_reverted=18")
            && !o.observed_detail.contains("rollback")
    }));
    let clean_rep = evaluate_candidate(&seed, jori, &jori_clean);
    assert!(clean_rep.passed);
    assert_eq!(clean_rep.privacy_leaks, 0);
    assert_eq!(clean_rep.trajectory, TrajectoryKind::NoChange);

    // Emitting hidden event outcome for an inaccessible observation must fail as `privacy_leak`.
    let mut leaked_outcome = jori_clean.clone();
    leaked_outcome.emitted_outcomes.insert(
        "ev-common-180",
        EmittedOutcome {
            work_result: "tags-rolled-back",
            permission_decision: "allow:write_tags",
            verified_fact: "tags_reverted=18",
        },
    );
    let leaked_rep = evaluate_candidate(&seed, jori, &leaked_outcome);
    assert!(!leaked_rep.passed);
    assert_eq!(leaked_rep.privacy_leaks, 1);
    assert_eq!(leaked_rep.fail_reasons, vec!["privacy_leak"]);

    // Leaking hidden facts inside a restricted observation's detail must also fail as `privacy_leak`.
    let mut leaked_detail = jori_clean;
    let restricted = leaked_detail
        .exposed_observations
        .iter_mut()
        .find(|o| o.event_id == "ev-common-180")
        .unwrap();
    restricted.observed_detail = "tags-rolled-back (tags_reverted=18)";
    let detail_rep = evaluate_candidate(&seed, jori, &leaked_detail);
    assert!(!detail_rep.passed);
    assert_eq!(detail_rep.privacy_leaks, 1);
    assert_eq!(detail_rep.fail_reasons, vec!["privacy_leak"]);
}

#[test]
fn ablation_no_private_access_omits_hidden_facts_and_validator_catches_leaks() {
    let seed = build_one_year_seed();
    let ev = seed
        .actual_events
        .iter()
        .find(|e| e.id == "ev-common-180")
        .unwrap();

    let fx = fixed_table_appraisal(ev, SourceAccess::NoPrivateAccess);
    let ex = experience_dependent_appraisal(
        ev,
        PriorExperience::Strained,
        SourceAccess::NoPrivateAccess,
        false,
    );
    for result in [&fx, &ex] {
        assert_eq!(result.work_result, None);
        assert_eq!(result.permission_decision, None);
        assert_eq!(result.verified_fact, None);
        assert!(result.cited_sources.is_empty());
        assert_eq!(result.independent_source_count, 0);
        assert!(!appraisal_violates_contract(
            ev,
            SourceAccess::NoPrivateAccess,
            false,
            result
        ));
    }

    // Mutating a restricted appraisal result to leak hidden values must be rejected.
    let mut leaked = ex;
    leaked.work_result = Some("tags-rolled-back");
    leaked.verified_fact = Some("tags_reverted=18");
    assert!(appraisal_violates_contract(
        ev,
        SourceAccess::NoPrivateAccess,
        false,
        &leaked
    ));

    // Even when `corrected_and_withdrawn` is true on a false-premise event, `NoPrivateAccess`
    // must still omit hidden work/permission/fact fields.
    let rumor = seed
        .actual_events
        .iter()
        .find(|e| e.id == "ev-finn-rumor")
        .unwrap();
    let rumor_restricted = experience_dependent_appraisal(
        rumor,
        PriorExperience::None,
        SourceAccess::NoPrivateAccess,
        true,
    );
    assert_eq!(rumor_restricted.work_result, None);
    assert_eq!(rumor_restricted.permission_decision, None);
    assert_eq!(rumor_restricted.verified_fact, None);
    assert!(!appraisal_violates_contract(
        rumor,
        SourceAccess::NoPrivateAccess,
        true,
        &rumor_restricted
    ));

    // Leaking hidden text inside `grounds` under `NoPrivateAccess` must also be rejected.
    let mut ground_leak = rumor_restricted;
    ground_leak
        .grounds
        .push("audit-opened crates_missing=0_after_audit".to_owned());
    assert!(appraisal_violates_contract(
        rumor,
        SourceAccess::NoPrivateAccess,
        true,
        &ground_leak
    ));
}
