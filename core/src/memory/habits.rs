//! Habits an agent keeps after the person made the same correction of its work twice (`docs/core/pages.md`, lina#2573).
//!
//! The agent says which earlier correction the new one repeats, and `memory.keep_habit` checks the claim. A habit is
//! derived data: its words and its reach (`memory.correction_reach`) are read from its source corrections every time, it
//! stands below the person's fixed rules, and it never touches `memory.standing_rules`.

use serde::Deserialize;
use serde_json::{Value, json};
use tokio_postgres::types::Json;
use uuid::Uuid;

use crate::memory::briefing::{RuleReceipt, listed, rule_beats};
use crate::memory::own_words::{sentences, strip_quoted_lines};
use crate::store::{StoreError, Transaction};
use crate::text::one_line;

pub const HEADING: &str = "## Habits from repeated corrections";

const INTRO: &str = "The person asked for each change below at least twice, in the words quoted. The fixed rules and what the person says now win over it. It reaches only work of the kind its words are about: for every recipient and goal, only for the recipient or goal it names, or, where its reach is unclear, only for work like the one corrected. If unsure whether a line applies, it does not. If the person objects to one, end it with `rule`:";

/// Provisional: how many characters of one correction are quoted.
const QUOTE_CAP: usize = 160;
/// Provisional: how many characters the section takes in a prompt.
const SECTION_CAP: usize = 1_200;
/// Provisional: how many earlier corrections the agent is shown at most to compare a new one with, a habit counted as one.
const EARLIER_SHOWN: i64 = 20;
/// Provisional: how many characters they take in the result of `rule`.
const EARLIER_CAP: usize = 3_500;
/// Provisional: how many corrections without a habit keep a place when the habits alone would fill the list.
const EARLIER_SINGLE: i64 = 3;
/// Provisional: how many corrections of one habit a list quotes, so that a habit fits a page. It names the others too: a
/// forget finds the list by them.
const LIST_QUOTED: usize = 10;
/// Provisional: how long the name of a recipient may be.
const RECIPIENT_CAP: usize = 80;

/// The newest correction of each live habit and those without one, in the order in which they get a place.
const EARLIER: &str =
    "SELECT jsonb_strip_nulls(jsonb_build_object('id', e.correction_id, 'said', e.said, 'on', e.at::date,
        'recipient', e.reach -> 'recipient', 'reach', e.reach -> 'kind', 'habit', e.habit_id))
    FROM (SELECT c.correction_id, c.said, c.at, c.detail -> 'reach' AS reach, h.habit_id,
            row_number() OVER (PARTITION BY h.habit_id ORDER BY c.at DESC, c.correction_id DESC) AS place
        FROM memory.corrections AS c
            LEFT JOIN memory.habit_sources AS s USING (correction_id) LEFT JOIN memory.habits AS h USING (habit_id)
        WHERE c.about = 'work' AND c.detail ? 'reach' AND c.correction_id <> $1 AND h.ended_at IS NULL) AS e
    WHERE e.habit_id IS NULL OR e.place = 1
    ORDER BY e.habit_id IS NULL AND e.place <= $2 DESC, e.habit_id IS NULL, e.at DESC, e.correction_id DESC LIMIT $3";

const ACTIVE: &str = "SELECT habit.habit_id, r.general, r.recipient, r.goal, r.recipient_missing, habit.sources
    FROM (SELECT h.habit_id, array_agg(c.correction_id) AS corrections,
            jsonb_agg(jsonb_build_object('id', c.correction_id, 'message', c.message_uid, 'said', c.said)
                      ORDER BY c.at DESC, c.correction_id DESC) AS sources,
            max(c.at) AS newest
        FROM memory.habits AS h JOIN memory.habit_sources AS s USING (habit_id) JOIN memory.corrections AS c USING (correction_id)
        WHERE h.ended_at IS NULL
        GROUP BY h.habit_id) AS habit
        CROSS JOIN LATERAL memory.correction_reach(habit.corrections) AS r
    ORDER BY habit.newest DESC, habit.habit_id";

