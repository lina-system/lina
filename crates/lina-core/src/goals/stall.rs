//! Runs that stopped making progress while their node keeps the lease (lina#1194, part of lina#71). Time alone decides:
//! a run quiet past [`Stall::wake`] is `progress_stalled`, and its goal session is woken once with its last activity
//! lines; a run quiet past [`Stall::stop`] is stopped and rejected with cause `stalled`, so the goal driver's follow-up
//! takes it up as any run the core rejected.

use std::time::{Duration, SystemTime};

use serde_json::json;
use tokio_postgres::Row;

use super::run::{STALLED, run_stalled};
use super::{Claim, Content, Decision, GoalId, Origin, RunId, decision_add, lock, run_result};
use crate::store::{StoreError, Transaction};

/// How long a running run may write no activity before it counts as stalled, and before it is stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stall {
    pub wake: Duration,
    pub stop: Duration,
}

pub const STALL: Stall = Stall {
    wake: Duration::from_secs(20 * 60),
    stop: Duration::from_secs(40 * 60),
};

/// The latest a declared command holds the clock, from the claim that declared it: the node's default wall time, and
/// the cap on how long the core waits for a claim it lost.
const RUN_MOST: Duration = Duration::from_secs(12 * 60 * 60);
const LINES: i64 = 5;
const LINE_CHARS: usize = 300;

/// Running runs whose node keeps the lease and that wait on nothing, with the time they went quiet. A run waiting for
/// a usage limit to reset is `queued`, and its next claim moves `state_at`. A run waiting on the person has an open
/// to-do on its task, and its clock starts again when that to-do moves. A tool that writes no activity is not read.
///
/// A long command holds the clock only as the core recorded it for the current claim (lina#1350): a `bash` start with
/// null `intent` and `failed`, a `command_until` after its own time and `claim_at_us` equal to the claim's start. It
/// holds until its end in the same claim, its `command_until`, or the claim's start plus [`RUN_MOST`], whichever comes
/// first, and the quiet time starts again there. Every bound is a stored time, so a renewed lease, a poll or a replayed
/// row moves none of them. Any other unfinished step holds nothing.
const QUIET: &str = "SELECT r.run_id, r.claim, t.goal_id, r.task_id,
        floor(extract(epoch FROM $1::timestamptz - q.since))::bigint AS quiet,
        (extract(epoch FROM q.since) * 1000000)::bigint AS since
    FROM goals.runs r JOIN goals.tasks t USING (task_id),
    LATERAL (SELECT greatest(r.activity_at, r.state_at,
        (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = r.task_id),
        (SELECT max(least(to_timestamp((s.data->>'command_until')::bigint), r.state_at + make_interval(secs => $3)))
            FROM goals.run_activity s
            WHERE s.run_id = r.run_id AND s.kind = 'step' AND s.data->>'name' = 'bash' AND s.data->>'phase' = 'start'
              AND jsonb_typeof(s.data->'intent') = 'null' AND jsonb_typeof(s.data->'failed') = 'null'
              AND jsonb_typeof(s.data->'command_until') = 'number'
              AND (s.data->>'command_until')::bigint > extract(epoch FROM s.at)
              AND (s.data->>'claim_at_us')::bigint = (extract(epoch FROM r.state_at) * 1000000)::bigint
              AND NOT EXISTS (SELECT FROM goals.run_activity e WHERE e.run_id = s.run_id AND e.seq > s.seq
                  AND e.kind = 'step' AND e.data->>'phase' = 'end' AND e.data->>'id' = s.data->>'id'
                  AND e.data->>'claim_at_us' = s.data->>'claim_at_us'))) AS since) q
    WHERE r.state = 'running' AND r.lease_until > $1
      AND (r.activity_at IS NOT NULL OR r.tool = 'lina-engine')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = r.task_id AND w.state = 'open'
          AND NOT goals.went_ahead(w.todo_id))
      AND q.since <= $1::timestamptz - make_interval(secs => $2)
    ORDER BY r.run_id FOR UPDATE OF r";
const TOLD: &str = "SELECT EXISTS (SELECT FROM goals.decisions WHERE goal_id = $1
    AND data @> jsonb_build_object('kind', 'progress_stalled', 'run_id', $2::uuid, 'since_us', $3::bigint))";

