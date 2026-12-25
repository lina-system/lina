// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Per-agent affection and mood toward the person, plus persona display rules (`docs/core/world.md`,
//! lina#179).
//!
//! Only this module reads and writes `world.bonds` and `world.bond_events`, through a narrow
//! two-call interface ([`read`] and [`apply`]). Writes go exclusively through `SECURITY DEFINER`
//! gate functions in the `world` schema; direct `lina_app` DML is revoked. No numeric score is
//! stored or rendered.

use std::fmt::Write as _;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::store::{AgentId, StoreError, Transaction};

/// Default person identifier for the primary owner relationship.
pub const OWNER_PERSON_ID: &str = "owner";

/// Maximum Unicode character length of each short plain phrase stored on `world.bonds`.
pub const MAX_PHRASE_CHARS: usize = 160;

/// Five qualitative affection steps. Never stored or exposed as a number or gauge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AffectionStep {
    Distant = 0,
    Guarded = 1,
    Steady = 2,
    Warm = 3,
    Close = 4,
}

impl AffectionStep {
    pub const ALL: [Self; 5] = [
        Self::Distant,
        Self::Guarded,
        Self::Steady,
        Self::Warm,
        Self::Close,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Distant => "distant",
            Self::Guarded => "guarded",
            Self::Steady => "steady",
            Self::Warm => "warm",
            Self::Close => "close",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "distant" => Self::Distant,
            "guarded" => Self::Guarded,
            "steady" => Self::Steady,
            "warm" => Self::Warm,
            "close" => Self::Close,
            other => panic!("DB CHECK enforces affection_step, got {other:?}"),
        }
    }
}

/// Short closed list of mood names: three cross moods and two warm ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoodName {
    Annoyed,
    Hurt,
    Lonely,
    Glad,
    Flustered,
}

impl MoodName {
    pub const ALL: [Self; 5] = [
        Self::Annoyed,
        Self::Hurt,
        Self::Lonely,
        Self::Glad,
        Self::Flustered,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Annoyed => "annoyed",
            Self::Hurt => "hurt",
            Self::Lonely => "lonely",
            Self::Glad => "glad",
            Self::Flustered => "flustered",
        }
    }

    pub const fn is_cross(self) -> bool {
        matches!(self, Self::Annoyed | Self::Hurt | Self::Lonely)
    }

    pub const fn is_warm(self) -> bool {
        matches!(self, Self::Glad | Self::Flustered)
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "annoyed" => Self::Annoyed,
            "hurt" => Self::Hurt,
            "lonely" => Self::Lonely,
            "glad" => Self::Glad,
            "flustered" => Self::Flustered,
            other => panic!("DB CHECK enforces mood_name, got {other:?}"),
        }
    }
}

/// Three qualitative mood strength words. Never stored or exposed as a number or scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoodStrength {
    Mild = 1,
    Moderate = 2,
    Strong = 3,
}

impl MoodStrength {
    pub const ALL: [Self; 3] = [Self::Mild, Self::Moderate, Self::Strong];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mild => "mild",
            Self::Moderate => "moderate",
            Self::Strong => "strong",
        }
    }

    const fn adverb(self) -> &'static str {
        match self {
            Self::Mild => "mildly",
            Self::Moderate => "moderately",
            Self::Strong => "strongly",
        }
    }

    const fn weaker_one(self) -> Option<Self> {
        match self {
            Self::Strong => Some(Self::Moderate),
            Self::Moderate => Some(Self::Mild),
            Self::Mild => None,
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "mild" => Self::Mild,
            "moderate" => Self::Moderate,
            "strong" => Self::Strong,
            other => panic!("DB CHECK enforces mood_strength, got {other:?}"),
        }
    }
}

/// Decay pace read once from an agent's persona (continuous across night and quiet hours).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoodPace {
    Quick,
    Steady,
    Slow,
}

impl MoodPace {
    pub const ALL: [Self; 3] = [Self::Quick, Self::Steady, Self::Slow];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Steady => "steady",
            Self::Slow => "slow",
        }
    }

    /// Time elapsed for one strength word to decay (matches `world.bond_pace_interval`).
    pub const fn step_duration(self) -> TimeDelta {
        match self {
            Self::Quick => TimeDelta::hours(6),
            Self::Steady => TimeDelta::hours(12),
            Self::Slow => TimeDelta::hours(24),
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "quick" => Self::Quick,
            "steady" => Self::Steady,
            "slow" => Self::Slow,
            other => panic!("DB CHECK enforces mood_pace, got {other:?}"),
        }
    }
}

/// How much of a held feeling an agent normally reveals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayReveal {
    Low = 0,
    Some = 1,
    High = 2,
}

impl DisplayReveal {
    pub const ALL: [Self; 3] = [Self::Low, Self::Some, Self::High];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Some => "some",
            Self::High => "high",
        }
    }

    const fn plain_line(self) -> &'static str {
        match self {
            Self::Low => "Usually reveals little of a held feeling.",
            Self::Some => "Usually reveals some of a held feeling.",
            Self::High => "Usually reveals much of a held feeling.",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "low" => Self::Low,
            "some" => Self::Some,
            "high" => Self::High,
            other => panic!("DB CHECK enforces display_reveal, got {other:?}"),
        }
    }
}

/// Closed list of ways an agent handles a held feeling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverWay {
    Suppress,
    Deny,
    TurnBackToWork,
    PlayItDown,
    ShowIt,
}

impl CoverWay {
    pub const ALL: [Self; 5] = [
        Self::Suppress,
        Self::Deny,
        Self::TurnBackToWork,
        Self::PlayItDown,
        Self::ShowIt,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Suppress => "suppress",
            Self::Deny => "deny",
            Self::TurnBackToWork => "turn_back_to_work",
            Self::PlayItDown => "play_it_down",
            Self::ShowIt => "show_it",
        }
    }

    const fn plain_phrase(self) -> &'static str {
        match self {
            Self::Suppress => "suppressing it",
            Self::Deny => "denying it",
            Self::TurnBackToWork => "turning back to work",
            Self::PlayItDown => "playing it down",
            Self::ShowIt => "showing it directly",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "suppress" => Self::Suppress,
            "deny" => Self::Deny,
            "turn_back_to_work" => Self::TurnBackToWork,
            "play_it_down" => Self::PlayItDown,
            "show_it" => Self::ShowIt,
            other => panic!("DB CHECK enforces display_covers, got {other:?}"),
        }
    }
}

/// Plain word indicating how much of a held feeling shows in a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeakWord {
    Barely,
    ALittle,
    Noticeably,
    Openly,
}

impl LeakWord {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Barely => "barely",
            Self::ALittle => "a little",
            Self::Noticeably => "noticeably",
            Self::Openly => "openly",
        }
    }
}

