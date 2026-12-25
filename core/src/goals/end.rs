//! Goal completion (lina#1758): opens one turn in the keeper's app conversation when a goal ends
//! so the keeper reports it in its own words without exposing the hidden goal conversation.

use std::fmt::Write as _;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use crate::events;
use crate::goals::drive::{Cursor, shared_or};
use crate::goals::session::{bullets, run_facts, section, section_bullets};
use crate::store::{AgentId, Store, StoreError, Transaction};
use crate::talk::goals::{self as talk, Opener, Said, Turn};

/// A top-level goal of an agent that ended.
pub struct Ended {
    pub id: Uuid,
    /// Whether it reached its result, not only stopped.
    pub done: bool,
    pub at: DateTime<Utc>,
}

/// The goals of `agent` that ended from `since` on, oldest first. One that only carried a duty's check is none.
pub(crate) async fn ended_since(
    tx: &Transaction<'_>,
    agent: &AgentId,
    since: DateTime<Utc>,
) -> Result<Vec<Ended>, StoreError> {
    let since: SystemTime = since.into();
    let rows = tx
        .query(
            concat!(
                "SELECT g.goal_id, g.state = 'done', g.state_at FROM goals.goals g
                 WHERE g.agent = $1 AND g.state IN ('done', 'stopped') AND g.task_id IS NULL AND g.state_at >= $2
                   AND NOT ",
                super::duty::carries_check!("g.goal_id"),
                " ORDER BY g.state_at, g.goal_id"
            ),
            &[&agent.as_str(), &since],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| Ended {
            id: row.get(0),
            done: row.get(1),
            at: row.get::<_, SystemTime>(2).into(),
        })
        .collect())
}

/// How `goal` ended at `at` and its title, in plain words. `None` when it is gone, open again or ended anew since.
pub(crate) async fn told_ending(
    tx: &Transaction<'_>,
    goal: Uuid,
    at: DateTime<Utc>,
) -> Result<Option<String>, StoreError> {
    let at: SystemTime = at.into();
    let row = tx
        .query_opt(
            "SELECT CASE state WHEN 'done' THEN 'A goal ended, completed: '
                 ELSE 'A goal ended, stopped before it was completed: ' END || title
             FROM goals.goals WHERE goal_id = $1 AND state IN ('done', 'stopped') AND state_at = $2",
            &[&goal, &at],
        )
        .await?;
    Ok(row.map(|row| row.get(0)))
}

/// `$desk` is the parameter that says the core commits to a forge. With one, an end is not told while the commit pass
/// still owes the Desk a file of the goal (lina#581), and an end held past its day is told within a day of the commit
/// that saved its last file.
macro_rules! endable {
    ($desk:literal) => {
        concat!(
            "g.state IN ('done', 'stopped') AND g.task_id IS NULL AND NOT (g.state = 'done' AND g.state_why = 'person')
            AND NOT ",
            crate::goals::drive::no_wake_shell!("g.goal_id"),
            " AND (g.state_at > now() - interval '1 day' OR EXISTS (
                SELECT FROM goals.artifacts a JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)
                WHERE t.goal_id = g.goal_id AND a.committed_at > g.state_at
                  AND a.committed_at > now() - interval '1 day'))
            AND NOT (",
            $desk,
            " AND EXISTS (
                SELECT FROM goals.artifacts a JOIN goals.runs r USING (run_id) JOIN goals.tasks t USING (task_id)
                WHERE t.goal_id = g.goal_id AND ",
            crate::forge::owed!(),
            "))"
        )
    };
}

// 1-day window avoids announcing pre-deploy goals; `end` hash changes if a resumed goal ends again.
const ENDS: &str = concat!(
    "SELECT g.goal_id, g.agent FROM goals.goals g WHERE ",
    endable!("$1"),
    " AND ($2::uuid[] IS NULL OR g.goal_id = ANY($2)) ORDER BY g.state_at, g.goal_id"
);
const END: &str = concat!(
    r#"SELECT g.goal_id, g.conversation_id, g.title, g.state, g.state_why, g.line, g.final_turn, md5(g.goal_id::text || '/' || extract(epoch FROM g.state_at)::text)::uuid AS "end" FROM goals.goals g WHERE g.goal_id = $1 AND g.agent = public.lina_current_agent() AND "#,
    endable!("$2")
);
const REPORTS: &str = "SELECT v.title || ' (report ' || r.report_id || '): ' || v.summary, v.body FROM goals.reports r JOIN goals.report_versions v ON v.report_id = r.report_id AND v.version = r.version WHERE r.goal = $1 ORDER BY r.created_at, r.report_id";

const WHY: &str = "Why you are woken: this goal ended. Tell the person in your own words, at most a few sentences: \
    point to its files and reports above; write no result, comparison or table of your own (lina#1698), and say \
    nothing of earlier replies the chat does not hold.";

/// `desk`: the core commits the files of runs to a forge.
pub async fn admit(store: &Store, desk: bool) -> Vec<Turn> {
    selected(store, desk, None, &mut Cursor::default())
        .await
        .unwrap_or_default()
}

