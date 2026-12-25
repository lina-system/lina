//! The board (lina#384): what waits on the person across all agents, what is under way and what ended, in the order
//! every client shows it. It is read from the record each time and stores nothing.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::read::{self, Item};
use super::recovery::Cause;
use super::run_result::{Outcome, RunResult};
use crate::store::{StoreError, Transaction};

/// The last runs of the planned tasks of goal `g` that left their task undone: all of them, the time of the newest, and
/// the one to name, which is the newest the person has not seen, else the newest. In a stopped goal a cancelled run
/// counts only when its node was lost: the stop itself cancels the live runs. In an open goal it is read only while
/// a linked request is blocked, when the drive starts nothing more by itself.
///
/// A run in its check when the goal stops can fail later, so such a failure is news of an ended goal too, here and in
/// the mark of [`super::goal::goal_seen`].
macro_rules! last_failures {
    () => {
        "SELECT array_agg(last.run_id) AS runs, max(last.state_at) AS state_at,
                (array_agg(last.run_id ORDER BY last.run_id = ANY (g.seen_runs), last.state_at DESC, last.run_id))[1] AS run_id
            FROM goals.tasks t
            JOIN LATERAL (SELECT r.run_id, r.state, r.cause, r.state_at FROM goals.runs r
                WHERE r.task_id = t.task_id ORDER BY r.attempt DESC LIMIT 1) last ON true
            WHERE t.goal_id = g.goal_id AND t.state = 'planned'
                AND (last.state IN ('rejected', 'unverified')
                    OR (last.state = 'cancelled' AND (g.state = 'open' OR last.cause = 'lost')))"
    };
}
pub(super) use last_failures;

/// The time of the news of goal `g`, and whether the person has not seen all of it. A failure carries the time its
/// transaction began, which can be before the person opened the goal, so the runs they saw decide, not the time alone.
macro_rules! news {
    () => {
        "SELECT greatest(g.state_at, failed.state_at) AS at,
            g.seen_at IS NULL OR g.seen_at < greatest(g.state_at, failed.state_at)
                OR NOT coalesce(failed.runs <@ g.seen_runs, true) AS unseen"
    };
}
pub(super) use news;

