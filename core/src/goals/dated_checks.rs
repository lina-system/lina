//! Dated checks for goals and decisions (lina#107): parse measurable expected lines,
//! enter due checks into their agent's session once, open one judgement question for
//! checks on the person's ground, and review each check once against kept sources dated
//! on or after its due date.

use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use serde_json::json;
use tokio_postgres::Row;
use uuid::Uuid;

use super::drive::{scoped_or, shared_or};
use super::session;
use super::{GoalId, Kind, NewTodo, OpenedBy, TodoId, event, lock};
use crate::memory::{forget, sources};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::goals::{self as talk, Opener, Said, Turn};

const SELECT_FOR_GOAL: &str = "SELECT check_id, goal_id, decision_id, what, direction,
        threshold::text, unit, due_date::text, origin, source_message_id, source_expected,
        on_person_ground, entered_at IS NOT NULL, entered_turn_id, question_todo_id,
        outcome, evidence_source_id, evidence_date::text, review_note
    FROM goals.dated_checks
    WHERE goal_id = $1
    ORDER BY due_date, created_at, check_id";

// `lina_app` has SELECT only; `lock(tx)` serializes callers and `goals.dated_check_enter` locks `FOR UPDATE`.
const LOCK_DUE: &str = "SELECT check_id, goal_id, decision_id, what, direction,
        threshold::text, unit, due_date::text, origin, on_person_ground
    FROM goals.dated_checks
    WHERE check_id = $1 AND entered_at IS NULL AND due_date <= $2::text::date";

const DUE_DATE_OF: &str = "SELECT due_date::text FROM goals.dated_checks WHERE check_id = $1";
const EXISTING_EXPECTED: &str = "SELECT check_id FROM goals.dated_checks
    WHERE goal_id = $1 AND decision_id IS NULL AND source_expected = $2";

const ADD: &str = "SELECT goals.dated_check_add(
        $1, $2, $3, $4, $5::text::numeric, $6, $7::text::date, $8, $9, $10, $11
    )";
const DUE_IDS: &str =
    "SELECT check_id, goal_id, agent_id FROM goals.due_dated_checks($1::text::date)";
const ENTER: &str = "SELECT goals.dated_check_enter($1, $2::text::date, $3, $4)";
const REVIEW: &str = "SELECT goals.dated_check_review($1, $2, $3, $4::text::date, $5)";

fn parse_pg_date(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").expect("postgres date")
}

str_enum!(pub enum CheckDirection [Clone, Copy, Debug, PartialEq, Eq] {
    Above => "above",
    Below => "below",
    AtLeast => "at_least",
    AtMost => "at_most",
    Equals => "equals",
});

impl CheckDirection {
    fn parse(value: &str) -> Self {
        match value {
            "above" => Self::Above,
            "below" => Self::Below,
            "at_least" => Self::AtLeast,
            "at_most" => Self::AtMost,
            "equals" => Self::Equals,
            other => unreachable!("goals.dated_checks.direction checked: {other}"),
        }
    }

    fn phrase(self) -> &'static str {
        match self {
            Self::Above => "above",
            Self::Below => "below",
            Self::AtLeast => "at least",
            Self::AtMost => "at most",
            Self::Equals => "equals",
        }
    }
}

str_enum!(pub enum CheckOrigin [Clone, Copy, Debug, PartialEq, Eq] {
    Person => "person",
    Agent => "agent",
});

impl CheckOrigin {
    fn parse(value: &str) -> Self {
        match value {
            "person" => Self::Person,
            "agent" => Self::Agent,
            other => unreachable!("goals.dated_checks.origin checked: {other}"),
        }
    }
}

str_enum!(pub enum CheckOutcome [Clone, Copy, Debug, PartialEq, Eq] {
    CameTrue => "came_true",
    DidNot => "did_not",
    Unclear => "unclear",
});

