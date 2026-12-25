//! Goals, their lines, and their decisions.

use std::time::SystemTime;

use serde::Serialize;
use tokio_postgres::types::ToSql;
use uuid::Uuid;

use super::{
    GoalId, Kind, RunId, TaskId, TodoId, artifact, emit, event, exec, exec_hit, exists, lock,
    lock_exec_event, query_col, query_map, query_opt_col, run, touch,
};
use crate::outgoing::{self, NewOutgoing, OutgoingError};
use crate::playbook::Pair;
use crate::store::{AgentId, StoreError, Transaction};

const OPEN: &str =
    "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, area, purpose)
    VALUES ($1, $2, $3, $4, $5, $6, $7)";
const OPEN_EXPECTED: &str =
    "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, area, purpose, expected)
    VALUES ($1, $2, $3, $4, $5, $6, $7, $8)";
const LINK: &str = "UPDATE goals.goals SET task_id = $2 WHERE goal_id = $1";
const CLOSED: &str = "SELECT FROM goals.goals WHERE goal_id = $1 AND agent = $2 AND state = 'done'";
const FOLLOW: &str = "UPDATE goals.goals SET follows = $2 WHERE goal_id = $1";
/// Single statement so inserting the old title and updating the current title share a snapshot.
const RENAME: &str = concat!(
    "WITH old AS (
        SELECT goal_id, title FROM goals.goals WHERE goal_id = $1 AND title IS DISTINCT FROM $2),
    kept AS (
        INSERT INTO goals.goal_titles (goal_id, n, title)
        SELECT goal_id, coalesce((SELECT max(n) FROM goals.goal_titles WHERE goal_id = old.goal_id), 0) + 1, title
        FROM old RETURNING goal_id),
    renamed AS (
        UPDATE goals.goals AS g SET title = $2, ",
    changed_at!(),
    ", wake_tries = 0
        FROM old WHERE g.goal_id = old.goal_id RETURNING g.goal_id)
    SELECT renamed.goal_id FROM renamed JOIN kept ON kept.goal_id = renamed.goal_id"
);
/// Single statement so keeping the old line and setting the new one share a snapshot.
const EXPECT: &str = concat!(
    "WITH old AS (
        SELECT goal_id, expected FROM goals.goals WHERE goal_id = $1 AND expected IS DISTINCT FROM $2),
    kept AS (
        INSERT INTO goals.goal_expected (goal_id, n, expected)
        SELECT goal_id, coalesce((SELECT max(n) FROM goals.goal_expected WHERE goal_id = old.goal_id), 0) + 1, expected
        FROM old WHERE expected IS NOT NULL)
    UPDATE goals.goals AS g SET expected = $2, ",
    changed_at!(),
    ", wake_tries = 0
    FROM old WHERE g.goal_id = old.goal_id"
);
const PLAYBOOK: &str = concat!(
    "UPDATE goals.goals SET how = $2, what = $3, ",
    changed_at!(),
    ", wake_tries = 0
    WHERE goal_id = $1 AND (how, what) IS DISTINCT FROM ($2, $3)"
);
const RECHECK: &str =
    "UPDATE goals.tasks SET recheck = true WHERE goal_id = $1 AND state IN ('planned', 'done')";
const KEEP: &str = "UPDATE goals.tasks SET recheck = false WHERE goal_id = $1 AND n = ANY($2)";
const TO_RECHECK: &str =
    "SELECT n FROM goals.tasks t WHERE goal_id = $1 AND recheck AND state IN ('planned', 'done')
      AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id = t.goal_id
                      AND newer.needs->>'replaces' = t.n::text) ORDER BY n";
const STOP: &str = concat!(
    "UPDATE goals.goals SET state = 'stopped', state_why = $2, end_reason = $4, state_at = coalesce($3::timestamptz, now()), ",
    changed_at!("coalesce($3::timestamptz, now())"),
    ", wake_tries = 0
    WHERE goal_id = $1 AND state = 'open'"
);
const FIRST: &str = "SELECT t.goal_id FROM goals.goals g JOIN goals.tasks t USING (task_id)
    WHERE g.goal_id = $1 AND t.state = 'planned'";
const PARTS: &str = "SELECT g.goal_id FROM goals.goals g JOIN goals.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND t.state = 'planned' AND g.state = 'open' ORDER BY t.n";
const LIVE_RUNS: &str = "SELECT r.run_id FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state IN ('queued','running') ORDER BY t.n";
const RESUME: &str = concat!(
    "UPDATE goals.goals SET state = 'open', state_why = '', end_reason = NULL, state_at = now(), ",
    changed_at!(),
    ", wake_tries = 0, wakes = 0,
        limit_reason = NULL, final_turn = NULL
    WHERE goal_id = $1 AND state = 'stopped'"
);
const DONE: &str = concat!(
    "UPDATE goals.goals g SET state = 'done', state_why = $3,
        end_reason = CASE WHEN $3 = 'person' THEN 'person_ended' ELSE 'completed' END,
        line = coalesce($2, g.line), state_at = now(), ",
    changed_at!(),
    ", wake_tries = 0
    WHERE g.goal_id = $1 AND g.state = 'open'
      AND NOT EXISTS (SELECT FROM goals.tasks t WHERE t.goal_id = g.goal_id AND t.state = 'planned'
                      AND goals.step_skipped(t.task_id) IS NULL)
      AND NOT EXISTS (SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id)
                      WHERE t.goal_id = g.goal_id AND r.state NOT IN ('proven','accepted','rejected','cancelled'))"
);
const UNFINISHED: &str = "SELECT n, 0, 'task ' || n || ' (' || title || ') is still planned'
    FROM goals.tasks WHERE goal_id = $1 AND state = 'planned' AND goals.step_skipped(task_id) IS NULL
    UNION ALL
    SELECT t.n, r.attempt, 'run ' || r.attempt || ' of task ' || t.n || ' (' || t.title || ') is ' || r.state
        || ' and has no verdict'
    FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE t.goal_id = $1 AND r.state NOT IN ('proven', 'accepted', 'rejected', 'cancelled')
    ORDER BY 1, 2";
