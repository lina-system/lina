use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{Claim, Kind, RunId, event, exec, exists, query_col, query_opt_col};
pub mod privacy;
use crate::store::{self, Store, StoreError, Transaction};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub seq: i64,
    pub at: i64,
    #[serde(flatten)]
    pub activity: Activity,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Start,
    End,
}

pub use crate::wire::frame::{RetryReason, SubagentState};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Number {
    pub value: String,
    pub source: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "data",
    rename_all = "lowercase",
    deny_unknown_fields
)]
pub enum Activity {
    Step {
        id: String,
        name: String,
        phase: Phase,
        #[serde(skip_serializing_if = "Option::is_none")]
        command_until: Option<i64>,
        intent: Option<String>,
        failed: Option<bool>,
    },
    File {
        path: String,
        added: u64,
        removed: u64,
    },
    Command {
        command: String,
        exit_code: Option<i32>,
        tail: Vec<String>,
    },
    Test {
        passed: u64,
        failed: u64,
    },
    Source {
        title: String,
        address: String,
        read_at: i64,
    },
    /// A part at its start, at each step of its own progress (another `start` with its tokens so far) and at its end.
    Subagent {
        id: String,
        agent: String,
        state: SubagentState,
        model: String,
        tokens: u64,
        /// The end of the part's own time budget or of the long command it declared and still runs, only on a `start`:
        /// the part is not quiet before it (lina#1660).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
    },
    Retry {
        id: String,
        from: String,
        to: String,
        reason: RetryReason,
    },
    Text {
        message: String,
        text: String,
    },
    Usage {
        model: String,
        tokens: u64,
    },
    End {
        pull_request: Option<String>,
        branch: Option<String>,
        files: Vec<String>,
        pictures: Vec<String>,
        numbers: Vec<Number>,
    },
}

// These sentences are also stored on older runs. Keep the app's translation keys
// tied to the literals used by both the activity writer and the live SQL view.
macro_rules! run_lines {
    ($($name:ident => $text:literal),+ $(,)?) => {
        macro_rules! run_line {
            $(($name) => { $text };)+
        }

        #[test]
        fn every_fixed_run_line_has_app_words_and_keeps_its_numbers() {
            let words: Value = serde_json::from_str(include_str!(
                "../../../apps/client/src/model/run-lines.json"
            )).unwrap();
            for text in [$($text),+] {
                let translated = words[text].as_str().unwrap_or_else(|| panic!("missing {text}"));
                assert!(!translated.is_empty());
                assert_eq!(text.matches("{}").count(), translated.matches("{}").count(), "{text}");
            }
        }
    };
}

run_lines! {
    file => "Changed a file with {} lines added and {} removed.",
    tests => "{} tests passed and {} failed.",
    success => "A command finished successfully.",
    failure => "A command failed.",
    command => "Running a command.",
    source => "Read a source.",
    retry => "Trying again with another model.",
    failed_step => "A step failed.",
    finished_step => "Finished a step.",
    limit => "Waiting for the usage limit to reset.",
    browser_profile => "Waiting for its browser profile to be free.",
    browser_gone => "The machine that kept its browser profile was removed. Plan the task again with a new profile.",
    browser_screen => "Waiting for the screen of its machine to be free.",
    pressure => "Requeued because the machine was under pressure.",
    drain => "Requeued because the machine is draining.",
    answer => "Waiting for your answer.",
    stalled => "Stalled.",
    long_command => "Waiting for a long command to finish.",
    working => "Working.",
    quiet => "No activity for five minutes.",
    last_activity => ", last activity {} minutes ago.",
    stray_proof => "The report names a proof the task does not have.",
    missing_proof => "Proof {} is missing.",
    unconfirmed_proof => "Proof {} was not confirmed.",
    sign_in => "The repository address holds a sign-in. Sign the node in to Git instead.",
}

pub(super) use run_line;

impl Activity {
    fn progress(&self) -> Option<String> {
        Some(match self {
            Self::File { added, removed, .. } => {
                format!(run_line!(file), added, removed)
            }
            Self::Test { passed, failed } => format!(run_line!(tests), passed, failed),
            Self::Command {
                exit_code: Some(0), ..
            } => run_line!(success).into(),
            Self::Command {
                exit_code: Some(_), ..
            } => run_line!(failure).into(),
            Self::Command { .. } => run_line!(command).into(),
            Self::Source { .. } => run_line!(source).into(),
            Self::Retry { .. } => run_line!(retry).into(),
            Self::Step {
                name,
                phase: Phase::End,
                failed: Some(true),
                ..
            } if name == "bash" => run_line!(failure).into(),
            Self::Step {
                failed: Some(true), ..
            } => run_line!(failed_step).into(),
            Self::Step {
                phase: Phase::End, ..
            } => run_line!(finished_step).into(),
            Self::Step { .. }
            | Self::Text { .. }
            | Self::Usage { .. }
            | Self::Subagent { .. }
            | Self::End { .. } => return None,
        })
    }
}

