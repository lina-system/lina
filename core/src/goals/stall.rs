//! Runs that stopped making progress while their node keeps the lease (lina#1194, part of lina#71). Time alone decides:
//! a run quiet past [`Stall::wake`] is `progress_stalled`, and its goal session is woken once with its last activity
//! lines; a run quiet past [`Stall::stop`] is stopped and rejected with cause `stalled`, so the goal driver's follow-up
//! takes it up as any run the core rejected. A part of a run that goes on is told the same way and never stopped (lina#1660).

use std::time::{Duration, SystemTime};

use serde_json::json;
use tokio_postgres::Row;
use uuid::Uuid;

use super::run::{STALLED, leave_note, run_stalled};
use super::{
    Claim, Content, Decision, GoalId, Kind, Noted, Origin, RunId, decision_add, event, lock,
    progress, query_map, run_result,
};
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
const REPORT_CHARS: usize = 2_000;

/// Running runs whose goal is open, whose node keeps the lease and that wait on nothing, with the time they went quiet.
/// Every run kind is read, including a run that never wrote activity (clocked from its claim start `state_at`). A run
/// waiting for a usage limit to reset is `queued`, and its next claim moves `state_at`. A run waiting on the person has
/// an open to-do on its task, and its clock starts again when that to-do moves.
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
    FROM goals.runs r JOIN goals.tasks t ON t.task_id = r.task_id JOIN goals.goals g ON g.goal_id = t.goal_id,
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
    WHERE g.state = 'open' AND r.state = 'running' AND r.lease_until > $1
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id AND e.claim=r.claim AND e.state='pending')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = r.task_id AND w.state = 'open'
          AND NOT goals.went_ahead(w.todo_id))
      AND q.since <= $1::timestamptz - make_interval(secs => $2)
    ORDER BY r.run_id FOR UPDATE OF r";
const TOLD: &str = "SELECT EXISTS (SELECT FROM goals.decisions WHERE goal_id = $1
    AND data @> jsonb_build_object('kind', 'progress_stalled', 'run_id', $2::uuid, 'since_us', $3::bigint))";

/// Parts (subagents) of running runs that have not ended and wrote nothing of their own past `$2` seconds, with the time
/// they went quiet (lina#1660). Only rows of the current claim count, so a replaced claim's rows neither start nor clear
/// a part's quiet time. A part is quiet from the latest of its own rows, its `retry` rows included, the end of its own
/// time budget or declared command (`until` on its latest `start`) and the last change of a to-do on its task. A part
/// the engine queued has sent no `start` and is not read. An open to-do on the task holds every part, as it holds the run.
const PARTS: &str = "SELECT r.run_id, t.goal_id, r.task_id, p.id, p.agent, p.seq,
        floor(extract(epoch FROM $1::timestamptz - p.since))::bigint AS quiet,
        (extract(epoch FROM p.since) * 1000000)::bigint AS since,
        (extract(epoch FROM r.state_at) * 1000000)::bigint AS claim_us
    FROM goals.runs r JOIN goals.tasks t ON t.task_id = r.task_id JOIN goals.goals g ON g.goal_id = t.goal_id,
    LATERAL (SELECT a.data->>'id' AS id, max(a.seq) AS seq,
            greatest(max(a.at), to_timestamp((array_agg((a.data->>'until')::bigint ORDER BY a.seq DESC)
                FILTER (WHERE a.kind = 'subagent'))[1]),
                (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = r.task_id)) AS since,
            (array_agg(a.data->>'state' ORDER BY a.seq DESC) FILTER (WHERE a.kind = 'subagent'))[1] AS state,
            (array_agg(a.data->>'agent' ORDER BY a.seq DESC) FILTER (WHERE a.kind = 'subagent'))[1] AS agent
        FROM goals.run_activity a WHERE a.run_id = r.run_id AND a.kind IN ('subagent', 'retry')
          AND (a.data->>'claim_at_us')::bigint = (extract(epoch FROM r.state_at) * 1000000)::bigint
        GROUP BY a.data->>'id') p
    WHERE g.state = 'open' AND r.state = 'running' AND r.lease_until > $1 AND p.state = 'start'
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id=r.run_id AND e.claim=r.claim AND e.state='pending')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = r.task_id AND w.state = 'open'
          AND NOT goals.went_ahead(w.todo_id))
      AND p.since <= $1::timestamptz - make_interval(secs => $2)
    ORDER BY r.run_id, p.id";
/// A pause of a part is named by the part's last row, so a to-do that moves during it starts no second one.
const PART_TOLD: &str = "SELECT EXISTS (SELECT FROM goals.decisions WHERE goal_id = $1
    AND data @> jsonb_build_object('kind', 'part_stalled', 'run_id', $2::uuid, 'seq', $3::bigint))";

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
        quiet_runs.push(row.get::<_, Uuid>("run_id"));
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
            mark_part(tx, &row, stall.wake).await?;
        }
    }
    Ok(())
}