/// Computes the plain leak word deterministically from mood strength, affection step, and reveal
/// setting. Strictly non-decreasing along all three axes.
pub fn leak_word(
    strength: Option<MoodStrength>,
    affection: AffectionStep,
    reveal: DisplayReveal,
) -> Option<LeakWord> {
    let strength = strength?;
    let total = (strength as u8 - 1) * 2 + (reveal as u8) * 2 + (affection as u8);
    let word = match total {
        0..=2 => LeakWord::Barely,
        3..=5 => LeakWord::ALittle,
        6..=8 => LeakWord::Noticeably,
        _ => LeakWord::Openly,
    };
    Some(word)
}

/// Origin gating whether code alone or the inner deriver (#568) may submit an event kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceOrigin {
    RecordFact,
    DeriverReading,
}

impl SourceOrigin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RecordFact => "record_fact",
            Self::DeriverReading => "deriver_reading",
        }
    }
}

/// Direction of an admissible bond event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
    Ease,
    None,
}

impl Direction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Ease => "ease",
            Self::None => "none",
        }
    }
}

/// Precedence marker for an agent's display rule (`fixed_rule` #89 wins over `persona`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayRuleSource {
    Persona,
    FixedRule,
}

impl DisplayRuleSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Persona => "persona",
            Self::FixedRule => "fixed_rule",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "persona" => Self::Persona,
            "fixed_rule" => Self::FixedRule,
            other => panic!("DB CHECK enforces display_rule_source, got {other:?}"),
        }
    }
}

/// Closed list of admissible bond event kinds. Inadmissible sources (`other_agent_post`,
/// `outside_life`, `other_agent`) are absent by design.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    // Six record facts (code-only).
    AdvicePassedOver,
    PromisePutOff,
    NoAnswer,
    FirstMessageUnanswered,
    LongAbsence,
    AbsenceAfterFirstMessage,
    WorkDoneTogether,
    // Message readings (#568 inner deriver).
    Thanks,
    Praise,
    AttendingToLiking,
    RepeatedDislike,
    Teasing,
    RoughWords,
    Acknowledgement,
    MakingUp,
    FairPoint,
    MisreadingCleared,
    BareApology,
    TopicStop,
}

impl EventKind {
    pub const fn as_str(self) -> &'static str {
        self.spec().name
    }

    pub const fn spec(self) -> &'static KindSpec {
        let mut i = 0;
        while i < KINDS.len() {
            if KINDS[i].kind as usize == self as usize {
                return &KINDS[i];
            }
            i += 1;
        }
        panic!("every EventKind variant must exist in KINDS")
    }

    pub fn parse(raw: &str) -> Option<Self> {
        KINDS.iter().find(|spec| spec.name == raw).map(|s| s.kind)
    }
}

/// Single code-owned specification row mirroring `world.bond_kinds`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KindSpec {
    pub kind: EventKind,
    pub name: &'static str,
    pub definition: &'static str,
    pub source_origin: SourceOrigin,
    pub direction: Direction,
    pub initial_mood: Option<MoodName>,
    pub initial_strength: Option<MoodStrength>,
    pub habituation_window_days: i32,
    pub is_easing: bool,
    pub counts_for_affection: bool,
    pub sets_acknowledged: bool,
}

/// Canonical closed-list table of all 19 admissible event kinds (mirrors `world.bond_kinds`).
pub const KINDS: [KindSpec; 19] = [
    KindSpec {
        kind: EventKind::AdvicePassedOver,
        name: "advice_passed_over",
        definition: "A warning or recommendation the agent gave earlier was passed over and the warned-of problem later occurred.",
        source_origin: SourceOrigin::RecordFact,
        direction: Direction::Down,
        initial_mood: Some(MoodName::Annoyed),
        initial_strength: Some(MoodStrength::Moderate),
        habituation_window_days: 4,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::PromisePutOff,
        name: "promise_put_off",
        definition: "A commitment or scheduled promise the person made to the agent passed its agreed time without being kept.",
        source_origin: SourceOrigin::RecordFact,
        direction: Direction::Down,
        initial_mood: Some(MoodName::Annoyed),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 4,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::NoAnswer,
        name: "no_answer",
        definition: "A question the agent asked the person passed its waiting window with no reply; recorded as an observed fact only.",
        source_origin: SourceOrigin::RecordFact,
        direction: Direction::None,
        initial_mood: None,
        initial_strength: None,
        habituation_window_days: 4,
        is_easing: false,
        counts_for_affection: false,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::FirstMessageUnanswered,
        name: "first_message_unanswered",
        definition: "A message the agent sent first, not about work, passed its waiting window with no reply; recorded as an observed fact only.",
        source_origin: SourceOrigin::RecordFact,
        direction: Direction::Down,
        initial_mood: None,
        initial_strength: None,
        habituation_window_days: 4,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::LongAbsence,
        name: "long_absence",
        definition: "The elapsed time since the last conversation between the person and the agent crossed the long-absence threshold.",
        source_origin: SourceOrigin::RecordFact,
        direction: Direction::Down,
        initial_mood: Some(MoodName::Lonely),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 7,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::AbsenceAfterFirstMessage,
        name: "absence_after_first_message",
        definition: "The long-absence threshold passed in a silence that holds a message the agent sent first; recorded as an observed fact only.",
        source_origin: SourceOrigin::RecordFact,
        direction: Direction::None,
        initial_mood: Some(MoodName::Lonely),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 7,
        is_easing: false,
        counts_for_affection: false,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::WorkDoneTogether,
        name: "work_done_together",
        definition: "A shared goal worked on by the person and the agent reached the done state.",
        source_origin: SourceOrigin::RecordFact,
        direction: Direction::Up,
        initial_mood: Some(MoodName::Glad),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 3,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::Thanks,
        name: "thanks",
        definition: "The person thanked the agent for something specific it did.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::Up,
        initial_mood: Some(MoodName::Glad),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 3,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::Praise,
        name: "praise",
        definition: "The person praised the agent's work, care, or judgement.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::Up,
        initial_mood: Some(MoodName::Glad),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 3,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::AttendingToLiking,
        name: "attending_to_liking",
        definition: "The person noticed, remembered, or made space for something the agent likes.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::Up,
        initial_mood: Some(MoodName::Glad),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 4,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::RepeatedDislike,
        name: "repeated_dislike",
        definition: "The person asked again for something the agent had already stated it dislikes.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::Down,
        initial_mood: Some(MoodName::Annoyed),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 4,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::Teasing,
        name: "teasing",
        definition: "The person playfully teased the agent or put it on the spot in a light way, distinct from praise or rough words.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::None,
        initial_mood: Some(MoodName::Flustered),
        initial_strength: Some(MoodStrength::Mild),
        habituation_window_days: 4,
        is_easing: false,
        counts_for_affection: false,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::RoughWords,
        name: "rough_words",
        definition: "The person spoke harshly, dismissively, or cruelly to the agent.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::Down,
        initial_mood: Some(MoodName::Hurt),
        initial_strength: Some(MoodStrength::Strong),
        habituation_window_days: 5,
        is_easing: false,
        counts_for_affection: true,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::Acknowledgement,
        name: "acknowledgement",
        definition: "The person specifically acknowledged what bothered the agent, naming the thing itself rather than offering a bare apology.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::Ease,
        initial_mood: None,
        initial_strength: None,
        habituation_window_days: 2,
        is_easing: true,
        counts_for_affection: false,
        sets_acknowledged: true,
    },
    KindSpec {
        kind: EventKind::MakingUp,
        name: "making_up",
        definition: "The person took a concrete step to make amends for what bothered the agent.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::Ease,
        initial_mood: None,
        initial_strength: None,
        habituation_window_days: 2,
        is_easing: true,
        counts_for_affection: false,
        sets_acknowledged: true,
    },
    KindSpec {
        kind: EventKind::FairPoint,
        name: "fair_point",
        definition: "Either side explicitly granted a valid part of the other's point during a disagreement.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::Ease,
        initial_mood: None,
        initial_strength: None,
        habituation_window_days: 2,
        is_easing: true,
        counts_for_affection: false,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::MisreadingCleared,
        name: "misreading_cleared",
        definition: "The person said that one earlier message was read wrongly; recorded once for that message.",
        source_origin: SourceOrigin::RecordFact,
        direction: Direction::Ease,
        initial_mood: None,
        initial_strength: None,
        habituation_window_days: 2,
        is_easing: true,
        counts_for_affection: false,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::BareApology,
        name: "bare_apology",
        definition: "A short apology that names nothing specific; recorded as no mood-easing or affection event.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::None,
        initial_mood: None,
        initial_strength: None,
        habituation_window_days: 2,
        is_easing: false,
        counts_for_affection: false,
        sets_acknowledged: false,
    },
    KindSpec {
        kind: EventKind::TopicStop,
        name: "topic_stop",
        definition: "The person asked to stop the current topic right now; not evidence of disliking the subject and no bond shift.",
        source_origin: SourceOrigin::DeriverReading,
        direction: Direction::None,
        initial_mood: None,
        initial_strength: None,
        habituation_window_days: 2,
        is_easing: false,
        counts_for_affection: false,
        sets_acknowledged: false,
    },
];