/// One row for each item on the board. An item is in one group at most: a goal that waits on the person is not also
/// under way, and one with a run still under way has not ended yet.
///
/// An ended goal the person has seen and that has no run under way is left out before the other lookups for each goal,
/// so old goals cost little.
///
/// A question that is held back, or that went ahead on its recommendation, is not on the person, so it does not stand
/// in for its goal.
const BOARD: &str = concat!("WITH goal AS MATERIALIZED (
        SELECT g.goal_id, g.state, g.created_at, g.due, g.line, g.task_id IS NULL AS top,
            -- The driver stops a goal at a limit it finds by itself with the limit as its reason only.
            coalesce(g.limit_reason, CASE WHEN g.state = 'stopped' AND g.state_why IN ('runs', 'wakes')
                THEN g.state_why END) AS limit_reason,
            -- A standalone run the person cancelled ends its goal: that is their own act.
            g.state_why, g.state_why = 'person' OR (g.state = 'stopped' AND g.state_why = 'cancelled' AND ",
                super::drive::no_wake_shell!("g.goal_id"), " AND EXISTS (
                SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = g.goal_id
                    AND t.state = 'planned' AND r.state = 'cancelled' AND r.cause = 'PERSON_STOPPED')) AS by_person,
            news.at AS news_at,
            news.unseen,
            g.goal_id IN (SELECT w.goal_id FROM goals.todos w WHERE w.goal_id IS NOT NULL AND w.state = 'open'
                AND w.shown_at IS NOT NULL AND NOT goals.went_ahead(w.todo_id)) AS asked,
            failed.run_id AS failed, live.run_id AS live, blocked.since AS blocked_since
        FROM goals.goals g
        CROSS JOIN LATERAL (", last_failures!(), ") failed
        CROSS JOIN LATERAL (", news!(), ") news
        LEFT JOIN LATERAL (
            SELECT r.run_id FROM goals.runs r JOIN goals.tasks t USING (task_id)
            WHERE t.goal_id = g.goal_id AND r.state IN ('running', 'checking', 'queued')
            ORDER BY array_position(ARRAY['running', 'checking', 'queued'], r.state), r.state_at DESC, r.run_id
            LIMIT 1) live ON true
        CROSS JOIN LATERAL (
            SELECT min(l.updated_at) AS since FROM goals.request_ledger_goals lg
            JOIN goals.request_ledger l USING (ledger_id)
            WHERE lg.goal_id = g.goal_id AND l.state = 'blocked') blocked
        WHERE (g.state <> 'done' OR g.state_at >= $1::timestamptz - interval '7 days')
            AND (g.state = 'open' OR news.unseen
                OR g.goal_id IN (SELECT t.goal_id FROM goals.runs r JOIN goals.tasks t USING (task_id)
                    WHERE r.state IN ('running', 'checking', 'queued')))
            AND NOT ", super::duty::carries_check!("g.goal_id"), "
    ), stands AS (
        SELECT *, top AND NOT asked AND CASE state
                WHEN 'stopped' THEN limit_reason IS NOT NULL OR failed IS NOT NULL OR (live IS NULL AND NOT by_person)
                WHEN 'open' THEN live IS NULL AND blocked_since IS NOT NULL AND failed IS NOT NULL
                ELSE false END AS waits
        FROM goal
    ), board AS (
        SELECT CASE w.opened_by WHEN 'person' THEN 'own' ELSE 'needs_me' END AS part, i.item_id, i.due,
            CASE w.opened_by WHEN 'person' THEN w.created_at ELSE greatest(w.state_at, w.shown_at) END AS at,
            NULL::uuid AS run_id, NULL::text AS goal_line, NULL::text AS limit_reason
        FROM goals.items i JOIN goals.todos w ON w.todo_id = i.item_id
        WHERE i.kind = 'todo' AND i.on_person
        UNION ALL
        -- Opening a failed or stopped goal clears it. A blocked open goal stays: only the person can move it on.
        SELECT 'needs_me', goal_id, due, CASE state WHEN 'open' THEN blocked_since ELSE news_at END, failed,
            CASE WHEN state = 'stopped' AND failed IS NULL AND limit_reason IS NULL
                THEN coalesce(NULLIF(line, ''), NULLIF(state_why, ''), 'The goal was stopped.') ELSE line END,
            limit_reason
        FROM stands WHERE waits AND (state = 'open' OR unseen)
        UNION ALL
        SELECT 'working', goal_id, NULL, created_at, live, line, NULL
        FROM stands WHERE state <> 'done' AND live IS NOT NULL AND NOT (waits AND unseen)
        UNION ALL
        SELECT 'done', goal_id, NULL, news_at, NULL, NULL, NULL
        FROM stands WHERE state = 'done' AND top AND NOT by_person AND unseen
            AND news_at >= $1::timestamptz - interval '7 days'
    )
    SELECT b.part, b.item_id, floor(extract(epoch FROM b.at))::bigint, b.goal_line,
        r.task_id, r.run_id, r.state, RUN_LINE, r.cause, r.result, r.failure_kind, b.limit_reason
    FROM board b LEFT JOIN goals.runs r ON r.run_id = b.run_id LEFT JOIN goals.tasks t ON t.task_id = r.task_id
    ORDER BY b.part, b.due NULLS LAST, CASE b.part WHEN 'done' THEN NULL ELSE b.at END, b.at DESC, b.item_id");

static ROWS: LazyLock<String> = LazyLock::new(|| {
    BOARD
        .replace("RUN_LINE", super::activity::RUN_LINE)
        .replace("PERSON_STOPPED", super::run::STOPPED_BY_PERSON)
});

/// The groups, in the order they are shown.
const PARTS: [&str; 4] = ["needs_me", "working", "done", "own"];

struct Row {
    part: String,
    at: i64,
    /// The line of the run the row names, else the goal's, and for a goal that waits [`why`] it does; none for a to-do
    /// and for a goal that ended.
    line: Option<String>,
    task: Option<Uuid>,
    run: Option<Uuid>,
}