impl CheckOutcome {
    fn parse(value: &str) -> Self {
        match value {
            "came_true" => Self::CameTrue,
            "did_not" => Self::DidNot,
            "unclear" => Self::Unclear,
            other => unreachable!("goals.dated_checks.outcome checked: {other}"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NewDatedCheck<'a> {
    pub goal: GoalId,
    pub decision: Option<i64>,
    pub what: &'a str,
    pub direction: CheckDirection,
    pub threshold: &'a str,
    pub unit: &'a str,
    pub due_date: NaiveDate,
    pub origin: CheckOrigin,
    pub source_message_id: Option<i64>,
    pub source_expected: Option<&'a str>,
    pub on_person_ground: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatedCheck {
    pub check_id: Uuid,
    pub goal_id: GoalId,
    pub decision_id: Option<i64>,
    pub what: String,
    pub direction: CheckDirection,
    pub threshold: String,
    pub unit: String,
    pub due_date: NaiveDate,
    pub origin: CheckOrigin,
    pub source_message_id: Option<i64>,
    pub source_expected: Option<String>,
    pub on_person_ground: bool,
    pub entered: bool,
    pub entered_turn_id: Option<Uuid>,
    pub question_todo_id: Option<TodoId>,
    pub outcome: Option<CheckOutcome>,
    pub evidence_source_id: Option<i64>,
    pub evidence_date: Option<NaiveDate>,
    pub review_note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedCheck {
    pub what: String,
    pub direction: CheckDirection,
    pub threshold: String,
    pub unit: String,
    pub due_date: NaiveDate,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewResult {
    Recorded {
        evidence_date: NaiveDate,
    },
    SourceUnavailable,
    EvidenceTooEarly {
        evidence_date: NaiveDate,
        due_date: NaiveDate,
    },
    AlreadyReviewed,
    Missing,
}

static EXPECTED_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:by|on|after|until|due)\s+(\d{4}-\d{2}-\d{2})\b").unwrap()
});
static EXPECTED_MEASURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|\s)(at least|no less than|at most|no more than|more than|greater than|exceeds|above|over|less than|fewer than|below|under|equal to|equals|exactly|>=|<=|≥|≤|>|<|=)\s+(-?(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?)(?:\s*(%)|\s+([^\d\s,;.:!?][^\s,;.:!?]*))",
    )
    .unwrap()
});

/// Extracts a measurable dated check from an expected line when it states what to measure,
/// a directional comparison, a numeric threshold with a unit, and an explicit ISO due date.
pub fn parse_expected(line: &str) -> Option<ParsedCheck> {
    let trimmed = line.trim();
    let date_cap = EXPECTED_DATE.captures(trimmed)?;
    let raw_date = date_cap.get(1)?.as_str();
    // PostgreSQL rejects year zero dates.
    if raw_date.starts_with("0000") {
        return None;
    }
    let due_date = NaiveDate::parse_from_str(raw_date, "%Y-%m-%d").ok()?;
    let date_match = date_cap.get(0)?;
    let without_date = format!(
        "{} {}",
        trimmed[..date_match.start()].trim_end(),
        trimmed[date_match.end()..].trim_start()
    );
    let body = without_date.trim().trim_end_matches(['.', ',', ';']);
    let cap = EXPECTED_MEASURE.captures(body)?;
    let dir_raw = cap.get(1)?.as_str().to_ascii_lowercase();
    let direction = match dir_raw.as_str() {
        "at least" | "no less than" | ">=" | "≥" => CheckDirection::AtLeast,
        "at most" | "no more than" | "<=" | "≤" => CheckDirection::AtMost,
        "above" | "over" | "more than" | "greater than" | "exceeds" | ">" => CheckDirection::Above,
        "below" | "under" | "less than" | "fewer than" | "<" => CheckDirection::Below,
        "equals" | "equal to" | "exactly" | "=" => CheckDirection::Equals,
        _ => return None,
    };
    let threshold = cap.get(2)?.as_str().replace(',', "");
    let unit = cap
        .get(3)
        .or_else(|| cap.get(4))?
        .as_str()
        .trim_end_matches(['.', ',', ';']);
    if unit.is_empty()
        || matches!(
            unit.to_ascii_lowercase().as_str(),
            "by" | "on" | "after" | "until" | "due"
        )
    {
        return None;
    }
    let before = body[..cap.get(0)?.start()]
        .trim()
        .trim_end_matches([',', ';', ':']);
    let after = body[cap.get(0)?.end()..]
        .trim()
        .trim_start_matches([',', ';', ':']);
    let what = if !before.is_empty() {
        before
    } else if !after.is_empty() {
        after
    } else {
        body
    };
    if what.is_empty() {
        return None;
    }
    Some(ParsedCheck {
        what: what.to_owned(),
        direction,
        threshold,
        unit: unit.to_owned(),
        due_date,
    })
}

