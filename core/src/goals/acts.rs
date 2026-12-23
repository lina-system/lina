//! The record of outward acts (lina#165). The engine cannot say whether a call that was cut off took effect, so an act
//! nobody reported is `outcome_unknown`, and only proof or the person's word lets a run do it again. `goals.acts` keeps
//! one current row per task and key; `goals.act_attempts` keeps each attempt's history and evidence without rewriting
//! an earlier uncertain attempt when a retry is requested.

use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{
    Claim, EndedBy, Kind, NewTodo, OpenedBy, RunId, TaskId, TodoId, event, exec_hit, lock,
    query_map, query_opt_col, todo_close, todo_open,
};
use crate::permissions::ask::todo::sorted;
use crate::permissions::{decision, redact};
use crate::store::{AgentId, Store, StoreError, Transaction};

/// The answers of the to-do that asks the person about a floor act whose outcome is unknown.
pub const WAS_DONE: &str = "it was done";
pub const AGAIN: &str = "do it again";

/// Default maximum number of automatic read-only lookup attempts for transient read errors.
pub const DEFAULT_READ_LIMIT: i32 = 3;
/// Default deadline window from the first transient read error during which automatic retries may continue.
pub const DEFAULT_READ_WINDOW: Duration = Duration::from_secs(60 * 60);
/// Lease window reserving an automatic read slot while the external lookup runs outside any transaction.
const READ_CLAIM_LEASE: Duration = Duration::from_secs(5 * 60);
const REF_MAX_CHARS: usize = 256;

/// Whether the act `a` is `failed` only because the person answered [`AGAIN`] on its to-do while its outcome was
/// unknown, and has not begun since: its earlier attempt may have gone out, so the state alone does not say that nothing
/// did. The mark is the row's own, which only that answer writes: the core asks the person only about an unknown
/// outcome it already read (`read_at`), and every other way to `failed` leaves `read_at` empty (a new attempt clears
/// it, and a reading settles only an unread row). A new attempt clears both, and nothing done later to the to-do, such
/// as reopening and answering it again, changes them. `$n` is the parameter that holds [`BY_PERSON_AGAIN`].
macro_rules! retried {
    ($by_person_again:literal) => {
        concat!(
            "(a.state = 'failed' AND a.read_at IS NOT NULL AND a.result = ",
            $by_person_again,
            ")"
        )
    };
}
pub(super) use retried;

/// Walks the task's replacement chain (`goals.tasks.needs->>'replaces'`) within the same goal starting at `$1`
/// (`depth = 0` is the task itself, `1` is the task it replaces, and so on). Guards against malformed values and cycles.
macro_rules! lineage {
    () => {
        "WITH RECURSIVE lineage(task_id, goal_id, replaces_n, depth, path) AS (
            SELECT t.task_id, t.goal_id,
                   CASE WHEN t.needs->>'replaces' ~ '^[1-9][0-9]{0,8}$'
                        THEN (t.needs->>'replaces')::int END,
                   0,
                   ARRAY[t.task_id]
            FROM goals.tasks t
            WHERE t.task_id = $1
            UNION ALL
            SELECT prev.task_id, prev.goal_id,
                   CASE WHEN prev.needs->>'replaces' ~ '^[1-9][0-9]{0,8}$'
                        THEN (prev.needs->>'replaces')::int END,
                   l.depth + 1,
                   l.path || prev.task_id
            FROM lineage l
            JOIN goals.tasks prev
              ON prev.goal_id = l.goal_id
             AND prev.n = l.replaces_n
            WHERE l.replaces_n IS NOT NULL
              AND NOT (prev.task_id = ANY(l.path))
        )"
    };
}
pub(super) use lineage;

const RETRIED: &str = concat!(
    lineage!(),
    " SELECT ",
    retried!("$3"),
    " FROM lineage l JOIN goals.acts a ON a.task_id = l.task_id
      WHERE a.key = $2
      ORDER BY (a.state = 'failed'), l.depth
      LIMIT 1"
);

const BY_PERSON_DONE: &str = "the person said it was done";
pub(super) const BY_PERSON_AGAIN: &str = "the person said to do it again";

const DECISION_INITIAL: &str = "initial_attempt";
const DECISION_RETRY_REQUESTED: &str = "retry_requested_by_person";
const DECISION_RETRY_AFTER_NOT_DONE: &str = "retry_after_non_execution";
const DECISION_CONFIRMED_BY_PERSON: &str = "confirmed_done_by_person";
const DECISION_RETRY_CANCELLED_BY_RECEIPT: &str = "retry_cancelled_by_receipt";

const HOLDER: &str = "SELECT task_id, claim_generation FROM goals.runs
    WHERE run_id = $1 AND claim = $2 AND state = 'running'";
const FIND_ROW: &str = concat!(
    lineage!(),
    " SELECT a.act_id, a.attempt, a.state, a.result, a.kind, a.summary, a.floor, ",
    "a.account_ref, a.destination_ref, a.request_ref, a.lookup_method, ",
    "a.read_count, a.read_limit, ",
    retried!("$4"),
    ", a.task_id, a.key ",
    "FROM lineage l JOIN goals.acts a ON a.task_id = l.task_id ",
    "WHERE a.key = ANY($2::text[]) ",
    "ORDER BY (a.state = 'failed'), l.depth, (a.key = $3) DESC ",
    "LIMIT 1"
);
const START: &str = "INSERT INTO goals.acts (
        act_id, task_id, run_id, key, kind, summary, floor, state,
        account_ref, destination_ref, request_ref, read_count, read_limit
    )
    VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6, 'started', $7, $8, $9, 0, $10)
    ON CONFLICT (task_id, key) DO UPDATE SET run_id = EXCLUDED.run_id, kind = EXCLUDED.kind,
        summary = EXCLUDED.summary, floor = EXCLUDED.floor, state = 'started', result = NULL,
        outcome_source = NULL, read_at = NULL, lookup_method = NULL, read_count = 0,
        read_limit = EXCLUDED.read_limit, read_deadline = NULL, next_read_at = NULL,
        evidence_ref = NULL, account_ref = EXCLUDED.account_ref,
        destination_ref = EXCLUDED.destination_ref, request_ref = EXCLUDED.request_ref,
        state_at = now(), attempt = goals.acts.attempt + 1
    WHERE goals.acts.state = 'failed'
    RETURNING act_id, attempt";
const APPEND_ATTEMPT: &str = "INSERT INTO goals.act_attempts (
        act_id, attempt, predecessor_attempt, run_id, claim_generation, state, decision,
        account_ref, destination_ref, request_ref, read_count, read_limit, withdrawn_before
    )
    VALUES ($1, $2, $3, $4, $5, 'started', $6, $7, $8, $9, 0, $10, $11)";
