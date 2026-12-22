use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::types::Json;

use super::{Condition, Reading, Request, Submission, fingerprint, parse_condition};
use crate::goals::run_result::{Outcome, RunResult};
use crate::goals::{self, Claim, End, RunId, branch};
use crate::nodes::MachineId;
use crate::store::{StoreError, Transaction};

const RUN: &str = "SELECT r.state, t.kind, t.done_when, r.head FROM goals.runs r
    JOIN goals.tasks t USING (task_id) WHERE r.run_id = $1 AND r.node_id = $2";
const ISSUE: &str =
    "INSERT INTO goals.run_checks (run_id, node_id, end_claim, kind, fingerprint, head, deadline)
    SELECT $1, $2, $3, $4, $5, $6, statement_timestamp() + make_interval(secs => $7)
    FROM goals.runs WHERE run_id = $1 AND node_id = $2 AND state = 'checking' AND head IS NOT DISTINCT FROM $6";
const REQUEST: &str = "SELECT check_id, floor(extract(epoch FROM deadline))::bigint, head
    FROM goals.run_checks WHERE run_id = $1 AND node_id = $2 AND end_claim = $3 AND fingerprint = $4
    AND head IS NOT DISTINCT FROM $5 AND deadline > clock_timestamp()
    AND (observation IS NULL
         OR (observation->>'kind' = 'all' AND observation->'observations' @> '[null]'::jsonb))";
const TARGET: &str = "SELECT t.done_when, c.kind, c.observation, r.state FROM goals.run_checks c
    JOIN goals.runs r USING (run_id, node_id) JOIN goals.tasks t USING (task_id)
    WHERE c.run_id = $1 AND c.node_id = $2 AND c.check_id = $3 AND c.fingerprint = $4
    AND c.head IS NOT DISTINCT FROM $5 AND c.head IS NOT DISTINCT FROM r.head";
const SAVE: &str = "UPDATE goals.run_checks SET observation = $2, observed_at = clock_timestamp()
    WHERE run_id = $1 AND observation IS NULL AND deadline > clock_timestamp()";
const SAVE_BATCH: &str =
    "UPDATE goals.run_checks SET observation = $2, observed_at = clock_timestamp()
    WHERE run_id = $1 AND check_id = $3 AND fingerprint = $4 AND head IS NOT DISTINCT FROM $5
    AND deadline > clock_timestamp()";
const STORED: &str = "SELECT c.fingerprint, c.observation, c.deadline > coalesce($2::timestamptz, clock_timestamp()) FROM goals.run_checks c
    JOIN goals.runs r USING (run_id, node_id) WHERE c.run_id = $1 AND c.head IS NOT DISTINCT FROM r.head";
const EXPIRE: &str = "UPDATE goals.run_checks SET observation = $2, observed_at = coalesce($3::timestamptz, clock_timestamp())
    WHERE run_id = $1 AND deadline <= coalesce($3::timestamptz, clock_timestamp())
    AND (observation IS NULL
         OR (observation->>'kind' = 'all' AND observation->'observations' @> '[null]'::jsonb))";

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum BatchKind {
    All,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    kind: BatchKind,
    observations: Vec<Option<Reading>>,
}

impl Batch {
    fn empty(len: usize) -> Self {
        Self {
            kind: BatchKind::All,
            observations: vec![None; len],
        }
    }

    fn filled(len: usize, reading: Reading) -> Self {
        Self {
            kind: BatchKind::All,
            observations: vec![Some(reading); len],
        }
    }

    fn decode(value: Value, len: usize) -> Option<Self> {
        let batch: Self = serde_json::from_value(value).ok()?;
        (batch.observations.len() == len).then_some(batch)
    }

    fn into_ready(self) -> Vec<Reading> {
        self.observations.into_iter().flatten().collect()
    }
}