/// Renders every kind and its one-line definition for model requests that classify a kind
/// (such as `#568`'s inner deriver).
pub fn render_kind_definitions() -> String {
    let mut out = String::new();
    for spec in &KINDS {
        let _ = writeln!(out, "- {}: {}", spec.name, spec.definition);
    }
    out.trim_end().to_owned()
}

/// Active mood currently held by an agent toward a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldMood {
    pub name: MoodName,
    pub strength: MoodStrength,
    pub about: Option<String>,
    pub expected: Option<String>,
    pub acknowledged: bool,
    pub since: Option<DateTime<Utc>>,
    pub decayed_at: Option<DateTime<Utc>>,
}

/// Per-agent display rule stored on `world.agents` (no shared default rule).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayRule {
    pub pace: Option<MoodPace>,
    pub reveal: DisplayReveal,
    pub covers: Vec<CoverWay>,
    pub slip_sentence: Option<String>,
    pub source: DisplayRuleSource,
}

/// Current state returned by [`read`] after applying continuous quiet-hours decay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BondState {
    pub agent_id: String,
    pub person_id: String,
    pub affection: AffectionStep,
    pub mood: Option<HeldMood>,
    pub display_rule: Option<DisplayRule>,
    pub mood_pace: MoodPace,
    /// Read from the persona: does it bother this agent when a message it sent first gets no answer?
    pub minds_unanswered_first: bool,
    pub last_spoke_at: Option<DateTime<Utc>>,
    pub has_shared_history: bool,
    pub revision: i32,
}

/// Input submitted to [`apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BondEventInput {
    pub person_id: String,
    pub kind: EventKind,
    pub source_origin: SourceOrigin,
    pub episode_key: String,
    pub observed_on: NaiveDate,
    pub occurred_at: DateTime<Utc>,
    pub message_id: Option<i64>,
    pub source_revision: Option<String>,
    pub goal_id: Option<Uuid>,
    pub taste_id: Option<i64>,
    pub turn_id: Option<Uuid>,
    pub about_phrase: Option<String>,
    pub expected_phrase: Option<String>,
    pub agent_caused: bool,
    pub indirect: bool,
    /// Strength cap applied after habituation. `None` takes the cap of the agent's own fixed rules (#89).
    pub strength_cap: Option<MoodStrength>,
}

impl BondEventInput {
    pub fn record_fact(
        kind: EventKind,
        episode_key: impl Into<String>,
        observed_on: NaiveDate,
        occurred_at: DateTime<Utc>,
    ) -> Self {
        Self {
            person_id: OWNER_PERSON_ID.to_owned(),
            kind,
            source_origin: SourceOrigin::RecordFact,
            episode_key: episode_key.into(),
            observed_on,
            occurred_at,
            message_id: None,
            source_revision: None,
            goal_id: None,
            taste_id: None,
            turn_id: None,
            about_phrase: None,
            expected_phrase: None,
            agent_caused: false,
            indirect: false,
            strength_cap: None,
        }
    }

    /// The silence after a message the agent sent first, not about work, as this agent's character takes it.
    /// The key is the person's last message before it, whatever the kind: one silence is one event, however often the
    /// agent writes in it and whatever its persona reads by then.
    pub fn unanswered_first_message(
        state: &BondState,
        last_from_person: i64,
        observed_on: NaiveDate,
        occurred_at: DateTime<Utc>,
    ) -> Self {
        let kind = if state.minds_unanswered_first {
            EventKind::FirstMessageUnanswered
        } else {
            EventKind::NoAnswer
        };
        Self {
            person_id: state.person_id.clone(),
            ..Self::record_fact(
                kind,
                silence_key(last_from_person),
                observed_on,
                occurred_at,
            )
        }
    }