const END: &str = "WITH cur AS (
        SELECT a.act_id, a.attempt
        FROM goals.acts a
        WHERE a.run_id = $1 AND a.key = $2 AND a.state = 'started'
          AND NOT EXISTS (
              SELECT 1 FROM goals.act_attempts h
              WHERE h.act_id = a.act_id AND h.attempt = a.attempt
                AND (h.run_id <> $1 OR h.claim_generation <> $5 OR h.state <> 'started')
          )
        FOR UPDATE OF a
    )
    UPDATE goals.acts a SET state = $3, result = $4, outcome_source = 'worker_report', state_at = now()
    FROM cur WHERE a.act_id = cur.act_id
    RETURNING a.act_id, a.attempt";
const END_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET state = $3, result = $4, outcome_source = 'worker_report', state_at = now()
    WHERE act_id = $1 AND attempt = $2 AND run_id = $5 AND claim_generation = $6 AND state = 'started'";
const UNKNOWN: &str = "UPDATE goals.acts SET state = 'outcome_unknown', state_at = now()
    WHERE run_id = $1 AND state = 'started' RETURNING act_id, attempt";
const UNKNOWN_ATTEMPT: &str =
    "UPDATE goals.act_attempts SET state = 'outcome_unknown', state_at = now()
    WHERE act_id = $1 AND attempt = $2 AND state = 'started'";
/// Atomically reserves one automatic read slot before invoking the external reader.
const CLAIM_READ: &str = "UPDATE goals.acts
    SET read_count = read_count + 1,
        next_read_at = least(
            coalesce(read_deadline, now() + make_interval(secs => $3)),
            now() + make_interval(secs => $4)
        ),
        state_at = now()
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown' AND read_at IS NULL
      AND read_count < read_limit
      AND (read_deadline IS NULL OR now() < read_deadline)
      AND (next_read_at IS NULL OR next_read_at <= now())
    RETURNING read_count, read_deadline, next_read_at";
const CLAIM_READ_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET read_count = $3, next_read_at = $4, state_at = now()
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown' AND read_at IS NULL";
/// Records a transient lookup failure while allowance and deadline remain. Keeps `read_at` NULL and only updates the
/// row if `read_count` still matches the claimed slot so a delayed reader cannot overwrite a newer schedule.
const DEFER_READ: &str = "UPDATE goals.acts
    SET lookup_method = coalesce($4, lookup_method),
        read_deadline = $5, next_read_at = $6, state_at = now()
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown'
      AND read_at IS NULL AND read_count = $3";
const DEFER_READ_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET lookup_method = coalesce($4, lookup_method),
        read_deadline = $5, next_read_at = $6, state_at = now()
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown'
      AND read_at IS NULL AND read_count = $3";
/// Marks an unread unknown attempt exhausted/read without changing its state.
const CLOSE_READ: &str = "UPDATE goals.acts
    SET read_at = now(), next_read_at = NULL, read_count = $3,
        lookup_method = coalesce($4, lookup_method), read_deadline = coalesce($5, read_deadline),
        evidence_ref = coalesce($6, evidence_ref)
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown'
      AND read_at IS NULL AND read_count = $7";
const CLOSE_READ_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET read_at = now(), next_read_at = NULL, read_count = $3,
        lookup_method = coalesce($4, lookup_method), read_deadline = coalesce($5, read_deadline),
        evidence_ref = coalesce($6, evidence_ref)
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown'
      AND read_at IS NULL AND read_count = $7";
/// Closes automatic reads once the allowance or deadline is spent without lowering `read_count`.
const EXHAUST_READ: &str = "UPDATE goals.acts
    SET read_at = now(), next_read_at = NULL, read_deadline = coalesce($3, read_deadline)
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown' AND read_at IS NULL";
const EXHAUST_READ_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET read_at = now(), next_read_at = NULL, read_deadline = coalesce($3, read_deadline)
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown' AND read_at IS NULL";
/// Settles the attempt a reading was about (`$4`), and no later one.
const SETTLE: &str = "UPDATE goals.acts
    SET state = $2, result = $3, outcome_source = 'receiver_proof',
        read_at = coalesce(read_at, now()), next_read_at = NULL,
        read_count = greatest(read_count, $5),
        lookup_method = coalesce($6, lookup_method), evidence_ref = coalesce($7, evidence_ref),
        state_at = now()
    WHERE act_id = $1 AND attempt = $4 AND state = 'outcome_unknown'";
const SETTLE_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET state = $2, result = $3, outcome_source = 'receiver_proof',
        read_at = coalesce(read_at, now()), next_read_at = NULL,
        read_count = greatest(read_count, $5),
        lookup_method = coalesce($6, lookup_method), evidence_ref = coalesce($7, evidence_ref),
        state_at = now()
    WHERE act_id = $1 AND attempt = $4 AND state = 'outcome_unknown'";
/// Cancels a requested retry when a final read-only check finds a matching confirmed receipt.
const SETTLE_RETRY_RECEIPT: &str = concat!(
    "UPDATE goals.acts a
    SET state = 'done', result = $3, outcome_source = 'receiver_proof',
        read_at = coalesce(read_at, now()), next_read_at = NULL, read_count = read_count + 1,
        lookup_method = coalesce($4, lookup_method), evidence_ref = coalesce($5, evidence_ref),
        state_at = now()
    WHERE a.act_id = $1 AND a.attempt = $2 AND ",
    retried!("$6")
);
const SETTLE_RETRY_RECEIPT_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET state = 'done', result = $3, outcome_source = 'receiver_proof',
        decision = $6, read_at = coalesce(read_at, now()), next_read_at = NULL,
        read_count = read_count + 1, lookup_method = coalesce($4, lookup_method),
        evidence_ref = coalesce($5, evidence_ref), state_at = now()
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown'";
/// The person answers only about an attempt the core read and asked about.
const ANSWER: &str = "UPDATE goals.acts
    SET state = $2, result = $3, outcome_source = $5, state_at = now()
    WHERE act_id = $1 AND attempt = $4 AND state = 'outcome_unknown' AND read_at IS NOT NULL";
const ANSWER_DONE_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET state = 'done', result = $2, outcome_source = 'owner_confirmation',
        decision = $4, state_at = now()
    WHERE act_id = $1 AND attempt = $3 AND state = 'outcome_unknown'";
/// Preserves the uncertain attempt's state and evidence when the person requests a retry.
const ANSWER_AGAIN_ATTEMPT: &str = "UPDATE goals.act_attempts
    SET retry_requested_at = now(), retry_requested_by = 'person', decision = $3
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown'";
/// Whether the attempt a pass is about to ask about is still the act's attempt, unknown and read.
const ASKABLE: &str = "SELECT FROM goals.acts
    WHERE act_id = $1 AND attempt = $2 AND state = 'outcome_unknown' AND read_at IS NOT NULL";