fn expired() -> Reading {
    Reading::Unavailable {
        reason: "the node did not return the check before its deadline".into(),
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RunUsage {
    class_key: String,
    peak_anon_mib: i32,
    cpu_secs: f64,
    wall_secs: f64,
}

impl RunUsage {
    pub(crate) fn valid(&self) -> bool {
        !self.class_key.trim().is_empty()
            && self.class_key.len() <= 256
            && !self.class_key.contains('\0')
            && self.peak_anon_mib >= 0
            && self.cpu_secs >= 0.0
            && self.wall_secs > 0.0
    }
}

pub(crate) enum Ended {
    Stale,
    Complete,
    Skipped,
    Check(Request),
}

pub(crate) async fn end(
    tx: &Transaction<'_>,
    run: RunId,
    node: MachineId,
    claim: Claim,
    end: End<'_>,
    supported: bool,
    usage: Option<&RunUsage>,
) -> Result<Ended, StoreError> {
    goals::lock(tx).await?;
    let Some(row) = tx.query_opt(RUN, &[&run.0, &node.0]).await? else {
        return Ok(Ended::Stale);
    };
    let spec: &str = row.get("done_when");
    let hash = fingerprint(spec);
    let head: Option<&str> = row.get("head");
    let head = match row.get::<_, &str>("state") {
        "running" => {
            if !goals::run_end(tx, run, claim, end).await? {
                return Ok(Ended::Stale);
            }
            if let Some(sample) = usage {
                tx.execute(
                    "INSERT INTO goals.run_usage (run_id, class_key, peak_anon_mib, cpu_secs, wall_secs)
                     VALUES ($1, $2, $3, $4, $5)",
                    &[&run.0, &sample.class_key, &sample.peak_anon_mib, &sample.cpu_secs, &sample.wall_secs],
                ).await?;
            }
            let head = end.head.or(head);
            if !supported
                || end.cause != "exit"
                || end.exit_code != Some(0)
                || end
                    .result
                    .and_then(RunResult::parse)
                    .is_none_or(|r| r.result != Outcome::Done)
                || head.map_or_else(
                    || row.get::<_, &str>("kind") == "code",
                    |h| !branch::commit(h),
                )
            {
                return Ok(Ended::Complete);
            }
            let (kind, seconds) = match parse_condition(spec) {
                Ok(Some(Condition::Command { timeout_secs, .. })) => {
                    ("command", timeout_secs.get().min(120))
                }
                Ok(Some(Condition::File { .. })) => ("file", 10),
                Ok(Some(Condition::Url { .. })) => ("url", 10),
                // `0262_run_checks.sql` constrains `kind` to leaf node kinds; `submit` and `read` derive per-slot kinds from `t.done_when`.
                Ok(Some(Condition::All(items))) => {
                    let Some(kind) = items.first().and_then(Condition::item_kind) else {
                        return Ok(Ended::Complete);
                    };
                    (kind, u32::try_from(items.len()).unwrap_or(4) * 10)
                }
                _ => return Ok(Ended::Complete),
            };
            // Leave room for delivery without extending the check on a repeated end report.
            let lifetime = f64::from(seconds + 30);
            if tx
                .execute(
                    ISSUE,
                    &[&run.0, &node.0, &claim.0, &kind, &hash, &head, &lifetime],
                )
                .await?
                == 0
            {
                return Ok(Ended::Skipped);
            }
            head
        }
        "checking" if supported => head,
        _ => return Ok(Ended::Stale),
    };
    let Some(request) = tx
        .query_opt(REQUEST, &[&run.0, &node.0, &claim.0, &hash, &head])
        .await?
    else {
        return Ok(Ended::Stale);
    };
    Ok(Ended::Check(Request {
        check_id: request.get(0),
        deadline: request.get(1),
        head: request.get(2),
        spec: spec.into(),
        fingerprint: hash,
    }))
}

pub(crate) async fn pending(
    tx: &Transaction<'_>,
    run: RunId,
    node: MachineId,
    claim: Claim,
) -> Result<Option<Request>, StoreError> {
    let Some(row) = tx.query_opt(RUN, &[&run.0, &node.0]).await? else {
        return Ok(None);
    };
    if row.get::<_, &str>("state") != "checking" {
        return Ok(None);
    }
    let spec: &str = row.get("done_when");
    let hash = fingerprint(spec);
    let head: Option<&str> = row.get("head");
    Ok(tx
        .query_opt(REQUEST, &[&run.0, &node.0, &claim.0, &hash, &head])
        .await?
        .map(|r| Request {
            check_id: r.get(0),
            deadline: r.get(1),
            head: r.get(2),
            spec: spec.into(),
            fingerprint: hash,
        }))
}

fn valid(kind: &str, observation: &Reading) -> bool {
    match (kind, observation) {
        (_, Reading::Unavailable { reason })
        | ("command", Reading::OfflineCommand { reason, .. }) => {
            !reason.trim().is_empty() && reason.len() <= 256 && !reason.contains(char::is_control)
        }
        ("command", Reading::Command { .. }) | ("file", Reading::Missing) => true,
        ("file", Reading::File { sha256, .. }) => {
            sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit())
        }
        ("url", Reading::Get { status, .. }) => (100..=599).contains(status),
        _ => false,
    }
}

pub(crate) async fn submit(
    tx: &Transaction<'_>,
    run: RunId,
    node: MachineId,
    result: &Submission,
) -> Result<bool, StoreError> {
    goals::lock(tx).await?;
    let Some(row) = tx
        .query_opt(
            TARGET,
            &[
                &run.0,
                &node.0,
                &result.check_id,
                &result.fingerprint,
                &result.head,
            ],
        )
        .await?
    else {
        return Ok(false);
    };
    let spec: &str = row.get(0);
    if fingerprint(spec) != result.fingerprint {
        return Ok(false);
    }
    if let Ok(Some(Condition::All(items))) = parse_condition(spec) {
        let Some(index) = result.index else {
            return Ok(false);
        };
        let Some(kind) = items.get(index).and_then(Condition::item_kind) else {
            return Ok(false);
        };
        if !valid(kind, &result.observation) {
            return Ok(false);
        }
        let mut batch = match row.get::<_, Option<Json<Value>>>(2) {
            None => Batch::empty(items.len()),
            Some(Json(value)) => {
                let Some(batch) = Batch::decode(value, items.len()) else {
                    return Ok(false);
                };
                batch
            }
        };
        if let Some(prior) = &batch.observations[index] {
            return Ok(prior == &result.observation);
        }
        if row.get::<_, &str>(3) != "checking" {
            return Ok(false);
        }
        batch.observations[index] = Some(result.observation.clone());
        return Ok(tx
            .execute(
                SAVE_BATCH,
                &[
                    &run.0,
                    &Json(&batch),
                    &result.check_id,
                    &result.fingerprint,
                    &result.head,
                ],
            )
            .await?
            == 1);
    }
    if result.index.is_some() || !valid(row.get(1), &result.observation) {
        return Ok(false);
    }
    if let Some(Json(value)) = row.get::<_, Option<Json<Value>>>(2) {
        return Ok(
            serde_json::from_value::<Reading>(value).is_ok_and(|prior| prior == result.observation)
        );
    }
    Ok(row.get::<_, &str>(3) == "checking"
        && tx
            .execute(SAVE, &[&run.0, &Json(&result.observation)])
            .await?
            == 1)
}

pub(in crate::goals) enum Evidence {
    Pending,
    Ready(Reading),
    ReadyAll(Vec<Reading>),
    Absent,
}

pub(in crate::goals) async fn read(
    tx: &Transaction<'_>,
    run: RunId,
    spec: &str,
) -> Result<Evidence, StoreError> {
    read_opt(tx, run, spec, None).await
}

pub(in crate::goals) async fn read_opt(
    tx: &Transaction<'_>,
    run: RunId,
    spec: &str,
    at: Option<SystemTime>,
) -> Result<Evidence, StoreError> {
    let Some(row) = tx.query_opt(STORED, &[&run.0, &at]).await? else {
        return Ok(Evidence::Absent);
    };
    if row.get::<_, &str>(0) != fingerprint(spec) {
        return Ok(Evidence::Absent);
    }
    if let Ok(Some(Condition::All(items))) = parse_condition(spec) {
        let Some(Json(value)) = row.get::<_, Option<Json<Value>>>(1) else {
            if row.get(2) {
                return Ok(Evidence::Pending);
            }
            let batch = Batch::filled(items.len(), expired());
            tx.execute(EXPIRE, &[&run.0, &Json(&batch), &at]).await?;
            return Ok(Evidence::ReadyAll(batch.into_ready()));
        };
        let Some(mut batch) = Batch::decode(value, items.len()) else {
            return Ok(Evidence::Absent);
        };
        if batch.observations.iter().all(Option::is_some) {
            return Ok(Evidence::ReadyAll(batch.into_ready()));
        }
        if row.get(2) {
            return Ok(Evidence::Pending);
        }
        let reason = expired();
        for slot in &mut batch.observations {
            slot.get_or_insert_with(|| reason.clone());
        }
        tx.execute(EXPIRE, &[&run.0, &Json(&batch), &at]).await?;
        return Ok(Evidence::ReadyAll(batch.into_ready()));
    }
    if let Some(Json(value)) = row.get::<_, Option<Json<Value>>>(1) {
        return Ok(
            serde_json::from_value::<Reading>(value).map_or(Evidence::Absent, Evidence::Ready)
        );
    }
    if row.get(2) {
        return Ok(Evidence::Pending);
    }
    let expired = expired();
    tx.execute(EXPIRE, &[&run.0, &Json(&expired), &at]).await?;
    Ok(Evidence::Ready(expired))
}