pub async fn dated_check_add(
    tx: &Transaction<'_>,
    new: NewDatedCheck<'_>,
) -> Result<Uuid, StoreError> {
    lock(tx).await?;
    if new.decision.is_none()
        && let Some(expected) = new.source_expected.map(str::trim).filter(|s| !s.is_empty())
        && let Some(row) = tx
            .query_opt(EXISTING_EXPECTED, &[&new.goal.0, &expected])
            .await?
    {
        return Ok(row.get(0));
    }
    let threshold = new.threshold.trim();
    let due_date = new.due_date.to_string();
    let check_id: Uuid = tx
        .query_one(
            ADD,
            &[
                &new.goal.0,
                &new.decision,
                &new.what,
                &new.direction.as_str(),
                &threshold,
                &new.unit,
                &due_date,
                &new.origin.as_str(),
                &new.source_message_id,
                &new.source_expected,
                &new.on_person_ground,
            ],
        )
        .await?
        .get(0);
    event(tx, Kind::Goal, new.goal.0).await?;
    Ok(check_id)
}

/// Records a dated check derived from `expected` when the line states a measurable outcome and due date.
pub async fn record_from_expected(
    tx: &Transaction<'_>,
    goal: GoalId,
    expected: &str,
    origin: CheckOrigin,
    source_message_id: Option<i64>,
) -> Result<Option<Uuid>, StoreError> {
    let trimmed = expected.trim();
    let Some(parsed) = parse_expected(trimmed) else {
        return Ok(None);
    };
    let id = dated_check_add(
        tx,
        NewDatedCheck {
            goal,
            decision: None,
            what: &parsed.what,
            direction: parsed.direction,
            threshold: &parsed.threshold,
            unit: &parsed.unit,
            due_date: parsed.due_date,
            origin,
            source_message_id,
            source_expected: Some(trimmed),
            on_person_ground: false,
        },
    )
    .await?;
    Ok(Some(id))
}

fn check_from_row(row: &Row) -> DatedCheck {
    DatedCheck {
        check_id: row.get(0),
        goal_id: GoalId(row.get(1)),
        decision_id: row.get(2),
        what: row.get(3),
        direction: CheckDirection::parse(row.get(4)),
        threshold: row.get(5),
        unit: row.get(6),
        due_date: parse_pg_date(row.get(7)),
        origin: CheckOrigin::parse(row.get(8)),
        source_message_id: row.get(9),
        source_expected: row.get(10),
        on_person_ground: row.get(11),
        entered: row.get(12),
        entered_turn_id: row.get(13),
        question_todo_id: row.get::<_, Option<Uuid>>(14).map(TodoId),
        outcome: row.get::<_, Option<&str>>(15).map(CheckOutcome::parse),
        evidence_source_id: row.get(16),
        evidence_date: row.get::<_, Option<&str>>(17).map(parse_pg_date),
        review_note: row.get(18),
    }
}

pub async fn dated_check_goal(
    tx: &Transaction<'_>,
    check_id: Uuid,
) -> Result<Option<GoalId>, StoreError> {
    const SQL: &str = "SELECT goal_id FROM goals.dated_checks WHERE check_id = $1";
    Ok(tx
        .query_opt(SQL, &[&check_id])
        .await?
        .map(|r| GoalId(r.get(0))))
}