pub(crate) enum Append {
    Accepted,
    Stale,
    Invalid,
}

const INSERT: &str = "INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
    SELECT DISTINCT ON (kind, CASE WHEN kind = 'text' THEN data->>'message' ELSE seq::text END)
        $1, seq, kind, CASE WHEN (kind = 'step' AND data->>'name' = 'bash') OR kind IN ('subagent', 'retry')
            THEN data || jsonb_build_object('claim_at_us', (SELECT (extract(epoch FROM state_at) * 1000000)::bigint
                FROM goals.runs WHERE run_id = $1)) ELSE data - 'pull_request' END, to_timestamp(at)
    FROM jsonb_to_recordset($2) AS incoming(seq bigint, kind text, data jsonb, at bigint)
    ORDER BY kind, CASE WHEN kind = 'text' THEN data->>'message' ELSE seq::text END, seq DESC
    ON CONFLICT (run_id, (data->>'message')) WHERE kind = 'text'
    DO UPDATE SET seq = excluded.seq, at = excluded.at, data = excluded.data";

pub(crate) async fn cursor(tx: &Transaction<'_>, run: RunId) -> Result<i64, StoreError> {
    query_col(
        tx,
        "SELECT coalesce(max(seq), 0) FROM goals.run_activity WHERE run_id = $1",
        &[&run.0],
    )
    .await
}

pub(crate) async fn usage(tx: &Transaction<'_>, run: RunId) -> Result<Value, StoreError> {
    query_col(
        tx,
        "SELECT coalesce(jsonb_object_agg(model, tokens), '{}'::jsonb) FROM (
        SELECT DISTINCT ON (data->>'model') data->>'model' AS model, data->'tokens' AS tokens
        FROM goals.run_activity WHERE run_id = $1 AND kind = 'usage'
        ORDER BY data->>'model', seq DESC) latest",
        &[&run.0],
    )
    .await
}

fn mask(value: &mut Value) {
    match value {
        Value::String(text) => *text = privacy::masked(text),
        Value::Array(items) => items.iter_mut().for_each(mask),
        Value::Object(fields) => fields.values_mut().for_each(mask),
        _ => (),
    }
}

const RESTART: &str = "WITH steps AS (SELECT seq, data FROM jsonb_to_recordset($2)
        AS incoming(seq bigint, kind text, data jsonb) WHERE kind = 'step' AND data->>'name' = 'bash')
    SELECT FROM steps s WHERE s.data->>'phase' = 'start' AND
        (EXISTS (SELECT FROM steps e WHERE e.seq < s.seq AND e.data->>'id' = s.data->>'id')
         OR EXISTS (SELECT FROM goals.run_activity a JOIN goals.runs r USING (run_id)
             WHERE a.run_id = $1 AND a.kind = 'step' AND a.data->>'name' = 'bash'
             AND (a.data->>'claim_at_us')::bigint = (extract(epoch FROM r.state_at) * 1000000)::bigint
             AND a.data->>'id' = s.data->>'id')) LIMIT 1";