const HAND_BACK: &str = "UPDATE goals.tasks t SET state = 'done', state_at = now(), line = g.line
    FROM goals.goals g WHERE g.goal_id = $1 AND t.task_id = g.task_id AND t.state = 'planned'
    RETURNING t.task_id, t.goal_id";
const AREA: &str = concat!(
    "UPDATE goals.goals SET area = $2, ",
    changed_at!(),
    ", wake_tries = 0
    WHERE goal_id = $1 AND state = 'open' AND area IS DISTINCT FROM $2"
);
/// A goal whose done mark the owner undid keeps its row, so the next end writes over it.
const RETRO: &str = "INSERT INTO goals.retros (goal_id, worked, failed) VALUES ($1, $2, $3)
    ON CONFLICT (goal_id) DO UPDATE SET worked = excluded.worked, failed = excluded.failed, at = now()";
/// What holds a done mark: whose it is, whether its result already went on (a goal follows it, or the mark handed a
/// part back), and whether its ten minutes are over.
const MARK: &str = "SELECT g.state = 'done' AND g.state_why = 'person',
        EXISTS (SELECT FROM goals.goals f WHERE f.follows = g.goal_id)
            OR EXISTS (SELECT FROM goals.tasks t
                       WHERE t.task_id = g.task_id AND t.state = 'done' AND t.state_at = g.state_at),
        g.state_at <= statement_timestamp() - interval '10 minutes'
    FROM goals.goals g WHERE g.goal_id = $1";
/// The files the mark accepted carry its transaction's time.
const UNACCEPT: &str = "UPDATE goals.artifacts a SET accepted_at = NULL
    FROM goals.runs r JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE a.run_id = r.run_id AND g.goal_id = $1 AND a.accepted_at = g.state_at";
const UNDO: &str = concat!(
    "UPDATE goals.goals SET state = 'open', state_why = '', end_reason = NULL, state_at = now(), ",
    changed_at!(),
    ",
        wake_tries = 0, wakes = 0
    WHERE goal_id = $1"
);
/// Only an ended goal with news since: a write on an open goal would give it a new handoff scope and cancel a handoff in
/// progress. The mark is the time of the news and the failed runs it shows, not the time of the opening: a failure that
/// waits for the lock meanwhile is not among those runs, so it stays news.
const SEEN: &str = concat!(
    "UPDATE goals.goals SET seen_at = seen.at, seen_runs = seen.runs
    FROM (SELECT g.goal_id, news.at, coalesce(failed.runs, '{}') AS runs
        FROM goals.goals g CROSS JOIN LATERAL (",
    super::board::last_failures!(),
    ") failed CROSS JOIN LATERAL (",
    super::board::news!(),
    ") news
        WHERE g.goal_id = $1 AND g.state IN ('done', 'stopped') AND news.unseen) seen
    WHERE goals.goal_id = seen.goal_id"
);
const KNOWN: &str = "SELECT FROM goals.goals WHERE goal_id = $1";
/// A linked goal (`task_id` set) reports to the goal that handed it the part, never to the person, whatever its task's state.
/// A goal that only carries a duty's check reports to its duty.
const GOAL_META: &str = concat!(
    "SELECT agent, title, line, (extract(epoch FROM state_at) * 1000000)::bigint
    FROM goals.goals g WHERE goal_id = $1 AND task_id IS NULL AND NOT ",
    super::duty::carries_check!("g.goal_id")
);
const GOAL_DONE_AND_VERIFIED: &str = "SELECT EXISTS (
        SELECT 1 FROM goals.goals g
        WHERE g.goal_id = $1 AND g.state = 'done'
          AND (
              EXISTS (
                  SELECT 1 FROM goals.runs r JOIN goals.tasks t USING (task_id)
                  WHERE t.goal_id = g.goal_id
                    AND (
                        r.state IN ('proven', 'accepted')
                        OR EXISTS (
                            SELECT 1 FROM goals.run_checks c
                            WHERE c.run_id = r.run_id AND c.observation IS NOT NULL
                              AND (c.observation->>'kind' IS DISTINCT FROM 'all'
                                   OR NOT (c.observation->'observations' @> '[null]'::jsonb))
                        )
                    )
              )
              OR NOT EXISTS (SELECT 1 FROM goals.tasks t WHERE t.goal_id = g.goal_id)
          )
    )";
const ITEM_HAS_ACTIVE_RUN: &str = "SELECT EXISTS (
        SELECT 1 FROM goals.runs r JOIN goals.tasks t USING (task_id)
        WHERE (t.goal_id = $1 OR t.task_id = $1 OR r.run_id = $1)
          AND r.state IN ('queued', 'running', 'checking')
    )";
const CURRENT_AREA: &str = "SELECT area FROM goals.goals WHERE goal_id = $1";
const KEPT_AREA: &str = "SELECT area FROM goals.goals WHERE goal_id = $1 AND agent = $2";
const WAKE: &str = "UPDATE goals.goals SET wake_tries = wake_tries + 1, wakes = wakes + 1 WHERE goal_id = $1 AND state = 'open'";
const FOLDERS: &str = "SELECT goal_id, title, area, floor(extract(epoch FROM created_at))::bigint, state = 'done' FROM goals.goals";
const LINE_SET: &str = "WITH g AS (UPDATE goals.goals SET line = $2 WHERE goal_id = $1 RETURNING 'goal' AS kind, goal_id),
         t AS (UPDATE goals.tasks SET line = $2 WHERE task_id = $1 RETURNING 'task', goal_id),
         w AS (UPDATE goals.todos SET line = $2 WHERE todo_id = $1 RETURNING 'todo', goal_id)
    SELECT * FROM g UNION ALL SELECT * FROM t UNION ALL SELECT * FROM w";
const DECISION_ADD_ID: &str = "INSERT INTO goals.decisions (goal_id, agent, sentence, data, origin, tier, todo_id, message_id, why, turn_id)
    SELECT goal_id, agent, $2, $3, $4, $5, $6, $7, $8, $9 FROM goals.goals WHERE goal_id = $1
    RETURNING decision_id";