pub struct Board {
    rows: Vec<Row>,
    /// The item of each of `rows`, in its order.
    pub items: Vec<Item>,
}

impl Board {
    /// The board as the API gives it.
    pub fn grouped(&self) -> Value {
        let mut groups = json!({});
        for part in PARTS {
            groups[part] = self
                .rows
                .iter()
                .zip(&self.items)
                .filter(|(row, _)| row.part == part)
                .map(|(row, item)| row.shown(item))
                .collect();
        }
        groups
    }
}

impl Row {
    fn shown(&self, item: &Item) -> Value {
        let Self {
            line, task, run, ..
        } = self;
        match self.part.as_str() {
            "needs_me" => json!({
                "item": item,
                "waiting_since": self.at,
                "failure": line.as_ref().map(|line| json!({"line": line, "task": task, "run": run})),
            }),
            "working" => json!({"item": item, "task": task, "run": run, "line": line}),
            _ => json!(item),
        }
    }
}

/// Why a goal waits, never empty. `goal` is the goal's line, and the rest is of the failed run, if one is named.
///
/// The run's own line is only progress and is never the reason, and neither is a success it claims: of a worker's words
/// only the reason of a blocked result counts. A lost or rejected run gives the failure the core recorded, in the core's
/// own words, before the goal's line, which can be older. The raw cause is never shown.
fn why(
    goal: String,
    state: Option<&str>,
    cause: Option<&str>,
    result: Option<&str>,
    kind: Option<&str>,
    limit: Option<&str>,
) -> String {
    if cause == Some(Cause::Lost.as_str()) {
        return Cause::Lost.line().to_owned();
    }
    if cause == Some(super::branch::SIGN_IN_REFUSED) {
        return super::activity::run_line!(sign_in).to_owned();
    }
    if let Some(report) = result.and_then(RunResult::parse)
        && report.result == Outcome::Blocked
    {
        return report.stands;
    }
    let line = match state {
        Some("rejected") => String::new(),
        Some("unverified") => cause.and_then(super::handoff::proof_line).unwrap_or(goal),
        _ => goal,
    };
    if !line.is_empty() {
        return line;
    }
    match (state, limit) {
        (None, Some(limit)) => format!("The goal reached its {limit} limit."),
        _ => Cause::recorded(kind.unwrap_or_default()).line().to_owned(),
    }
}

/// The board at `now`; `hold`, `desk` and `contacts` are what [`read::items_by_id`] reads an item with.
pub async fn board(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    hold: Duration,
    desk: bool,
    contacts: Option<&Value>,
) -> Result<Board, StoreError> {
    // On a large store the estimated cost of these reads makes PostgreSQL compile them for seconds, to read a few rows.
    tx.batch_execute("SET LOCAL jit = off").await?;
    let found = tx.query(ROWS.as_str(), &[&SystemTime::from(now)]).await?;
    let ids: Vec<Uuid> = found.iter().map(|r| r.get(1)).collect();
    let mut items: HashMap<Uuid, Item> = read::items_by_id(tx, &ids, hold, desk, contacts)
        .await?
        .into_iter()
        .map(|item| (item.id(), item))
        .collect();
    let mut board = Board {
        rows: Vec::with_capacity(ids.len()),
        items: Vec::with_capacity(ids.len()),
    };
    for (r, id) in found.iter().zip(&ids) {
        // Each statement has its own snapshot, so an item can be gone by the second one.
        let Some(item) = items.remove(id) else {
            continue;
        };
        let part: String = r.get(0);
        let state: Option<&str> = r.get(6);
        let line = r.get::<_, Option<String>>(3).map(|goal| {
            if part == "needs_me" {
                return why(goal, state, r.get(8), r.get(9), r.get(10), r.get(11));
            }
            state
                .and_then(|state| read::run_line(state, r.get(7), r.get(8), r.get(9)))
                .filter(|line| !line.is_empty())
                .unwrap_or(goal)
        });
        board.rows.push(Row {
            part,
            at: r.get(2),
            line,
            task: r.get(4),
            run: r.get(5),
        });
        board.items.push(item);
    }
    Ok(board)
}