pub(crate) async fn append(
    tx: &Transaction<'_>,
    run: RunId,
    node: Uuid,
    claim: Claim,
    lines: &[Line],
) -> Result<Append, StoreError> {
    if !exists(tx, concat!("SELECT FROM goals.runs WHERE run_id = $1 AND node_id = $2 AND claim = $3 AND state = 'running' AND ", crate::goals::runtime::started!(), " AND lease_until > now() FOR UPDATE"),
        &[&run.0, &node, &claim.0]).await? {
        return Ok(Append::Stale);
    }
    let last = cursor(tx, run).await?;
    let replayed = lines.partition_point(|line| line.seq <= last);
    let fresh = &lines[replayed..];
    let Some(first) = fresh.first() else {
        return Ok(Append::Accepted);
    };
    if first.seq != last + 1 {
        return Ok(Append::Invalid);
    }
    let mut rows = serde_json::to_value(fresh).expect("activity rows serialize");
    mask(&mut rows);
    let mut starts_command = false;
    let mut receipts = std::collections::BTreeMap::new();
    for (index, line) in fresh.iter().enumerate() {
        match &line.activity {
            Activity::Text { message, text } if message.starts_with("run_note:") => {
                let Ok(id) = Uuid::parse_str(&message["run_note:".len()..]) else {
                    return Ok(Append::Invalid);
                };
                if *message != format!("run_note:{id}")
                    || !matches!(text.as_str(), "taken" | "queued" | "refused")
                    || receipts.insert(id, text).is_some()
                    || !exists(
                        tx,
                        "SELECT FROM goals.run_notes WHERE run_id = $1 AND note_id = $2
                        AND handed_at IS NOT NULL AND outcome IS NULL",
                        &[&run.0, &id],
                    )
                    .await?
                {
                    return Ok(Append::Invalid);
                }
                // A receipt is a canonical UUID, even when its digits resemble a card number.
                rows[index]["data"]["message"] = Value::String(message.clone());
            }
            Activity::Step {
                name,
                phase: Phase::Start,
                command_until,
                intent,
                failed,
                ..
            } if name == "bash" => {
                starts_command = true;
                if let Some(until) = command_until
                    && (failed.is_some()
                        || intent.is_some()
                        || *until <= line.at
                        || *until > 253402300799)
                {
                    return Ok(Append::Invalid);
                }
            }
            Activity::Step {
                command_until: Some(_),
                ..
            } => return Ok(Append::Invalid),
            Activity::Subagent {
                state,
                until: Some(until),
                ..
            } if *state != SubagentState::Start || *until <= line.at || *until > 253402300799 => {
                return Ok(Append::Invalid);
            }
            _ => {}
        }
    }
    if starts_command && exists(tx, RESTART, &[&run.0, &rows]).await? {
        return Ok(Append::Invalid);
    }
    let has_activity = receipts.len() < fresh.len();
    for (id, outcome) in receipts {
        exec(
            tx,
            "UPDATE goals.run_notes SET outcome = $2 WHERE note_id = $1",
            &[&id, outcome],
        )
        .await?;
    }
    exec(tx, INSERT, &[&run.0, &rows]).await?;
    // A note delivery receipt confirms the node handed the note, not worker progress.
    if has_activity {
        let progress = fresh.iter().rev().find_map(|line| line.activity.progress());
        exec(
            tx,
            "UPDATE goals.runs SET activity_at = clock_timestamp(),
            last_report_at = greatest(last_report_at, clock_timestamp()),
            line = coalesce($2, nullif(line, $3), $4) WHERE run_id = $1",
            &[&run.0, &progress, &run_line!(quiet), &run_line!(working)],
        )
        .await?;
    }
    Ok(Append::Accepted)
}

pub(crate) async fn after(
    tx: &Transaction<'_>,
    run: RunId,
    after: i64,
) -> Result<Option<Value>, StoreError> {
    query_opt_col(
        tx,
        "SELECT coalesce((SELECT jsonb_agg(jsonb_build_object(
        'seq', a.seq, 'kind', a.kind, 'at', extract(epoch FROM a.at)::bigint,
        'data', CASE WHEN a.kind = 'end' THEN a.data || jsonb_build_object('pull_request',
            CASE WHEN r.head ~ $3 AND EXISTS (
                SELECT FROM goals.pull_request_checks c WHERE c.run_id = r.run_id AND c.head = r.head
                AND r.pull_request = '/forge/pulls/' || c.pull_request_id::text
            ) THEN r.pull_request END) ELSE a.data - 'claim_at_us' END) ORDER BY a.seq)
        FROM goals.run_activity a WHERE a.run_id = r.run_id AND a.seq > $2), '[]'::jsonb)
        FROM goals.runs r WHERE r.run_id = $1",
        &[&run.0, &after, &super::verify::code::FULL_HEAD],
    )
    .await
}

macro_rules! open_commands {
    () => {
        " FROM goals.run_activity s WHERE s.run_id = r.run_id AND s.kind = 'step'
            AND s.data->>'phase' = 'start' AND s.data->>'name' = 'bash'
            AND (s.data->>'claim_at_us')::bigint = (extract(epoch FROM r.state_at) * 1000000)::bigint
            AND NOT EXISTS (SELECT FROM goals.run_activity e WHERE e.run_id = s.run_id AND e.seq > s.seq
                AND e.kind = 'step' AND e.data->>'phase' = 'end' AND e.data->>'id' = s.data->>'id')"
    };
}

