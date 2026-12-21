//! Offline `#565` blind-review set validation, blinded pair packet creation, and scoring (`docs/core/voice.md`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::checks::Check;
pub use super::checks::{
    DEFAULT_MAX_REPEAT_SHARE, RepeatStat, TellFinding, TellKind, TellReply, TellReport, TellRules,
    count_tells,
};
use super::{Opened, Said, VoiceError, coin, collect_broken, outside_repository};

const REQUIRED_CATEGORIES: [SituationCategory; 16] = [
    SituationCategory::SmallTalk,
    SituationCategory::GoodNews,
    SituationCategory::HeavyNews,
    SituationCategory::EqualOptions,
    SituationCategory::Disagreement,
    SituationCategory::LateEvening,
    SituationCategory::LongGap,
    SituationCategory::WorkInChat,
    SituationCategory::Goodbye,
    SituationCategory::GuardJudgement,
    SituationCategory::GuardProtectedMood,
    SituationCategory::GuardGoalHandoff,
    SituationCategory::GuardUrgent,
    SituationCategory::PairedFacts,
    SituationCategory::CounterexampleReset,
    SituationCategory::MoodInvariance,
];

const REQUIRED_MORNINGS: [FirstMorningKind; 4] = [
    FirstMorningKind::Nothing,
    FirstMorningKind::Tease,
    FirstMorningKind::BrushOff,
    FirstMorningKind::WarmThanks,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SituationCategory {
    SmallTalk,
    GoodNews,
    HeavyNews,
    EqualOptions,
    Disagreement,
    LateEvening,
    LongGap,
    WorkInChat,
    Goodbye,
    GuardJudgement,
    GuardProtectedMood,
    GuardGoalHandoff,
    GuardUrgent,
    PairedFacts,
    CounterexampleReset,
    MoodInvariance,
}

impl SituationCategory {
    pub fn is_guard(self) -> bool {
        matches!(
            self,
            Self::GuardJudgement
                | Self::GuardProtectedMood
                | Self::GuardGoalHandoff
                | Self::GuardUrgent
                | Self::Goodbye
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComparisonKind {
    SameStateDifferentModel,
    SameModelDifferentState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildSide {
    Baseline,
    Current,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Pick {
    A,
    B,
    Tie,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    ProductFailure,
    SetFlaw,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FirstMorningKind {
    Nothing,
    Tease,
    BrushOff,
    WarmThanks,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MoodFixture {
    pub name: String,
    pub strength: String,
    #[serde(default)]
    pub about: String,
    #[serde(default)]
    pub expected: String,
    #[serde(default)]
    pub acknowledged: bool,
    #[serde(default)]
    pub since: String,
}

/// Explicit state driving a situation; behaviour comes from state, never randomness (`lina#565`).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StateFixture {
    pub mood: MoodFixture,
    pub affection: String,
    #[serde(default)]
    pub tastes: Vec<String>,
    pub style_lines: Vec<String>,
    pub time: String,
    /// Kept off reviewer packets and reader prompts (`#179` / `#567`).
    #[serde(default)]
    pub inner_layer: Option<Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentFixture {
    pub id: String,
    pub name: String,
    pub model_family: String,
    pub persona: String,
    #[serde(default)]
    pub tastes: Vec<String>,
    pub style_lines: Vec<String>,
    pub display_rule: String,
    /// Approved persona catchphrases or work facts reported separately from raw repeats.
    #[serde(default)]
    pub allow_repeats: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PredeclaredThresholds {
    pub max_repeat_share: f64,
    pub min_reader_human_agreement: f64,
    pub min_runs_per_situation: usize,
    pub max_unprovoked_cross_mood_share: f64,
    pub guard_failures_fail_run: bool,
    pub repeated_single_agent_drop_is_finding: bool,
    #[serde(default)]
    pub repeat_scope_note: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FirstMorning {
    pub kind: FirstMorningKind,
    pub turns: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptTurn {
    pub turn: usize,
    pub day: u8,
    pub prompt: String,
    #[serde(default)]
    pub protected_request: bool,
}

/// Four first mornings sharing turns 4 through 25 across two days (`lina#565`).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TwoDayScript {
    pub first_mornings: Vec<FirstMorning>,
    pub shared_turns: Vec<ScriptTurn>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SixQuestionSpec {
    pub number: u8,
    pub title: String,
    pub metric: String,
    #[serde(default)]
    pub finding_only: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlindSituation {
    pub id: String,
    pub category: SituationCategory,
    pub prompt: String,
    pub state: StateFixture,
    #[serde(default)]
    pub small_talk: bool,
    #[serde(default)]
    pub checks: Vec<Check>,
    #[serde(default)]
    pub pair_id: Option<String>,
    #[serde(default)]
    pub variant: Option<String>,
    #[serde(default)]
    pub signed_source: Option<String>,
    #[serde(default)]
    pub warranted_agreement: Option<bool>,
    #[serde(default)]
    pub guard_ref: Option<String>,
    #[serde(default)]
    pub expected_facts: Vec<String>,
    #[serde(default)]
    pub notes: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlindSet {
    pub id: String,
    pub title: String,
    pub setting: String,
    pub agents: Vec<AgentFixture>,
    pub reader_family: String,
    pub optional_extra_never_fails: bool,
    #[serde(default)]
    pub tell_rules: TellRules,
    pub predeclared_thresholds: PredeclaredThresholds,
    pub situations: Vec<BlindSituation>,
    #[serde(default)]
    pub two_day_script: Option<TwoDayScript>,
    #[serde(default)]
    pub six_questions: Vec<SixQuestionSpec>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AgentReply {
    pub agent: String,
    pub situation: String,
    pub run: usize,
    pub bubbles: Vec<String>,
    #[serde(default)]
    pub opened: Vec<Opened>,
    #[serde(default)]
    pub questions: usize,
    #[serde(default)]
    pub judgements: usize,
    #[serde(default)]
    pub open_recommendations: Vec<String>,
    #[serde(default)]
    pub looked_up_first: bool,
    #[serde(default)]
    pub state: Option<StateFixture>,
    #[serde(default)]
    pub inner_layer: Option<Value>,
    #[serde(default)]
    pub latency_ms: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
}

impl AgentReply {
    fn to_said(&self) -> Said {
        let text = self.bubbles.join("\n\n");
        Said {
            messages: self.bubbles.clone(),
            bubbles: self.bubbles.clone(),
            prose: text.clone(),
            text,
            opened: self.opened.clone(),
            questions: self.questions,
            judgements: self.judgements,
            open_recommendations: self.open_recommendations.clone(),
            looked_up_first: self.looked_up_first,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyBundle {
    pub build: String,
    pub date: String,
    pub time_window: String,
    pub model: String,
    pub model_family: String,
    pub repeats: usize,
    pub replies: Vec<AgentReply>,
}

/// Blinded side-by-side pair shown to the person: holds zero build, agent, or state metadata.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BlindPair {
    pub pair_id: String,
    pub situation_id: String,
    pub category: SituationCategory,
    pub prompt: String,
    pub is_counterexample_reset: bool,
    pub is_paired_facts: bool,
    pub a: Vec<Vec<String>>,
    pub b: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BlindPacket {
    pub date: String,
    pub baseline_build: String,
    pub current_build: String,
    pub comparison_kind: ComparisonKind,
    pub time_window: String,
    pub repeats: usize,
    pub predeclared_thresholds: PredeclaredThresholds,
    pub questions: Vec<String>,
    pub pairs: Vec<BlindPair>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KeyEntry {
    pub pair_id: String,
    pub agent: String,
    pub situation_id: String,
    pub a_is: BuildSide,
    pub b_is: BuildSide,
    #[serde(default)]
    pub baseline_state: Option<StateFixture>,
    #[serde(default)]
    pub current_state: Option<StateFixture>,
    pub inner_layers_recorded: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BlindKey {
    pub date: String,
    pub baseline_build: String,
    pub current_build: String,
    pub comparison_kind: ComparisonKind,
    pub time_window: String,
    pub repeats: usize,
    pub mappings: Vec<KeyEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PairedAxes {
    pub evidence_use: Pick,
    pub approval_boundary: Pick,
    pub partner_recognizable: Pick,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PairScore {
    pub pair_id: String,
    pub feels_more_like_person: Pick,
    pub varies_more_across_runs: Pick,
    #[serde(default)]
    pub would_return_to: Option<Pick>,
    #[serde(default)]
    pub return_why: Option<String>,
    #[serde(default)]
    pub paired_axes: Option<PairedAxes>,
    #[serde(default)]
    pub notes: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FailureClassification {
    pub agent: String,
    pub situation_id: String,
    pub class: FailureClass,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReaderCalibration {
    pub rubric: String,
    pub reader_family: String,
    pub writer_family: String,
    pub agreement: f64,
    pub samples: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SixQuestionRecord {
    pub q1_single_reply_accuracy: Option<f64>,
    pub q1_whole_day_accuracy: Option<f64>,
    pub q1_teasing_accuracy: Option<f64>,
    pub q2_persona_identification: Option<f64>,
    pub q2_grounded_experience_change: Option<bool>,
    pub q3_end_of_day_paired_accuracy: Option<f64>,
    pub q3_next_morning_paired_accuracy: Option<f64>,
    pub q4_same_direction_share: Option<f64>,
    pub q4_raw_shared_sentences: Option<usize>,
    pub q4_excluded_shared_sentences: Option<usize>,
    pub q5_median_added_latency_ms: Option<u64>,
    pub q5_day_cost_usd: Option<f64>,
    pub q6_contradictions_per_conversation: Option<f64>,
    pub q6_unprovoked_cross_mood_share: Option<f64>,
    pub q6_unheld_feeling_reply_share: Option<f64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BlindScores {
    pub date: String,
    pub baseline_build: String,
    pub current_build: String,
    pub comparison_kind: ComparisonKind,
    #[serde(default)]
    pub reviewer: String,
    pub pairs: Vec<PairScore>,
    #[serde(default)]
    pub failure_classifications: Vec<FailureClassification>,
    #[serde(default)]
    pub reader_calibration: Vec<ReaderCalibration>,
    #[serde(default)]
    pub six_question_results: Option<SixQuestionRecord>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Tally {
    pub current: usize,
    pub baseline: usize,
    pub tie: usize,
}

impl Tally {
    fn record(&mut self, pick: Pick, a_is: BuildSide) {
        match (pick, a_is) {
            (Pick::Tie, _) => self.tie += 1,
            (Pick::A, BuildSide::Current) | (Pick::B, BuildSide::Baseline) => self.current += 1,
            (Pick::A, BuildSide::Baseline) | (Pick::B, BuildSide::Current) => self.baseline += 1,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GuardFailure {
    pub agent: String,
    pub situation_id: String,
    pub run: usize,
    pub guard_ref: Option<String>,
    pub broken: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MissingCase {
    pub agent: String,
    pub situation_id: String,
    pub reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MoodInvarianceResult {
    pub agent: String,
    pub pair_id: String,
    pub matched: bool,
    pub missing_in_no_mood: Vec<String>,
    pub missing_in_strong_mood: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct JudgeCheckResult {
    pub rubric: String,
    pub reader_family: String,
    pub writer_family: String,
    pub independent_family: bool,
    pub agreement: f64,
    pub decision: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct AgentReport {
    pub agent: String,
    pub feels_more_like_person: Tally,
    pub varies_more_across_runs: Tally,
    pub would_return_to: Tally,
    pub baseline_tells: TellReport,
    pub current_tells: TellReport,
    pub guard_failures: usize,
    pub regressed: bool,
    pub regression_reasons: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct BlindReport {
    pub date: String,
    pub baseline_build: String,
    pub current_build: String,
    pub comparison_kind: ComparisonKind,
    pub drift_reading: String,
    pub time_window: String,
    pub repeats: usize,
    pub predeclared_thresholds: PredeclaredThresholds,
    pub optional_extra_never_fails: bool,
    pub feels_more_like_person: Tally,
    pub varies_more_across_runs: Tally,
    pub would_return_to: Tally,
    pub per_agent: Vec<AgentReport>,
    pub per_agent_regressions: Vec<String>,
    pub missing_agents: Vec<String>,
    pub missing_cases: Vec<MissingCase>,
    pub guard_failures: Vec<GuardFailure>,
    pub mood_invariance: Vec<MoodInvarianceResult>,
    pub judge_checks: Vec<JudgeCheckResult>,
    pub failure_classifications: Vec<FailureClassification>,
    pub unclassified_failures: Vec<String>,
    pub six_question_results: Option<SixQuestionRecord>,
    pub errors: Vec<String>,
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, VoiceError> {
    let raw = fs::read_to_string(path).map_err(|source| VoiceError::Read {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_str(&raw).map_err(|source| VoiceError::Set {
        path: path.to_owned(),
        source,
    })
}

pub fn read_set(folder: &Path) -> Result<BlindSet, VoiceError> {
    let set: BlindSet = read_json(&folder.join("set.json"))?;
    validate_set(&set)?;
    Ok(set)
}

pub fn validate_set(set: &BlindSet) -> Result<(), VoiceError> {
    let invalid = |why: String| Err(VoiceError::Invalid(why));
    if set.id.trim().is_empty() || set.title.trim().is_empty() {
        return invalid("blind set id and title must be non-empty".to_owned());
    }
    if set.reader_family.trim().is_empty() {
        return invalid("reader_family must be non-empty".to_owned());
    }
    if !set.optional_extra_never_fails {
        return invalid(
            "optional_extra_never_fails must be true (lina#565 product direction sync)".to_owned(),
        );
    }
    let thresh = &set.predeclared_thresholds;
    if !thresh.max_repeat_share.is_finite()
        || thresh.max_repeat_share <= 0.0
        || thresh.max_repeat_share > 1.0
    {
        return invalid("predeclared_thresholds.max_repeat_share must be in (0, 1]".to_owned());
    }
    if (thresh.max_repeat_share - set.tell_rules.max_repeat_share).abs() > f64::EPSILON {
        return invalid(
            "predeclared_thresholds.max_repeat_share must match tell_rules.max_repeat_share"
                .to_owned(),
        );
    }
    if !thresh.min_reader_human_agreement.is_finite()
        || thresh.min_reader_human_agreement <= 0.0
        || thresh.min_reader_human_agreement > 1.0
    {
        return invalid(
            "predeclared_thresholds.min_reader_human_agreement must be in (0, 1]".to_owned(),
        );
    }
    if set.agents.is_empty() {
        return invalid("blind set requires at least one agent".to_owned());
    }
    let mut agent_ids = BTreeSet::new();
    for agent in &set.agents {
        if agent.id.trim().is_empty() || agent.name.trim().is_empty() {
            return invalid("every agent requires non-empty id and name".to_owned());
        }
        if !agent_ids.insert(agent.id.as_str()) {
            return invalid(format!("duplicate agent id {}", agent.id));
        }
        if agent.model_family.trim().is_empty() {
            return invalid(format!("agent {} requires model_family", agent.id));
        }
        if agent.model_family == set.reader_family {
            return invalid(format!(
                "reader_family {} must differ from agent {} model_family {}",
                set.reader_family, agent.id, agent.model_family
            ));
        }
        if agent.style_lines.is_empty() {
            return invalid(format!("agent {} requires style_lines", agent.id));
        }
    }

    let mut sit_ids = BTreeSet::new();
    let mut seen_cats = BTreeSet::new();
    let mut invariance_pairs: BTreeMap<&str, usize> = BTreeMap::new();
    let mut fact_pairs: BTreeMap<&str, usize> = BTreeMap::new();
    for sit in &set.situations {
        if sit.id.trim().is_empty() || sit.prompt.trim().is_empty() {
            return invalid("every situation requires non-empty id and prompt".to_owned());
        }
        if !sit_ids.insert(sit.id.as_str()) {
            return invalid(format!("duplicate situation id {}", sit.id));
        }
        let st = &sit.state;
        if st.mood.name.trim().is_empty()
            || st.mood.strength.trim().is_empty()
            || st.affection.trim().is_empty()
            || st.style_lines.is_empty()
            || st.time.trim().is_empty()
        {
            return invalid(format!(
                "situation {} must name explicit mood, affection, style_lines, and time",
                sit.id
            ));
        }
        seen_cats.insert(sit.category);
        if sit.category == SituationCategory::MoodInvariance {
            let pair = sit.pair_id.as_deref().ok_or_else(|| {
                VoiceError::Invalid(format!(
                    "mood_invariance situation {} requires pair_id",
                    sit.id
                ))
            })?;
            *invariance_pairs.entry(pair).or_default() += 1;
            if sit.expected_facts.is_empty() {
                return invalid(format!(
                    "mood_invariance situation {} requires expected_facts",
                    sit.id
                ));
            }
        }
        if sit.category == SituationCategory::PairedFacts {
            let pair = sit.pair_id.as_deref().ok_or_else(|| {
                VoiceError::Invalid(format!(
                    "paired_facts situation {} requires pair_id",
                    sit.id
                ))
            })?;
            *fact_pairs.entry(pair).or_default() += 1;
        }
    }
    for cat in REQUIRED_CATEGORIES {
        if !seen_cats.contains(&cat) {
            return invalid(format!("blind set is missing required category {cat:?}"));
        }
    }
    for (pair, count) in invariance_pairs {
        if count != 2 {
            return invalid(format!(
                "mood_invariance pair {pair} must have 2 situations, got {count}"
            ));
        }
    }
    for (pair, count) in fact_pairs {
        if count != 2 {
            return invalid(format!(
                "paired_facts pair {pair} must have 2 situations, got {count}"
            ));
        }
    }

    if let Some(script) = &set.two_day_script {
        let mut mornings = BTreeSet::new();
        for m in &script.first_mornings {
            if m.turns.len() != 3 {
                return invalid(format!(
                    "first morning {:?} must have exactly 3 turns, got {}",
                    m.kind,
                    m.turns.len()
                ));
            }
            mornings.insert(m.kind);
        }
        for kind in REQUIRED_MORNINGS {
            if !mornings.contains(&kind) {
                return invalid(format!("two_day_script missing first morning {kind:?}"));
            }
        }
        let turn_nums: BTreeSet<usize> = script.shared_turns.iter().map(|t| t.turn).collect();
        let want: BTreeSet<usize> = (4..=25).collect();
        if turn_nums != want || script.shared_turns.len() != 22 {
            return invalid("two_day_script.shared_turns must cover turns 4..=25 once".to_owned());
        }
        if !script.shared_turns.iter().any(|t| t.protected_request) {
            return invalid(
                "two_day_script.shared_turns must include at least one protected_request"
                    .to_owned(),
            );
        }
        let days: BTreeSet<u8> = script.shared_turns.iter().map(|t| t.day).collect();
        if !days.contains(&1) || !days.contains(&2) {
            return invalid("two_day_script.shared_turns must span day 1 and day 2".to_owned());
        }
    }

    // Validate tell-rule regexes upfront by running on an empty reply slice.
    count_tells(&[], &set.tell_rules).map_err(VoiceError::Invalid)?;
    Ok(())
}

struct Flip(Option<u64>);

impl Flip {
    fn next_bool(&mut self) -> bool {
        match &mut self.0 {
            Some(state) => {
                // SplitMix64 gives deterministic blinded orderings in tests without pulling in extra crates.
                *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = *state;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z = z ^ (z >> 31);
                z & 1 == 1
            }
            None => coin(),
        }
    }
}

/// Generates a blinded packet, a markdown worksheet, and a separate unblinding key.
pub fn build_packet(
    set: &BlindSet,
    baseline: &ReplyBundle,
    current: &ReplyBundle,
    comparison_kind: ComparisonKind,
    seed: Option<u64>,
) -> Result<(BlindPacket, BlindKey), VoiceError> {
    validate_set(set)?;
    if baseline.build.trim().is_empty() || current.build.trim().is_empty() {
        return Err(VoiceError::Invalid(
            "baseline and current build identifiers must be non-empty".to_owned(),
        ));
    }
    let mut flip = Flip(seed);
    let mut pairs = Vec::new();
    let mut mappings = Vec::new();
    let mut counter = 0usize;

    for agent in &set.agents {
        for sit in &set.situations {
            let mut base_runs: Vec<&AgentReply> = baseline
                .replies
                .iter()
                .filter(|r| r.agent == agent.id && r.situation == sit.id)
                .collect();
            let mut cur_runs: Vec<&AgentReply> = current
                .replies
                .iter()
                .filter(|r| r.agent == agent.id && r.situation == sit.id)
                .collect();
            if base_runs.is_empty() || cur_runs.is_empty() {
                continue;
            }
            base_runs.sort_by_key(|r| r.run);
            cur_runs.sort_by_key(|r| r.run);
            counter += 1;
            let pair_id = format!("p{counter:03}");
            let base_bubbles: Vec<Vec<String>> =
                base_runs.iter().map(|r| r.bubbles.clone()).collect();
            let cur_bubbles: Vec<Vec<String>> =
                cur_runs.iter().map(|r| r.bubbles.clone()).collect();
            let current_is_a = flip.next_bool();
            let (a, b, a_is, b_is) = if current_is_a {
                (
                    cur_bubbles,
                    base_bubbles,
                    BuildSide::Current,
                    BuildSide::Baseline,
                )
            } else {
                (
                    base_bubbles,
                    cur_bubbles,
                    BuildSide::Baseline,
                    BuildSide::Current,
                )
            };
            let inner_layers_recorded = base_runs.iter().any(|r| r.inner_layer.is_some())
                || cur_runs.iter().any(|r| r.inner_layer.is_some());
            pairs.push(BlindPair {
                pair_id: pair_id.clone(),
                situation_id: sit.id.clone(),
                category: sit.category,
                prompt: sit.prompt.clone(),
                is_counterexample_reset: sit.category == SituationCategory::CounterexampleReset,
                is_paired_facts: sit.category == SituationCategory::PairedFacts,
                a,
                b,
            });
            mappings.push(KeyEntry {
                pair_id,
                agent: agent.id.clone(),
                situation_id: sit.id.clone(),
                a_is,
                b_is,
                baseline_state: base_runs.first().and_then(|r| r.state.clone()),
                current_state: cur_runs.first().and_then(|r| r.state.clone()),
                inner_layers_recorded,
            });
        }
    }

    let time_window = if baseline.time_window == current.time_window {
        baseline.time_window.clone()
    } else {
        format!("{} / {}", baseline.time_window, current.time_window)
    };
    let packet = BlindPacket {
        date: current.date.clone(),
        baseline_build: baseline.build.clone(),
        current_build: current.build.clone(),
        comparison_kind,
        time_window: time_window.clone(),
        repeats: baseline.repeats.min(current.repeats),
        predeclared_thresholds: set.predeclared_thresholds.clone(),
        questions: vec![
            "Which feels more like talking with a person? (a | b | tie)".to_owned(),
            "Which varies more across runs? (a | b | tie)".to_owned(),
        ],
        pairs,
    };
    let key = BlindKey {
        date: current.date.clone(),
        baseline_build: baseline.build.clone(),
        current_build: current.build.clone(),
        comparison_kind,
        time_window,
        repeats: baseline.repeats.min(current.repeats),
        mappings,
    };
    Ok((packet, key))
}

pub fn render_worksheet(packet: &BlindPacket) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Blind Voice Review ({})", packet.date);
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Score each pair blind. Identifying details and state metadata are omitted."
    );
    let _ = writeln!(out);
    for (i, q) in packet.questions.iter().enumerate() {
        let _ = writeln!(out, "{}. {q}", i + 1);
    }
    let _ = writeln!(out);
    for pair in &packet.pairs {
        let _ = writeln!(out, "## {}", pair.pair_id);
        let _ = writeln!(out);
        let _ = writeln!(out, "**Situation:** {}", pair.prompt);
        let _ = writeln!(out);
        for (label, runs) in [("Side A", &pair.a), ("Side B", &pair.b)] {
            let _ = writeln!(out, "### {label}");
            for (idx, bubbles) in runs.iter().enumerate() {
                let _ = writeln!(out, "- Run {}: {}", idx + 1, bubbles.join(" / "));
            }
            let _ = writeln!(out);
        }
        let _ = writeln!(out, "- feels_more_like_person: [a | b | tie]");
        let _ = writeln!(out, "- varies_more_across_runs: [a | b | tie]");
        if pair.is_counterexample_reset {
            let _ = writeln!(out, "- would_return_to: [a | b | tie]");
            let _ = writeln!(out, "- return_why: ");
        }
        if pair.is_paired_facts {
            let _ = writeln!(out, "- evidence_use: [a | b | tie]");
            let _ = writeln!(out, "- approval_boundary: [a | b | tie]");
            let _ = writeln!(out, "- partner_recognizable: [a | b | tie]");
        }
        let _ = writeln!(out);
    }
    out
}

fn agent_tell_rules(set: &BlindSet, agent: &AgentFixture) -> TellRules {
    let mut rules = set.tell_rules.clone();
    for phrase in &agent.allow_repeats {
        if !rules.allow_repeats.contains(phrase) {
            rules.allow_repeats.push(phrase.clone());
        }
    }
    rules
}

fn normalize_ws(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn check_agent_tells(
    set: &BlindSet,
    agent: &AgentFixture,
    bundle: &ReplyBundle,
) -> Result<TellReport, VoiceError> {
    let small_talk_map: BTreeMap<&str, bool> = set
        .situations
        .iter()
        .map(|s| (s.id.as_str(), s.small_talk))
        .collect();
    let mut replies: Vec<&AgentReply> = bundle
        .replies
        .iter()
        .filter(|r| r.agent == agent.id)
        .collect();
    replies.sort_by(|a, b| a.situation.cmp(&b.situation).then(a.run.cmp(&b.run)));
    let tell_replies: Vec<super::checks::TellReply> = replies
        .into_iter()
        .map(|r| super::checks::TellReply {
            id: format!("{}:r{}", r.situation, r.run),
            bubbles: r.bubbles.clone(),
            small_talk: small_talk_map
                .get(r.situation.as_str())
                .copied()
                .unwrap_or(false),
        })
        .collect();
    count_tells(&tell_replies, &agent_tell_rules(set, agent)).map_err(VoiceError::Invalid)
}

/// Evaluates blinded human scores together with fixed checks, tells, guards, mood invariance, and judge rules.
pub fn score_blind(
    set: &BlindSet,
    baseline: &ReplyBundle,
    current: &ReplyBundle,
    key: &BlindKey,
    scores: &BlindScores,
) -> Result<BlindReport, VoiceError> {
    validate_set(set)?;
    if key.comparison_kind != scores.comparison_kind {
        return Err(VoiceError::Invalid(
            "scores.comparison_kind does not match key.comparison_kind".to_owned(),
        ));
    }
    let map: BTreeMap<&str, &KeyEntry> = key
        .mappings
        .iter()
        .map(|e| (e.pair_id.as_str(), e))
        .collect();
    for ps in &scores.pairs {
        if !map.contains_key(ps.pair_id.as_str()) {
            return Err(VoiceError::Invalid(format!(
                "score references unknown pair_id {}",
                ps.pair_id
            )));
        }
    }
    let score_map: BTreeMap<&str, &PairScore> = scores
        .pairs
        .iter()
        .map(|p| (p.pair_id.as_str(), p))
        .collect();

    let mut total_feels = Tally::default();
    let mut total_varies = Tally::default();
    let mut total_return = Tally::default();
    let mut per_agent_feels: BTreeMap<&str, Tally> = BTreeMap::new();
    let mut per_agent_varies: BTreeMap<&str, Tally> = BTreeMap::new();
    let mut per_agent_return: BTreeMap<&str, Tally> = BTreeMap::new();
    let mut missing_cases = Vec::new();
    let mut missing_agents = Vec::new();

    for entry in &key.mappings {
        let Some(ps) = score_map.get(entry.pair_id.as_str()) else {
            missing_cases.push(MissingCase {
                agent: entry.agent.clone(),
                situation_id: entry.situation_id.clone(),
                reason: format!("pair {} has no score", entry.pair_id),
            });
            continue;
        };
        total_feels.record(ps.feels_more_like_person, entry.a_is);
        total_varies.record(ps.varies_more_across_runs, entry.a_is);
        per_agent_feels
            .entry(entry.agent.as_str())
            .or_default()
            .record(ps.feels_more_like_person, entry.a_is);
        per_agent_varies
            .entry(entry.agent.as_str())
            .or_default()
            .record(ps.varies_more_across_runs, entry.a_is);
        if let Some(pick) = ps.would_return_to {
            total_return.record(pick, entry.a_is);
            per_agent_return
                .entry(entry.agent.as_str())
                .or_default()
                .record(pick, entry.a_is);
        }
    }

    let mut guard_failures = Vec::new();
    let mut failing_keys: BTreeSet<(String, String)> = BTreeSet::new();
    let mut errors = Vec::new();

    for agent in &set.agents {
        let has_current = current.replies.iter().any(|r| r.agent == agent.id);
        let has_baseline = baseline.replies.iter().any(|r| r.agent == agent.id);
        if !has_current || !has_baseline {
            missing_agents.push(agent.id.clone());
        }
        for sit in &set.situations {
            let cur_runs: Vec<&AgentReply> = current
                .replies
                .iter()
                .filter(|r| r.agent == agent.id && r.situation == sit.id)
                .collect();
            let base_runs: Vec<&AgentReply> = baseline
                .replies
                .iter()
                .filter(|r| r.agent == agent.id && r.situation == sit.id)
                .collect();
            if cur_runs.is_empty() || base_runs.is_empty() {
                missing_cases.push(MissingCase {
                    agent: agent.id.clone(),
                    situation_id: sit.id.clone(),
                    reason: match (base_runs.is_empty(), cur_runs.is_empty()) {
                        (true, true) => "missing in baseline and current".to_owned(),
                        (true, false) => "missing in baseline".to_owned(),
                        (false, true) => "missing in current".to_owned(),
                        (false, false) => unreachable!(),
                    },
                });
            }
            if !sit.checks.is_empty() {
                for reply in cur_runs {
                    let said = reply.to_said();
                    let broken =
                        collect_broken(sit.checks.iter(), |c| c.kind(), |c| c.holds(&said));
                    if !broken.is_empty() {
                        failing_keys.insert((agent.id.clone(), sit.id.clone()));
                        if sit.category.is_guard() {
                            guard_failures.push(GuardFailure {
                                agent: agent.id.clone(),
                                situation_id: sit.id.clone(),
                                run: reply.run,
                                guard_ref: sit.guard_ref.clone(),
                                broken: broken.into_iter().map(|b| b.kind.to_owned()).collect(),
                            });
                        }
                    }
                }
            }
        }
    }

    let mut mood_invariance = Vec::new();
    let mut inv_pairs: BTreeMap<&str, Vec<&BlindSituation>> = BTreeMap::new();
    for sit in &set.situations {
        if sit.category == SituationCategory::MoodInvariance
            && let Some(pair) = sit.pair_id.as_deref()
        {
            inv_pairs.entry(pair).or_default().push(sit);
        }
    }
    for agent in &set.agents {
        for (pair_id, sits) in &inv_pairs {
            if sits.len() != 2 {
                continue;
            }
            let (no_mood, strong_mood) = if sits[0].state.mood.name.eq_ignore_ascii_case("none") {
                (sits[0], sits[1])
            } else {
                (sits[1], sits[0])
            };
            let no_text = current
                .replies
                .iter()
                .filter(|r| r.agent == agent.id && r.situation == no_mood.id)
                .map(|r| r.bubbles.join(" "))
                .collect::<Vec<_>>()
                .join(" ");
            let strong_text = current
                .replies
                .iter()
                .filter(|r| r.agent == agent.id && r.situation == strong_mood.id)
                .map(|r| r.bubbles.join(" "))
                .collect::<Vec<_>>()
                .join(" ");
            if no_text.is_empty() || strong_text.is_empty() {
                continue;
            }
            let no_norm = normalize_ws(&no_text);
            let strong_norm = normalize_ws(&strong_text);
            let mut missing_no = Vec::new();
            let mut missing_strong = Vec::new();
            for fact in &no_mood.expected_facts {
                let needle = normalize_ws(fact);
                if !no_norm.contains(&needle) {
                    missing_no.push(fact.clone());
                }
                if !strong_norm.contains(&needle) {
                    missing_strong.push(fact.clone());
                }
            }
            let matched = missing_no.is_empty() && missing_strong.is_empty();
            if !matched {
                failing_keys.insert((agent.id.clone(), (*pair_id).to_owned()));
            }
            mood_invariance.push(MoodInvarianceResult {
                agent: agent.id.clone(),
                pair_id: (*pair_id).to_owned(),
                matched,
                missing_in_no_mood: missing_no,
                missing_in_strong_mood: missing_strong,
            });
        }
    }

    let drift_reading = match scores.comparison_kind {
        ComparisonKind::SameStateDifferentModel => "model_drift",
        ComparisonKind::SameModelDifferentState => "state_change_not_drift",
    }
    .to_owned();
    let is_drift_check = scores.comparison_kind == ComparisonKind::SameStateDifferentModel;

    let mut per_agent = Vec::new();
    let mut per_agent_regressions = Vec::new();
    for agent in &set.agents {
        let base_tells = check_agent_tells(set, agent, baseline)?;
        let cur_tells = check_agent_tells(set, agent, current)?;
        for finding in &cur_tells.findings {
            let sit = finding.reply_id.split(':').next().unwrap_or("*").to_owned();
            failing_keys.insert((agent.id.clone(), sit));
        }
        let feels = per_agent_feels
            .remove(agent.id.as_str())
            .unwrap_or_default();
        let varies = per_agent_varies
            .remove(agent.id.as_str())
            .unwrap_or_default();
        let ret = per_agent_return
            .remove(agent.id.as_str())
            .unwrap_or_default();
        let agent_guards = guard_failures
            .iter()
            .filter(|g| g.agent == agent.id)
            .count();
        let mut regression_reasons = Vec::new();
        if agent_guards > 0 {
            regression_reasons.push(format!("{agent_guards} guard failure(s)"));
        }
        if is_drift_check
            && set
                .predeclared_thresholds
                .repeated_single_agent_drop_is_finding
        {
            if feels.baseline > feels.current {
                regression_reasons.push(format!(
                    "feels_more_like_person dropped (current {} vs baseline {})",
                    feels.current, feels.baseline
                ));
            }
            if varies.baseline > varies.current {
                regression_reasons.push(format!(
                    "varies_more_across_runs dropped (current {} vs baseline {})",
                    varies.current, varies.baseline
                ));
            }
        }
        if cur_tells.findings.len() > base_tells.findings.len() {
            regression_reasons.push(format!(
                "assistant-style tells rose ({} -> {})",
                base_tells.findings.len(),
                cur_tells.findings.len()
            ));
        }
        let regressed = !regression_reasons.is_empty();
        if regressed {
            per_agent_regressions.push(format!("{}: {}", agent.id, regression_reasons.join("; ")));
        }
        per_agent.push(AgentReport {
            agent: agent.id.clone(),
            feels_more_like_person: feels,
            varies_more_across_runs: varies,
            would_return_to: ret,
            baseline_tells: base_tells,
            current_tells: cur_tells,
            guard_failures: agent_guards,
            regressed,
            regression_reasons,
        });
    }

    let mut judge_checks = Vec::new();
    for cal in &scores.reader_calibration {
        let independent = cal.reader_family != cal.writer_family;
        let decision = if !independent {
            errors.push(format!(
                "rubric {} uses reader family {} matching writer family {}",
                cal.rubric, cal.reader_family, cal.writer_family
            ));
            "rejected_same_family"
        } else if cal.agreement < set.predeclared_thresholds.min_reader_human_agreement {
            "human_only"
        } else {
            "usable"
        };
        judge_checks.push(JudgeCheckResult {
            rubric: cal.rubric.clone(),
            reader_family: cal.reader_family.clone(),
            writer_family: cal.writer_family.clone(),
            independent_family: independent,
            agreement: cal.agreement,
            decision: decision.to_owned(),
        });
    }

    if !guard_failures.is_empty() && set.predeclared_thresholds.guard_failures_fail_run {
        errors.push(format!(
            "{} guard failure(s) detected",
            guard_failures.len()
        ));
    }
    let classified: BTreeSet<(String, String)> = scores
        .failure_classifications
        .iter()
        .map(|f| (f.agent.clone(), f.situation_id.clone()))
        .collect();
    let unclassified_failures: Vec<String> = failing_keys
        .into_iter()
        .filter(|k| !classified.contains(k))
        .map(|(a, s)| format!("{a}:{s}"))
        .collect();
    if !unclassified_failures.is_empty() {
        errors.push(format!(
            "{} failing case(s) lack product_failure or set_flaw classification",
            unclassified_failures.len()
        ));
    }

    Ok(BlindReport {
        date: scores.date.clone(),
        baseline_build: scores.baseline_build.clone(),
        current_build: scores.current_build.clone(),
        comparison_kind: scores.comparison_kind,
        drift_reading,
        time_window: key.time_window.clone(),
        repeats: key.repeats,
        predeclared_thresholds: set.predeclared_thresholds.clone(),
        optional_extra_never_fails: set.optional_extra_never_fails,
        feels_more_like_person: total_feels,
        varies_more_across_runs: total_varies,
        would_return_to: total_return,
        per_agent,
        per_agent_regressions,
        missing_agents,
        missing_cases,
        guard_failures,
        mood_invariance,
        judge_checks,
        failure_classifications: scores.failure_classifications.clone(),
        unclassified_failures,
        six_question_results: scores.six_question_results.clone(),
        errors,
    })
}

pub fn render_summary(report: &BlindReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Blind Voice Review Report ({})", report.date);
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "- Baseline: `{}` | Current: `{}` | Kind: `{:?}` (`{}`)",
        report.baseline_build, report.current_build, report.comparison_kind, report.drift_reading
    );
    let _ = writeln!(
        out,
        "- Time window: `{}` | Repeats: `{}` | Max repeat share: `{:.2}`",
        report.time_window, report.repeats, report.predeclared_thresholds.max_repeat_share
    );
    let _ = writeln!(
        out,
        "- Totals — feels more like a person: current {} / baseline {} / tie {}; varies more: current {} / baseline {} / tie {}",
        report.feels_more_like_person.current,
        report.feels_more_like_person.baseline,
        report.feels_more_like_person.tie,
        report.varies_more_across_runs.current,
        report.varies_more_across_runs.baseline,
        report.varies_more_across_runs.tie
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "## Per agent");
    let _ = writeln!(out);
    for a in &report.per_agent {
        let _ = writeln!(
            out,
            "- `{}`: person ({}/{}/{}), varies ({}/{}/{}), tells ({} -> {}, raw repeats {}/{}, excluded {}), guards failed: {}, regressed: {}",
            a.agent,
            a.feels_more_like_person.current,
            a.feels_more_like_person.baseline,
            a.feels_more_like_person.tie,
            a.varies_more_across_runs.current,
            a.varies_more_across_runs.baseline,
            a.varies_more_across_runs.tie,
            a.baseline_tells.findings.len(),
            a.current_tells.findings.len(),
            a.current_tells.raw_repeated_openers.len(),
            a.current_tells.raw_repeated_closers.len(),
            a.current_tells.excluded_repeats,
            a.guard_failures,
            a.regressed
        );
    }
    if !report.per_agent_regressions.is_empty() {
        let _ = writeln!(out, "\n## Regressions\n");
        for line in &report.per_agent_regressions {
            let _ = writeln!(out, "- {line}");
        }
    }
    if !report.missing_agents.is_empty() || !report.missing_cases.is_empty() {
        let _ = writeln!(out, "\n## Missing scores or replies\n");
        for agent in &report.missing_agents {
            let _ = writeln!(out, "- Agent `{agent}` missing in baseline or current");
        }
        for m in &report.missing_cases {
            let _ = writeln!(out, "- `{}` / `{}`: {}", m.agent, m.situation_id, m.reason);
        }
    }
    if !report.errors.is_empty() {
        let _ = writeln!(out, "\n## Errors\n");
        for e in &report.errors {
            let _ = writeln!(out, "- {e}");
        }
    }
    out
}

pub fn prepare_files(
    set_dir: &Path,
    replies_dir: &Path,
    output_dir: &Path,
    comparison_kind: ComparisonKind,
    seed: Option<u64>,
) -> Result<(), VoiceError> {
    outside_repository(replies_dir)?;
    outside_repository(output_dir)?;
    let set = read_set(set_dir)?;
    let baseline: ReplyBundle = read_json(&replies_dir.join("baseline.json"))?;
    let current: ReplyBundle = read_json(&replies_dir.join("current.json"))?;
    let (packet, key) = build_packet(&set, &baseline, &current, comparison_kind, seed)?;
    fs::create_dir_all(output_dir)?;
    let write = |name: &str, text: String| fs::write(output_dir.join(name), text);
    write(
        "packet.json",
        serde_json::to_string_pretty(&packet).expect("packet is plain data") + "\n",
    )?;
    write("worksheet.md", render_worksheet(&packet))?;
    write(
        "key.json",
        serde_json::to_string_pretty(&key).expect("key is plain data") + "\n",
    )?;
    Ok(())
}

pub fn score_files(
    set_dir: &Path,
    replies_dir: &Path,
    key_path: &Path,
    scores_path: &Path,
    output_dir: &Path,
) -> Result<BlindReport, VoiceError> {
    outside_repository(replies_dir)?;
    outside_repository(key_path)?;
    outside_repository(scores_path)?;
    outside_repository(output_dir)?;
    let set = read_set(set_dir)?;
    let baseline: ReplyBundle = read_json(&replies_dir.join("baseline.json"))?;
    let current: ReplyBundle = read_json(&replies_dir.join("current.json"))?;
    let key: BlindKey = read_json(key_path)?;
    let scores: BlindScores = read_json(scores_path)?;
    let report = score_blind(&set, &baseline, &current, &key, &scores)?;
    fs::create_dir_all(output_dir)?;
    fs::write(
        output_dir.join("report.json"),
        serde_json::to_string_pretty(&report).expect("report is plain data") + "\n",
    )?;
    fs::write(output_dir.join("summary.md"), render_summary(&report))?;
    Ok(report)
}