pub(super) async fn selected(
    store: &Store,
    desk: bool,
    targets: Option<&[Uuid]>,
    cursor: &mut Cursor,
) -> Option<Vec<Turn>> {
    let mut turns = Vec::new();
    if targets == Some(&[]) {
        return Some(turns);
    }
    let ends = shared_or(store, async |tx| {
        Ok(Some(tx.query(ENDS, &[&desk, &targets]).await?))
    })
    .await?;
    for end in ends {
        let (goal, agent): (Uuid, AgentId) = (
            end.get("goal_id"),
            AgentId::new(end.get::<_, String>("agent")),
        );
        match store
            .scoped(&agent, async |tx| {
                tell(tx, &agent, goal, desk, cursor).await
            })
            .await
        {
            Ok(turn) => turns.extend(turn),
            Err(e) => {
                crate::store::report(&e);
                cursor.retry.insert(goal);
            }
        }
    }
    Some(turns)
}

async fn tell(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal: Uuid,
    desk: bool,
    cursor: &mut Cursor,
) -> Result<Option<Turn>, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let Some(row) = talk::agent(tx, agent).await? else {
        return Ok(None);
    };
    let Some(end) = tx.query_opt(END, &[&goal, &desk]).await? else {
        return Ok(None);
    };
    let (session, id): (Uuid, Uuid) = (end.get("conversation_id"), end.get("end"));
    if talk::turn_exists(tx, id).await? {
        return Ok(None);
    }
    if talk::turn_times(tx, session).await?.pending {
        cursor.wait_for_turn(agent, goal);
        return Ok(None);
    }
    let finish = match super::read::item(tx, goal, Duration::ZERO).await? {
        Some(item) => item.finish().clone(),
        None => Value::Null,
    };
    let mat = material(tx, &end, &finish).await?;
    let conv = talk::app_conversation(tx, agent, &row).await?;
    let mut turn = talk::queue_turn(tx, agent, &row, conv, id).await?;
    let native = Some(json!({"ended": {"goal": goal.to_string(), "finish": finish}}));
    turn.content = talk::insert_message(
        tx,
        &turn,
        &turn.message,
        row.get("timezone"),
        Said::Core(Opener::Goal, &mat),
        native,
    )
    .await?;
    Ok(Some(turn))
}

/// What the core proved apart from what the goal's agent accepted on its own judgement and what a linked goal finished,
/// as the finish keeps them (lina#109, lina#55).
const CHECKED: [(&str, &str); 3] = [
    ("Proven by the core's check of the done-when:", "proven"),
    (
        "Accepted by the goal's agent, not proven by the core:",
        "not_proven",
    ),
    ("Done by a linked goal:", "delegated"),
];

async fn material(tx: &Transaction<'_>, end: &Row, finish: &Value) -> Result<String, StoreError> {
    let goal: Uuid = end.get("goal_id");
    let (title, state, why, line): (&str, &str, &str, &str) = (
        end.get("title"),
        end.get("state"),
        end.get("state_why"),
        end.get("line"),
    );
    let ended = if state == "stopped" {
        format!("stopped - {why}")
    } else {
        state.to_owned()
    };
    let mut lines = vec![format!("{title} (goal {goal}) ended: {ended}")];
    super::transfer::outstanding(tx, end.get("conversation_id"), &mut lines).await?;
    if !line.is_empty() {
        lines.push(format!("Line: {line}"));
    }
    if let Some(expected) = finish["expected"].as_str() {
        lines.push(format!("Expected: {expected}"));
    }
    let (runs, files) = run_facts(tx, goal).await?;
    section_bullets(&mut lines, "Runs:", &runs);
    for (heading, list) in CHECKED {
        let tasks: Vec<String> = finish[list]
            .as_array()
            .into_iter()
            .flatten()
            .map(|task| {
                let (title, when) = (task["title"].as_str(), task["done_when"].as_str());
                let mut line = format!(
                    "{}. {} (done when: {})",
                    task["n"],
                    title.unwrap_or(""),
                    when.unwrap_or("")
                );
                if let Some(pr) = task["pull_request"].as_str() {
                    let _ = write!(line, "; pull request submitted: {pr}");
                }
                if let Some(goal) = task["goal"].as_str() {
                    let _ = write!(line, "; goal {goal}");
                }
                line
            })
            .collect();
        section_bullets(&mut lines, heading, &tasks);
    }
    section_bullets(&mut lines, "Files:", &files);
    let mut reports = Vec::new();
    for r in tx.query(REPORTS, &[&goal.to_string()]).await? {
        reports.extend(bullets(&[r.get(0)]));
        reports.extend(r.get::<_, &str>(1).lines().map(|l| format!("  {l}")));
    }
    section(&mut lines, "Reports:", reports);
    let session: Uuid = end.get("conversation_id");
    let last: Option<Uuid> = end.get("final_turn");
    let finish = talk::finish_messages(tx, session, last).await?;
    if last.is_some() {
        let usage = tx
            .query_one(
                "SELECT report_tokens, report_cost, unknown_tokens, unknown_cost
            FROM goals.goal_receipts(ARRAY[$1::uuid])",
                &[&goal],
            )
            .await?;
        if finish.is_empty() {
            lines.push("The final turn left no report. Use the work record above.".into());
        }
        let amount = |column: usize| match usage.get::<_, Option<&str>>(column) {
            None => "unknown".to_owned(),
            Some(value) => match usage.get::<_, i64>(column + 2) {
                0 => value.to_owned(),
                missing => format!("{value} ({missing} calls unknown)"),
            },
        };
        lines.push(format!(
            "Include the goal's model use in your reply. Tokens: {}. Cost in USD: {}.",
            amount(0),
            amount(1)
        ));
    }
    section(&mut lines, "Finish report:", finish);
    Ok(format!("{}\n\n{WHY}", lines.join("\n")))
}