const DECISION_HELD: &str = "SELECT EXISTS (SELECT FROM goals.decisions
    WHERE goal_id = $1 AND origin = 'person' AND todo_id IS NULL AND message_id = $2 AND sentence = $3)";
const WORK_PLAN: &str = "UPDATE goals.goals
    SET work_kit = $2, work_size = $3, placement = $4, pinned_node_id = $5
    WHERE goal_id = $1";
const STANDALONE_SHELL_RUN: &str = "SELECT g.goal_id, t.task_id, g.agent, g.title,
        g.state AS goal_state, g.state_why AS goal_state_why, t.state AS task_state,
        r.run_id, r.attempt, r.state AS run_state, nullif(r.cause, '') AS cause,
        r.exit_code, r.result,
        coalesce(ARRAY(
            SELECT a.name FROM goals.artifacts a
            WHERE a.run_id = r.run_id AND a.name <> 'RESULT.md'
            ORDER BY a.name
        ), '{}') AS artifacts
    FROM goals.goals g
    JOIN goals.tasks t ON t.goal_id = g.goal_id
    LEFT JOIN LATERAL (
        SELECT run_id, attempt, state, cause, exit_code, result
        FROM goals.runs
        WHERE task_id = t.task_id
        ORDER BY attempt DESC LIMIT 1
    ) r ON true
    WHERE g.goal_id = $1
      AND EXISTS (
          SELECT 1 FROM goals.tasks orig
          WHERE orig.goal_id = g.goal_id
            AND orig.tool = 'shell'
            AND orig.needs -> 'no_wake' = 'true'::jsonb
      )
    ORDER BY (t.state = 'dropped'), t.n DESC LIMIT 1";

pub async fn goal_set_work_plan(
    tx: &Transaction<'_>,
    goal: GoalId,
    work_kit: Option<&str>,
    work_size: Option<&str>,
    placement: Option<&str>,
    pinned_node_id: Option<Uuid>,
) -> Result<(), StoreError> {
    tx.execute(
        WORK_PLAN,
        &[&goal.0, &work_kit, &work_size, &placement, &pinned_node_id],
    )
    .await?;
    Ok(())
}

pub async fn goal_open(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    title: &str,
    direction: &str,
    area: Option<&str>,
    purpose: Option<&str>,
) -> Result<GoalId, StoreError> {
    goal_open_with(
        tx,
        agent,
        conversation,
        title,
        direction,
        area,
        purpose,
        None,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "matches goal_open fields plus the required expected line stored atomically"
)]
pub(super) async fn goal_open_expected(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    title: &str,
    direction: &str,
    area: Option<&str>,
    purpose: Option<&str>,
    expected: &str,
) -> Result<GoalId, StoreError> {
    goal_open_with(
        tx,
        agent,
        conversation,
        title,
        direction,
        area,
        purpose,
        Some(expected),
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared insert helper keeping a single goal event when expected is supplied at open"
)]
async fn goal_open_with(
    tx: &Transaction<'_>,
    agent: &AgentId,
    conversation: Uuid,
    title: &str,
    direction: &str,
    area: Option<&str>,
    purpose: Option<&str>,
    expected: Option<&str>,
) -> Result<GoalId, StoreError> {
    lock(tx).await?;
    let goal = GoalId(Uuid::new_v4());
    match expected {
        Some(expected) => {
            exec(
                tx,
                OPEN_EXPECTED,
                &[
                    &goal.0,
                    &agent.as_str(),
                    &conversation,
                    &title,
                    &direction,
                    &area,
                    &purpose,
                    &expected,
                ],
            )
            .await?;
        }
        None => {
            exec(
                tx,
                OPEN,
                &[
                    &goal.0,
                    &agent.as_str(),
                    &conversation,
                    &title,
                    &direction,
                    &area,
                    &purpose,
                ],
            )
            .await?;
        }
    }
    if let Some(area) = area {
        remember(tx, area).await?;
    }
    event(tx, Kind::Goal, goal.0).await?;
    Ok(goal)
}

pub async fn goal_rename(
    tx: &Transaction<'_>,
    goal: GoalId,
    title: &str,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    if !exists(tx, RENAME, &[&goal.0, &title]).await? {
        return Ok(false);
    }
    event(tx, Kind::Goal, goal.0).await?;
    Ok(true)
}

pub async fn goal_expect(
    tx: &Transaction<'_>,
    goal: GoalId,
    expected: &str,
) -> Result<bool, StoreError> {
    lock_exec_event(tx, EXPECT, &[&goal.0, &expected], Kind::Goal, goal.0).await
}