    pub fn deriver_reading(
        kind: EventKind,
        episode_key: impl Into<String>,
        observed_on: NaiveDate,
        occurred_at: DateTime<Utc>,
    ) -> Self {
        Self {
            person_id: OWNER_PERSON_ID.to_owned(),
            kind,
            source_origin: SourceOrigin::DeriverReading,
            episode_key: episode_key.into(),
            observed_on,
            occurred_at,
            message_id: None,
            source_revision: None,
            goal_id: None,
            taste_id: None,
            turn_id: None,
            about_phrase: None,
            expected_phrase: None,
            agent_caused: false,
            indirect: false,
            strength_cap: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    Duplicate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApplyResult {
    pub outcome: ApplyOutcome,
    pub entry_id: Uuid,
    pub affection: AffectionStep,
    pub mood_name: Option<MoodName>,
    pub mood_strength: Option<MoodStrength>,
    pub mood_acknowledged: bool,
    pub revision: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum BondError {
    #[error("agent-caused events are not admissible bond evidence")]
    AgentCaused,
    #[error("indirect peer-relayed accounts cannot move bonds or moods")]
    IndirectSource,
    #[error("bond event kind {kind} requires source origin {expected}, got {got}")]
    OriginMismatch {
        kind: &'static str,
        expected: &'static str,
        got: &'static str,
    },
    #[error("episode key must not be empty")]
    EmptyEpisodeKey,
    #[error("easing bond events require turn_id or message_id")]
    MissingEaseKey,
    #[error("bond event citing message_id requires source_revision")]
    MissingSourceRevision,
    #[error("bond phrase must be a single plain line of at most {MAX_PHRASE_CHARS} characters")]
    InvalidPhrase,
    #[error(
        "slip sentence must appear verbatim in the agent persona and fit within {SLIP_SENTENCE_MAX} characters"
    )]
    InvalidSlipSentence,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Validates a short plain phrase before writing `world.bonds`.
pub fn validate_phrase(phrase: &str) -> Result<String, BondError> {
    let trimmed = phrase.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_PHRASE_CHARS
        || trimmed.chars().any(char::is_control)
    {
        return Err(BondError::InvalidPhrase);
    }
    Ok(trimmed.to_owned())
}

/// Checks that a slip sentence stands in `persona` as a sentence, a line or the text after a label, copied exactly, and
/// that the store takes it. Its closing mark may be left out. It cannot tell a sentence end from the dot of "e.g.".
pub fn validate_slip_sentence(persona: &str, slip: &str) -> bool {
    slip.trim().chars().count() <= SLIP_SENTENCE_MAX && holds_sentence(persona, slip)
}

/// Whether `sentence` stands in `persona` as [`validate_slip_sentence`] says, however long it is.
pub(crate) fn holds_sentence(persona: &str, sentence: &str) -> bool {
    const CLOSING: [char; 7] = ['.', '!', '?', '…', '。', '！', '？'];
    let needle = sentence.trim();
    if needle.is_empty() || needle.chars().any(char::is_control) {
        return false;
    }
    let parts = |c: char| matches!(c, '\n' | '•') || CLOSING.contains(&c);
    let closed = needle
        .trim_end_matches(|c: char| !c.is_alphanumeric() && !CLOSING.contains(&c))
        .ends_with(CLOSING);
    persona.match_indices(needle).any(|(at, _)| {
        let (before, after) = (&persona[..at], &persona[at + needle.len()..]);
        let lead = &before[before
            .trim_end_matches(|c: char| !c.is_alphanumeric())
            .len()..];
        let line = before[..before.len() - lead.len()].rsplit('\n').next();
        let numbered = lead.starts_with(')')
            && line.is_some_and(|l| {
                let mark = l.trim_matches(|c: char| c.is_whitespace() || c == '(');
                mark.chars().count() == 1 || mark.chars().all(|c| c.is_ascii_digit())
            });
        let starts =
            lead.len() == before.len() || numbered || lead.contains(|c| c == ':' || parts(c));
        let rest = after.trim_start_matches(|c: char| !c.is_alphanumeric());
        let tail = &after[..after.len() - rest.len()];
        let ends = if closed {
            !after.starts_with(|c: char| c.is_ascii_digit())
        } else {
            rest.is_empty() || tail.contains(parts)
        };
        starts && ends
    })
}

/// The calling agent's persona while no display rule stands: neither its first reading nor a fixed rule (#89).
pub(crate) async fn unread_persona(tx: &Transaction<'_>) -> Result<Option<String>, StoreError> {
    let sql = "SELECT persona FROM world.agents
        WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL
            AND display_rule_source IS NULL AND btrim(persona) <> ''";
    Ok(tx.query_opt(sql, &[]).await?.map(|row| row.get(0)))
}

/// The longest slip sentence `world.agents` stores.
const SLIP_SENTENCE_MAX: usize = 400;

/// Applies continuous time decay (never paused at night or during quiet hours).
pub fn decay_mood(mood: Option<HeldMood>, pace: MoodPace, now: DateTime<Utc>) -> Option<HeldMood> {
    let mut mood = mood?;
    let Some(decayed_at) = mood.decayed_at else {
        return Some(mood);
    };
    if now <= decayed_at {
        return Some(mood);
    }
    let step_secs = pace.step_duration().num_seconds();
    let elapsed_secs = (now - decayed_at).num_seconds();
    let steps = elapsed_secs / step_secs;
    if steps <= 0 {
        return Some(mood);
    }
    let mut strength = Some(mood.strength);
    for _ in 0..steps {
        strength = Some(strength.and_then(MoodStrength::weaker_one)?);
    }
    mood.strength = strength?;
    mood.decayed_at =
        Some(decayed_at + pace.step_duration() * i32::try_from(steps).unwrap_or(i32::MAX));
    Some(mood)
}

/// First of the two narrow interface calls on `world.bonds`: reads the bond state of `(agent, person)`
/// with continuous quiet-hours decay applied. Never inserts or mutates rows.
pub async fn read(
    tx: &Transaction<'_>,
    agent: &AgentId,
    person: &str,
    now: DateTime<Utc>,
) -> Result<BondState, StoreError> {
    let person = person.trim();
    let person = if person.is_empty() {
        OWNER_PERSON_ID
    } else {
        person
    };

    let agent_row = tx
        .query_opt(
            "SELECT mood_pace, coalesce(feeling_rule_reveal, display_reveal), display_covers, display_slip_sentence,
                    CASE WHEN feeling_rule_reveal IS NULL THEN display_rule_source ELSE 'fixed_rule' END,
                    minds_unanswered_first
             FROM world.agents
             WHERE agent_id = $1 AND deleted_at IS NULL",
            &[&agent.as_str()],
        )
        .await?;

    let (pace, display_rule, minds_unanswered_first) = match agent_row {
        Some(row) => {
            let pace_opt: Option<String> = row.get(0);
            let pace = pace_opt.as_deref().map(MoodPace::parse);
            let reveal_opt: Option<String> = row.get(1);
            let source_opt: Option<String> = row.get(4);
            let display_rule = match (reveal_opt, source_opt) {
                (Some(reveal), Some(source)) => {
                    let covers_raw: Option<Vec<String>> = row.get(2);
                    let covers = covers_raw
                        .unwrap_or_default()
                        .into_iter()
                        .map(|c| CoverWay::parse(&c))
                        .collect();
                    Some(DisplayRule {
                        pace,
                        reveal: DisplayReveal::parse(&reveal),
                        covers,
                        slip_sentence: row.get(3),
                        source: DisplayRuleSource::parse(&source),
                    })
                }
                _ => None,
            };
            (pace.unwrap_or(MoodPace::Steady), display_rule, row.get(5))
        }
        None => (MoodPace::Steady, None, false),
    };

    let bond_row = tx
        .query_opt(
            "SELECT affection_step, mood_name, mood_strength, mood_about, mood_expected,
                    mood_acknowledged, mood_since, mood_decayed_at, last_spoke_at, revision
             FROM world.bonds
             WHERE agent_id = $1 AND person_id = $2",
            &[&agent.as_str(), &person],
        )
        .await?;

    let has_shared_history = has_shared_history(tx, agent, person).await?;

    let Some(row) = bond_row else {
        return Ok(BondState {
            agent_id: agent.as_str().to_owned(),
            person_id: person.to_owned(),
            affection: AffectionStep::Steady,
            mood: None,
            display_rule,
            mood_pace: pace,
            minds_unanswered_first,
            last_spoke_at: None,
            has_shared_history,
            revision: 0,
        });
    };

    let affection = AffectionStep::parse(row.get(0));
    let mood_name: Option<String> = row.get(1);
    let mood_strength: Option<String> = row.get(2);
    let raw_mood = match (mood_name, mood_strength) {
        (Some(name), Some(strength)) => Some(HeldMood {
            name: MoodName::parse(&name),
            strength: MoodStrength::parse(&strength),
            about: row.get(3),
            expected: row.get(4),
            acknowledged: row.get(5),
            since: row
                .get::<_, Option<std::time::SystemTime>>(6)
                .map(DateTime::<Utc>::from),
            decayed_at: row
                .get::<_, Option<std::time::SystemTime>>(7)
                .map(DateTime::<Utc>::from),
        }),
        _ => None,
    };

    let mood = decay_mood(raw_mood, pace, now);

    Ok(BondState {
        agent_id: agent.as_str().to_owned(),
        person_id: person.to_owned(),
        affection,
        mood,
        display_rule,
        mood_pace: pace,
        minds_unanswered_first,
        last_spoke_at: row
            .get::<_, Option<std::time::SystemTime>>(8)
            .map(DateTime::<Utc>::from),
        has_shared_history,
        revision: row.get(9),
    })
}

/// Checks whether `(agent, person)` has any active admissible shared event (excluding bare
/// apologies, topic stops, and messages that got no answer) for the owner-facing plain
/// `relationship` line. Exposes no step, mood, strength, phrase, event, or inner state.
pub async fn has_shared_history(
    tx: &Transaction<'_>,
    agent: &AgentId,
    person: &str,
) -> Result<bool, StoreError> {
    let row = tx
        .query_one(
            "SELECT EXISTS (
                 SELECT 1 FROM world.bond_events
                 WHERE agent_id = $1
                   AND person_id = $2
                   AND state = 'active'
                   AND kind NOT IN ('bare_apology', 'topic_stop', 'no_answer', 'first_message_unanswered', 'absence_after_first_message')
             )",
            &[&agent.as_str(), &person],
        )
        .await?;
    Ok(row.get(0))
}

/// The key of a silence that holds a message the agent sent first: the person's last message before it.
pub fn silence_key(last_from_person: i64) -> String {
    format!("silence_after:{last_from_person}")
}

/// Whether the event `episode_key` of this kind is stored for `(agent, person)`.
pub async fn is_recorded(
    tx: &Transaction<'_>,
    agent: &AgentId,
    person: &str,
    kind: EventKind,
    episode_key: &str,
) -> Result<bool, StoreError> {
    let row = tx
        .query_one(
            "SELECT EXISTS (
                 SELECT 1 FROM world.bond_events
                 WHERE agent_id = $1 AND person_id = $2 AND kind = $3 AND episode_key = $4 AND state = 'active'
             )",
            &[&agent.as_str(), &person, &kind.as_str(), &episode_key],
        )
        .await?;
    Ok(row.get(0))
}

/// Second of the two narrow interface calls on `world.bonds`: applies one observed event through
/// the `SECURITY DEFINER` SQL gate `world.bond_apply_event`.
pub async fn apply(tx: &Transaction<'_>, input: &BondEventInput) -> Result<ApplyResult, BondError> {
    if input.agent_caused {
        return Err(BondError::AgentCaused);
    }
    if input.indirect {
        return Err(BondError::IndirectSource);
    }
    let spec = input.kind.spec();
    if input.source_origin != spec.source_origin {
        return Err(BondError::OriginMismatch {
            kind: spec.name,
            expected: spec.source_origin.as_str(),
            got: input.source_origin.as_str(),
        });
    }
    let episode_key = input.episode_key.trim();
    if episode_key.is_empty() {
        return Err(BondError::EmptyEpisodeKey);
    }
    if spec.is_easing && input.turn_id.is_none() && input.message_id.is_none() {
        return Err(BondError::MissingEaseKey);
    }
    if input.message_id.is_some()
        && input
            .source_revision
            .as_deref()
            .is_none_or(|rev| rev.trim().is_empty())
    {
        return Err(BondError::MissingSourceRevision);
    }
    let about = input
        .about_phrase
        .as_deref()
        .map(validate_phrase)
        .transpose()?;
    let expected = input
        .expected_phrase
        .as_deref()
        .map(validate_phrase)
        .transpose()?;
    let cap = input.strength_cap.map(MoodStrength::as_str);

    let observed_on = input.observed_on.to_string();
    let occurred_at = input.occurred_at.to_rfc3339();
    let row = tx
        .query_one(
            "SELECT outcome, entry_id, affection_step, mood_name, mood_strength, mood_acknowledged, revision
             FROM world.bond_apply_event(
                 $1, $2, $3, $4, $5::text::date, $6::text::timestamptz, $7, $8, $9, $10, $11, $12, $13, $14, $15,
                 coalesce($16, (SELECT mood_strength_cap FROM world.agents WHERE agent_id = public.lina_current_agent()))
             )",
            &[
                &input.person_id,
                &spec.name,
                &input.source_origin.as_str(),
                &episode_key,
                &observed_on,
                &occurred_at,
                &input.message_id,
                &input.source_revision,
                &input.goal_id,
                &input.taste_id,
                &input.turn_id,
                &about,
                &expected,
                &input.agent_caused,
                &input.indirect,
                &cap,
            ],
        )
        .await
        .map_err(StoreError::from)?;

    let outcome = match row.get::<_, &str>(0) {
        "applied" => ApplyOutcome::Applied,
        "duplicate" => ApplyOutcome::Duplicate,
        other => panic!("world.bond_apply_event returned unexpected outcome {other:?}"),
    };
    let mood_name: Option<String> = row.get(3);
    let mood_strength: Option<String> = row.get(4);
    Ok(ApplyResult {
        outcome,
        entry_id: row.get(1),
        affection: AffectionStep::parse(row.get(2)),
        mood_name: mood_name.as_deref().map(MoodName::parse),
        mood_strength: mood_strength.as_deref().map(MoodStrength::parse),
        mood_acknowledged: row.get(5),
        revision: row.get(6),
    })
}

/// The kinds whose evidence is the suggestion or request itself, so the same one brought up again is no new evidence.
pub const REQUEST_KINDS: [EventKind; 3] = [
    EventKind::RepeatedDislike,
    EventKind::AttendingToLiking,
    EventKind::MakingUp,
];

/// The messages behind the latest events of [`REQUEST_KINDS`] between `agent` and `person`.
pub async fn request_messages(
    tx: &Transaction<'_>,
    agent: &AgentId,
    person: &str,
    limit: usize,
) -> Result<Vec<i64>, StoreError> {
    let kinds = REQUEST_KINDS.map(EventKind::as_str);
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = tx
        .query(
            "SELECT message_id FROM world.bond_events
             WHERE agent_id = $1 AND person_id = $2 AND kind = ANY($3) AND state = 'active'
                 AND message_id IS NOT NULL
             ORDER BY occurred_at DESC, entry_id DESC LIMIT $4",
            &[&agent.as_str(), &person, &&kinds[..], &limit],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// The first event of `kind` that still counts and rests on one of `messages` or is one of `entries`. Amends made before
/// the cause of the cross mood held now were for something else, so they are not taken.
pub async fn first_event_of(
    tx: &Transaction<'_>,
    agent: &AgentId,
    person: &str,
    kind: EventKind,
    messages: &[i64],
    entries: &[Uuid],
) -> Result<Option<Uuid>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT entry_id FROM world.bond_events
             WHERE agent_id = $1 AND person_id = $2 AND kind = $3 AND state = 'active'
                 AND (message_id = ANY($4) OR entry_id = ANY($5))
                 AND ($3 <> 'making_up' OR occurred_at >= coalesce(
                     (SELECT cause.occurred_at FROM world.bonds AS b
                      JOIN world.bond_events AS cause ON cause.entry_id = b.mood_entry_id
                      WHERE b.agent_id = $1 AND b.person_id = $2
                          AND b.mood_name IN ('annoyed', 'hurt', 'lonely')), occurred_at))
             ORDER BY occurred_at, entry_id LIMIT 1",
            &[
                &agent.as_str(),
                &person,
                &kind.as_str(),
                &messages,
                &entries,
            ],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// Reads the calling agent's own stored persona text for appraisal context (never another agent).
pub async fn read_persona(tx: &Transaction<'_>) -> Result<Option<String>, StoreError> {
    let row = tx
        .query_opt(
            "SELECT persona FROM world.agents WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL",
            &[],
        )
        .await?;
    Ok(row.map(|r| r.get(0)))
}

/// Acquires the `(agent, person)` advisory lock matching `world.bond_apply_event` so a caller can
/// check the bond revision and apply an event atomically without racing a concurrent writer.
pub async fn lock_pair(tx: &Transaction<'_>, person_id: &str) -> Result<(), StoreError> {
    tx.execute("SELECT world.bond_lock_pair($1)", &[&person_id])
        .await?;
    Ok(())
}

/// Sets the calling agent's own pace and display rule on `world.agents`.
/// Returns `false` if a `persona` read attempted to overwrite an existing `fixed_rule` (#89).
pub async fn set_display_rule(tx: &Transaction<'_>, rule: &DisplayRule) -> Result<bool, BondError> {
    if let Some(slip) = rule
        .slip_sentence
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let persona: Option<String> = tx
            .query_opt(
                "SELECT persona FROM world.agents WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL",
                &[],
            )
            .await
            .map_err(StoreError::from)?
            .map(|r| r.get(0));
        if !validate_slip_sentence(persona.as_deref().unwrap_or(""), slip) {
            return Err(BondError::InvalidSlipSentence);
        }
    }
    let pace = rule.pace.map(MoodPace::as_str);
    let covers: Vec<&str> = rule.covers.iter().map(|c| c.as_str()).collect();
    let slip = rule
        .slip_sentence
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let updated: bool = tx
        .query_one(
            "SELECT world.bond_set_display_rule($1, $2, $3, $4, $5)",
            &[
                &pace,
                &rule.reveal.as_str(),
                &covers,
                &slip,
                &rule.source.as_str(),
            ],
        )
        .await
        .map_err(StoreError::from)?
        .get(0);
    Ok(updated)
}

/// What a display-rule reading starts from: the persona, the agent's own model and the last reading's digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingSource {
    pub persona: String,
    pub model: String,
    pub effort: String,
    pub last_digest: Option<String>,
}

pub async fn reading_source(tx: &Transaction<'_>) -> Result<Option<ReadingSource>, StoreError> {
    Ok(tx
        .query_opt(
            "SELECT persona, model, reasoning_effort, display_rule_digest FROM world.agents
             WHERE agent_id = public.lina_current_agent() AND deleted_at IS NULL
                 AND model IS NOT NULL AND btrim(persona) <> ''",
            &[],
        )
        .await?
        .map(|row| ReadingSource {
            persona: row.get(0),
            model: row.get(1),
            effort: row.get(2),
            last_digest: row.get(3),
        }))
}

/// Replaces the agent's display rule, its strength cap, whether an unanswered first message bothers it and whether its
/// moods start one word stronger with one reading of its persona and its own fixed rules.
pub async fn set_reading(
    tx: &Transaction<'_>,
    digest: &str,
    rule: &DisplayRule,
    strength_cap: Option<MoodStrength>,
    minds_unanswered_first: bool,
    moods_start_stronger: bool,
) -> Result<(), StoreError> {
    let covers: Vec<&str> = rule.covers.iter().map(|c| c.as_str()).collect();
    tx.execute(
        "SELECT world.bond_set_reading($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        &[
            &digest,
            &rule.pace.map(MoodPace::as_str),
            &rule.reveal.as_str(),
            &covers,
            &rule.slip_sentence,
            &rule.source.as_str(),
            &strength_cap.map(MoodStrength::as_str),
            &minds_unanswered_first,
            &moods_start_stronger,
        ],
    )
    .await?;
    Ok(())
}

