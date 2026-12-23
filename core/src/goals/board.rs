//! The board (lina#384): what waits on the person across all agents, what is under way and what ended, in the order
//! every client shows it. It is read from the record each time and stores nothing.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::read::{self, Item};
use crate::store::{StoreError, Transaction};

/// One row for each item on the board. An item is in one group at most: a goal that waits on the person is not also
/// under way, and one with a run still under way has not ended yet.
///
/// `failed` is the newest last run of a planned task that left the task undone. In a stopped goal a cancelled run
/// counts only when its node was lost: the stop itself cancels the live runs. In an open goal it is read only while
/// a linked request is blocked, when the drive starts nothing more by itself.
///
/// A question that went ahead on its recommendation waits on nobody, so it does not stand in for its goal.
const BOARD: &str = "WITH goal AS MATERIALIZED (
        SELECT g.goal_id, g.state, g.state_at, g.created_at, g.due, g.line, g.task_id IS NULL AS top,
            g.state_why = 'person' AS by_person, g.limit_reason IS NOT NULL AS limited,
            g.seen_at IS NULL OR g.seen_at < g.state_at AS unseen,
            EXISTS (SELECT FROM goals.todos w WHERE w.goal_id = g.goal_id AND w.state = 'open'
                AND NOT goals.went_ahead(w.todo_id)) AS asked,
            failed.run_id AS failed, live.run_id AS live, blocked.since AS blocked_since
        FROM goals.goals g
        LEFT JOIN LATERAL (
            SELECT last.run_id FROM goals.tasks t
            JOIN LATERAL (SELECT r.run_id, r.state, r.cause, r.state_at FROM goals.runs r
                WHERE r.task_id = t.task_id ORDER BY r.attempt DESC LIMIT 1) last ON true
            WHERE t.goal_id = g.goal_id AND t.state = 'planned'
                AND (last.state IN ('rejected', 'unverified')
                    OR (last.state = 'cancelled' AND (g.state = 'open' OR last.cause = 'lost')))
            ORDER BY last.state_at DESC, last.run_id LIMIT 1) failed ON true
        LEFT JOIN LATERAL (
            SELECT r.run_id FROM goals.runs r JOIN goals.tasks t USING (task_id)
            WHERE t.goal_id = g.goal_id AND r.state IN ('running', 'checking', 'queued')
            ORDER BY array_position(ARRAY['running', 'checking', 'queued'], r.state), r.state_at DESC, r.run_id
            LIMIT 1) live ON true
        CROSS JOIN LATERAL (
            SELECT min(l.updated_at) AS since FROM goals.request_ledger_goals lg
            JOIN goals.request_ledger l USING (ledger_id)
            WHERE lg.goal_id = g.goal_id AND l.state = 'blocked') blocked
        WHERE g.state <> 'done' OR g.state_at >= $1::timestamptz - interval '7 days'
    ), stands AS (
        SELECT *, top AND NOT asked AND CASE state
                WHEN 'stopped' THEN limited OR failed IS NOT NULL
                WHEN 'open' THEN live IS NULL AND blocked_since IS NOT NULL AND failed IS NOT NULL
                ELSE false END AS waits
        FROM goal
    ), board AS (
        SELECT CASE w.opened_by WHEN 'person' THEN 'own' ELSE 'needs_me' END AS part, i.item_id, i.due,
            CASE w.opened_by WHEN 'person' THEN w.created_at ELSE greatest(w.state_at, w.shown_at) END AS at,
            NULL::uuid AS run_id, NULL::text AS goal_line
        FROM goals.items i JOIN goals.todos w ON w.todo_id = i.item_id
        WHERE i.kind = 'todo' AND i.on_person
        UNION ALL
        -- Opening a failed or stopped goal clears it. A blocked open goal stays: only the person can move it on.
        SELECT 'needs_me', goal_id, due, CASE state WHEN 'open' THEN blocked_since ELSE state_at END, failed, line
        FROM stands WHERE waits AND (state = 'open' OR unseen)
        UNION ALL
        SELECT 'working', goal_id, NULL, created_at, live, line
        FROM stands WHERE state <> 'done' AND live IS NOT NULL AND NOT (waits AND unseen)
        UNION ALL
        -- A goal its agent stopped with nothing failed has ended, and is shown as stopped.
        SELECT 'done', goal_id, NULL, state_at, NULL, NULL
        FROM stands WHERE top AND NOT by_person AND unseen AND state_at >= $1::timestamptz - interval '7 days'
            AND (state = 'done' OR (state = 'stopped' AND NOT asked AND NOT waits AND live IS NULL))
    )
    SELECT b.part, b.item_id, floor(extract(epoch FROM b.at))::bigint, b.goal_line,
        r.task_id, r.run_id, r.state, RUN_LINE, r.cause, r.result
    FROM board b LEFT JOIN goals.runs r ON r.run_id = b.run_id LEFT JOIN goals.tasks t ON t.task_id = r.task_id
    ORDER BY b.part, b.due NULLS LAST, CASE b.part WHEN 'done' THEN NULL ELSE b.at END, b.at DESC, b.item_id";

static ROWS: LazyLock<String> =
    LazyLock::new(|| BOARD.replace("RUN_LINE", super::activity::RUN_LINE));

/// The groups, in the order they are shown.
const PARTS: [&str; 4] = ["needs_me", "working", "done", "own"];

struct Row {
    part: String,
    at: i64,
    /// The line of the run the row names, else the goal's; none for a to-do and for a goal that ended.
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

/// The board at `now`; `hold`, `desk` and `contacts` are what [`read::items_by_id`] reads an item with.
pub async fn board(
    tx: &Transaction<'_>,
    now: DateTime<Utc>,
    hold: Duration,
    desk: bool,
    contacts: Option<&Value>,
) -> Result<Board, StoreError> {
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
        let run_line = r.get::<_, Option<&str>>(6).and_then(|state| {
            read::run_line(state, r.get(7), r.get(8), r.get(9)).filter(|line| !line.is_empty())
        });
        board.rows.push(Row {
            part: r.get(0),
            at: r.get(2),
            line: r
                .get::<_, Option<String>>(3)
                .map(|goal| run_line.unwrap_or(goal)),
            task: r.get(4),
            run: r.get(5),
        });
        board.items.push(item);
    }
    Ok(board)
}