/// Open questions about the act that are not the question about attempt `$2`.
const STALE: &str = "SELECT todo_id FROM goals.todos
    WHERE state = 'open' AND (once_key = 'act:' || $1::uuid OR starts_with(once_key, 'act:' || $1::uuid || ':'))
      AND once_key <> 'act:' || $1::uuid || ':' || $2::int";
const STALE_NOTE: &str = "this question was about another attempt of the act";
const UNSETTLED: &str = "SELECT a.act_id, a.task_id, a.run_id, a.key, a.kind, a.summary, a.floor,
        a.attempt, a.account_ref, a.destination_ref, a.request_ref, a.lookup_method,
        a.read_count, a.read_limit, a.read_deadline,
        a.read_at IS NULL
            AND a.read_count < a.read_limit
            AND (a.read_deadline IS NULL OR now() < a.read_deadline)
            AND (a.next_read_at IS NULL OR a.next_read_at <= now()) AS read_due,
        a.read_at IS NULL
            AND ((a.read_count >= a.read_limit
                  AND (a.next_read_at IS NULL OR a.next_read_at <= now()))
                 OR (a.read_deadline IS NOT NULL AND now() >= a.read_deadline)) AS read_exhausted,
        g.agent
    FROM goals.acts a JOIN goals.tasks t USING (task_id) JOIN goals.goals g USING (goal_id)
    WHERE a.state = 'outcome_unknown'
      AND (
          (a.read_at IS NULL AND (
              (a.read_count < a.read_limit
               AND (a.read_deadline IS NULL OR now() < a.read_deadline)
               AND (a.next_read_at IS NULL OR a.next_read_at <= now()))
              OR (a.read_count >= a.read_limit
                  AND (a.next_read_at IS NULL OR a.next_read_at <= now()))
              OR (a.read_deadline IS NOT NULL AND now() >= a.read_deadline)
          ))
          OR (a.read_at IS NOT NULL AND a.floor AND NOT EXISTS (
              SELECT FROM goals.todos w WHERE w.once_key = 'act:' || a.act_id || ':' || a.attempt
                AND w.state = 'open'))
      )
    ORDER BY coalesce(a.next_read_at, a.state_at), a.act_id";
const PRIOR_RECEIPTS: &str = concat!(
    lineage!(),
    " SELECT a.key = $2 AS same_act, a.kind, a.summary, h.attempt,
        h.state, h.outcome_source, h.decision, h.evidence_ref, h.retry_requested_by
    FROM lineage l
    JOIN goals.acts a ON a.task_id = l.task_id
    JOIN goals.act_attempts h USING (act_id)
    WHERE a.key = $2 OR h.state = 'done'
    ORDER BY h.started_at, l.depth DESC, h.attempt"
);

str_enum!(enum State [Clone, Copy] {
    Done => "done", Failed => "failed", Unknown => "outcome_unknown",
});

str_enum!(pub enum OutcomeSource [Clone, Copy, Debug, PartialEq, Eq] {
    WorkerReport => "worker_report",
    ReceiverProof => "receiver_proof",
    OwnerConfirmation => "owner_confirmation",
    RetryRequest => "retry_request",
});

/// What Permissions says of an act that may begin (lina#572, lina#607). The record keeps no list of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Refused(&'static str),
    /// The act may go out now. `floor`: it is on the approval floor, and this spent the person's approval of it.
    Go {
        floor: bool,
    },
    /// It waits for the person's answer on this to-do.
    Wait {
        todo: TodoId,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct NewAct<'a> {
    pub kind: &'a str,
    pub summary: &'a str,
    pub content: &'a Value,
}

/// The core's answer to a run that declares an act.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Begun {
    Refused(&'static str),
    /// The act is recorded as started: the run acts, then reports with [`act_end`].
    Go,
    /// An earlier run did it. The run does not act and goes on from the stored result.
    Done {
        result: Option<String>,
    },
    /// It was begun and nobody knows how it ended. The run does not act and ends as blocked.
    OutcomeUnknown,
    /// It waits for the person's approval on this to-do. Nothing is recorded; the run does not act and ends as
    /// blocked.
    Wait {
        todo: TodoId,
    },
}

/// What the run says of an act it began. Its word that the act failed is not proof that nothing went out: a call that
/// timed out or was cut off may have arrived, and that is [`Outcome::Unknown`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It took effect.
    Done,
    /// It did not happen: the receiver refused it, or the call never left.
    NotDone,
    /// The run cannot tell.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reported {
    Recorded,
    /// The claim does not hold the run.
    Stale,
    /// The run has no started act under that key.
    NotStarted,
}

/// Evidence returned by a read-only destination adapter for one outward act attempt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActEvidence {
    /// Opaque account reference returned by the lookup (must match the attempt's `account_ref`).
    pub account_ref: Option<String>,
    /// Opaque destination reference returned by the lookup, when known.
    pub destination_ref: Option<String>,
    /// Request or idempotency reference returned by the lookup (matches `request_ref` or `key`).
    pub request_ref: Option<String>,
    /// Attempt number the receipt belongs to, when the receiver distinguishes attempts.
    pub attempt: Option<i32>,
    /// Opaque receipt or evidence reference persisted without raw bodies or credentials.
    pub evidence_ref: Option<String>,
    /// Lookup method identifier persisted for recovery diagnostics.
    pub lookup_method: Option<String>,
}

/// Result of a read-only receiver lookup, distinguishing permanent unavailability from retryable transient errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActLookup {
    /// Receiver proof that this exact occurrence and attempt took effect.
    Done(ActEvidence),
    /// Receiver proof that this exact occurrence and attempt did not happen.
    NotDone(ActEvidence),
    /// Transient lookup error (timeout, 5xx, reset). Retries only within `read_limit` and `read_deadline`.
    Transient {
        lookup_method: Option<String>,
        retry_after: Duration,
    },
    /// No adapter or permanent unavailability. Exhausts automatic reads without retrying.
    Unavailable,
    /// Delayed empty listing or inconclusive evidence. Leaves `outcome_unknown`.
    Inconclusive {
        lookup_method: Option<String>,
        evidence_ref: Option<String>,
    },
    /// Conflicting evidence. Leaves `outcome_unknown`.
    Contradictory {
        lookup_method: Option<String>,
        evidence_ref: Option<String>,
    },
}

impl From<Seen> for ActLookup {
    fn from(seen: Seen) -> Self {
        match seen {
            Seen::Done => Self::Done(ActEvidence::default()),
            Seen::NotDone => Self::NotDone(ActEvidence::default()),
            Seen::Unavailable => Self::Unavailable,
            Seen::Inconclusive => Self::Inconclusive {
                lookup_method: None,
                evidence_ref: None,
            },
            Seen::Contradictory => Self::Contradictory {
                lookup_method: None,
                evidence_ref: None,
            },
        }
    }
}