/// Records one `part_stalled` decision for each quiet spell of a part. It stops nothing, starts nothing again and fails
/// nothing: the goal session decides, and the run's own clock and recovery stay as they are.
async fn mark_part(tx: &Transaction<'_>, row: &Row, wake: Duration) -> Result<(), StoreError> {
    let (goal, run, seq) = (
        GoalId(row.get("goal_id")),
        RunId(row.get("run_id")),
        row.get::<_, i64>("seq"),
    );
    if tx
        .query_one(PART_TOLD, &[&goal.0, &run.0, &seq])
        .await?
        .get::<_, bool>(0)
    {
        return Ok(());
    }
    let data = json!({
        "kind": "part_stalled", "run_id": run.0, "task_id": row.get::<_, Uuid>("task_id"),
        "part": row.get::<_, &str>("id"), "agent": row.get::<_, Option<&str>>("agent"), "seq": seq,
        "claim_at_us": row.get::<_, i64>("claim_us"), "since_us": row.get::<_, i64>("since"), "quiet_seconds": row.get::<_, i64>("quiet"),
        "wake_seconds": wake.as_secs(),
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
    let nudge = format!(
        "No activity has been recorded for {} minutes. Report your current progress and next step, or finish with RESULT.md if done.",
        quiet / 60
    );
    let nudged = matches!(
        leave_note(tx, run, &nudge, Uuid::new_v4()).await?,
        Noted::Left
    );
    let data = json!({
        "kind": "progress_stalled", "run_id": run.0, "task_id": row.get::<_, Uuid>("task_id"),
        "since_us": since, "quiet_seconds": quiet, "stop_seconds": stop.as_secs(), "nudged": nudged,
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
    decision_add(tx, goal, decision).await?;
    event(tx, Kind::Run, run.0).await
}

/// Run `r` of task `t` is still quiet on its `progress_stalled` mark `d`: it wrote nothing, kept its claim and had no
/// to-do moved since the quiet time the mark names.
macro_rules! stalled {
    () => {
        "d.goal_id = t.goal_id AND d.origin = 'default' AND r.state = 'running'
            AND EXISTS (SELECT FROM goals.goals g WHERE g.goal_id = t.goal_id AND g.state = 'open')
            AND d.data @> jsonb_build_object('kind', 'progress_stalled', 'run_id', r.run_id)
            AND (d.data->>'since_us')::bigint >= (extract(epoch FROM greatest(r.activity_at, r.state_at,
                (SELECT max(w.state_at) FROM goals.todos w WHERE w.task_id = r.task_id))) * 1000000)::bigint"
    };
}
pub(super) use stalled;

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

const STANDING: &str = concat!(
    "SELECT r.run_id, t.n, (d.data->>'quiet_seconds')::bigint, (d.data->>'stop_seconds')::bigint,
        d.decision_id, coalesce((d.data->>'nudged')::boolean, false)
    FROM goals.tasks t JOIN goals.runs r USING (task_id) JOIN goals.decisions d ON ",
    stalled!(),
    " WHERE t.goal_id = $1 ORDER BY t.n, d.decision_id"
);
const LAST_REPORT: &str = "SELECT data->>'text', at FROM goals.run_activity
    WHERE run_id = $1 AND kind = 'text' AND data->>'message' = $2
    ORDER BY seq DESC LIMIT 1";
const LAST: &str = "SELECT seq, kind, data::text, at FROM goals.run_activity
    WHERE run_id = $1 AND kind <> 'usage'
      AND NOT ($2::boolean AND kind = 'text' AND data->>'message' = $3)
    ORDER BY seq DESC LIMIT $4";

/// Each `part_stalled` mark whose part is still quiet: its run is running under the claim the mark was made in, and that
/// claim has no newer row of the part. A row of another claim does not end the pause. A to-do on the task that opened
/// after the mark holds it, and once none is open the mark stands again `wake_seconds` after the last one moved.
const PARTS_STANDING: &str =
    "SELECT r.run_id, t.n, (d.data->>'quiet_seconds')::bigint, d.decision_id, d.data->>'part',
        a.seq, a.kind, a.data::text, a.at
    FROM goals.tasks t JOIN goals.goals g ON g.goal_id = t.goal_id JOIN goals.runs r ON r.task_id = t.task_id
    JOIN goals.decisions d ON d.goal_id = t.goal_id AND d.origin = 'default'
        AND d.data @> jsonb_build_object('kind', 'part_stalled', 'run_id', r.run_id)
    JOIN goals.run_activity a ON a.run_id = r.run_id AND a.seq = (d.data->>'seq')::bigint
    WHERE t.goal_id = $1 AND g.state = 'open' AND r.state = 'running'
      AND (d.data->>'claim_at_us')::bigint = (extract(epoch FROM r.state_at) * 1000000)::bigint
      AND NOT EXISTS (SELECT FROM goals.run_activity n WHERE n.run_id = r.run_id AND n.seq > a.seq
          AND n.kind IN ('subagent', 'retry') AND n.data->>'id' = d.data->>'part'
          AND n.data->>'claim_at_us' = d.data->>'claim_at_us')
      AND NOT EXISTS (SELECT FROM goals.end_reports e WHERE e.run_id = r.run_id AND e.claim = r.claim AND e.state = 'pending')
      AND NOT EXISTS (SELECT FROM goals.todos w WHERE w.task_id = r.task_id
          AND ((w.state = 'open' AND NOT goals.went_ahead(w.todo_id))
            OR ((extract(epoch FROM w.state_at) * 1000000)::bigint > (d.data->>'since_us')::bigint
              AND w.state_at > now() - make_interval(secs => (d.data->>'wake_seconds')::float8))))
    ORDER BY t.n, d.decision_id";

/// A run of the goal, or one part of it, that is still quiet on the decision `mark`.
pub(super) struct Stalled {
    run: RunId,
    n: i32,
    quiet: i64,
    what: What,
    pub mark: i64,
}

enum What {
    /// The whole run, which the core stops after `stop` quiet seconds.
    Run { stop: i64, nudged: bool },
    /// One part, with its last confirmed row.
    Part {
        id: String,
        line: String,
        at: SystemTime,
    },
}

pub(super) async fn standing(
    tx: &Transaction<'_>,
    goal: GoalId,
) -> Result<Vec<Stalled>, StoreError> {
    let mut stalls = query_map(tx, STANDING, &[&goal.0], |row| Stalled {
        run: RunId(row.get(0)),
        n: row.get(1),
        quiet: row.get(2),
        what: What::Run {
            stop: row.get(3),
            nudged: row.get(5),
        },
        mark: row.get(4),
    })
    .await?;
    let parts = query_map(tx, PARTS_STANDING, &[&goal.0], |row| Stalled {
        run: RunId(row.get(0)),
        n: row.get(1),
        quiet: row.get(2),
        what: What::Part {
            id: row.get(4),
            line: format!(
                "#{} {} {}",
                row.get::<_, i64>(5),
                row.get::<_, &str>(6),
                row.get::<_, &str>(7)
            ),
            at: row.get(8),
        },
        mark: row.get(3),
    })
    .await?;
    stalls.extend(parts);
    Ok(stalls)
}

fn tail_chars(text: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_owned();
    }
    let cut = text
        .char_indices()
        .nth(total - max)
        .map_or(0, |(idx, _)| idx);
    format!("\u{2026}{}", &text[cut..])
}

/// What the goal session reads of a stall, with the last report and activity of the run or of its part quoted as data.
pub(super) async fn told(tx: &Transaction<'_>, stalled: &Stalled) -> Result<String, StoreError> {
    let &Stalled { run, n, quiet, .. } = stalled;
    let (stop, nudged) = match &stalled.what {
        What::Run { stop, nudged } => (*stop, *nudged),
        What::Part { id, line, at } => {
            return Ok(format!(
                "part {id} of run {} of task {n} wrote nothing of its own for {} minutes while the run went on. The \
                 core does not stop the part or the run for it. If its last activity shows it stuck, send the run a \
                 note with run_note or change the plan.\n\n{}",
                run.0,
                quiet / 60,
                run_result::quote(run, *at, "last activity of the part", line)
            ));
        }
    };
    let report = tx
        .query_opt(LAST_REPORT, &[&run.0, &progress::FILE])
        .await?;
    let report = report.as_ref().and_then(|r| {
        let text: &str = r.get(0);
        let trimmed = text.trim_end();
        (!trimmed.is_empty()).then(|| (trimmed, r.get::<_, SystemTime>(1)))
    });
    let lines = tx
        .query(LAST, &[&run.0, &report.is_some(), &progress::FILE, &LINES])
        .await?;
    let mut why = format!(
        "run {} of task {n} wrote no activity for {} minutes while its node kept its lease.{} The core stops it as \
         stalled once it has been quiet for {} minutes. If its last activity shows it stuck, send it a note with \
         run_note or change the plan.",
        run.0,
        quiet / 60,
        if nudged {
            " The core nudged it once."
        } else {
            ""
        },
        stop / 60
    );
    if report.is_none() && lines.is_empty() {
        why.push_str(" It wrote no activity at all.");
        return Ok(why);
    }
    if let Some((text, at)) = report {
        why.push_str("\n\n");
        why.push_str(&run_result::quote(
            run,
            at,
            "last report",
            &tail_chars(text, REPORT_CHARS),
        ));
    }
    if let Some(latest) = lines.first().map(|l| l.get::<_, SystemTime>(3)) {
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
    }
    Ok(why)
}