#[derive(Debug, Deserialize)]
pub struct Source {
    pub id: Uuid,
    pub message: String,
    pub said: String,
}

#[derive(Debug)]
pub struct Habit {
    pub id: Uuid,
    /// It is about how the person works, so no recipient and no goal bounds it.
    pub general: bool,
    pub recipient: Option<String>,
    pub goal: Option<Uuid>,
    /// It depends on a recipient that no source names, so no prompt shows it.
    pub recipient_missing: bool,
    /// Newest first.
    pub sources: Vec<Source>,
}

/// The name a correction gives for the recipient of the work, on one line. A blank one names nobody.
pub(crate) fn recipient(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    let name = raw.map(one_line).filter(|name| !name.is_empty());
    if name
        .as_ref()
        .is_some_and(|name| name.chars().count() > RECIPIENT_CAP)
    {
        return Err("Name the one recipient of the work in a few words.");
    }
    Ok(name)
}

/// Taken before the turn's message is locked, by a call that records a correction, joins two or ends a habit.
pub(crate) async fn lock(tx: &Transaction<'_>) -> Result<(), StoreError> {
    tx.execute("SELECT memory.lock_habits()", &[]).await?;
    Ok(())
}

/// The work corrections that `correction` may repeat, as many as fit: one for each live habit, then the newest without one.
pub async fn earlier(tx: &Transaction<'_>, correction: Uuid) -> Result<Vec<Value>, StoreError> {
    let rows = tx
        .query(EARLIER, &[&correction, &EARLIER_SINGLE, &EARLIER_SHOWN])
        .await?;
    let (mut habits, mut single) = (Vec::new(), Vec::new());
    let mut room = EARLIER_CAP;
    for row in &rows {
        let Json(mut shown): Json<Value> = row.get(0);
        shown["said"] = json!(quote(shown["said"].as_str().unwrap_or_default()));
        // The row and the comma after it.
        let Some(left) = room.checked_sub(shown.to_string().chars().count() + 1) else {
            break;
        };
        room = left;
        if shown["habit"].is_null() {
            single.push(shown);
        } else {
            habits.push(shown);
        }
    }
    habits.append(&mut single);
    Ok(habits)
}

pub(crate) struct Kept {
    pub habit: Uuid,
    pub recipient_missing: bool,
}

/// Joins two corrections of the same work, and the habits they belong to, in one habit, or says why they make none.
pub(crate) async fn keep(
    tx: &Transaction<'_>,
    correction: Uuid,
    earlier: Uuid,
) -> Result<Result<Kept, &'static str>, StoreError> {
    let row = tx
        .query_one(
            "SELECT outcome, habit FROM memory.keep_habit($1, $2)",
            &[&correction, &earlier],
        )
        .await?;
    Ok(match row.get::<_, &str>(0) {
        outcome @ ("kept" | "recipient_missing") => Ok(Kept {
            habit: row.get(1),
            recipient_missing: outcome == "recipient_missing",
        }),
        "same_message" => Err(
            "One message is on both sides, the same one or sent again as a retry, and it counts once.",
        ),
        "other_recipient" => Err(
            "They were for different recipients and not all are general, so each stays with its own.",
        ),
        "other_reach" => Err(
            "One is general and the other depends on the recipient, so they make no habit together. This one is recorded, and an earlier habit stays as it was. If you named the wrong reach for this one, call correct again with the right reach and same_as.",
        ),
        "objected" => Err(
            "The person ended the habit from that correction. This one counts as a first correction.",
        ),
        _ => Err("No such earlier work correction. Take the id from `earlier`."),
    })
}

/// Ends a habit on the person's objection in `message`. False when the agent has no such habit.
pub async fn end(tx: &Transaction<'_>, habit: Uuid, message: &str) -> Result<bool, StoreError> {
    Ok(tx
        .query_one("SELECT memory.end_habit($1, $2)", &[&habit, &message])
        .await?
        .get(0))
}