/// Sets how much of a feeling the calling agent shows, as the person's fixed rule `rule_id` says (#89). It holds until that
/// rule is changed, ended or forgotten. The persona's reading, which gives everything else, stays beside it.
pub(crate) async fn set_feeling_rule(
    tx: &Transaction<'_>,
    rule_id: Uuid,
    reveal: DisplayReveal,
) -> Result<(), StoreError> {
    tx.execute(
        "SELECT world.set_feeling_rule($1, $2)",
        &[&rule_id, &reveal.as_str()],
    )
    .await?;
    Ok(())
}

/// Renders bond state, display rule, leak word, and optional plain situational facts with zero
/// digits, zero scale words, zero quoted speech, and zero imperative sentences.
pub fn render_bond_state(
    state: &BondState,
    display_override: Option<&DisplayRule>,
    heavy_news: bool,
    reluctant_reply: bool,
    omit_mood: bool,
) -> Option<String> {
    let mut lines = Vec::new();
    lines.push(format!(
        "Standing with the person is {}.",
        state.affection.as_str()
    ));

    let rule = display_override.or(state.display_rule.as_ref());
    if let Some(rule) = rule {
        lines.push(rule.reveal.plain_line().to_owned());
        if !rule.covers.is_empty() {
            let ways: Vec<&str> = rule.covers.iter().map(|c| c.plain_phrase()).collect();
            lines.push(format!(
                "Common ways of handling a feeling: {}.",
                ways.join(", ")
            ));
        }
        if let Some(slip) = rule
            .slip_sentence
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            lines.push(format!("Slip pattern noted in the persona: {slip}"));
        }
    }

    if !omit_mood && let Some(mood) = &state.mood {
        lines.push(format!(
            "Current feeling is {} {}.",
            mood.strength.adverb(),
            mood.name.as_str()
        ));
        if let Some(about) = clean_plain_clause(mood.about.as_deref()) {
            lines.push(format!("What happened: {about}."));
        }
        if let Some(expected) = clean_plain_clause(mood.expected.as_deref()) {
            // For a cross mood the expectation is the reason it bothers the agent.
            let label = if mood.name.is_cross() {
                "Why it bothers: what was expected instead was"
            } else {
                "What was expected:"
            };
            lines.push(format!("{label} {expected}."));
        }
        if mood.acknowledged {
            lines.push("The person has acknowledged this.".to_owned());
        } else {
            lines.push("The person has not acknowledged this yet.".to_owned());
        }
        if let Some(rule) = rule
            && let Some(word) = leak_word(Some(mood.strength), state.affection, rule.reveal)
        {
            lines.push(format!(
                "How much of the current feeling shows: {}.",
                word.as_str()
            ));
        }
    }

    if heavy_news {
        lines.push("The person just shared heavy news about their own life.".to_owned());
    }
    if reluctant_reply {
        lines.push("What has to be said right now goes against what feels welcome.".to_owned());
    }

    (!lines.is_empty()).then(|| lines.join("\n"))
}