/// The one line of run `r` of task `t`. Silence alone never reads as a stall: only the core's standing mark does.
pub(super) const RUN_LINE: &str = concat!("CASE
    WHEN r.state = 'queued' AND r.requeue_reason = 'pressure' THEN '", run_line!(pressure), "'
    WHEN r.state = 'queued' AND r.requeue_reason = 'drain' THEN '", run_line!(drain), "'
    WHEN r.state = 'queued' AND r.limit_until > now() THEN '", run_line!(limit), "'
    WHEN r.state = 'queued' AND EXISTS (SELECT FROM goals.tasks bt JOIN goals.browser_profiles p
        ON p.profile_id = (bt.needs #>> '{browser,profile}')::uuid JOIN ", crate::nodes::removed_nodes!(), " n USING (node_id)
        WHERE bt.task_id = r.task_id) THEN '", run_line!(browser_gone), "'
    WHEN r.state = 'queued' AND EXISTS (SELECT FROM goals.browser_profiles p JOIN goals.tasks bt
        ON p.profile_id = (bt.needs #>> '{browser,profile}')::uuid
        WHERE bt.task_id = r.task_id AND p.run_id IS NOT NULL) THEN '", run_line!(browser_profile), "'
    WHEN r.state = 'queued' AND EXISTS (SELECT FROM goals.tasks bt JOIN goals.runs b
        ON (b.node_id = (bt.needs #>> '{browser,node}')::uuid AND b.state = 'running')
            OR EXISTS (SELECT FROM goals.browser_profiles p
                WHERE p.run_id = b.run_id AND p.node_id = (bt.needs #>> '{browser,node}')::uuid)
        JOIN goals.tasks o ON o.task_id = b.task_id
        WHERE bt.task_id = r.task_id AND (bt.needs #>> '{browser,headed}')::boolean
            AND (coalesce((o.needs #>> '{browser,headed}')::boolean, false)
                OR coalesce(o.needs #> '{joined,permissions}', '[]'::jsonb) <> '[]'::jsonb))
        THEN '", run_line!(browser_screen), "'
    WHEN r.state <> 'running' THEN r.line
    WHEN EXISTS (SELECT FROM goals.todos w WHERE w.task_id = r.task_id AND w.state = 'open'
        AND NOT goals.went_ahead(w.todo_id)) THEN '", run_line!(answer), "'
    WHEN r.activity_at IS NULL AND r.tool IS DISTINCT FROM 'lina-engine'
        AND NOT EXISTS (SELECT FROM goals.decisions d WHERE ", super::stall::stalled!(), ") THEN r.line
    ELSE (SELECT CASE WHEN minutes >= 5 THEN rtrim(summary, '.') || replace('", run_line!(last_activity), "', '{}', minutes::text)
            ELSE summary END
        FROM (SELECT floor(extract(epoch FROM now() - greatest(r.activity_at, r.state_at)) / 60)::bigint AS minutes,
            CASE WHEN EXISTS (SELECT FROM goals.decisions d WHERE ", super::stall::stalled!(), ") THEN '", run_line!(stalled), "'
                WHEN bool_or((s.data->>'command_until')::bigint > extract(epoch FROM now()))
                    THEN '", run_line!(long_command), "'
                WHEN bool_or(NOT (s.data ? 'command_until')) THEN '", run_line!(command), "'
                ELSE coalesce(nullif(r.line, '", run_line!(quiet), "'), '", run_line!(working), "') END AS summary",
    open_commands!(),
    ") progress) END"
);

const PENDING: &str = concat!("UPDATE goals.runs r SET activity_notified_at = now()
    WHERE state = 'running' AND (activity_notified_at IS NULL OR activity_notified_at <= now() - interval '1 second')
      AND (activity_at > coalesce(activity_notified_at, '-infinity') OR
        ((activity_at IS NOT NULL OR tool = 'lina-engine') AND greatest(activity_at, state_at) <= now() - interval '5 minutes'
         AND (activity_notified_at IS NULL OR floor(extract(epoch FROM now() - greatest(activity_at, state_at)) / 60)
             > floor(extract(epoch FROM activity_notified_at - greatest(activity_at, state_at)) / 60)))
        OR EXISTS (SELECT", open_commands!(), "
            AND (s.data->>'command_until')::bigint > extract(epoch FROM r.activity_notified_at)
            AND (s.data->>'command_until')::bigint <= extract(epoch FROM now())))
    RETURNING run_id"
);

pub(crate) async fn notifications(store: Store, changed: std::sync::Arc<tokio::sync::Notify>) {
    use std::time::Duration;
    loop {
        if let Err(error) = store.shared(async |tx| notify(tx).await).await {
            store::report(&error);
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        tokio::select! {
            _ = changed.notified() => {},
            _ = tokio::time::sleep(Duration::from_secs(9)) => {},
        }
    }
}

/// The events lock, tagged so that `pg_stat_activity` tells the run activity notifier from the core's other writers.
const LOCK: &str =
    "SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0)) /* activity */";

async fn notify(tx: &Transaction<'_>) -> Result<(), StoreError> {
    exec(tx, LOCK, &[]).await?;
    for row in tx.query(PENDING, &[]).await? {
        event(tx, Kind::Run, row.get(0)).await?;
    }
    Ok(())
}