pub async fn dated_checks_for_goal(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Vec<DatedCheck>, StoreError> {
    let rows = tx.query(SELECT_FOR_GOAL, &[&goal.0]).await?;
    Ok(rows.iter().map(check_from_row).collect())
}

/// Enters every un-entered check due on or before `today` into its agent's session exactly once.
/// Checks on the person's ground open one judgement question without a recommendation or default.
pub async fn dated_checks_due(store: &Store, today: NaiveDate) -> Vec<Turn> {
    let today_s = today.to_string();
    let due: Vec<(Uuid, Uuid, AgentId)> = shared_or(store, async |tx| {
        let rows = tx.query(DUE_IDS, &[&today_s]).await?;
        Ok(rows
            .into_iter()
            .map(|r| (r.get(0), r.get(1), AgentId::new(r.get::<_, String>(2))))
            .collect())
    })
    .await;
    let mut turns = Vec::new();
    for (check_id, _goal_id, agent) in due {
        let entered = scoped_or(store, &agent, async |tx| {
            enter_one(tx, &agent, check_id, today).await
        })
        .await;
        turns.extend(entered);
    }
    turns
}

async fn enter_one(
    tx: &Transaction<'_>,
    agent: &AgentId,
    check_id: Uuid,
    today: NaiveDate,
) -> Result<Option<Turn>, StoreError> {
    tx.execute(forget::LOCK, &[]).await?;
    lock(tx).await?;
    let today_s = today.to_string();
    let Some(row) = tx.query_opt(LOCK_DUE, &[&check_id, &today_s]).await? else {
        return Ok(None);
    };
    let Some(agent_row) = talk::agent(tx, agent).await? else {
        return Ok(None);
    };
    let goal_id = GoalId(row.get(1));
    let decision_id: Option<i64> = row.get(2);
    let what: &str = row.get(3);
    let direction = CheckDirection::parse(row.get(4));
    let threshold: &str = row.get(5);
    let unit: &str = row.get(6);
    let due_date = parse_pg_date(row.get(7));
    let origin = CheckOrigin::parse(row.get(8));
    let on_person_ground: bool = row.get(9);

    let scope = match decision_id {
        Some(id) => format!("; decision {id}"),
        None => String::new(),
    };
    let mut words = format!(
        "Dated check {check_id} is due ({due_date}): {what} ({} {threshold} {unit}; origin: {}{scope}). \
         Review it once with check_review against evidence dated on or after {due_date}.",
        direction.phrase(),
        origin.as_str(),
    );
    let todo = if on_person_ground {
        words.push_str(
            " This check sits on the person's ground, so a question card without a recommendation or default is open for the person.",
        );
        let once_key = format!("dated_check:{check_id}");
        let question = format!(
            "{what} ({} {threshold} {unit}, due {due_date})",
            direction.phrase()
        );
        let why = format!(
            "Dated check {check_id} is due on {due_date} and requires your own judgment before acting."
        );
        let new = NewTodo {
            goal: Some(goal_id),
            task: None,
            what: &question,
            why: &why,
            recommend: "",
            material: "",
            once_key: Some(&once_key),
            options: &[],
            due: Some(due_date),
            judgement: true,
            held: false,
            opened_by: OpenedBy::Agent,
        };
        let todo = super::todo_open(tx, agent, new).await?;
        if let Some(todo) = todo {
            let chat = talk::app_conversation(tx, agent, &agent_row).await?;
            talk::point_card(tx, chat, todo.0, None).await?;
        }
        todo
    } else {
        None
    };

    if on_person_ground && todo.is_none() {
        return Ok(None);
    }

    let turn = match session::of_goal(tx, goal_id).await? {
        Some(g) if g.state == "open" => session::admit_wake(tx, &g, &agent_row, &words).await?,
        _ => {
            let chat = talk::app_conversation(tx, agent, &agent_row).await?;
            talk::queue(
                tx,
                agent,
                &agent_row,
                chat,
                Uuid::new_v4(),
                Said::Core(Opener::Note, &words),
                Some(json!({"dated_check": check_id.to_string()})),
            )
            .await?
        }
    };

    let entered: bool = tx
        .query_one(ENTER, &[&check_id, &today_s, &turn.id, &todo.map(|t| t.0)])
        .await?
        .get(0);
    if !entered {
        return Err(StoreError::MissingGoalReading(check_id));
    }
    event(tx, Kind::Goal, goal_id.0).await?;
    Ok(Some(turn))
}

/// Reviews a dated check once against a live kept source owned by the calling agent.
/// Refuses evidence whose authoritative date precedes the check's due date and any second review.
pub async fn dated_check_review(
    tx: &Transaction<'_>,
    check_id: Uuid,
    outcome: CheckOutcome,
    evidence_source_id: i64,
    note: Option<&str>,
) -> Result<ReviewResult, StoreError> {
    lock(tx).await?;
    let Some(source) = sources::source_date(tx, evidence_source_id).await? else {
        return Ok(ReviewResult::SourceUnavailable);
    };
    let evidence_date = source.evidence_date();
    let evidence_date_s = evidence_date.to_string();
    let status: String = tx
        .query_one(
            REVIEW,
            &[
                &check_id,
                &outcome.as_str(),
                &evidence_source_id,
                &evidence_date_s,
                &note,
            ],
        )
        .await?
        .get(0);
    match status.as_str() {
        "recorded" => Ok(ReviewResult::Recorded { evidence_date }),
        "already_reviewed" => Ok(ReviewResult::AlreadyReviewed),
        "evidence_too_early" => {
            let due_date = parse_pg_date(tx.query_one(DUE_DATE_OF, &[&check_id]).await?.get(0));
            Ok(ReviewResult::EvidenceTooEarly {
                evidence_date,
                due_date,
            })
        }
        "missing" => Ok(ReviewResult::Missing),
        other => unreachable!("goals.dated_check_review returned unexpected status: {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn parse_expected_handles_measurable_lines_and_skips_prose() {
        assert_eq!(
            parse_expected("Signups at least 200 users by 2027-01-15"),
            Some(ParsedCheck {
                what: "Signups".into(),
                direction: CheckDirection::AtLeast,
                threshold: "200".into(),
                unit: "users".into(),
                due_date: day(2027, 1, 15),
            })
        );
        assert_eq!(
            parse_expected("Cheapest quote under 9,000 dollars by 2027-01-10."),
            Some(ParsedCheck {
                what: "Cheapest quote".into(),
                direction: CheckDirection::Below,
                threshold: "9000".into(),
                unit: "dollars".into(),
                due_date: day(2027, 1, 10),
            })
        );
        assert_eq!(
            parse_expected("Retention >= 82.5% due 2027-03-01"),
            Some(ParsedCheck {
                what: "Retention".into(),
                direction: CheckDirection::AtLeast,
                threshold: "82.5".into(),
                unit: "%".into(),
                due_date: day(2027, 3, 1),
            })
        );
        assert_eq!(
            parse_expected("p95 latency <= 150 ms on 2027-02-01"),
            Some(ParsedCheck {
                what: "p95 latency".into(),
                direction: CheckDirection::AtMost,
                threshold: "150".into(),
                unit: "ms".into(),
                due_date: day(2027, 2, 1),
            })
        );
        assert_eq!(
            parse_expected("Revenue above 50000 USD by 2027-03-31"),
            Some(ParsedCheck {
                what: "Revenue".into(),
                direction: CheckDirection::Above,
                threshold: "50000".into(),
                unit: "USD".into(),
                due_date: day(2027, 3, 31),
            })
        );
        assert_eq!(
            parse_expected("Budget equals 12000 euros on 2027-01-30"),
            Some(ParsedCheck {
                what: "Budget".into(),
                direction: CheckDirection::Equals,
                threshold: "12000".into(),
                unit: "euros".into(),
                due_date: day(2027, 1, 30),
            })
        );

        for plain in [
            "Five chair vendors with prices in one table.",
            "Latency below 150 ms",
            "Ship draft by 2027-01-15",
            "Signups at least 200 by 2027-01-15",
            "Signups at least 200 users by 2027-02-30",
            "Signups at least 200 users by 0000-01-15",
        ] {
            assert_eq!(parse_expected(plain), None, "{plain}");
        }
    }
}