/// A prior attempt or receipt surfaced beside a new approval card as context only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PriorReceipt {
    pub same_act: bool,
    pub kind: String,
    pub summary: String,
    pub attempt: i32,
    pub state: String,
    pub outcome_source: Option<String>,
    pub decision: Option<String>,
    pub evidence_ref: Option<String>,
    pub retry_requested_by: Option<String>,
}

impl PriorReceipt {
    pub fn line(&self) -> String {
        let label = if self.same_act {
            format!("Earlier attempt {} of this act", self.attempt)
        } else {
            format!(
                "Previous act ({}, {}, attempt {})",
                self.kind, self.summary, self.attempt
            )
        };
        let detail = match (
            self.state.as_str(),
            self.outcome_source.as_deref(),
            self.retry_requested_by.is_some(),
        ) {
            ("outcome_unknown", _, true) => {
                "outcome_unknown (earlier attempt may have gone out; person requested retry)"
            }
            ("done", Some("receiver_proof"), _) => "done (receiver proof)",
            ("done", Some("owner_confirmation"), _) => {
                "done (owner confirmation, not receiver proof)"
            }
            ("done", Some("worker_report"), _) => "done (worker report)",
            ("failed", Some("receiver_proof"), _) => "failed (receiver proof: not executed)",
            ("failed", _, _) => "failed (recorded as not done)",
            (state, _, _) => state,
        };
        match self.evidence_ref.as_deref() {
            Some(ev) => format!("- {label}: {detail}; evidence: {ev}"),
            None => format!("- {label}: {detail}"),
        }
    }
}

