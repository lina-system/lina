//! What a step's lost access holds back (lina#675). PROVISIONAL, an open owner choice. Before it, a sign-in, permission
//! or missing-program failure stopped the whole of a goal linked to an owner request (lina#2000) and held nothing in a
//! goal with no such link, so there this rule holds more than before.
//!
//! Such a failure stands while the step's last ended run is that failure. It ends when a retry of the step ends any
//! other way, when the step is dropped, or when the goal is resumed. While it stands, a step that needs the same access
//! does not start and its queued run is not given out, unless the session or the person asked for that run. Everything
//! is read from the runs at that moment and nothing is stored, so the rule can change without a migration.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::{Value, json};
use uuid::Uuid;

use super::recovery::Cause;
use super::{GoalId, TaskId, exec, query_col};
use crate::nodes::{ACTIVE_OFFERS, MachineId};
use crate::store::{StoreError, Transaction};

macro_rules! kinds {
    () => {
        "('authentication', 'permission', 'missing_binary')"
    };
}
pub(super) use kinds;

/// The steps whose access failure stands. The report's time counts, since a verdict after a resume moves `state_at`.
macro_rules! lost {
    () => {
        concat!(
            "(SELECT o.goal_id, o.task_id, o.n, o.title, o.repo, o.secrets, f.tool, f.node_id, f.failure_kind
              FROM goals.tasks o JOIN goals.goals g USING (goal_id) CROSS JOIN LATERAL (
                  SELECT e.tool, e.node_id, e.failure_kind, coalesce(e.last_report_at, e.state_at) AS at FROM goals.runs e
                  WHERE e.task_id = o.task_id AND e.state IN ('unverified', 'rejected')
                    AND e.failure_kind IS DISTINCT FROM 'lost' ORDER BY e.attempt DESC LIMIT 1) f
              WHERE o.state = 'planned' AND g.state = 'open' AND f.at >= g.state_at
                AND f.failure_kind IN ",
            kinds!(),
            ")"
        )
    };
}

/// The steps `s`, with their queued run `q` if any, that need what step `l` lost, named in `u.what`. A refused sign-in
/// and a missing program go with the worker's tool, so a failed model sign-in holds every engine step. A step that
/// names no tool may be given that one. The shell is no account and no program of its own. A refused sign-in or
/// permission also goes with the vault items and the repository of the step.
///
/// A program is missing on a node, not in the goal: the step is held only while no other active node could take it, and
/// `at`, the node that asks for a run, is refused when the program is missing there. `lost` names the failed steps.
fn held_at(lost: &str, at: Option<&str>) -> String {
    let fit = super::run::machine_can_take(
        "other.tools",
        "other.facts",
        "other.os_only",
        "coalesce(q.tool, s.tool)",
        "s.needs->'joined'",
    );
    let here = at.map_or_else(String::new, |node| format!("l.node_id = {node} OR "));
    format!(
        "goals.tasks s LEFT JOIN goals.runs q ON q.task_id = s.task_id AND q.state = 'queued'
         JOIN {lost} l ON l.goal_id = s.goal_id AND l.task_id <> s.task_id
         CROSS JOIN LATERAL (SELECT coalesce(
             CASE WHEN l.failure_kind <> 'permission' AND l.tool <> 'shell' AND coalesce(q.tool, s.tool, l.tool) = l.tool
                  THEN 'the tool ' || l.tool END,
             CASE WHEN l.failure_kind <> 'missing_binary' THEN coalesce(
                 (SELECT format('the vault item \"%s\"', min(mine ->> 'item'))
                  FROM jsonb_array_elements(s.secrets) mine JOIN jsonb_array_elements(l.secrets) theirs
                      ON mine ->> 'item' = theirs ->> 'item' HAVING count(*) > 0),
                 CASE WHEN s.repo = l.repo THEN 'the same repository' END) END) AS what) u
         WHERE s.state = 'planned' AND s.doer IS NULL AND u.what IS NOT NULL
           AND coalesce(q.started_by, 'plan') IN ('plan', 'rule')
           AND (l.failure_kind <> 'missing_binary' OR {here}NOT EXISTS (
               SELECT FROM {ACTIVE_OFFERS} other WHERE {fit} AND NOT EXISTS (
                   SELECT FROM {lost} z WHERE z.goal_id = s.goal_id AND z.failure_kind = 'missing_binary'
                     AND z.tool = l.tool AND z.node_id = other.node_id)))"
    )
}