/// Marks each run quiet past `stall.wake` as `progress_stalled` once per quiet spell, and stops each run quiet past
/// `stall.stop`. `now` is the clock the thresholds are read on.
pub async fn runs_stall(
    tx: &Transaction<'_>,
    now: SystemTime,
    stall: Stall,
) -> Result<(), StoreError> {
    lock(tx).await?;
    let (wake, most) = (stall.wake.as_secs_f64(), RUN_MOST.as_secs_f64());
    for row in tx.query(QUIET, &[&now, &wake, &most]).await? {
        let quiet: i64 = row.get("quiet");
        if quiet >= i64::try_from(stall.stop.as_secs()).unwrap_or(i64::MAX) {
            let cause = format!("{STALLED}: no activity for {} minutes", quiet / 60);
            run_stalled(
                tx,
                RunId(row.get("run_id")),
                Claim(row.get("claim")),
                &cause,
            )
            .await?;
        } else {
            mark(tx, &row, quiet, stall.stop).await?;
        }
    }
    Ok(())
}

async fn mark(
    tx: &Transaction<'_>,
    row: &Row,
    quiet: i64,
    stop: Duration,
) -> Result<(), StoreError> {
    let (goal, run, since) = (
        GoalId(row.get("goal_id")),
        RunId(row.get("run_id")),
        row.get::<_, i64>("since"),
    );
    if tx
        .query_one(TOLD, &[&goal.0, &run.0, &since])
        .await?
        .get::<_, bool>(0)
    {
        return Ok(());
    }
    let data = json!({
        "kind": "progress_stalled", "run_id": run.0, "task_id": row.get::<_, uuid::Uuid>("task_id"),
        "since_us": since, "quiet_seconds": quiet, "stop_seconds": stop.as_secs(),
    });
    let decision = Decision {
        content: Content::Data(&data),
        origin: Origin::Default,
        tier: None,
        todo: None,
        message: None,
        why: Some("The run wrote no activity while its node kept the lease."),
        turn: None,
    };
    decision_add(tx, goal, decision).await
}

/// The latest `progress_stalled` mark of a run of the goal that is still running, recorded after `after` (the goal
/// session's last turn began then), so each mark wakes the session at most once.
const UNTOLD: &str = "SELECT r.run_id, t.n, (d.data->>'quiet_seconds')::bigint, (d.data->>'stop_seconds')::bigint
    FROM goals.decisions d JOIN goals.runs r ON r.run_id = (d.data->>'run_id')::uuid JOIN goals.tasks t USING (task_id)
    WHERE d.goal_id = $1 AND d.origin = 'default' AND d.data->>'kind' = 'progress_stalled'
      AND d.at > coalesce($2::timestamptz, '-infinity') AND r.state = 'running'
    ORDER BY d.at DESC LIMIT 1";
const LAST: &str = "SELECT seq, kind, data::text, at FROM goals.run_activity
    WHERE run_id = $1 AND kind <> 'usage' ORDER BY seq DESC LIMIT $2";

/// Why the goal session is woken for a stalled run, with the run's last activity lines quoted as the run's data.
pub(super) async fn wake(
    tx: &Transaction<'_>,
    goal: GoalId,
    after: Option<SystemTime>,
) -> Result<Option<String>, StoreError> {
    let Some(row) = tx.query_opt(UNTOLD, &[&goal.0, &after]).await? else {
        return Ok(None);
    };
    let (run, n, quiet, stop): (RunId, i32, i64, i64) =
        (RunId(row.get(0)), row.get(1), row.get(2), row.get(3));
    let lines = tx.query(LAST, &[&run.0, &LINES]).await?;
    let mut why = format!(
        "run {} of task {n} wrote no activity for {} minutes while its node kept its lease. The core stops it as \
         stalled once it has been quiet for {} minutes. If its last activity shows it stuck, send it a note with \
         run_note or change the plan.",
        run.0,
        quiet / 60,
        stop / 60
    );
    let Some(latest) = lines.first().map(|l| l.get::<_, SystemTime>(3)) else {
        why.push_str(" It wrote no activity at all.");
        return Ok(Some(why));
    };
    let text = lines
        .iter()
        .rev()
        .map(|l| {
            let line = format!(
                "#{} {} {}",
                l.get::<_, i64>(0),
                l.get::<_, &str>(1),
                l.get::<_, &str>(2)
            );
            match line.char_indices().nth(LINE_CHARS) {
                Some((cut, _)) => format!("{}\u{2026}", &line[..cut]),
                None => line,
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    why.push_str("\n\n");
    why.push_str(&run_result::quote(run, latest, "last activity", &text));
    Ok(Some(why))
}