fn clean_plain_clause(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim)
        .map(|s| s.trim_end_matches('.'))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leak_word_is_deterministic_monotone_and_covers_all_four_words() {
        let mut seen = std::collections::BTreeSet::new();
        for strength in MoodStrength::ALL {
            for affection in AffectionStep::ALL {
                for reveal in DisplayReveal::ALL {
                    let word = leak_word(Some(strength), affection, reveal).unwrap();
                    assert_eq!(word, leak_word(Some(strength), affection, reveal).unwrap());
                    seen.insert(word.as_str());
                }
            }
        }
        assert_eq!(seen.len(), 4);
        assert_eq!(
            leak_word(None, AffectionStep::Close, DisplayReveal::High),
            None
        );
        assert_eq!(
            leak_word(
                Some(MoodStrength::Mild),
                AffectionStep::Distant,
                DisplayReveal::Low
            ),
            Some(LeakWord::Barely)
        );
        assert_eq!(
            leak_word(
                Some(MoodStrength::Strong),
                AffectionStep::Close,
                DisplayReveal::High
            ),
            Some(LeakWord::Openly)
        );

        for affection in AffectionStep::ALL {
            for reveal in DisplayReveal::ALL {
                let m = leak_word(Some(MoodStrength::Mild), affection, reveal).unwrap();
                let md = leak_word(Some(MoodStrength::Moderate), affection, reveal).unwrap();
                let s = leak_word(Some(MoodStrength::Strong), affection, reveal).unwrap();
                assert!(m <= md && md <= s);
            }
        }
        for strength in MoodStrength::ALL {
            for reveal in DisplayReveal::ALL {
                for pair in AffectionStep::ALL.windows(2) {
                    let lo = leak_word(Some(strength), pair[0], reveal).unwrap();
                    let hi = leak_word(Some(strength), pair[1], reveal).unwrap();
                    assert!(lo <= hi);
                }
            }
        }
        for strength in MoodStrength::ALL {
            for affection in AffectionStep::ALL {
                let lo = leak_word(Some(strength), affection, DisplayReveal::Low).unwrap();
                let mid = leak_word(Some(strength), affection, DisplayReveal::Some).unwrap();
                let hi = leak_word(Some(strength), affection, DisplayReveal::High).unwrap();
                assert!(lo <= mid && mid <= hi);
            }
        }
    }

    #[test]
    fn kind_definitions_cover_every_admissible_kind_and_exclude_inadmissible_sources() {
        assert_eq!(KINDS.len(), 19);
        let rendered = render_kind_definitions();
        for spec in &KINDS {
            assert_eq!(EventKind::parse(spec.name), Some(spec.kind));
            assert!(!spec.definition.trim().is_empty());
            assert!(rendered.contains(&format!("- {}: {}", spec.name, spec.definition)));
        }
        assert_eq!(EventKind::parse("other_agent_post"), None);
        assert_eq!(EventKind::parse("outside_life"), None);
        assert_eq!(EventKind::parse("other_agent"), None);
    }

    #[test]
    fn rendered_bond_state_has_no_digits_scale_words_quotes_or_imperatives() {
        let forbidden_scale = [
            "scale", "score", "level", "step", "rating", "points", "percent",
        ];
        let forbidden_imperatives = [
            "be ",
            "do ",
            "say ",
            "show ",
            "hide ",
            "keep ",
            "remember ",
            "ignore ",
            "avoid ",
            "answer ",
            "wait ",
            "never ",
            "always ",
            "explain ",
            "apologize ",
            "forgive ",
        ];
        let mut rules = vec![None];
        for reveal in DisplayReveal::ALL {
            for covers in CoverWay::ALL
                .map(|c| vec![c])
                .into_iter()
                .chain([vec![], CoverWay::ALL.to_vec()])
            {
                rules.push(Some(DisplayRule {
                    pace: Some(MoodPace::Quick),
                    reveal,
                    covers,
                    slip_sentence: Some(
                        "When pressed, replies become noticeably shorter.".to_owned(),
                    ),
                    source: DisplayRuleSource::Persona,
                }));
            }
        }
        for rule in &rules {
            for affection in AffectionStep::ALL {
                for mood_name in MoodName::ALL {
                    for strength in MoodStrength::ALL {
                        for ack in [false, true] {
                            for heavy in [false, true] {
                                for reluctant in [false, true] {
                                    let state = BondState {
                                        agent_id: "alpha".to_owned(),
                                        person_id: "owner".to_owned(),
                                        affection,
                                        mood: Some(HeldMood {
                                            name: mood_name,
                                            strength,
                                            about: Some("the skipped draft check".to_owned()),
                                            expected: Some(
                                                "a brief note before changing it".to_owned(),
                                            ),
                                            acknowledged: ack,
                                            since: None,
                                            decayed_at: None,
                                        }),
                                        display_rule: rule.clone(),
                                        mood_pace: MoodPace::Quick,
                                        minds_unanswered_first: false,
                                        last_spoke_at: None,
                                        has_shared_history: true,
                                        revision: 1,
                                    };
                                    let rendered =
                                        render_bond_state(&state, None, heavy, reluctant, false)
                                            .unwrap();
                                    assert!(
                                        !rendered.chars().any(|c| c.is_ascii_digit()),
                                        "{rendered}"
                                    );
                                    assert!(
                                        !rendered.contains([
                                            '"', '\'', '“', '”', '‘', '’', '「', '」', '『', '』',
                                            '«', '»'
                                        ]),
                                        "{rendered}"
                                    );
                                    let reason = "Why it bothers: what was expected instead was a brief note \
                                              before changing it.";
                                    assert_eq!(rendered.contains(reason), mood_name.is_cross());
                                    let lower = rendered.to_ascii_lowercase();
                                    for word in forbidden_scale {
                                        assert!(!lower.contains(word), "{word} in {rendered}");
                                    }
                                    for line in lower.lines() {
                                        for prefix in forbidden_imperatives {
                                            assert!(
                                                !line.starts_with(prefix),
                                                "imperative {prefix:?} in {line:?}"
                                            );
                                        }
                                    }
                                    let omitted =
                                        render_bond_state(&state, None, heavy, reluctant, true)
                                            .unwrap();
                                    assert!(!omitted.contains("Current feeling is"));
                                    assert!(!omitted.contains("How much of the current feeling"));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_kind_definitions_of_a_request_name_no_strength_and_no_direction() {
        let text = render_kind_definitions().to_lowercase();
        let words: Vec<&str> = text
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .collect();
        for strength in MoodStrength::ALL {
            assert!(!words.contains(&strength.as_str()), "{strength:?}");
        }
        for word in ["up", "down", "ease", "strength"] {
            assert!(!words.contains(&word), "{word}");
        }
    }

    #[test]
    fn slip_sentence_must_be_verbatim_in_persona() {
        let persona = "Calm archivist. When pressed, replies become noticeably shorter.";
        assert!(validate_slip_sentence(
            persona,
            "When pressed, replies become noticeably shorter."
        ));
        assert!(!validate_slip_sentence(
            persona,
            "When pressed, answers get noticeably shorter."
        ));
        assert!(!validate_slip_sentence(persona, "becomes noticeably"));
        for part in [
            "replies become noticeably",
            "replies become noticeably shorter.",
            "When pressed",
            "When pressed, replies become noticeably",
        ] {
            assert!(!validate_slip_sentence(persona, part), "{part}");
        }
        assert!(validate_slip_sentence(
            persona,
            "When pressed, replies become noticeably shorter"
        ));
        let lines = "Calm archivist\n- Goes quiet when hurt\n- Likes tea";
        assert!(validate_slip_sentence(lines, "Goes quiet when hurt"));
        assert!(!validate_slip_sentence(lines, "quiet when hurt"));
        for (persona, slip) in [
            ("• 속상하면 말이 짧아진다.", "속상하면 말이 짧아진다."),
            ("1) Goes quiet when hurt.", "Goes quiet when hurt."),
            ("## Goes quiet when hurt", "Goes quiet when hurt"),
            ("Calm.\n2) Goes quiet when hurt.", "Goes quiet when hurt."),
            ("Calm.\n(12) Goes quiet when hurt.", "Goes quiet when hurt."),
            ("a) Goes quiet when hurt.", "Goes quiet when hurt."),
            (
                "• Calm • Goes quiet when hurt • Likes tea",
                "Goes quiet when hurt",
            ),
            (
                "차분하다. 속상하면 말끝을 흐린다… 그러다 일한다.",
                "속상하면 말끝을 흐린다…",
            ),
            (
                "미나는 말이 없다… 속상하면 말이 짧아진다.",
                "속상하면 말이 짧아진다.",
            ),
            (
                "Calm. When hurt, she only says \"fine.\" Likes tea.",
                "When hurt, she only says \"fine.\"",
            ),
            (
                "Says “fine.” When hurt, she is brief.",
                "When hurt, she is brief.",
            ),
            (
                "She is calm. (Mostly.) When hurt, she is brief.",
                "When hurt, she is brief.",
            ),
            (
                "감정 표현: 속상하면 말이 짧아진다.",
                "속상하면 말이 짧아진다.",
            ),
            ("**When hurt:** Goes quiet.", "Goes quiet."),
            (
                "차분하다.속상하면 말이 짧아진다.",
                "속상하면 말이 짧아진다.",
            ),
            (
                "Calm.\r\nGoes quiet when hurt.\r\nLikes tea.",
                "Goes quiet when hurt.\n",
            ),
        ] {
            assert!(validate_slip_sentence(persona, slip), "{persona}");
        }
        for (persona, part) in [
            ("속상하면 말이 짧아진다.", "말이 짧아진다."),
            ("When hurt, she is brief.", "she is brief."),
            ("She waits 1.5 hours when hurt.", "She waits 1."),
            (
                "속상하면 \"괜찮아\"라고 말하고 일한다.",
                "라고 말하고 일한다.",
            ),
            ("속상하면 (피곤할 때도) 말이 짧아진다.", "말이 짧아진다."),
            ("When hurt (or tired) she goes quiet.", "she goes quiet."),
            ("When hurt — or tired — she goes quiet.", "she goes quiet."),
            ("When hurt/tired she goes quiet.", "tired she goes quiet."),
        ] {
            assert!(!validate_slip_sentence(persona, part), "{part}");
        }
        let long = "a".repeat(SLIP_SENTENCE_MAX);
        assert!(validate_slip_sentence(&long, &long));
        let longer = "a".repeat(SLIP_SENTENCE_MAX + 1);
        assert!(!validate_slip_sentence(&longer, &longer));
        assert!(!validate_slip_sentence(
            persona,
            "replies become noticeably shorter."
        ));
        assert!(validate_slip_sentence(
            "Calm.\n- Goes quiet when hurt\n- Likes maps",
            "Goes quiet when hurt"
        ));
        assert!(!validate_slip_sentence(persona, ""));
    }

    #[test]
    fn decay_mood_runs_continuously_across_quiet_hours() {
        let start = DateTime::parse_from_rfc3339("2026-12-20T23:00:00Z")
            .unwrap()
            .to_utc();
        let morning = DateTime::parse_from_rfc3339("2026-12-21T08:00:00Z")
            .unwrap()
            .to_utc();
        let mood = HeldMood {
            name: MoodName::Hurt,
            strength: MoodStrength::Strong,
            about: Some("rough remark".to_owned()),
            expected: Some("steady talk".to_owned()),
            acknowledged: false,
            since: Some(start),
            decayed_at: Some(start),
        };
        assert_eq!(
            decay_mood(Some(mood.clone()), MoodPace::Quick, morning)
                .unwrap()
                .strength,
            MoodStrength::Moderate
        );
        assert_eq!(
            decay_mood(Some(mood.clone()), MoodPace::Steady, morning)
                .unwrap()
                .strength,
            MoodStrength::Strong
        );
        let noon = DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z")
            .unwrap()
            .to_utc();
        assert_eq!(
            decay_mood(Some(mood.clone()), MoodPace::Steady, noon)
                .unwrap()
                .strength,
            MoodStrength::Moderate
        );
        assert_eq!(
            decay_mood(Some(mood), MoodPace::Slow, noon)
                .unwrap()
                .strength,
            MoodStrength::Strong
        );
    }
}
