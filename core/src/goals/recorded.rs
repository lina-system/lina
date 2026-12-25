//! What the store records of a run or an outward act that failed (lina#1764), for the `recorded_failure` tool: codes and
//! references of the goals the agent keeps. A cause, a result or a reason in words stays in its row; the read only says
//! that there is one. A run names an earlier one as the attempt of the same task before it, an act attempt by its
//! `predecessor_attempt`.

use std::time::SystemTime;

use uuid::Uuid;

use super::{query_map, run};
use crate::store::{AgentId, StoreError, Transaction};

/// Whether run `r` failed or was stopped. One that waits for its review is unverified too, and has not failed: it has an
/// exit code, and the core's own words for it are none of [`run::EXECUTION_FAILURES`], which is `$3`. A run the core could
/// not start, or whose end it could not take, has no exit code. The cause can also hold the worker's own words, so nothing
/// in it rules a failure out.
macro_rules! failed {
    () => {
        "(r.state IN ('rejected', 'cancelled') OR r.state = 'unverified' AND (r.failure_kind IS NOT NULL
            OR r.exit_code IS NULL OR EXISTS (SELECT FROM unnest($3::text[]) AS w
                WHERE strpos(r.unverified_cause, w) > 0)))"
    };
}
/// Stopping a goal and dropping a task cancel the live run in the same transaction and keep the reason on their own row,
/// so the run's end has the time of theirs.
const RUN: &str = concat!(
    "SELECT r.attempt, r.state, r.cause, r.failure_kind, ",
    failed!(),
    ", r.state_at, r.started_by, g.goal_id, g.state, g.end_reason, t.n, t.state,
        (SELECT d.data ->> 'kind' FROM goals.decisions d WHERE d.goal_id = g.goal_id AND d.origin = 'default'
            AND d.data ->> 'kind' IN ('node_quiet', 'node_revoked')
            AND d.data @> jsonb_build_object('run_id', r.run_id) LIMIT 1),
        (SELECT p.run_id FROM goals.runs p WHERE p.task_id = r.task_id AND p.attempt = r.attempt - 1),
        e.cause, coalesce(e.words, false), coalesce(r.verified_by = 'core', false)
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
        LEFT JOIN LATERAL (
            SELECT 'task_dropped' AS cause, t.state_why <> '' AS words
            WHERE r.state = 'cancelled' AND t.state = 'dropped' AND t.state_at = r.state_at
            UNION ALL
            SELECT 'goal_stopped', g.state_why <> ''
            WHERE r.state = 'cancelled' AND g.state = 'stopped' AND g.state_at = r.state_at
            LIMIT 1) AS e ON true
    WHERE r.run_id = $1 AND g.agent = $2 AND NOT ",
    super::duty::carries_check!("g.goal_id")
);
const RUN_ACTS: &str = "SELECT h.act_id, h.attempt, h.state
    FROM goals.runs r JOIN goals.acts a USING (task_id) JOIN goals.act_attempts h USING (act_id)
    WHERE r.run_id = $1 AND h.run_id = r.run_id AND h.state IN ('failed', 'outcome_unknown')
    ORDER BY h.started_at, h.act_id, h.attempt";
/// `$3` is the attempt, null for the current one.
const ACT: &str = "SELECT h.attempt, a.kind, h.state, h.outcome_source, h.decision, h.result IS NOT NULL, h.state_at,
        h.run_id, h.predecessor_attempt
    FROM goals.acts a JOIN goals.act_attempts h USING (act_id) JOIN goals.tasks t ON t.task_id = a.task_id
        JOIN goals.goals g USING (goal_id)
    WHERE a.act_id = $1 AND g.agent = $2 AND h.attempt = coalesce($3::int, a.attempt)";
const RECENT_RUNS: &str = concat!(
    "SELECT r.run_id, r.state_at
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE g.agent = $1 AND r.state_at > now() - make_interval(days => $2) AND NOT ",
    super::duty::carries_check!("g.goal_id"),
    " AND ",
    failed!(),
    " ORDER BY r.state_at DESC LIMIT $4"
);
const RECENT_ACTS: &str = "SELECT a.act_id, a.state_at
    FROM goals.acts a JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE g.agent = $1 AND a.state_at > now() - make_interval(days => $2)
      AND a.state IN ('failed', 'outcome_unknown')
    ORDER BY a.state_at DESC LIMIT $3";