/// Sets the method and target the goal plans and checks by. When they change, every task planned before needs its proof
/// again, but the ones in `keep`, whose result holds under the corrected criteria too. Answers the tasks to recheck.
pub(crate) async fn goal_playbook(
    tx: &Transaction<'_>,
    goal: GoalId,
    pair: &Pair,
    keep: &[i32],
) -> Result<Vec<i32>, StoreError> {
    let what = pair.what.map(|what| what.key.as_str());
    let params: [&(dyn ToSql + Sync); 3] = [&goal.0, &pair.how.key, &what];
    lock(tx).await?;
    // A goal that just opened has no task to mark, and its opening already sent its event.
    if exec_hit(tx, PLAYBOOK, &params).await? && exec_hit(tx, RECHECK, &[&goal.0]).await? {
        event(tx, Kind::Goal, goal.0).await?;
    }
    exec(tx, KEEP, &[&goal.0, &keep]).await?;
    let rows = tx.query(TO_RECHECK, &[&goal.0]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// Whether the task's proof stands on a method or target that was corrected since.
pub(crate) async fn task_recheck(tx: &Transaction<'_>, task: TaskId) -> Result<bool, StoreError> {
    let sql = "SELECT recheck FROM goals.tasks WHERE task_id = $1";
    query_col(tx, sql, &[&task.0]).await
}

pub(crate) async fn goal_link(
    tx: &Transaction<'_>,
    goal: GoalId,
    task: TaskId,
) -> Result<(), StoreError> {
    exec(tx, LINK, &[&goal.0, &task.0]).await
}

/// A done goal of an agent, which a new goal of that agent may follow. The writers' lock it is read under keeps the
/// owner's undo of a done mark out until the link is stored.
#[derive(Debug)]
pub struct Closed(GoalId);

pub async fn goal_closed(
    tx: &Transaction<'_>,
    agent: &AgentId,
    goal: GoalId,
) -> Result<Option<Closed>, StoreError> {
    lock(tx).await?;
    let closed = exists(tx, CLOSED, &[&goal.0, &agent.as_str()]).await?;
    Ok(closed.then_some(Closed(goal)))
}

/// Links a goal just opened to the done goal it follows. Both goals' items change, so both get an event.
pub async fn goal_follow(
    tx: &Transaction<'_>,
    goal: GoalId,
    follows: Closed,
) -> Result<(), StoreError> {
    lock(tx).await?;
    exec(tx, FOLLOW, &[&goal.0, &follows.0.0]).await?;
    event(tx, Kind::Goal, goal.0).await?;
    event(tx, Kind::Goal, follows.0.0).await
}

/// Whether the id is a goal's, in any state.
pub async fn goal_known(tx: &Transaction<'_>, goal: GoalId) -> Result<bool, StoreError> {
    exists(tx, KNOWN, &[&goal.0]).await
}

/// Shared between [`goal_pause`] and `goals::read::item` so both agree on when a stopped goal is confirmed stopped.
macro_rules! goal_pause_counts {
    ($goal_id:literal) => {
        concat!(
            "WITH RECURSIVE tree(goal_id) AS (
                SELECT ", $goal_id, "
                UNION
                SELECT child.goal_id
                FROM goals.goals child
                JOIN goals.tasks ct ON ct.task_id = child.task_id
                JOIN tree ON ct.goal_id = tree.goal_id
            ),
            counts AS (
                SELECT
                    count(*) FILTER (
                        WHERE r.pause_observed = 'running'
                           OR (r.pause_wanted IS NULL AND r.state = 'cancelled'
                               AND r.exit_confirmed IS FALSE AND r.exit_claim_hash IS NOT NULL)
                    )::bigint AS pending_runs,
                    count(*) FILTER (
                        WHERE r.pause_observed = 'unknown'
                           OR (r.pause_wanted IS NULL AND r.state = 'cancelled'
                               AND r.exit_confirmed IS FALSE AND r.exit_claim_hash IS NULL)
                    )::bigint AS untracked_runs
                FROM goals.runs r
                JOIN goals.tasks pt USING (task_id)
                JOIN tree ON pt.goal_id = tree.goal_id
                WHERE r.pause_wanted = 'stopped'
                   OR (r.pause_wanted IS NULL AND r.state = 'cancelled' AND r.exit_confirmed IS FALSE)
            )"
        )
    };
}
pub(super) use goal_pause_counts;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PauseStatus {
    pub wanted: String,
    pub observed: String,
    pub done: bool,
    pub pending_runs: i64,
    pub untracked_runs: i64,
}

/// Returns the observed pause confirmation state of a stopped goal, including linked sub-goals.
pub async fn goal_pause(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<PauseStatus>, StoreError> {
    const SQL: &str = concat!(
        goal_pause_counts!("$1::uuid"),
        " SELECT pending_runs, untracked_runs FROM counts WHERE EXISTS (
            SELECT FROM goals.goals WHERE goal_id = $1 AND state = 'stopped'
        )"
    );
    let Some(row) = tx.query_opt(SQL, &[&goal.0]).await? else {
        return Ok(None);
    };
    let pending_runs: i64 = row.get(0);
    let untracked_runs: i64 = row.get(1);
    let observed = if pending_runs > 0 {
        "running"
    } else if untracked_runs > 0 {
        "unknown"
    } else {
        "stopped"
    };
    Ok(Some(PauseStatus {
        wanted: "stopped".to_owned(),
        observed: observed.to_owned(),
        done: pending_runs == 0 && untracked_runs == 0,
        pending_runs,
        untracked_runs,
    }))
}

/// Stops an open goal, cancels live runs, recursively stops linked sub-goals, and touches any waiting parent goal.
pub async fn goal_stop(tx: &Transaction<'_>, goal: GoalId, why: &str) -> Result<bool, StoreError> {
    goal_stop_inner(tx, goal, why, None, None, None).await
}

/// Stops an open goal with the agent's one line on what was checked or changed, which a duty's receipt keeps.
pub async fn goal_stop_with_line(
    tx: &Transaction<'_>,
    goal: GoalId,
    why: &str,
    line: Option<&str>,
) -> Result<bool, StoreError> {
    goal_stop_inner(tx, goal, why, None, None, line).await
}

/// Stops an open goal with an explicit structured [`super::ledger::EndReason`].
pub async fn goal_stop_with_reason(
    tx: &Transaction<'_>,
    goal: GoalId,
    reason: super::ledger::EndReason,
    why: &str,
) -> Result<bool, StoreError> {
    goal_stop_inner(tx, goal, why, None, Some(reason), None).await
}

pub async fn goal_stop_at(
    tx: &Transaction<'_>,
    goal: GoalId,
    why: &str,
    at: Option<SystemTime>,
) -> Result<bool, StoreError> {
    goal_stop_inner(tx, goal, why, at, None, None).await
}

async fn goal_stop_inner(
    tx: &Transaction<'_>,
    goal: GoalId,
    why: &str,
    at: Option<SystemTime>,
    reason: Option<super::ledger::EndReason>,
    line: Option<&str>,
) -> Result<bool, StoreError> {
    let reason_str = reason.map(super::ledger::EndReason::as_str);
    if !lock_exec_event(
        tx,
        STOP,
        &[&goal.0, &why, &at, &reason_str],
        Kind::Goal,
        goal.0,
    )
    .await?
    {
        return Ok(false);
    }
    for row in tx.query(LIVE_RUNS, &[&goal.0]).await? {
        run::cancel_at(tx, RunId(row.get(0)), at).await?;
    }
    for row in tx.query(PARTS, &[&goal.0]).await? {
        Box::pin(goal_stop_inner(
            tx,
            GoalId(row.get(0)),
            why,
            at,
            reason,
            None,
        ))
        .await?;
    }
    for row in tx.query(FIRST, &[&goal.0]).await? {
        touch(tx, GoalId(row.get(0))).await?;
    }
    if let Some(reason) = reason
        && reason != super::ledger::EndReason::Completed
    {
        let by = match reason {
            super::ledger::EndReason::ExplicitWithdrawal
            | super::ledger::EndReason::PersonEnded => super::ledger::EndBy::Person,
            _ => super::ledger::EndBy::Core,
        };
        let note = if why.trim().is_empty() {
            reason.as_str()
        } else {
            why
        };
        super::ledger::sync_goal_ended(tx, goal, reason, by, note).await?;
    }
    super::duty::receipt(tx, goal, false, why, line).await?;
    if why != "person" {
        record_goal_end_outgoing(tx, goal, true).await?;
    }
    Ok(true)
}

pub(crate) async fn goal_resume_checked(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<bool, StoreError> {
    let resumed = lock_exec_event(tx, RESUME, &[&goal.0], Kind::Goal, goal.0).await?;
    if resumed {
        super::ledger::clear_blocker_for_goal(tx, goal).await?;
        super::resume_card::close(tx, goal).await?;
        // The goal runs again, so the notice of its stop is over, sent or not.
        outgoing::drop_for_item(tx, "goal", &goal.0.to_string()).await?;
    }
    Ok(resumed)
}

pub async fn goal_resume(tx: &Transaction<'_>, goal: GoalId) -> Result<bool, StoreError> {
    if matches!(
        crate::intake::check_stored_resume_grounds(tx, goal).await?,
        crate::intake::GroundsCheck::Invalid { .. }
    ) {
        return Ok(false);
    }
    goal_resume_checked(tx, goal).await
}

/// Words that name a place to put work rather than a piece of work.
const BUCKETS: [&str; 37] = [
    "admin",
    "backlog",
    "bits",
    "catchall",
    "chores",
    "ends",
    "errands",
    "etc",
    "everything",
    "followup",
    "followups",
    "general",
    "inbox",
    "items",
    "later",
    "leftovers",
    "list",
    "misc",
    "miscellaneous",
    "note",
    "notes",
    "odds",
    "other",
    "others",
    "pieces",
    "random",
    "someday",
    "stuff",
    "sundry",
    "tasks",
    "things",
    "todo",
    "todos",
    "uncategorized",
    "unsorted",
    "various",
    "work",
];
/// Words a bucket title joins its bucket words with: "odds and ends", "my to-dos", "things to do".
const JOINERS: [&str; 11] = [
    "a", "all", "and", "do", "for", "my", "of", "our", "some", "the", "to",
];

/// A goal title that names one piece of work. A title made only of bucket words ("Misc", "Other tasks",
/// "Odds and ends") would gather unrelated work under one goal, so it does not parse (lina#67).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoalTitle<'a>(&'a str);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "'{0}' names a bucket for work, not one piece of work: open a goal for each item, titled by what it does"
)]
pub struct CatchAll(pub String);

