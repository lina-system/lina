//! Gate-managed per-agent talking style lines learned from the person (`docs/core/pages.md`, lina#564).
//!
//! Spoken style lines keep the person's own sentence(s) verbatim (verified via `own_words`), with
//! applicability kept as structured context fields rendered in fixed wording. Behavioral observations
//! (such as short replies to long ones or no answer to a list) never carry model-written text: they
//! store a fixed `BehaviorCode` rendered only as one of the core's fixed sentences.
//!
//! Adoption uses the same episode gate as tastes (`world.tastes`, #96): 3+ independent conversations
//! over 2+ distinct days with no contrary conversation promote `candidate -> adopted`. Forgetting a
//! style line removes it through the `forget` path and keeps its hash permanently so it is never
//! proposed again, without touching `world.tastes`.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::memory::own_words;
use crate::store::{StoreError, Transaction};

/// Heading for the frozen style block placed immediately after fixed rules in app conversations.
pub const HEADING: &str = "## How the person likes to be talked to";

/// Fixed sentence introducing the frozen style block.
pub const INTRO: &str = "Learned talking style for this person. Follow a line only when its condition holds now; skip it when it does not. This never overrides fixed rules, asking a judgement in full, or doing work that matters in full:";

/// Maximum Unicode character length of the frozen talking-style block.
pub const FROZEN_BLOCK_CAP: usize = 1_200;

/// Maximum Unicode character length of a single verbatim owner style sentence.
pub const MAX_STATEMENT_CHARS: usize = 300;

/// Core-owned fixed sentences for style learned from how the person answers (never model prose).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BehaviorCode {
    BriefReplies,
    DetailedReplies,
    AvoidLists,
    FollowUpQuestions,
}

