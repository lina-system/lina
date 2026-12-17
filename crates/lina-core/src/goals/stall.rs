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

const LINES: i64 = 5;
const LINE_CHARS: usize = 300;

/// Running runs whose node keeps the lease and that wait on nothing, with the time they went quiet. A run waiting for
/// a usage limit to reset is `queued`, and its next claim moves `state_at`. A run waiting on the person has an open
/// to-do on its task, and its clock starts again when that to-do moves. A tool that writes no activity is not read.
///
/// A long command holds the clock only as the core recorded it for the current claim (lina#1350): a `bash` start with
/// null `intent` and `failed`, a `command_until` after its own time and `claim_at_us` equal to the claim's start. It
/// holds until its end in the same claim or its `command_until`, whichever comes first, and the quiet time starts again
/// there. The node sends the earlier of the shell's and the run's own deadlines as `command_until`; the core keeps no
/// run deadline of its own to bound it. Both bounds are stored, so a renewed lease, a poll or a replayed row moves
/// neither. Any other unfinished step holds nothing.
const QUIET: &str = "SELECT r.run_id, r.claim, t.goal_id, r.task_id,
        floor(extract(epoch FROM $1::timestamptz - q.since))::bigint AS quiet,
        (extract(epoch FROM q.since) * 1000000)::bigint AS since
    FROM goals.runs r JOIN goals.tasks t USING (task_id),
    LATERAL (SELECT greatest(r.activity_at, r.state_at,
        (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = r.task_id),
        (SELECT max(to_timestamp((s.data->>'command_until')::bigint))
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
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id AND e.claim=r.claim AND e.state='pending')
      AND (r.activity_at IS NOT NULL OR r.tool = 'lina-engine')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = r.task_id AND w.state = 'open'
          AND NOT goals.went_ahead(w.todo_id))
      AND q.since <= $1::timestamptz - make_interval(secs => $2)
    ORDER BY r.run_id FOR UPDATE OF r";
const TOLD: &str = "SELECT EXISTS (SELECT FROM goals.decisions WHERE goal_id = $1
    AND data @> jsonb_build_object('kind', 'progress_stalled', 'run_id', $2::uuid, 'since_us', $3::bigint))";

/// Parts (subagents) of running runs that have not ended and wrote nothing of their own past `$2` seconds, with the time
/// they went quiet (lina#1660). Only rows of the current claim count, so a replaced claim's rows neither start nor clear
/// a part's quiet time. A part is quiet from the latest of its own rows, its `retry` rows included, and the end of its
/// own time budget or declared command (`until` on its latest `start`). A part the engine queued has sent no `start` and is not read. The
/// run must wait on nothing the run-level rule reads as a wait: an open to-do on its task holds every part.
const PARTS: &str = "SELECT r.run_id, t.goal_id, r.task_id, p.id, p.agent, p.seq,
        floor(extract(epoch FROM $1::timestamptz - p.since))::bigint AS quiet,
        (extract(epoch FROM p.since) * 1000000)::bigint AS since,
        (extract(epoch FROM r.state_at) * 1000000)::bigint AS claim_us
    FROM goals.runs r JOIN goals.tasks t USING (task_id),
    LATERAL (SELECT a.data->>'id' AS id, max(a.seq) AS seq,
            greatest(max(a.at), to_timestamp((array_agg((a.data->>'until')::bigint ORDER BY a.seq DESC)
                FILTER (WHERE a.kind = 'subagent'))[1])) AS since,
            (array_agg(a.data->>'state' ORDER BY a.seq DESC) FILTER (WHERE a.kind = 'subagent'))[1] AS state,
            (array_agg(a.data->>'agent' ORDER BY a.seq DESC) FILTER (WHERE a.kind = 'subagent'))[1] AS agent
        FROM goals.run_activity a WHERE a.run_id = r.run_id AND a.kind IN ('subagent', 'retry')
          AND (a.data->>'claim_at_us')::bigint = (extract(epoch FROM r.state_at) * 1000000)::bigint
        GROUP BY a.data->>'id') p
    WHERE r.state = 'running' AND r.lease_until > $1 AND p.state = 'start'
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id AND e.claim=r.claim AND e.state='pending')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = r.task_id AND w.state = 'open'
          AND NOT goals.went_ahead(w.todo_id))
      AND p.since <= $1::timestamptz - make_interval(secs => $2)
    ORDER BY r.run_id, p.id";
const PART_TOLD: &str = "SELECT EXISTS (SELECT FROM goals.decisions WHERE goal_id = $1
    AND data @> jsonb_build_object('kind', 'part_stalled', 'run_id', $2::uuid, 'part', $3::text, 'since_us', $4::bigint))";