pub(crate) struct RecordedRun {
    pub(crate) attempt: i32,
    pub(crate) state: String,
    pub(crate) cause: Option<String>,
    /// The run's row, or that of the goal or task it ended with, also holds a cause in words.
    pub(crate) words: bool,
    pub(crate) failed: bool,
    /// The person ended it, or it ended with its goal or its task.
    pub(crate) stopped: bool,
    pub(crate) at: SystemTime,
    pub(crate) started_by: String,
    pub(crate) goal: Uuid,
    pub(crate) goal_state: String,
    pub(crate) goal_end_reason: Option<String>,
    pub(crate) task: i32,
    pub(crate) task_state: String,
    /// Why the core took the run off its node and queued the next attempt.
    pub(crate) node_event: Option<String>,
    pub(crate) previous: Option<Uuid>,
    /// The acts this run began that failed or whose outcome is unknown: the act, its attempt and its state.
    pub(crate) acts: Vec<(Uuid, i32, String)>,
}

pub(crate) struct RecordedAct {
    pub(crate) attempt: i32,
    pub(crate) kind: String,
    pub(crate) state: String,
    pub(crate) outcome_source: Option<String>,
    pub(crate) decision: Option<String>,
    /// The row also holds a result in words.
    pub(crate) words: bool,
    pub(crate) at: SystemTime,
    pub(crate) run: Uuid,
    pub(crate) predecessor: Option<i32>,
}

impl RecordedAct {
    pub(crate) fn failed(&self) -> bool {
        matches!(self.state.as_str(), "failed" | "outcome_unknown")
    }
}

pub(crate) async fn run(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Uuid,
) -> Result<Option<RecordedRun>, StoreError> {
    let params: super::Params<'_> = &[&id, &agent.as_str(), &run::EXECUTION_FAILURES.as_slice()];
    let Some(row) = tx.query_opt(RUN, params).await? else {
        return Ok(None);
    };
    let (text, kind, failed): (&str, Option<&str>, bool) = (row.get(2), row.get(3), row.get(4));
    let ended_with: Option<&str> = row.get(14);
    // An agent's verdict is kept as the cause too, with the agent as its author. Only the core cancels a run.
    let by_core = row.get::<_, &str>(1) == "cancelled" || row.get(16);
    let code = run::recorded_cause(text).filter(|_| by_core);
    let kind = kind
        .filter(|_| failed)
        .map(|k| super::recovery::Cause::recorded(k).as_str());
    let stopped = by_core && run::by_person(text) || ended_with.is_some();
    let acts = query_map(tx, RUN_ACTS, &[&id], |r| (r.get(0), r.get(1), r.get(2))).await?;
    Ok(Some(RecordedRun {
        attempt: row.get(0),
        cause: code.or(ended_with).or(kind).map(str::to_owned),
        words: failed && code.is_none() && !text.is_empty() || row.get(15),
        failed,
        stopped,
        at: row.get(5),
        started_by: row.get(6),
        goal: row.get(7),
        goal_state: row.get(8),
        goal_end_reason: row.get(9),
        task: row.get(10),
        task_state: row.get(11),
        node_event: row.get(12),
        // A stop needs no earlier attempt to explain it.
        previous: row.get::<_, Option<Uuid>>(13).filter(|_| !stopped),
        acts,
        state: row.get(1),
    }))
}

pub(crate) async fn act(
    tx: &Transaction<'_>,
    agent: &AgentId,
    id: Uuid,
    attempt: Option<i32>,
) -> Result<Option<RecordedAct>, StoreError> {
    let row = tx.query_opt(ACT, &[&id, &agent.as_str(), &attempt]).await?;
    Ok(row.map(|row| RecordedAct {
        attempt: row.get(0),
        kind: row.get(1),
        state: row.get(2),
        outcome_source: row.get(3),
        decision: row.get(4),
        words: row.get(5),
        at: row.get(6),
        run: row.get(7),
        predecessor: row.get(8),
    }))
}

/// The newest `limit` runs of the last `days` that failed or were stopped, each with its time.
pub(crate) async fn recent_runs(
    tx: &Transaction<'_>,
    agent: &AgentId,
    days: i32,
    limit: i64,
) -> Result<Vec<(Uuid, SystemTime)>, StoreError> {
    let params: super::Params<'_> = &[
        &agent.as_str(),
        &days,
        &run::EXECUTION_FAILURES.as_slice(),
        &limit,
    ];
    query_map(tx, RECENT_RUNS, params, |r| (r.get(0), r.get(1))).await
}

/// The newest `limit` acts of the last `days` that failed or whose outcome is unknown, each with its time.
pub(crate) async fn recent_acts(
    tx: &Transaction<'_>,
    agent: &AgentId,
    days: i32,
    limit: i64,
) -> Result<Vec<(Uuid, SystemTime)>, StoreError> {
    query_map(tx, RECENT_ACTS, &[&agent.as_str(), &days, &limit], |r| {
        (r.get(0), r.get(1))
    })
    .await
}