impl BehaviorCode {
    pub const ALL: [Self; 4] = [
        Self::BriefReplies,
        Self::DetailedReplies,
        Self::AvoidLists,
        Self::FollowUpQuestions,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::BriefReplies => "brief_replies",
            Self::DetailedReplies => "detailed_replies",
            Self::AvoidLists => "avoid_lists",
            Self::FollowUpQuestions => "follow_up_questions",
        }
    }

    pub fn fixed_sentence(self) -> &'static str {
        match self {
            Self::BriefReplies => "Keep replies brief.",
            Self::DetailedReplies => "Give fuller, more conversational replies.",
            Self::AvoidLists => "Prefer prose over bulleted lists.",
            Self::FollowUpQuestions => "Feel free to ask a follow-up question back.",
        }
    }

    fn parse(raw: &str) -> Self {
        match raw {
            "brief_replies" => Self::BriefReplies,
            "detailed_replies" => Self::DetailedReplies,
            "avoid_lists" => Self::AvoidLists,
            "follow_up_questions" => Self::FollowUpQuestions,
            other => panic!("DB CHECK enforces behavior_code, got {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalContext {
    #[default]
    Any,
    GoalRunning,
    NoGoal,
}

impl GoalContext {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::GoalRunning => "goal_running",
            Self::NoGoal => "no_goal",
        }
    }

    pub fn phrase(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::GoalRunning => Some("while a goal is running"),
            Self::NoGoal => Some("when no goal is running"),
        }
    }

    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        match raw {
            "any" => Ok(Self::Any),
            "goal_running" => Ok(Self::GoalRunning),
            "no_goal" => Ok(Self::NoGoal),
            _ => Err("context_goal must be one of: any, goal_running, no_goal"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimeContext {
    #[default]
    Any,
    Morning,
    Afternoon,
    Evening,
    Night,
}

impl TimeContext {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Morning => "morning",
            Self::Afternoon => "afternoon",
            Self::Evening => "evening",
            Self::Night => "night",
        }
    }

    pub fn phrase(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::Morning => Some("in the morning"),
            Self::Afternoon => Some("in the afternoon"),
            Self::Evening => Some("in the evening"),
            Self::Night => Some("at night"),
        }
    }

    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        match raw {
            "any" => Ok(Self::Any),
            "morning" => Ok(Self::Morning),
            "afternoon" => Ok(Self::Afternoon),
            "evening" => Ok(Self::Evening),
            "night" => Ok(Self::Night),
            _ => Err("context_time must be one of: any, morning, afternoon, evening, night"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StateContext {
    #[default]
    Any,
    AfterHardDay,
}

impl StateContext {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::AfterHardDay => "after_hard_day",
        }
    }

    pub fn phrase(self) -> Option<&'static str> {
        match self {
            Self::Any => None,
            Self::AfterHardDay => Some("after a hard day"),
        }
    }

    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        match raw {
            "any" => Ok(Self::Any),
            "after_hard_day" => Ok(Self::AfterHardDay),
            _ => Err("context_state must be one of: any, after_hard_day"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleContext {
    #[serde(default)]
    pub goal: GoalContext,
    #[serde(default)]
    pub time: TimeContext,
    #[serde(default)]
    pub state: StateContext,
}

impl StyleContext {
    /// Formats the structured context fields using core-owned fixed wording only.
    pub fn fixed_phrase(self) -> String {
        let mut parts = Vec::new();
        if let Some(p) = self.goal.phrase() {
            parts.push(p);
        }
        if let Some(p) = self.time.phrase() {
            parts.push(p);
        }
        if let Some(p) = self.state.phrase() {
            parts.push(p);
        }
        if parts.is_empty() {
            "In general".to_owned()
        } else {
            let joined = parts.join(", ");
            let mut chars = joined.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StyleKind {
    Said,
    Behavior,
}

impl StyleKind {
    fn parse(raw: &str) -> Self {
        match raw {
            "said" => Self::Said,
            "behavior" => Self::Behavior,
            other => panic!("DB CHECK enforces style kind, got {other:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StyleStatus {
    Candidate,
    Adopted,
    Forgotten,
}

impl StyleStatus {
    fn parse(raw: &str) -> Self {
        match raw {
            "candidate" => Self::Candidate,
            "adopted" => Self::Adopted,
            "forgotten" => Self::Forgotten,
            other => panic!("DB CHECK enforces style status, got {other:?}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyleLine {
    pub style_id: Uuid,
    pub person_ref: String,
    pub page_slug: String,
    pub kind: StyleKind,
    pub statement: Option<String>,
    pub behavior_code: Option<BehaviorCode>,
    pub context: StyleContext,
    pub status: StyleStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedStyle {
    pub style_id: Uuid,
    pub status: StyleStatus,
    pub support_episodes: i32,
    pub support_days: i32,
    pub contrary_episodes: i32,
}

/// Validates a spoken style line against the person's own written message parts.
pub fn validate_said_statement(owner_text: &str, statement: &str) -> Result<String, &'static str> {
    own_words::check_sentences(owner_text, statement)?;
    let trimmed = statement.trim();
    if trimmed.chars().count() > MAX_STATEMENT_CHARS {
        return Err("Keep a style line to 300 characters or fewer.");
    }
    Ok(trimmed.to_owned())
}

/// Formats one adopted style line using only fixed core wording plus either the person's own
/// verbatim sentence(s) or a core-owned fixed `BehaviorCode` sentence.
pub fn format_line(line: &StyleLine) -> Option<String> {
    if line.status != StyleStatus::Adopted {
        return None;
    }
    let when = line.context.fixed_phrase();
    match (line.kind, line.statement.as_deref(), line.behavior_code) {
        (StyleKind::Said, Some(text), None) if !text.trim().is_empty() => {
            let clean = crate::text::one_line(text);
            Some(format!("- {when}: \"{clean}\""))
        }
        (StyleKind::Behavior, None, Some(code)) => {
            Some(format!("- {when}: {}", code.fixed_sentence()))
        }
        _ => None,
    }
}

/// Checks whether a rendered bullet inside the frozen style block contains only fixed core wording
/// and either one of `person_sentences` verbatim or one of the core's fixed behavior sentences.
pub fn is_valid_rendered_bullet(bullet: &str, person_sentences: &[&str]) -> bool {
    let Some(body) = bullet.strip_prefix("- ") else {
        return false;
    };
    let Some((prefix, rest)) = body.split_once(": ") else {
        return false;
    };
    if !all_context_phrases().iter().any(|p| p == prefix) {
        return false;
    }
    if BehaviorCode::ALL
        .iter()
        .any(|code| code.fixed_sentence() == rest)
    {
        return true;
    }
    let Some(quoted) = rest.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return false;
    };
    person_sentences
        .iter()
        .any(|s| crate::text::one_line(s) == quoted)
}

fn all_context_phrases() -> Vec<String> {
    let mut out = Vec::new();
    for goal in [
        GoalContext::Any,
        GoalContext::GoalRunning,
        GoalContext::NoGoal,
    ] {
        for time in [
            TimeContext::Any,
            TimeContext::Morning,
            TimeContext::Afternoon,
            TimeContext::Evening,
            TimeContext::Night,
        ] {
            for state in [StateContext::Any, StateContext::AfterHardDay] {
                out.push(StyleContext { goal, time, state }.fixed_phrase());
            }
        }
    }
    out
}

/// Renders adopted style lines into one capped block, or `None` when none are adopted.
pub fn render_frozen_block(lines: &[StyleLine]) -> Option<String> {
    let rendered: Vec<String> = lines.iter().filter_map(format_line).collect();
    if rendered.is_empty() {
        return None;
    }
    let mut block = format!("{HEADING}\n{INTRO}");
    let mut used = block.chars().count();
    let mut added = 0;
    for line in rendered {
        let next = used + 1 + line.chars().count();
        if next > FROZEN_BLOCK_CAP {
            break;
        }
        let _ = write!(block, "\n{line}");
        used = next;
        added += 1;
    }
    (added > 0).then_some(block)
}

/// Records a spoken style correction (candidate or supporting episode) linked to `person:owner@<agent>`.
#[expect(
    clippy::too_many_arguments,
    reason = "maps directly to validated parameters of memory.record_style_evidence"
)]
pub async fn record_said_evidence(
    tx: &Transaction<'_>,
    person_ref: &str,
    conversation_id: Uuid,
    message_uid: &str,
    statement: &str,
    context: StyleContext,
    correction_id: Option<Uuid>,
    sign: i16,
    observed_on: Option<&str>,
    at_rfc3339: Option<&str>,
) -> Result<RecordedStyle, StoreError> {
    let row = tx
        .query_one(
            "SELECT style_id, status, support_episodes, support_days, contrary_episodes
             FROM memory.record_style_evidence(
                 $1, 'said', $2, NULL, $3, $4, $5, $6, $7, $8, $9, $10::text::date, $11::text::timestamptz
             )",
            &[
                &person_ref,
                &statement,
                &context.goal.as_str(),
                &context.time.as_str(),
                &context.state.as_str(),
                &conversation_id,
                &message_uid,
                &correction_id,
                &sign,
                &observed_on,
                &at_rfc3339,
            ],
        )
        .await?;
    Ok(decode_recorded(row))
}

/// Records a behavioral style observation (such as short replies to long messages or unanswered
/// lists) using a core-owned `BehaviorCode` only — never model-authored prose.
#[expect(
    clippy::too_many_arguments,
    reason = "maps directly to validated parameters of memory.record_style_evidence"
)]
pub async fn record_behavior_evidence(
    tx: &Transaction<'_>,
    person_ref: &str,
    conversation_id: Uuid,
    message_uid: &str,
    behavior_code: BehaviorCode,
    context: StyleContext,
    sign: i16,
    observed_on: Option<&str>,
    at_rfc3339: Option<&str>,
) -> Result<RecordedStyle, StoreError> {
    let row = tx
        .query_one(
            "SELECT style_id, status, support_episodes, support_days, contrary_episodes
             FROM memory.record_style_evidence(
                 $1, 'behavior', NULL, $2, $3, $4, $5, $6, $7, NULL, $8, $9::text::date, $10::text::timestamptz
             )",
            &[
                &person_ref,
                &behavior_code.as_str(),
                &context.goal.as_str(),
                &context.time.as_str(),
                &context.state.as_str(),
                &conversation_id,
                &message_uid,
                &sign,
                &observed_on,
                &at_rfc3339,
            ],
        )
        .await?;
    Ok(decode_recorded(row))
}

/// Lists non-forgotten style lines visible to the calling agent (scoped by RLS).
pub async fn list_for_agent(
    tx: &Transaction<'_>,
    person_ref: &str,
) -> Result<Vec<StyleLine>, StoreError> {
    let rows = tx
        .query(
            "SELECT style_id, person_ref, page_slug, kind, statement, behavior_code,
                    context_goal, context_time, context_state, status
             FROM memory.style_lines
             WHERE person_ref = $1 AND status <> 'forgotten'
             ORDER BY coalesce(adopted_at, last_evidenced_at, created_at) ASC, style_id ASC",
            &[&person_ref],
        )
        .await?;
    Ok(rows.into_iter().map(decode_line).collect())
}

/// Lists adopted style lines ready for the conversation briefing block.
pub async fn frozen_block(
    tx: &Transaction<'_>,
    person_ref: &str,
) -> Result<Option<String>, StoreError> {
    let lines = list_for_agent(tx, person_ref).await?;
    Ok(render_frozen_block(&lines))
}

/// Checks whether every style bullet currently stored in `section` matches an adopted live row.
pub async fn section_is_fresh(
    tx: &Transaction<'_>,
    person_ref: &str,
    section: &str,
) -> Result<bool, StoreError> {
    let lines = list_for_agent(tx, person_ref).await?;
    let expected: Vec<String> = lines.iter().filter_map(format_line).collect();
    for line in section.lines() {
        if line.starts_with("- ") && !expected.iter().any(|e| e == line) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Returns whether an assistant reply contains a markdown bulleted or numbered list.
pub fn has_list(text: &str) -> bool {
    let items = text
        .lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            trimmed.starts_with("- ")
                || trimmed.starts_with("* ")
                || trimmed.split_once(". ").is_some_and(|(num, _)| {
                    !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())
                })
        })
        .count();
    items >= 2
}

/// Returns whether an assistant reply ends by asking the person a question back.
pub fn asks_question(text: &str) -> bool {
    text.trim_end().ends_with('?') || text.trim_end().ends_with('？')
}

/// Compares one conversation exchange and returns deterministic behavioral signals, if any.
/// Never reads or stores model-generated text.
pub fn observe_answer(
    prev_reply_chars: usize,
    prev_reply_had_list: bool,
    prev_reply_asked_question: bool,
    person_reply_chars: Option<usize>,
) -> Vec<(BehaviorCode, i16)> {
    let mut signals = Vec::new();
    match person_reply_chars {
        None => {
            if prev_reply_had_list {
                signals.push((BehaviorCode::AvoidLists, 1));
            }
        }
        Some(len) => {
            if prev_reply_chars >= 400 && len <= 40 {
                signals.push((BehaviorCode::BriefReplies, 1));
                signals.push((BehaviorCode::DetailedReplies, -1));
            }
            if prev_reply_asked_question && len >= 120 {
                signals.push((BehaviorCode::FollowUpQuestions, 1));
                signals.push((BehaviorCode::DetailedReplies, 1));
                signals.push((BehaviorCode::BriefReplies, -1));
            }
        }
    }
    signals
}

fn decode_recorded(row: tokio_postgres::Row) -> RecordedStyle {
    RecordedStyle {
        style_id: row.get(0),
        status: StyleStatus::parse(row.get(1)),
        support_episodes: row.get(2),
        support_days: row.get(3),
        contrary_episodes: row.get(4),
    }
}

fn decode_line(row: tokio_postgres::Row) -> StyleLine {
    StyleLine {
        style_id: row.get(0),
        person_ref: row.get(1),
        page_slug: row.get(2),
        kind: StyleKind::parse(row.get(3)),
        statement: row.get(4),
        behavior_code: row.get::<_, Option<&str>>(5).map(BehaviorCode::parse),
        context: StyleContext {
            goal: GoalContext::parse(row.get(6)).expect("DB CHECK enforces context_goal"),
            time: TimeContext::parse(row.get(7)).expect("DB CHECK enforces context_time"),
            state: StateContext::parse(row.get(8)).expect("DB CHECK enforces context_state"),
        },
        status: StyleStatus::parse(row.get(9)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(statement: &str, context: StyleContext, status: StyleStatus) -> StyleLine {
        StyleLine {
            style_id: Uuid::new_v4(),
            person_ref: "owner".to_owned(),
            page_slug: "person:owner@alpha".to_owned(),
            kind: StyleKind::Said,
            statement: Some(statement.to_owned()),
            behavior_code: None,
            context,
            status,
        }
    }

    fn behavior(code: BehaviorCode, context: StyleContext, status: StyleStatus) -> StyleLine {
        StyleLine {
            style_id: Uuid::new_v4(),
            person_ref: "owner".to_owned(),
            page_slug: "person:owner@alpha".to_owned(),
            kind: StyleKind::Behavior,
            statement: None,
            behavior_code: Some(code),
            context,
            status,
        }
    }

    #[test]
    fn renders_only_adopted_lines_with_fixed_wording_and_verbatim_sentences() {
        let brief = StyleContext {
            goal: GoalContext::GoalRunning,
            time: TimeContext::Any,
            state: StateContext::Any,
        };
        let evening = StyleContext {
            goal: GoalContext::NoGoal,
            time: TimeContext::Evening,
            state: StateContext::Any,
        };
        let lines = vec![
            said("Just give me the answer.", brief, StyleStatus::Adopted),
            said("Too long.", evening, StyleStatus::Candidate),
            behavior(BehaviorCode::DetailedReplies, evening, StyleStatus::Adopted),
            said("Dropped line.", brief, StyleStatus::Forgotten),
        ];
        let block = render_frozen_block(&lines).expect("adopted lines render");
        assert!(block.starts_with(HEADING));
        assert!(block.contains(INTRO));
        assert!(!block.contains("Too long."));
        assert!(!block.contains("Dropped line."));
        for bullet in block.lines().filter(|l| l.starts_with("- ")) {
            assert!(
                is_valid_rendered_bullet(bullet, &["Just give me the answer."]),
                "unexpected bullet: {bullet}"
            );
        }
        assert!(
            !is_valid_rendered_bullet(
                "- While a goal is running: Be snappy and terse.",
                &["Just give me the answer."]
            ),
            "model-invented prose must fail bullet validation"
        );
    }

    #[test]
    fn observe_answer_emits_only_fixed_behavior_codes() {
        assert_eq!(
            observe_answer(500, false, false, Some(12)),
            vec![
                (BehaviorCode::BriefReplies, 1),
                (BehaviorCode::DetailedReplies, -1),
            ]
        );
        assert_eq!(
            observe_answer(200, true, false, None),
            vec![(BehaviorCode::AvoidLists, 1)]
        );
        assert_eq!(
            observe_answer(180, false, true, Some(180)),
            vec![
                (BehaviorCode::FollowUpQuestions, 1),
                (BehaviorCode::DetailedReplies, 1),
                (BehaviorCode::BriefReplies, -1),
            ]
        );
        assert!(observe_answer(100, false, false, Some(50)).is_empty());
    }
}