/// Marks each run quiet past `stall.wake` as `progress_stalled` once per quiet spell, and stops each run quiet past
/// `stall.stop`. `now` is the clock the thresholds are read on.
pub async fn runs_stall(
    tx: &Transaction<'_>,
    now: SystemTime,
    stall: Stall,
) -> Result<(), StoreError> {
    lock(tx).await?;
    let wake = stall.wake.as_secs_f64();
    let mut quiet_runs = Vec::new();
    for row in tx.query(QUIET, &[&now, &wake]).await? {
        quiet_runs.push(row.get::<_, uuid::Uuid>("run_id"));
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
    // A quiet run is the run-level rule's alone: its parts add no notice of their own, so it wakes the session once.
    for row in tx.query(PARTS, &[&now, &wake]).await? {
        if !quiet_runs.contains(&row.get("run_id")) {
            mark_part(tx, &row).await?;
        }
    }
    Ok(())
}

/// Records one `part_stalled` decision for each quiet spell of a part. It stops nothing, starts nothing again and fails
/// nothing: the goal session decides, and the run's own clock and recovery stay as they are.
async fn mark_part(tx: &Transaction<'_>, row: &Row) -> Result<(), StoreError> {
    let (goal, run, part, since) = (
        GoalId(row.get("goal_id")),
        RunId(row.get("run_id")),
        row.get::<_, &str>("id"),
        row.get::<_, i64>("since"),
    );
    if tx
        .query_one(PART_TOLD, &[&goal.0, &run.0, &part, &since])
        .await?
        .get::<_, bool>(0)
    {
        return Ok(());
    }
    let data = json!({
        "kind": "part_stalled", "run_id": run.0, "task_id": row.get::<_, uuid::Uuid>("task_id"),
        "part": part, "agent": row.get::<_, Option<&str>>("agent"), "seq": row.get::<_, i64>("seq"),
        "claim_at_us": row.get::<_, i64>("claim_us"), "since_us": since, "quiet_seconds": row.get::<_, i64>("quiet"),
    });
    let decision = Decision {
        content: Content::Data(&data),
        origin: Origin::Default,
        tier: None,
        todo: None,
        message: None,
        why: Some("A part of the run wrote nothing of its own while the run went on."),
        turn: None,
    };
    decision_add(tx, goal, decision).await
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
        return part_wake(tx, goal, after).await;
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

/// Every `part_stalled` mark recorded after `after` whose part is still quiet: its run is running under the claim the
/// mark was made in, and that claim has no newer row of the part. A part's own progress clears its mark; a row of
/// another claim does not.
const PARTS_UNTOLD: &str = "SELECT r.run_id, t.n, d.data->>'part', (d.data->>'quiet_seconds')::bigint,
        a.seq, a.kind, a.data::text, a.at
    FROM goals.decisions d JOIN goals.runs r ON r.run_id = (d.data->>'run_id')::uuid JOIN goals.tasks t USING (task_id)
    JOIN goals.run_activity a ON a.run_id = r.run_id AND a.seq = (d.data->>'seq')::bigint
    WHERE d.goal_id = $1 AND d.origin = 'default' AND d.data->>'kind' = 'part_stalled'
      AND d.at > coalesce($2::timestamptz, '-infinity') AND r.state = 'running'
      AND (d.data->>'claim_at_us')::bigint = (extract(epoch FROM r.state_at) * 1000000)::bigint
      AND NOT EXISTS (SELECT FROM goals.run_activity n WHERE n.run_id = r.run_id AND n.seq > a.seq
          AND n.kind IN ('subagent', 'retry') AND n.data->>'id' = d.data->>'part'
          AND n.data->>'claim_at_us' = d.data->>'claim_at_us')
    ORDER BY d.at, d.data->>'part'";

/// Why the goal session is woken for parts that stopped making progress while their run goes on: one reason for each,
/// with the part's last confirmed row quoted as the run's data.
async fn part_wake(
    tx: &Transaction<'_>,
    goal: GoalId,
    after: Option<SystemTime>,
) -> Result<Option<String>, StoreError> {
    let rows = tx.query(PARTS_UNTOLD, &[&goal.0, &after]).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let reasons = rows
        .iter()
        .map(|row| {
            let (run, n, part, quiet) = (
                RunId(row.get(0)),
                row.get::<_, i32>(1),
                row.get::<_, &str>(2),
                row.get::<_, i64>(3),
            );
            let line = format!("#{} {} {}", row.get::<_, i64>(4), row.get::<_, &str>(5), row.get::<_, &str>(6));
            format!(
                "part {part} of run {} of task {n} wrote nothing of its own for {} minutes while the run went on. The \
                 core does not stop the part or the run for it. If its last activity shows it stuck, send the run a note \
                 with run_note or change the plan.\n\n{}",
                run.0,
                quiet / 60,
                run_result::quote(run, row.get(7), "last activity of the part", &line)
            )
        })
        .collect::<Vec<_>>();
    Ok(Some(reasons.join("\n\n")))
}