impl<'a> GoalTitle<'a> {
    pub fn parse(title: &'a str) -> Result<Self, CatchAll> {
        if catch_all(title) {
            return Err(CatchAll(title.to_owned()));
        }
        Ok(Self(title))
    }

    pub fn as_str(self) -> &'a str {
        self.0
    }
}

/// Words a hyphen writes as one: any other hyphen, mark or space splits words, and a number labels a bucket.
const COMPOUNDS: [(&str, &str); 3] = [
    ("to-do", "todo"),
    ("catch-all", "catchall"),
    ("follow-up", "followup"),
];

fn catch_all(title: &str) -> bool {
    let lower = COMPOUNDS
        .iter()
        .fold(title.to_lowercase(), |text, (written, word)| {
            text.replace(written, word)
        });
    let words: Vec<&str> = lower
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let bucket = |word: &&str| BUCKETS.contains(word);
    let joiner = |word: &&str| JOINERS.contains(word) || word.bytes().all(|b| b.is_ascii_digit());
    let named = words.iter().any(bucket) || words.windows(2).any(|w| matches!(w, ["to", "do"]));
    named && words.iter().all(|word| bucket(word) || joiner(word))
}

pub fn valid_area(name: &str) -> bool {
    !name.is_empty()
        && name != crate::forge::INBOX
        && name != crate::forge::BRAIN
        && !name.starts_with(['.', '-'])
        && !name.chars().any(|ch| {
            matches!(ch, '/' | '\\' | '\0' | '?' | '#' | ':')
                || ch.is_whitespace()
                || ch.is_control()
        })
}

pub async fn goal_area(tx: &Transaction<'_>, goal: GoalId, area: &str) -> Result<bool, StoreError> {
    if area != crate::forge::INBOX && !valid_area(area) {
        return Ok(false);
    }
    lock(tx).await?;
    if !exec_hit(tx, AREA, &[&goal.0, &area]).await? {
        return Ok(false);
    }
    remember(tx, area).await?;
    event(tx, Kind::Goal, goal.0).await?;
    Ok(true)
}

async fn remember(tx: &Transaction<'_>, area: &str) -> Result<(), StoreError> {
    if valid_area(area) {
        exec(
            tx,
            "INSERT INTO goals.area_repos (area) VALUES ($1) ON CONFLICT DO NOTHING",
            &[&area],
        )
        .await?;
    }
    Ok(())
}

pub async fn goal_done(
    tx: &Transaction<'_>,
    goal: GoalId,
    line: Option<&str>,
    worked: &[String],
    failed: &[String],
) -> Result<bool, StoreError> {
    lock(tx).await?;
    if super::recheck::has_targets(tx, goal).await? {
        return Ok(false);
    }
    end(tx, goal, line, "", worked, failed).await
}

/// Closes `goal` after a live delivery recheck verified every active `at_delivery` URL task in this transaction.
pub async fn goal_done_rechecked(
    tx: &Transaction<'_>,
    goal: GoalId,
    line: Option<&str>,
    worked: &[String],
    failed: &[String],
    confirmed: &super::recheck::ConfirmedDelivery,
) -> Result<bool, StoreError> {
    lock(tx).await?;
    if !confirmed.covers(tx, goal).await? {
        return Ok(false);
    }
    end(tx, goal, line, "", worked, failed).await
}

