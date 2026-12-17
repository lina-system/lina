//! Runs that stopped making progress while their node keeps the lease (lina#1194, part of lina#71). Time alone decides:
//! a run quiet past [`Stall::wake`] is `progress_stalled`, and its goal session is woken once with its last activity
//! lines; a run quiet past [`Stall::stop`] is stopped and rejected with cause `stalled`, so the goal driver's follow-up
//! takes it up as any run the core rejected.

use std::time::{Duration, SystemTime};

use serde_json::json;
use tokio_postgres::Row;
use uuid::Uuid;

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

/// Marks each run quiet past `stall.wake` as `progress_stalled` once per quiet spell, and stops each run quiet past
/// `stall.stop`. `now` is the clock the thresholds are read on.
pub async fn runs_stall(
    tx: &Transaction<'_>,
    now: SystemTime,
    stall: Stall,
) -> Result<(), StoreError> {
    lock(tx).await?;
    let wake = stall.wake.as_secs_f64();
    for row in tx.query(QUIET, &[&now, &wake]).await? {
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
        "kind": "progress_stalled", "run_id": run.0, "task_id": row.get::<_, Uuid>("task_id"),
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

/// Run `r` of task `t` is still quiet on its `progress_stalled` mark `d`: it wrote nothing, kept its claim and had no
/// to-do moved since the quiet time the mark names.
macro_rules! stalled {
    () => {
        "d.goal_id = t.goal_id AND d.origin = 'default' AND r.state = 'running'
            AND d.data @> jsonb_build_object('kind', 'progress_stalled', 'run_id', r.run_id)
            AND (d.data->>'since_us')::bigint >= (extract(epoch FROM greatest(r.activity_at, r.state_at,
                (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = r.task_id))) * 1000000)::bigint"
    };
}

/// What holds run `r` of task `t` while it is under way, null when nothing does.
pub(super) const MID_STATE: &str = concat!(
    "CASE
    WHEN r.state = 'queued' AND r.limit_until > now() THEN 'account_limit'
    WHEN r.state = 'running' AND EXISTS (SELECT FROM goals.todos w WHERE w.task_id = r.task_id AND w.state = 'open'
        AND NOT goals.went_ahead(w.todo_id)) THEN 'awaiting_input'
    WHEN EXISTS (SELECT FROM goals.decisions d WHERE ",
    stalled!(),
    ") THEN 'progress_stalled' END"
);

/// The marks of the goal's runs no turn of its session quoted yet. The turn that quotes a mark names it in its
/// message, so neither the time of the mark nor what else woke the session can lose or repeat one.
const UNTOLD: &str = concat!(
    "SELECT r.run_id, t.n, (d.data->>'quiet_seconds')::bigint, (d.data->>'stop_seconds')::bigint, d.decision_id
    FROM goals.tasks t JOIN goals.runs r USING (task_id) JOIN goals.decisions d ON ",
    stalled!(),
    " WHERE t.goal_id = $1 AND NOT EXISTS (SELECT FROM talk.messages m
        WHERE m.conversation_id = $2 AND m.native->'stalls' @> to_jsonb(d.decision_id))
    ORDER BY t.n, d.decision_id"
);
const LAST: &str = "SELECT seq, kind, data::text, at FROM goals.run_activity
    WHERE run_id = $1 AND kind <> 'usage' ORDER BY seq DESC LIMIT $2";

/// The stalled runs a turn of the goal's session has to quote, and the marks it quotes by doing so.
pub(super) struct Untold {
    pub marks: Vec<i64>,
    pub words: String,
}

/// Each stalled run no turn quoted yet, with its last activity lines quoted as the run's data.
pub(super) async fn untold(
    tx: &Transaction<'_>,
    goal: GoalId,
    conversation: Uuid,
) -> Result<Option<Untold>, StoreError> {
    let rows = tx.query(UNTOLD, &[&goal.0, &conversation]).await?;
    let (mut marks, mut words) = (Vec::new(), Vec::new());
    for row in &rows {
        marks.push(row.get(4));
        words.push(told(tx, row).await?);
    }
    Ok((!marks.is_empty()).then(|| Untold {
        marks,
        words: words.join("\n\n"),
    }))
}

async fn told(tx: &Transaction<'_>, row: &Row) -> Result<String, StoreError> {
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
        return Ok(why);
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
    Ok(why)
}