/// [`held_at`] for a step that no node asks for yet.
pub(super) fn held() -> &'static str {
    static SQL: LazyLock<String> = LazyLock::new(|| held_at(lost!(), None));
    SQL.as_str()
}

static RUN_HELD: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT EXISTS (SELECT FROM {} AND s.task_id = $1)",
        held_at(lost!(), Some("$2"))
    )
});
/// The failed steps with no new run on its way, and the steps that would start or run now but for them. Every read of
/// goals asks this, so it finds the failures first and most often ends there.
static SHOWN: LazyLock<String> = LazyLock::new(|| {
    format!(
        "WITH failed AS MATERIALIZED (SELECT * FROM {} f WHERE f.goal_id = ANY ($1))
        SELECT DISTINCT ON (goal_id, n) goal_id, title, what, lost_by, failure_kind FROM (
            SELECT l.goal_id, l.n, l.title, NULL AS what, NULL AS lost_by, l.failure_kind FROM failed l
            WHERE NOT EXISTS (SELECT FROM goals.runs r WHERE r.task_id = l.task_id
                              AND r.state IN ('queued', 'running', 'checking'))
            UNION ALL
            SELECT s.goal_id, s.n, s.title, u.what, l.title, l.failure_kind FROM {}
              AND (q.run_id IS NOT NULL OR goals.step_ready(s.task_id))) shown
        ORDER BY goal_id, n, lost_by NULLS FIRST",
        lost!(),
        held_at("failed", None)
    )
});
/// The goal's request is blocked on lost access, and no step but the failed ones has an ended run to decide on.
const WAITS: &str = concat!(
    "SELECT EXISTS (SELECT FROM goals.request_ledger_goals lg JOIN goals.request_ledger b USING (ledger_id)
            WHERE lg.goal_id = $1 AND b.state = 'blocked' AND b.blocker_kind IN ",
    kinds!(),
    ") AND EXISTS (SELECT FROM ",
    lost!(),
    " l WHERE l.goal_id = $1)
        AND NOT EXISTS (SELECT FROM goals.tasks t CROSS JOIN LATERAL (
                SELECT r.state, r.review_deadline FROM goals.runs r WHERE r.task_id = t.task_id
                ORDER BY r.attempt DESC LIMIT 1) r
            WHERE t.goal_id = $1 AND t.state = 'planned'
              AND (r.state IN ('rejected', 'cancelled')
                   OR r.state = 'unverified' AND coalesce(r.review_deadline <= now(), true))
              AND NOT EXISTS (SELECT FROM ",
    lost!(),
    " l WHERE l.task_id = t.task_id))"
);

/// Whether `node` is not given the task's queued run, since another step lost access it needs.
pub(super) async fn run_held(
    tx: &Transaction<'_>,
    task: TaskId,
    node: MachineId,
) -> Result<bool, StoreError> {
    query_col(tx, &RUN_HELD, &[&task.0, &node.0]).await
}

/// Whether only the person can move the goal on: waking its session would repeat what the card says already.
pub(super) async fn waits_for_person(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<bool, StoreError> {
    query_col(tx, WAITS, &[&goal.0]).await
}

/// The goal's requests that lost access blocks, once no such failure stands in any goal they started.
const REOPEN: &str = concat!(
    "UPDATE goals.request_ledger l SET state = 'open', blocker_kind = NULL, blocker_reason = NULL,
            next_action = format('follow goal %s', lg.goal_id), no_progress_count = 0, last_failure_sig = NULL, updated_at = now()
        FROM goals.request_ledger_goals lg
        WHERE lg.ledger_id = l.ledger_id AND lg.goal_id = $1 AND l.state = 'blocked' AND l.blocker_kind IN ",
    kinds!(),
    " AND NOT EXISTS (SELECT FROM goals.request_ledger_goals part JOIN ",
    lost!(),
    " f ON f.goal_id = part.goal_id WHERE part.ledger_id = l.ledger_id)"
);

/// Lets go of the requests that no longer wait for access, after a run of the goal made verified progress. The goal went
/// on without a stop, so no resume clears them.
pub(super) async fn reopen_requests(tx: &Transaction<'_>, goal: GoalId) -> Result<(), StoreError> {
    exec(tx, REOPEN, &[&goal.0]).await
}

struct Shown {
    task: String,
    why: String,
}

/// The failed and the held steps of each goal, with the reason.
pub(crate) struct Waiting(HashMap<Uuid, Vec<Shown>>);

impl Waiting {
    /// Says it in the `detail` of `goals.goal_stand`, as the view says a step the plan holds, in place of the line that
    /// calls the step queued or about to start. The whole title counts, since one title can end as another does.
    pub(crate) fn tell(&self, goal: Uuid, detail: &mut Vec<String>) {
        for Shown { task, why } in self.0.get(&goal).into_iter().flatten() {
            let plain = |line: &String| {
                let limited = || line.strip_prefix("usage limit until ")?.split_once("Z: ");
                let title = line
                    .strip_prefix("queued: ")
                    .or_else(|| line.strip_prefix("to start: "))
                    .or_else(|| limited().map(|(_, title)| title));
                title == Some(task.as_str())
            };
            if let Some(at) = detail.iter().position(plain) {
                detail.remove(at);
            }
            detail.push(format!("held: {task}: {why}"));
        }
    }
}

pub(crate) async fn waiting(tx: &Transaction<'_>, goals: &[Uuid]) -> Result<Waiting, StoreError> {
    let mut found: HashMap<Uuid, Vec<Shown>> = HashMap::new();
    if goals.is_empty() {
        return Ok(Waiting(found));
    }
    for row in super::query_standing(tx, &SHOWN, &[&goals]).await? {
        let line = Cause::recorded(row.get(4)).line();
        let why = match (row.get::<_, Option<&str>>(2), row.get::<_, Option<&str>>(3)) {
            (Some(what), Some(step)) => {
                format!("it needs {what}, which failed for \"{step}\": {line}")
            }
            _ => format!("its last run failed: {line}"),
        };
        let task = row.get(1);
        found
            .entry(row.get(0))
            .or_default()
            .push(Shown { task, why });
    }
    Ok(Waiting(found))
}

/// Names the failed and the held steps in the `detail` and the `waits` of each goal's card, in place of a plain
/// `queued` or `to_start`. A stuck goal's card has no `detail`.
pub(super) async fn show(tx: &Transaction<'_>, items: &mut [Value]) -> Result<(), StoreError> {
    let id = |item: &Value| -> Option<Uuid> {
        (item["kind"] == "goal").then(|| item["id"].as_str()?.parse().ok())?
    };
    let goals: Vec<Uuid> = items.iter().filter_map(id).collect();
    let mut found = waiting(tx, &goals).await?;
    for item in items {
        let Some(goal) = id(item) else { continue };
        if item["state"] != "stuck"
            && let Some(detail) = item["detail"].as_array()
        {
            let lines = detail.iter().filter_map(Value::as_str);
            let mut lines: Vec<String> = lines.map(str::to_owned).collect();
            found.tell(goal, &mut lines);
            item["detail"] = json!(lines);
        }
        let Some(steps) = found.0.remove(&goal) else {
            continue;
        };
        let Some(waits) = item
            .pointer_mut("/goal/waits")
            .and_then(Value::as_array_mut)
        else {
            continue;
        };
        for Shown { task, mut why } in steps {
            let listed = waits.iter().position(|w| {
                w["task"] == task.as_str()
                    && matches!(w["kind"].as_str(), Some("queued" | "to_start" | "held"))
            });
            if let Some(plan) = listed.and_then(|at| waits[at]["why"].as_str()) {
                why = format!("{plan}; {why}");
            }
            let held = json!({"kind": "held", "task": task, "why": why});
            match listed {
                Some(at) => waits[at] = held,
                None => waits.push(held),
            }
        }
    }
    Ok(())
}