/// The agent's habits that apply now, the last corrected first.
pub async fn active(tx: &Transaction<'_>) -> Result<Vec<Habit>, StoreError> {
    let rows = tx.query(ACTIVE, &[]).await?;
    Ok(rows
        .iter()
        .map(|row| {
            let Json(sources) = row.get(5);
            Habit {
                id: row.get(0),
                general: row.get(1),
                recipient: row.get(2),
                goal: row.get(3),
                recipient_missing: row.get(4),
                sources,
            }
        })
        .collect())
}

pub(crate) async fn list(tx: &Transaction<'_>) -> Result<Vec<Value>, StoreError> {
    let shown = |habit: Habit| {
        let sources = habit.sources.iter().enumerate().map(|(n, s)| {
            let mut source = json!({"correction": s.id, "message": s.message});
            if n < LIST_QUOTED {
                source["said"] = json!(quote(&s.said));
            }
            source
        });
        json!({"id": habit.id, "general": habit.general, "recipient": habit.recipient, "recipient_missing": habit.recipient_missing, "goal": habit.goal, "sources": sources.collect::<Vec<_>>()})
    };
    Ok(active(tx).await?.into_iter().map(shown).collect())
}

/// The section for a prompt, empty without a habit that reaches this place.
pub(crate) async fn section(
    tx: &Transaction<'_>,
    goal: Option<Uuid>,
    rules: &[RuleReceipt],
) -> Result<String, StoreError> {
    let lines = lines(tx, goal, rules).await?;
    Ok(listed(&format!("{HEADING}\n{INTRO}"), &lines, SECTION_CAP, "habit").0)
}

/// Whether every habit in a stored prompt still applies. A new one waits for the next render, as a fixed rule does.
pub(crate) async fn section_is_fresh(
    tx: &Transaction<'_>,
    goal: Option<Uuid>,
    rules: &[RuleReceipt],
    section: &str,
) -> Result<bool, StoreError> {
    let live = lines(tx, goal, rules).await?;
    Ok(section
        .lines()
        .filter(|line| line.starts_with("- "))
        .all(|line| live.iter().any(|l| l == line)))
}

async fn lines(
    tx: &Transaction<'_>,
    goal: Option<Uuid>,
    rules: &[RuleReceipt],
) -> Result<Vec<String>, StoreError> {
    let reaches =
        |habit: &Habit| !habit.recipient_missing && (habit.goal.is_none() || habit.goal == goal);
    let beaten = |habit: &Habit| {
        habit.sources.iter().any(|s| {
            sentences(&s.said)
                .iter()
                .any(|said| rules.iter().any(|rule| rule_beats(&rule.words, said)))
        })
    };
    Ok(active(tx)
        .await?
        .iter()
        .filter(|habit| reaches(habit) && !beaten(habit))
        .filter_map(line)
        .collect())
}

/// Quotes the two newest corrections, so a line stays short however often the person repeats one. None when the person
/// only quoted someone else in them.
fn line(habit: &Habit) -> Option<String> {
    let words: Vec<String> = habit
        .sources
        .iter()
        .map(|s| quote(&s.said))
        .filter(|own| !own.is_empty())
        .take(2)
        .map(|own| format!("\"{own}\""))
        .collect();
    let reach = match (&habit.recipient, habit.goal) {
        _ if habit.general => "For every recipient: ".to_owned(),
        (Some(name), Some(_)) => format!("For {name}, in this goal: "),
        (Some(name), None) => format!("For {name}: "),
        (None, Some(_)) => "In this goal: ".to_owned(),
        (None, None) => "Reach unclear: ".to_owned(),
    };
    (!words.is_empty()).then(|| format!("- {reach}{}", words.join("; ")))
}

/// The person's own words in a message, without the lines they quoted.
fn quote(said: &str) -> String {
    let line = one_line(&strip_quoted_lines(said));
    if line.chars().count() <= QUOTE_CAP {
        return line;
    }
    let cut: String = line.chars().take(QUOTE_CAP - 3).collect();
    format!("{}...", cut.trim_end())
}