/// The planned tasks and the undecided runs that keep the goal open, one line each. A skipped task keeps nothing open.
pub(crate) async fn unfinished(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Vec<String>, StoreError> {
    query_map(tx, UNFINISHED, &[&goal.0], |row| row.get(2)).await
}

/// A replacement carries the obligation forward even if it too gets dropped. A done task whose proof stands on a
/// corrected method or target is as open as a dropped one.
pub(crate) async fn uncovered(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Vec<String>, StoreError> {
    let rows = tx
        .query(
            "SELECT t.n, t.title, t.done_when FROM goals.tasks t
         WHERE t.goal_id = $1
           AND (t.state = 'dropped' AND t.proof <> '[]'::jsonb OR t.state = 'done' AND t.recheck)
           AND NOT EXISTS (SELECT FROM goals.tasks newer WHERE newer.goal_id = t.goal_id
                           AND newer.needs->>'replaces' = t.n::text)
           AND NOT EXISTS (SELECT FROM goals.goal_requests q
                           WHERE q.goal_id = t.goal_id
                             AND q.task_id = t.task_id
                             AND q.status = 'withdrawn'
                             AND q.end_reason = 'explicit_withdrawal'
                             AND q.end_by = 'person')
         ORDER BY t.n",
            &[&goal.0],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| {
            format!(
                "task {} ({}): {}",
                r.get::<_, i32>(0),
                r.get::<_, &str>(1),
                r.get::<_, &str>(2)
            )
        })
        .collect())
}

async fn end(
    tx: &Transaction<'_>,
    goal: GoalId,
    line: Option<&str>,
    why: &str,
    worked: &[String],
    failed: &[String],
) -> Result<bool, StoreError> {
    lock(tx).await?;
    if why != "person" {
        let comparison = super::ledger::compare_for_end(tx, goal).await?;
        if !comparison.ready {
            return Ok(false);
        }
    }
    let gaps = uncovered(tx, goal).await?;
    let missing;
    let line = if gaps.is_empty() {
        line
    } else if why == "person" {
        missing = format!("Missing proof for {}", gaps.join("; "));
        Some(missing.as_str())
    } else {
        return Ok(false);
    };
    if !exec_hit(tx, DONE, &[&goal.0, &line, &why]).await? {
        return Ok(false);
    }
    super::connection::goal_ended(tx, goal).await?;
    if why == "person" {
        super::ledger::mark_request_person_ended(tx, goal).await?;
    }
    let end_reason = if why == "person" {
        super::ledger::EndReason::PersonEnded
    } else {
        super::ledger::EndReason::Completed
    };
    let end_by = if why == "person" {
        super::ledger::EndBy::Person
    } else {
        super::ledger::EndBy::Agent
    };
    let outcome = line
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Goal completed.");
    super::ledger::sync_goal_ended(tx, goal, end_reason, end_by, outcome).await?;
    exec(tx, RETRO, &[&goal.0, &worked, &failed]).await?;
    super::lessons::record_from_retro(tx, goal, worked, failed).await?;
    event(tx, Kind::Goal, goal.0).await?;
    for row in tx.query(HAND_BACK, &[&goal.0]).await? {
        let parent_task = TaskId(row.get(0));
        super::ledger::sync_request_evidence_for_linked_goal(tx, parent_task, goal).await?;
        emit(tx, Kind::Task, parent_task.0, Some(row.get(1))).await?;
        super::steps::bind_inputs(tx, GoalId(row.get(1))).await?;
    }
    // A person's end writes no line of its own: a missing-proof note is the core's, not an account of the work.
    let account = line.filter(|_| why != "person");
    super::duty::receipt(tx, goal, true, why, account).await?;
    if why != "person" {
        record_goal_end_outgoing(tx, goal, false).await?;
    }
    Ok(true)
}

async fn record_goal_end_outgoing(
    tx: &Transaction<'_>,
    goal: GoalId,
    stopped: bool,
) -> Result<(), StoreError> {
    let Some(meta) = tx.query_opt(GOAL_META, &[&goal.0]).await? else {
        return Ok(());
    };
    let (agent, title, line): (&str, &str, &str) = (meta.get(0), meta.get(1), meta.get(2));
    let id_str = goal.0.to_string();
    let purpose = if !stopped && goal_done_and_verified(tx, goal.0).await? {
        outgoing::Purpose::Result
    } else {
        outgoing::Purpose::Answer
    };
    let once_key = if stopped {
        // A resumed goal can stop again, and each stop is told once.
        format!("goal_stop:{id_str}:{}", meta.get::<_, i64>(3))
    } else {
        format!("goal_end:{id_str}")
    };
    let res = outgoing::record(
        tx,
        NewOutgoing {
            agent,
            kind: outgoing::Kind::GoalEnd,
            purpose: Some(purpose),
            item_kind: Some("goal"),
            item_id: Some(&id_str),
            title,
            body: line,
            attention: None,
            due_at: None,
            deliver_after: None,
            once_key: Some(&once_key),
            blocking: false,
            irreversible_loss_on_wait: false,
            monitor_exceeded: false,
            failed_or_stopped_run: stopped,
        },
        outgoing::now_utc(),
        "UTC",
    )
    .await;
    match res {
        Ok(_) => Ok(()),
        Err(OutgoingError::Store(err)) => Err(err),
        Err(_) => Ok(()),
    }
}

/// True when `goal` is `done` and has recorded verification checks (or accepted/proven runs, or no tasks).
pub async fn goal_done_and_verified(tx: &Transaction<'_>, goal: Uuid) -> Result<bool, StoreError> {
    query_col(tx, GOAL_DONE_AND_VERIFIED, &[&goal]).await
}

/// True when any run linked to `item` (goal, task, or run id) is actively executing.
pub async fn item_has_active_run(tx: &Transaction<'_>, item: Uuid) -> Result<bool, StoreError> {
    query_col(tx, ITEM_HAS_ACTIVE_RUN, &[&item]).await
}

#[derive(Debug, PartialEq, Eq)]
pub enum AreaSet {
    Changed,
    Unchanged,
    Unknown,
    NotOpen,
    Invalid,
}

/// The area of a goal this agent keeps, `None` inside when the goal has none yet. `None` when the agent keeps no such
/// goal.
pub async fn goal_area_kept(
    tx: &Transaction<'_>,
    goal: GoalId,
    agent: &str,
) -> Result<Option<Option<String>>, StoreError> {
    query_opt_col(tx, KEPT_AREA, &[&goal.0, &agent]).await
}

pub async fn goal_area_by_person(
    tx: &Transaction<'_>,
    goal: GoalId,
    area: &str,
) -> Result<AreaSet, StoreError> {
    if !valid_area(area) {
        return Ok(AreaSet::Invalid);
    }
    if goal_area(tx, goal, area).await? {
        return Ok(AreaSet::Changed);
    }
    let Some(current) = query_opt_col::<Option<String>>(tx, CURRENT_AREA, &[&goal.0]).await? else {
        return Ok(AreaSet::Unknown);
    };
    if current.as_deref() == Some(area) {
        return Ok(AreaSet::Unchanged);
    }
    // The update matches only an open goal whose area differs, so any remaining known goal is not open.
    Ok(AreaSet::NotOpen)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Renamed {
    Changed,
    Unchanged,
    Unknown,
}

pub async fn goal_rename_by_person(
    tx: &Transaction<'_>,
    goal: GoalId,
    title: &str,
) -> Result<Renamed, StoreError> {
    if goal_rename(tx, goal, title).await? {
        return Ok(Renamed::Changed);
    }
    Ok(if exists(tx, KNOWN, &[&goal.0]).await? {
        Renamed::Unchanged
    } else {
        Renamed::Unknown
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Marked {
    Done,
    Unknown,
    Refused,
}

/// Person-marked completion also accepts every artifact on the goal's runs; an agent's `goal_done` accepts none.
pub async fn goal_done_by_person(tx: &Transaction<'_>, goal: GoalId) -> Result<Marked, StoreError> {
    if end(tx, goal, None, "person", &[], &[]).await? {
        artifact::artifacts_accept(tx, goal).await?;
        return Ok(Marked::Done);
    }
    Ok(if exists(tx, KNOWN, &[&goal.0]).await? {
        Marked::Refused
    } else {
        Marked::Unknown
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Undone {
    Open,
    Unknown,
    NotTheirs,
    WentOn,
    Expired,
}

/// Undoes the person's own done mark within ten minutes of it (lina#54). This corrects a slip of the hand; a result
/// that did not turn out right gets a new goal that follows it.
pub async fn goal_undo_done(tx: &Transaction<'_>, goal: GoalId) -> Result<Undone, StoreError> {
    lock(tx).await?;
    let Some(mark) = tx.query_opt(MARK, &[&goal.0]).await? else {
        return Ok(Undone::Unknown);
    };
    if !mark.get::<_, bool>(0) {
        return Ok(Undone::NotTheirs);
    }
    if mark.get(1) {
        return Ok(Undone::WentOn);
    }
    if mark.get(2) {
        return Ok(Undone::Expired);
    }
    let done_at: SystemTime = tx
        .query_one(
            "SELECT state_at FROM goals.goals WHERE goal_id = $1",
            &[&goal.0],
        )
        .await?
        .get(0);
    exec(tx, UNACCEPT, &[&goal.0]).await?;
    exec(tx, UNDO, &[&goal.0]).await?;
    super::ledger::restore_after_undo_done(tx, goal, done_at).await?;
    super::connection::goal_undone(tx, goal, done_at).await?;
    event(tx, Kind::Goal, goal.0).await?;
    Ok(Undone::Open)
}

/// Records that the person opened a goal (lina#384), `false` when no goal has this id. It is no change of the goal's
/// work, so it leaves `changed_at` and `wake_tries` alone; a second opening without news writes nothing and appends no
/// event.
pub async fn goal_seen(tx: &Transaction<'_>, goal: GoalId) -> Result<bool, StoreError> {
    Ok(
        lock_exec_event(tx, SEEN, &[&goal.0], Kind::Goal, goal.0).await?
            || goal_known(tx, goal).await?,
    )
}

pub struct GoalFolder {
    pub goal: Uuid,
    pub title: String,
    pub area: Option<String>,
    pub started_at: i64,
    pub done: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct StandaloneShellRunAttempt {
    pub run_id: Uuid,
    pub attempt: i32,
    pub state: String,
    pub cause: Option<String>,
    pub exit_code: Option<i32>,
    pub result: Option<String>,
    pub artifacts: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StandaloneShellRun {
    pub goal_id: Uuid,
    pub task_id: Uuid,
    pub agent: String,
    pub title: String,
    pub goal_state: String,
    pub goal_state_why: String,
    pub task_state: String,
    pub verified: bool,
    pub run: Option<StandaloneShellRunAttempt>,
}

/// Reads the current status, latest run outcome, exit code, raw `RESULT.md`, and uploaded artifact
/// names for a standalone no-wake shell goal. `verified` is true only when the goal and task are
/// `done` and the latest run was core-verified as `proven`.
pub async fn standalone_shell_run(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Option<StandaloneShellRun>, StoreError> {
    let Some(row) = tx.query_opt(STANDALONE_SHELL_RUN, &[&goal.0]).await? else {
        return Ok(None);
    };
    let goal_state: String = row.get("goal_state");
    let task_state: String = row.get("task_state");
    let run = row
        .get::<_, Option<Uuid>>("run_id")
        .map(|run_id| StandaloneShellRunAttempt {
            run_id,
            attempt: row.get("attempt"),
            state: row.get("run_state"),
            cause: row.get("cause"),
            exit_code: row.get("exit_code"),
            result: row.get("result"),
            artifacts: row.get("artifacts"),
        });
    let verified = goal_state == "done"
        && task_state == "done"
        && run
            .as_ref()
            .is_some_and(|attempt| attempt.state == "proven");
    Ok(Some(StandaloneShellRun {
        goal_id: row.get("goal_id"),
        task_id: row.get("task_id"),
        agent: row.get("agent"),
        title: row.get("title"),
        goal_state,
        goal_state_why: row.get("goal_state_why"),
        task_state,
        verified,
        run,
    }))
}

pub async fn goal_folders(tx: &Transaction<'_>) -> Result<Vec<GoalFolder>, StoreError> {
    query_map(tx, FOLDERS, &[], |r| GoalFolder {
        goal: r.get(0),
        title: r.get(1),
        area: r.get(2),
        started_at: r.get(3),
        done: r.get(4),
    })
    .await
}

/// Counts one wake without changing `changed_at`, so three no-op wakes read as stuck.
pub async fn goal_wake(tx: &Transaction<'_>, goal: GoalId) -> Result<bool, StoreError> {
    lock_exec_event(tx, WAKE, &[&goal.0], Kind::Goal, goal.0).await
}

/// Writes the state line on a goal, task, or to-do; on a task, also mirrors onto its running run.
pub async fn line_set(tx: &Transaction<'_>, item: Uuid, line: &str) -> Result<bool, StoreError> {
    lock(tx).await?;
    let Some(row) = tx.query_opt(LINE_SET, &[&item, &line]).await? else {
        return Ok(false);
    };
    let kind = match row.get::<_, &str>(0) {
        "goal" => Kind::Goal,
        "task" => Kind::Task,
        "todo" => Kind::Todo,
        other => unreachable!("the statement returns no kind {other}"),
    };
    emit(tx, kind, item, row.get(1)).await?;
    if matches!(kind, Kind::Task) {
        exec(
            tx,
            "UPDATE goals.runs SET line = NULLIF($2, '') WHERE task_id = $1 AND state = 'running'",
            &[&item, &line],
        )
        .await?;
    }
    Ok(true)
}

str_enum!(pub enum Origin [Clone, Copy, Debug, PartialEq, Eq] {
    Person => "person", Agent => "agent", Default => "default"
});

#[derive(Clone, Copy, Debug)]
pub enum Content<'a> {
    Sentence(&'a str),
    Data(&'a serde_json::Value),
}

#[derive(Clone, Copy, Debug)]
pub struct Decision<'a> {
    pub content: Content<'a>,
    pub origin: Origin,
    pub tier: Option<i16>,
    pub todo: Option<TodoId>,
    pub message: Option<i64>,
    pub why: Option<&'a str>,
    /// The goal turn that records it, none outside a turn (lina#827).
    pub turn: Option<Uuid>,
}

/// Records one decision and marks the goal changed, deduplicating a person sentence from the same message.
pub async fn decision_add(
    tx: &Transaction<'_>,
    goal: GoalId,
    decision: Decision<'_>,
) -> Result<(), StoreError> {
    decision_add_id(tx, goal, decision).await?;
    Ok(())
}

/// Inserts a decision and returns its `decision_id`, or `None` if the same person decision was already held.
pub async fn decision_add_id(
    tx: &Transaction<'_>,
    goal: GoalId,
    decision: Decision<'_>,
) -> Result<Option<i64>, StoreError> {
    let (sentence, data) = match decision.content {
        Content::Sentence(s) => (Some(s), None),
        Content::Data(d) => (None, Some(d)),
    };
    lock(tx).await?;
    if let (Origin::Person, None, Some(message), Some(sentence)) =
        (decision.origin, decision.todo, decision.message, sentence)
        && query_col::<bool>(tx, DECISION_HELD, &[&goal.0, &message, &sentence]).await?
    {
        return Ok(None);
    }
    let id: i64 = tx
        .query_one(
            DECISION_ADD_ID,
            &[
                &goal.0,
                &sentence,
                &data,
                &decision.origin.as_str(),
                &decision.tier,
                &decision.todo.map(|t| t.0),
                &decision.message,
                &decision.why,
                &decision.turn,
            ],
        )
        .await?
        .get(0);
    emit(tx, Kind::Goal, goal.0, Some(goal.0)).await?;
    Ok(Some(id))
}

#[cfg(test)]
mod tests {
    use super::{CatchAll, GoalTitle, valid_area};

    #[test]
    fn a_title_made_only_of_bucket_words_is_a_catch_all() {
        for title in [
            "Misc",
            "misc.",
            "General",
            "Other",
            "TODO",
            "To-do",
            "to do",
            "Things to do",
            "Tasks",
            "Inbox",
            " Notes ",
            "Admin",
            "Various",
            "Stuff",
            "Catch-all",
            "Other tasks",
            "Misc / other",
            "General admin",
            "Other-tasks",
            "Follow-ups",
            "Odds and ends",
            "Odds & ends",
            "My to-dos",
            "Random stuff 2",
        ] {
            assert_eq!(
                GoalTitle::parse(title),
                Err(CatchAll(title.to_owned())),
                "{title:?}"
            );
        }
    }

    #[test]
    fn a_title_that_names_the_work_is_kept_as_written() {
        for title in [
            "Renew the domain",
            "Buy chairs",
            "Look up vendors",
            "Sort the inbox",
            "Tidy the notes",
            "Other vendors",
            "Admin panel login",
            "Follow-up with the vendor",
            "Meeting notes for Friday",
            "Do it",
            "To the coast",
            "2026",
            "Plan",
            "write",
            "의자를 산다",
        ] {
            assert_eq!(
                GoalTitle::parse(title).map(GoalTitle::as_str),
                Ok(title),
                "{title:?}"
            );
        }
    }

    #[test]
    fn valid_area_accepts_single_segments_and_rejects_unsafe_names() {
        for name in ["work", "client-acme", "업무", "v1.0", "acme_2"] {
            assert!(valid_area(name), "{name:?}");
        }
        for name in [
            "",
            "inbox",
            "brain",
            ".",
            "..",
            ".hidden",
            "-flag",
            "--upload-pack=x",
            "a/b",
            "a\\b",
            "a\0b",
            "a?b",
            "a#b",
            "a:b",
            "a b",
            "a\tb",
            "a\nb",
            "a\x1bb",
            "a\x7fb",
        ] {
            assert!(!valid_area(name), "{name:?}");
        }
    }
}