fn canonical_content(content: &Value) -> Value {
    match content {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(k, _)| !matches!(k.as_str(), "node" | "node_id" | "run" | "run_id"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn opaque_ref(prefix: &str, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let digest = Sha256::digest(format!("{prefix}\0{trimmed}"));
    Some(format!(
        "{prefix}:{}",
        base16ct::lower::encode_string(&digest)
    ))
}

fn clean_ref(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let masked = redact::stored(trimmed);
    Some(masked.chars().take(REF_MAX_CHARS).collect())
}

/// Opaque account reference extracted from act content without storing credentials.
pub fn account_ref(content: &Value) -> Option<String> {
    content
        .get("account")
        .or_else(|| content.get("account_id"))
        .and_then(Value::as_str)
        .and_then(|s| opaque_ref("acct", s))
}

/// Opaque destination reference extracted from act content without storing credentials or URL queries.
pub fn destination_ref(content: &Value) -> Option<String> {
    ["destination", "to", "recipient", "channel", "repo", "url"]
        .into_iter()
        .find_map(|field| content.get(field).and_then(Value::as_str))
        .and_then(|s| opaque_ref("dest", s))
}

fn request_ref(content: &Value, key: &str) -> String {
    if let Some(id) = content
        .get("request_ref")
        .or_else(|| content.get("request_id"))
        .and_then(Value::as_str)
        .and_then(|s| opaque_ref("req", s))
    {
        return id;
    }
    if let Some(sha) = content
        .get("request_sha256")
        .and_then(Value::as_str)
        .and_then(|s| clean_ref(Some(s)))
    {
        return format!("sha256:{sha}");
    }
    format!("key:{key}")
}

/// The key of an act: the sha256 of its kind and canonical content with object keys in order (excluding top-level
/// `node`/`node_id`/`run`/`run_id`), so the same act of a later run has the same key. A receiver that takes an
/// idempotency key is given this one.
pub fn act_key(kind: &str, content: &Value) -> String {
    key_of(kind, &canonical_content(content))
}

fn key_of(kind: &str, content: &Value) -> String {
    let fixed = sorted(&json!({"kind": kind, "content": content})).to_string();
    base16ct::lower::encode_string(&Sha256::digest(fixed))
}

/// Returns the pre-0349 key when `content` carries top-level `node`/`node_id`/`run`/`run_id`, so an act recorded
/// before those fields were stripped is still matched when identical content is replayed.
fn legacy_act_key(kind: &str, content: &Value) -> Option<String> {
    let canonical = canonical_content(content);
    if canonical == *content {
        return None;
    }
    let legacy = key_of(kind, content);
    (legacy != key_of(kind, &canonical)).then_some(legacy)
}

async fn find_act(
    tx: &Transaction<'_>,
    task: Uuid,
    new: NewAct<'_>,
) -> Result<(String, Option<tokio_postgres::Row>), StoreError> {
    let canonical = act_key(new.kind, new.content);
    let legacy = legacy_act_key(new.kind, new.content);
    let keys: Vec<&str> = match legacy.as_deref() {
        Some(legacy) => vec![canonical.as_str(), legacy],
        None => vec![canonical.as_str()],
    };
    // Prefer any non-failed row (canonical before pre-0349 legacy on the closest task in the replacement chain)
    // so an active, done, or unknown act on the task or a replaced ancestor is never repeated under a fresh key.
    let Some(row) = tx
        .query_opt(FIND_ROW, &[&task, &keys, &canonical, &BY_PERSON_AGAIN])
        .await?
    else {
        return Ok((canonical, None));
    };
    let key: String = row.get(15);
    Ok((key, Some(row)))
}

async fn holder(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
) -> Result<Option<(Uuid, i64)>, StoreError> {
    Ok(tx
        .query_opt(HOLDER, &[&run.0, &claim.0])
        .await?
        .map(|row| (row.get(0), row.get(1))))
}

/// Reads prior receipts and earlier attempts on the same task and any tasks it replaces for display beside a new approval card.
pub async fn prior_receipts(
    tx: &Transaction<'_>,
    task: TaskId,
    key: &str,
) -> Result<Vec<PriorReceipt>, StoreError> {
    query_map(tx, PRIOR_RECEIPTS, &[&task.0, &key], |row| PriorReceipt {
        same_act: row.get("same_act"),
        kind: row.get("kind"),
        summary: row.get("summary"),
        attempt: row.get("attempt"),
        state: row.get("state"),
        outcome_source: row.get("outcome_source"),
        decision: row.get("decision"),
        evidence_ref: row.get("evidence_ref"),
        retry_requested_by: row.get("retry_requested_by"),
    })
    .await
}

/// Declares an act before the run does it, and gives its key with the answer. `None` when the claim does not hold the
/// run. An act the record already holds as done, started or unknown is answered from the record. Only a new act, or
/// one that failed, is put to Permissions with its key, in this transaction, so an approval is spent with the write of
/// `started` or not at all. Only [`Begun::Go`] writes: it appends one event and one attempt row, and it is given once
/// for a key until that act is recorded as failed.
pub async fn act_begin(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    new: NewAct<'_>,
    permissions: impl AsyncFnOnce(&Transaction<'_>, &str) -> Result<Standing, StoreError>,
) -> Result<Option<(String, Begun)>, StoreError> {
    lock(tx).await?;
    let Some((task, claim_generation)) = holder(tx, run, claim).await? else {
        return Ok(None);
    };
    let (key, existing) = find_act(tx, task, new).await?;
    let answer = match &existing {
        Some(row) if row.get::<_, &str>(2) == "done" => Begun::Done { result: row.get(3) },
        Some(row) if row.get::<_, &str>(2) != "failed" => Begun::OutcomeUnknown,
        _ => match permissions(tx, &key).await? {
            Standing::Refused(reason) => Begun::Refused(reason),
            Standing::Wait { todo } => Begun::Wait { todo },
            Standing::Go { floor } => {
                let summary = redact::stored(new.summary);
                let account = account_ref(new.content);
                let destination = destination_ref(new.content);
                let request = request_ref(new.content, &key);
                let row = tx
                    .query_one(
                        START,
                        &[
                            &task,
                            &run.0,
                            &key,
                            &new.kind,
                            &summary,
                            &floor,
                            &account,
                            &destination,
                            &request,
                            &DEFAULT_READ_LIMIT,
                        ],
                    )
                    .await?;
                let (act, attempt): (Uuid, i32) = (row.get(0), row.get(1));
                let (predecessor, decision) = match &existing {
                    Some(prev) => {
                        let prev_act: Uuid = prev.get(0);
                        let prev_attempt: i32 = prev.get(1);
                        let retried: bool = prev.get(13);
                        let why = if retried {
                            DECISION_RETRY_REQUESTED
                        } else {
                            DECISION_RETRY_AFTER_NOT_DONE
                        };
                        // A retry after a replaced task's failed act inserts a new row starting at attempt 1,
                        // whose predecessor_attempt must stay NULL (CHECK predecessor_attempt < attempt).
                        ((prev_act == act).then_some(prev_attempt), why)
                    }
                    None => (None, DECISION_INITIAL),
                };
                let withdrawn = super::outward::withdrawn_before(tx, run, claim, &key).await?;
                tx.execute(
                    APPEND_ATTEMPT,
                    &[
                        &act,
                        &attempt,
                        &predecessor,
                        &run.0,
                        &claim_generation,
                        &decision,
                        &account,
                        &destination,
                        &request,
                        &DEFAULT_READ_LIMIT,
                        &withdrawn,
                    ],
                )
                .await?;
                event(tx, Kind::Act, act).await?;
                Begun::Go
            }
        },
    };
    Ok(Some((key, answer)))
}

/// If the act under `new` is a retry requested by the person after an unknown outcome, returns its current attempt so
/// the caller can perform a read-only receiver check outside any transaction before dispatching.
pub async fn act_retry_target(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    new: NewAct<'_>,
) -> Result<Option<Unknown>, StoreError> {
    lock(tx).await?;
    let Some((task, _)) = holder(tx, run, claim).await? else {
        return Ok(None);
    };
    let (key, Some(row)) = find_act(tx, task, new).await? else {
        return Ok(None);
    };
    if !row.get::<_, bool>(13) {
        return Ok(None);
    }
    Ok(Some(Unknown {
        act: row.get(0),
        task: TaskId(row.get(14)),
        run,
        key,
        kind: row.get(4),
        summary: row.get(5),
        attempt: row.get(1),
        account_ref: row.get(7),
        destination_ref: row.get(8),
        request_ref: row.get(9),
        lookup_method: row.get(10),
        read_count: row.get(11),
        read_limit: row.get(12),
    }))
}

/// Like [`act_begin`], except that before authorizing a retry requested after an unknown outcome it runs `read` outside
/// any transaction. A matching confirmed receipt cancels the retry, settles the earlier attempt as `done` with
/// `receiver_proof`, and returns [`Begun::Done`] without calling `permissions` or starting a second attempt. Any other
/// result leaves the earlier attempt's evidence untouched and proceeds through `permissions`.
pub async fn act_begin_checked(
    store: &Store,
    run: RunId,
    claim: Claim,
    new: NewAct<'_>,
    read: impl AsyncFn(&Unknown) -> ActLookup,
    permissions: impl AsyncFnOnce(&Transaction<'_>, &str) -> Result<Standing, StoreError>,
) -> Result<Option<(String, Begun)>, StoreError> {
    let target = store
        .shared(async |tx| act_retry_target(tx, run, claim, new).await)
        .await?;
    let checked = match target {
        Some(unknown) => {
            let lookup = read(&unknown).await;
            Some((unknown, lookup))
        }
        None => None,
    };
    store
        .shared(async |tx| {
            lock(tx).await?;
            if let Some((unknown, ActLookup::Done(ev))) = checked
                && holder(tx, run, claim).await?.is_some()
                && verify_evidence(&unknown, &ev).is_ok()
            {
                let method = clean_ref(ev.lookup_method.as_deref());
                let evidence = clean_ref(ev.evidence_ref.as_deref());
                let msg = Seen::Done.read();
                if exec_hit(
                    tx,
                    SETTLE_RETRY_RECEIPT,
                    &[
                        &unknown.act,
                        &unknown.attempt,
                        &msg,
                        &method,
                        &evidence,
                        &BY_PERSON_AGAIN,
                    ],
                )
                .await?
                {
                    tx.execute(
                        SETTLE_RETRY_RECEIPT_ATTEMPT,
                        &[
                            &unknown.act,
                            &unknown.attempt,
                            &msg,
                            &method,
                            &evidence,
                            &DECISION_RETRY_CANCELLED_BY_RECEIPT,
                        ],
                    )
                    .await?;
                    super::spend::settle_confirmed_checkout(tx, unknown.act).await?;
                    event(tx, Kind::Act, unknown.act).await?;
                    return Ok(Some((
                        unknown.key,
                        Begun::Done {
                            result: Some(msg.to_owned()),
                        },
                    )));
                }
            }
            act_begin(tx, run, claim, new, permissions).await
        })
        .await
}

/// Reports how a started act of the run ended, with one event. Matches the active attempt and claim generation.
/// An act that did not happen is `failed` and may be begun again; one the run cannot tell about is `outcome_unknown`
/// at once.
pub async fn act_end(
    tx: &Transaction<'_>,
    run: RunId,
    claim: Claim,
    key: &str,
    outcome: Outcome,
    result: &str,
) -> Result<Reported, StoreError> {
    lock(tx).await?;
    let Some((_, claim_generation)) = holder(tx, run, claim).await? else {
        return Ok(Reported::Stale);
    };
    let state = match outcome {
        Outcome::Done => State::Done,
        Outcome::NotDone => State::Failed,
        Outcome::Unknown => State::Unknown,
    };
    let result = redact::stored(result);
    let Some(row) = tx
        .query_opt(
            END,
            &[&run.0, &key, &state.as_str(), &result, &claim_generation],
        )
        .await?
    else {
        return Ok(Reported::NotStarted);
    };
    let (act, attempt): (Uuid, i32) = (row.get(0), row.get(1));
    tx.execute(
        END_ATTEMPT,
        &[
            &act,
            &attempt,
            &state.as_str(),
            &result,
            &run.0,
            &claim_generation,
        ],
    )
    .await?;
    super::spend::settle_checkout(tx, act).await?;
    event(tx, Kind::Act, act).await?;
    Ok(Reported::Recorded)
}

/// Whether the act of the task under `key` is a new attempt the person asked for while the earlier one's outcome was
/// unknown ([`retried`]).
pub(super) async fn asked_again(
    tx: &Transaction<'_>,
    task: TaskId,
    key: &str,
) -> Result<bool, StoreError> {
    Ok(
        query_opt_col(tx, RETRIED, &[&task.0, &key, &BY_PERSON_AGAIN])
            .await?
            .unwrap_or(false),
    )
}

pub(super) async fn started_to_unknown(tx: &Transaction<'_>, run: RunId) -> Result<(), StoreError> {
    for row in tx.query(UNKNOWN, &[&run.0]).await? {
        let (act, attempt): (Uuid, i32) = (row.get(0), row.get(1));
        tx.execute(UNKNOWN_ATTEMPT, &[&act, &attempt]).await?;
        event(tx, Kind::Act, act).await?;
    }
    Ok(())
}

async fn settle_row(
    tx: &Transaction<'_>,
    (act, attempt): (Uuid, i32),
    state: State,
    result: &str,
    read_count: i32,
    lookup_method: Option<&str>,
    evidence_ref: Option<&str>,
) -> Result<bool, StoreError> {
    if !exec_hit(
        tx,
        SETTLE,
        &[
            &act,
            &state.as_str(),
            &result,
            &attempt,
            &read_count,
            &lookup_method,
            &evidence_ref,
        ],
    )
    .await?
    {
        return Ok(false);
    }
    tx.execute(
        SETTLE_ATTEMPT,
        &[
            &act,
            &state.as_str(),
            &result,
            &attempt,
            &read_count,
            &lookup_method,
            &evidence_ref,
        ],
    )
    .await?;
    let core = AgentId::new("");
    crate::store::within(tx, &core, async || {
        super::spend::settle_checkout(tx, act).await
    })
    .await?;
    event(tx, Kind::Act, act).await?;
    Ok(true)
}

/// The once key of the question about one attempt of an act: an answer settles that attempt and no other.
fn question_key(act: Uuid, attempt: i32) -> String {
    format!("act:{act}:{attempt}")
}

fn asked_about(once_key: &str) -> Option<(Uuid, i32)> {
    let (act, attempt) = once_key.strip_prefix("act:")?.split_once(':')?;
    Some((Uuid::parse_str(act).ok()?, attempt.parse().ok()?))
}

/// The person's answer on the question about one attempt, in the transaction that ends it. A question of another
/// attempt, or of a record from before attempts were counted (`act:<act_id>`), settles nothing. Confirmation is
/// recorded as `owner_confirmation`; a retry request keeps the attempt row `outcome_unknown` without rewriting its
/// evidence.
pub(super) async fn answered(
    tx: &Transaction<'_>,
    once_key: &str,
    answer: &str,
) -> Result<(), StoreError> {
    let Some((act, attempt)) = asked_about(once_key) else {
        return Ok(());
    };
    let (state, result, source) = match answer {
        WAS_DONE => (
            State::Done,
            BY_PERSON_DONE,
            OutcomeSource::OwnerConfirmation,
        ),
        AGAIN => (State::Failed, BY_PERSON_AGAIN, OutcomeSource::RetryRequest),
        _ => return Ok(()),
    };
    if !exec_hit(
        tx,
        ANSWER,
        &[&act, &state.as_str(), &result, &attempt, &source.as_str()],
    )
    .await?
    {
        return Ok(());
    }
    match source {
        OutcomeSource::OwnerConfirmation => {
            tx.execute(
                ANSWER_DONE_ATTEMPT,
                &[&act, &result, &attempt, &DECISION_CONFIRMED_BY_PERSON],
            )
            .await?;
        }
        OutcomeSource::RetryRequest => {
            tx.execute(
                ANSWER_AGAIN_ATTEMPT,
                &[&act, &attempt, &DECISION_RETRY_REQUESTED],
            )
            .await?;
        }
        _ => {}
    }
    // A person's answer runs as the keeper. Only the core can settle paid_calls.
    let core = AgentId::new("");
    crate::store::within(tx, &core, async || {
        super::spend::settle_checkout(tx, act).await
    })
    .await?;
    event(tx, Kind::Act, act).await?;
    Ok(())
}

/// What the core read about an act whose outcome nobody reported, without repeating the act. Only proof settles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// Proof that it took effect.
    Done,
    /// Proof that it did not happen.
    NotDone,
    /// The core has no place to read it, or the place did not answer.
    Unavailable,
    /// What the core read proves neither.
    Inconclusive,
    /// What the core read says both.
    Contradictory,
}

impl Seen {
    fn settles(self) -> Option<(State, &'static str)> {
        match self {
            Seen::Done => Some((State::Done, "recorded as done")),
            Seen::NotDone => Some((
                State::Failed,
                "recorded as not done, so a later run may do it",
            )),
            Seen::Unavailable | Seen::Inconclusive | Seen::Contradictory => None,
        }
    }

    fn read(self) -> &'static str {
        match self {
            Seen::Done => "the core read that it took effect",
            Seen::NotDone => "the core read that it did not happen",
            Seen::Unavailable => "the core could not read whether it took effect",
            Seen::Inconclusive => "what the core read does not say whether it took effect",
            Seen::Contradictory => {
                "what the core read says both that it took effect and that it did not"
            }
        }
    }
}

fn verify_evidence(unknown: &Unknown, ev: &ActEvidence) -> Result<(), &'static str> {
    if unknown.account_ref != ev.account_ref {
        return Err("the receipt's account does not match this act");
    }
    if ev.destination_ref.is_some() && ev.destination_ref != unknown.destination_ref {
        return Err("the receipt's destination does not match this act");
    }
    if let Some(actual) = ev.request_ref.as_deref() {
        let matches_req = unknown.request_ref.as_deref() == Some(actual);
        let matches_key = actual == unknown.key;
        if !matches_req && !matches_key {
            return Err("the receipt's request reference does not match this act");
        }
    }
    if let Some(attempt) = ev.attempt
        && attempt != unknown.attempt
    {
        return Err("the receipt belongs to another attempt of this act");
    }
    Ok(())
}

/// An act whose outcome is unknown, as the reader of the settling pass is given it.
#[derive(Clone, Debug)]
pub struct Unknown {
    pub act: Uuid,
    pub task: TaskId,
    pub run: RunId,
    pub key: String,
    pub kind: String,
    pub summary: String,
    pub attempt: i32,
    pub account_ref: Option<String>,
    pub destination_ref: Option<String>,
    pub request_ref: Option<String>,
    pub lookup_method: Option<String>,
    pub read_count: i32,
    pub read_limit: i32,
}

pub(super) struct Unsettled {
    pub unknown: Unknown,
    pub agent: AgentId,
    pub floor: bool,
    pub read_due: bool,
    pub read_exhausted: bool,
    read_deadline: Option<SystemTime>,
}

pub(super) async fn unsettled(tx: &Transaction<'_>) -> Result<Vec<Unsettled>, StoreError> {
    query_map(tx, UNSETTLED, &[], |row| Unsettled {
        unknown: Unknown {
            act: row.get("act_id"),
            task: TaskId(row.get("task_id")),
            run: RunId(row.get("run_id")),
            key: row.get("key"),
            kind: row.get("kind"),
            summary: row.get("summary"),
            attempt: row.get("attempt"),
            account_ref: row.get("account_ref"),
            destination_ref: row.get("destination_ref"),
            request_ref: row.get("request_ref"),
            lookup_method: row.get("lookup_method"),
            read_count: row.get("read_count"),
            read_limit: row.get("read_limit"),
        },
        agent: AgentId::new(row.get::<_, String>("agent")),
        floor: row.get("floor"),
        read_due: row.get("read_due"),
        read_exhausted: row.get("read_exhausted"),
        read_deadline: row.get("read_deadline"),
    })
    .await
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decided {
    Settled,
    StillUnknown,
    Waiting,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct ReadClaim {
    read_count: i32,
    read_deadline: Option<SystemTime>,
}

pub(super) async fn claim_read(
    tx: &Transaction<'_>,
    act: &Unsettled,
) -> Result<Option<ReadClaim>, StoreError> {
    lock(tx).await?;
    let window = DEFAULT_READ_WINDOW.as_secs_f64();
    let lease = READ_CLAIM_LEASE.as_secs_f64();
    let Some(row) = tx
        .query_opt(
            CLAIM_READ,
            &[&act.unknown.act, &act.unknown.attempt, &window, &lease],
        )
        .await?
    else {
        return Ok(None);
    };
    let read_count: i32 = row.get(0);
    let read_deadline: Option<SystemTime> = row.get(1);
    let next_read_at: SystemTime = row.get(2);
    tx.execute(
        CLAIM_READ_ATTEMPT,
        &[
            &act.unknown.act,
            &act.unknown.attempt,
            &read_count,
            &next_read_at,
        ],
    )
    .await?;
    Ok(Some(ReadClaim {
        read_count,
        read_deadline,
    }))
}

pub(super) async fn exhaust(tx: &Transaction<'_>, act: &Unsettled) -> Result<Decided, StoreError> {
    lock(tx).await?;
    let id = act.unknown.act;
    let attempt = act.unknown.attempt;
    if !exec_hit(tx, EXHAUST_READ, &[&id, &attempt, &act.read_deadline]).await? {
        return Ok(Decided::Settled);
    }
    tx.execute(EXHAUST_READ_ATTEMPT, &[&id, &attempt, &act.read_deadline])
        .await?;
    if !act.floor {
        let evidence = json!({
            "act": id, "task": act.unknown.task.0, "run": act.unknown.run.0,
            "kind": act.unknown.kind, "key": act.unknown.key, "attempt": attempt,
            "read": "automatic read limit or deadline reached",
            "read_count": act.unknown.read_count,
            "lookup_method": act.unknown.lookup_method,
        });
        decision::act(
            tx,
            &act.agent,
            &act.unknown.summary,
            "left unknown, so no run does it again",
            &evidence,
        )
        .await?;
    }
    Ok(Decided::StillUnknown)
}

pub(super) async fn decide(
    tx: &Transaction<'_>,
    act: &Unsettled,
    seen: Seen,
) -> Result<Decided, StoreError> {
    decide_inner(tx, act, None, ActLookup::from(seen), false).await
}

pub(super) async fn decide_lookup(
    tx: &Transaction<'_>,
    act: &Unsettled,
    claim: ReadClaim,
    lookup: ActLookup,
) -> Result<Decided, StoreError> {
    decide_inner(tx, act, Some(claim), lookup, true).await
}

async fn decide_inner(
    tx: &Transaction<'_>,
    act: &Unsettled,
    claim: Option<ReadClaim>,
    lookup: ActLookup,
    verify: bool,
) -> Result<Decided, StoreError> {
    lock(tx).await?;
    let id = act.unknown.act;
    let attempt = act.unknown.attempt;
    let (expected_count, next_count, current_deadline) = match claim {
        Some(c) => (
            c.read_count,
            c.read_count,
            c.read_deadline.or(act.read_deadline),
        ),
        None => (
            act.unknown.read_count,
            act.unknown.read_count + 1,
            act.read_deadline,
        ),
    };
    let now = SystemTime::now();
    if let ActLookup::Transient {
        lookup_method,
        retry_after,
    } = lookup
    {
        let method = clean_ref(lookup_method.as_deref());
        let deadline = current_deadline.unwrap_or(now + DEFAULT_READ_WINDOW);
        if next_count < act.unknown.read_limit && now < deadline {
            let due = (now + retry_after).min(deadline);
            let hit = exec_hit(
                tx,
                DEFER_READ,
                &[&id, &attempt, &expected_count, &method, &deadline, &due],
            )
            .await?;
            if !hit {
                return Ok(Decided::Settled);
            }
            tx.execute(
                DEFER_READ_ATTEMPT,
                &[&id, &attempt, &expected_count, &method, &deadline, &due],
            )
            .await?;
            return Ok(Decided::Waiting);
        }
        if !exec_hit(
            tx,
            CLOSE_READ,
            &[
                &id,
                &attempt,
                &next_count,
                &method,
                &Some(deadline),
                &Option::<String>::None,
                &expected_count,
            ],
        )
        .await?
        {
            return Ok(Decided::Settled);
        }
        tx.execute(
            CLOSE_READ_ATTEMPT,
            &[
                &id,
                &attempt,
                &next_count,
                &method,
                &Some(deadline),
                &Option::<String>::None,
                &expected_count,
            ],
        )
        .await?;
        if !act.floor {
            let evidence = json!({
                "act": id, "task": act.unknown.task.0, "run": act.unknown.run.0,
                "kind": act.unknown.kind, "key": act.unknown.key, "attempt": attempt,
                "read": "transient lookup errors exhausted the read limit or deadline",
                "read_count": next_count, "lookup_method": method,
            });
            decision::act(
                tx,
                &act.agent,
                &act.unknown.summary,
                "left unknown, so no run does it again",
                &evidence,
            )
            .await?;
        }
        return Ok(Decided::StillUnknown);
    }
    let (seen, ev, lookup_method, evidence_ref) = match lookup {
        ActLookup::Done(ev) => (Seen::Done, Some(ev), None, None),
        ActLookup::NotDone(ev) => (Seen::NotDone, Some(ev), None, None),
        ActLookup::Unavailable => (Seen::Unavailable, None, None, None),
        ActLookup::Inconclusive {
            lookup_method,
            evidence_ref,
        } => (Seen::Inconclusive, None, lookup_method, evidence_ref),
        ActLookup::Contradictory {
            lookup_method,
            evidence_ref,
        } => (Seen::Contradictory, None, lookup_method, evidence_ref),
        ActLookup::Transient { .. } => unreachable!("handled above"),
    };
    let (method, evidence_ref, mismatch) = if let Some(ev) = &ev {
        let method = clean_ref(ev.lookup_method.as_deref());
        let evidence = clean_ref(ev.evidence_ref.as_deref());
        let mismatch = verify
            .then(|| verify_evidence(&act.unknown, ev).err())
            .flatten();
        (method, evidence, mismatch)
    } else {
        (
            clean_ref(lookup_method.as_deref()),
            clean_ref(evidence_ref.as_deref()),
            None,
        )
    };
    let effective = if mismatch.is_some() {
        Seen::Inconclusive
    } else {
        seen
    };
    let read_note = mismatch.unwrap_or_else(|| effective.read());
    let settles = effective.settles();
    let (written, choice) = match settles {
        Some((state, choice)) => (
            settle_row(
                tx,
                (id, attempt),
                state,
                read_note,
                next_count,
                method.as_deref(),
                evidence_ref.as_deref(),
            )
            .await?,
            choice,
        ),
        None => (
            exec_hit(
                tx,
                CLOSE_READ,
                &[
                    &id,
                    &attempt,
                    &next_count,
                    &method,
                    &current_deadline,
                    &evidence_ref,
                    &expected_count,
                ],
            )
            .await?,
            "left unknown, so no run does it again",
        ),
    };
    if !written {
        return Ok(Decided::Settled);
    }
    if settles.is_none() {
        tx.execute(
            CLOSE_READ_ATTEMPT,
            &[
                &id,
                &attempt,
                &next_count,
                &method,
                &current_deadline,
                &evidence_ref,
                &expected_count,
            ],
        )
        .await?;
    }
    if settles.is_some() || !act.floor {
        let evidence = json!({
            "act": id, "task": act.unknown.task.0, "run": act.unknown.run.0,
            "kind": act.unknown.kind, "key": act.unknown.key, "attempt": attempt,
            "read": read_note, "read_count": next_count,
            "lookup_method": method, "evidence_ref": evidence_ref,
        });
        decision::act(tx, &act.agent, &act.unknown.summary, choice, &evidence).await?;
    }
    Ok(if settles.is_some() {
        Decided::Settled
    } else {
        Decided::StillUnknown
    })
}

pub(super) async fn ask(
    tx: &Transaction<'_>,
    act: &Unsettled,
) -> Result<Option<TodoId>, StoreError> {
    lock(tx).await?;
    let (id, attempt) = (act.unknown.act, act.unknown.attempt);
    // The pass saw this attempt in an earlier transaction: it asks only while that attempt is still unknown and read.
    if tx.query_opt(ASKABLE, &[&id, &attempt]).await?.is_none() {
        return Ok(None);
    }
    for row in tx.query(STALE, &[&id, &attempt]).await? {
        todo_close(
            tx,
            TodoId(row.get(0)),
            None,
            EndedBy::Core,
            Some(STALE_NOTE),
        )
        .await?;
    }
    let Unknown { kind, summary, .. } = &act.unknown;
    let key = question_key(id, attempt);
    let what = format!("Was this done? {summary}");
    let why = format!(
        "The run stopped before it reported how this {kind} ended, so nobody knows whether it went out."
    );
    let options = [WAS_DONE.to_owned(), AGAIN.to_owned()];
    let new = NewTodo {
        goal: None,
        task: Some(act.unknown.task),
        what: &what,
        why: &why,
        recommend: "",
        material: "",
        once_key: Some(&key),
        options: &options,
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    };
    todo_open(tx, &act.agent, new).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{ActEvidence, Unknown, account_ref, act_key, destination_ref, verify_evidence};
    use crate::goals::{RunId, TaskId};
    use uuid::Uuid;

    #[test]
    fn the_same_act_has_the_same_key_however_its_content_is_ordered() {
        let mail = json!({"to": "a@example.com", "body": {"subject": "Hello", "text": "Hi"}});
        let reordered = json!({"body": {"text": "Hi", "subject": "Hello"}, "to": "a@example.com"});
        let key = act_key("mail", &mail);
        assert_eq!(key, act_key("mail", &reordered));
        assert_eq!(key.len(), 64);
        assert!(
            key.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_ne!(key, act_key("message", &mail));
        assert_ne!(
            key,
            act_key(
                "mail",
                &json!({"to": "b@example.com", "body": mail["body"]})
            )
        );
        assert_ne!(
            act_key("post", &json!(["a", "b"])),
            act_key("post", &json!(["b", "a"]))
        );
    }

    #[test]
    fn canonical_key_excludes_node_and_run_and_scopes_account_and_destination() {
        let a = json!({"account": "acct-a", "destination": "https://pay.example.com", "amount": 50, "node": "mac-1", "run": "r1"});
        let b = json!({"account": "acct-a", "destination": "https://pay.example.com", "amount": 50, "node": "linux-2", "run": "r2"});
        let other_acct =
            json!({"account": "acct-b", "destination": "https://pay.example.com", "amount": 50});
        assert_eq!(act_key("payment", &a), act_key("payment", &b));
        assert_ne!(act_key("payment", &a), act_key("payment", &other_acct));
        let acct_a = account_ref(&a).unwrap();
        let acct_b = account_ref(&other_acct).unwrap();
        assert_ne!(acct_a, acct_b);
        assert!(!acct_a.contains("acct-a"));
        let dest = destination_ref(&a).unwrap();
        assert!(!dest.contains("pay.example.com"));
        let unknown = Unknown {
            act: Uuid::new_v4(),
            task: TaskId(Uuid::new_v4()),
            run: RunId(Uuid::new_v4()),
            key: act_key("payment", &a),
            kind: "payment".into(),
            summary: "Pay".into(),
            attempt: 1,
            account_ref: Some(acct_a.clone()),
            destination_ref: Some(dest.clone()),
            request_ref: Some("req:1".into()),
            lookup_method: None,
            read_count: 0,
            read_limit: 3,
        };
        let wrong_acct = ActEvidence {
            account_ref: Some(acct_b),
            destination_ref: Some(dest.clone()),
            request_ref: Some("req:1".into()),
            attempt: Some(1),
            ..Default::default()
        };
        assert!(verify_evidence(&unknown, &wrong_acct).is_err());
        let right = ActEvidence {
            account_ref: Some(acct_a),
            destination_ref: Some(dest),
            request_ref: Some("req:1".into()),
            attempt: Some(1),
            ..Default::default()
        };
        assert!(verify_evidence(&unknown, &right).is_ok());
    }
}
