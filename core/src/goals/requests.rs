//! The model requests of a run that have no usage report yet (lina#1408), in `goals.runs.requests` under the id the
//! engine sent each with. The relay reserves a request in the statement that checks the claim, before it asks the
//! gateway, and notes that it goes out before the gateway can have it. The run's report of the request takes it off in
//! the transaction that writes its `public.model_calls` row. What is still there once the run has ended can get no
//! report, as its claim is gone: a request that went out becomes a failed row with no kind, as a call the core stops
//! waiting for does; one whose whole answer the relay passed on becomes an answered row. Either has the usage the
//! gateway gave (lina#2038), and an answered row without one is what the sums count as unmeasured. One with no such note
//! never reached the gateway: it stays here, counted nowhere and never sent again. A core that stops between the
//! note and the send leaves a request the gateway does not have with the note of one it may have, so that one becomes a
//! failed row too.
//! A run that waits for a usage limit keeps its requests: its next claim still reports them under their ids.

use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::model::{self, Attempt, Course, Purpose, Recorded, WorkerCall};
use crate::store::{AgentId, Store, StoreError, Transaction};

/// The run `$1` while the claim `$2` may ask a model; `$tools` is the parameter that holds
/// [`crate::goals::node_tools::asking`], the tools whose runs ask models through the relay.
macro_rules! asks_under_claim {
    ($tools:literal) => {
        concat!("r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND r.lease_until > clock_timestamp()
      AND ", crate::goals::runtime::started!(), " AND r.tool = ANY(", $tools, "::text[]) AND (r.resume_revision IS NULL OR
        (r.restored_claim=r.claim AND EXISTS (SELECT FROM goals.resume_points p WHERE p.run_id=r.run_id AND p.revision=r.resume_revision AND p.state='committed' AND p.pins=r.resume_pins)))")
    };
}

pub(crate) use asks_under_claim;

const RESERVE: &str = concat!(
    "UPDATE goals.runs r SET requests = r.requests || jsonb_build_object($3::text, jsonb_build_object(
        'model', $4::text, 'by', $5::text, 'generation', r.claim_generation,
        'at', floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint))
    WHERE NOT r.requests ? $3 AND ",
    asks_under_claim!("$6")
);
const NOTE: &str = "UPDATE goals.runs
    SET requests = jsonb_set(requests, ARRAY[$2::text], requests -> $2 || $3::jsonb)
    WHERE run_id = $1 AND requests ? $2";
const TAKE_OFF: &str =
    "UPDATE goals.runs SET requests = requests - $2::text WHERE run_id = $1 AND requests ? $2";
const MODEL: &str = "SELECT requests -> $2::text ->> 'model' FROM goals.runs WHERE run_id = $1";
const LEFT: &str = "SELECT r.run_id, g.agent FROM goals.runs r JOIN goals.tasks t USING (task_id)
        JOIN goals.goals g USING (goal_id)
    WHERE r.requests <> '{}' AND r.state NOT IN ('queued', 'running') AND g.agent IS NOT NULL
      AND EXISTS (SELECT FROM jsonb_each(r.requests) AS e WHERE e.value ? 'sent')
    ORDER BY r.state_at LIMIT 100";
const ENDED: &str = "SELECT requests, state_at FROM goals.runs
    WHERE run_id = $1 AND state NOT IN ('queued', 'running') FOR UPDATE";

/// Who in the run made the request, as the engine's header and the reservation name it.
pub(crate) fn by(word: &str) -> Option<WorkerCall> {
    match word {
        "run" => Some(WorkerCall::Own),
        "subagent" => Some(WorkerCall::Subagent),
        "summary" => Some(WorkerCall::Summary),
        _ => None,
    }
}

fn word(call: WorkerCall) -> &'static str {
    match call {
        WorkerCall::Own => "run",
        WorkerCall::Subagent => "subagent",
        WorkerCall::Summary => "summary",
    }
}

/// Reserves the request `id`. False when the claim no longer holds the run, or the id is on its way already.
pub(crate) async fn reserve(
    tx: &Transaction<'_>,
    run: Uuid,
    claim: Uuid,
    id: Uuid,
    model: &str,
    call: WorkerCall,
) -> Result<bool, StoreError> {
    let tools = crate::goals::node_tools::asking();
    let params: [&(dyn tokio_postgres::types::ToSql + Sync); 6] =
        [&run, &claim, &id.to_string(), &model, &word(call), &tools];
    Ok(tx.execute(RESERVE, &params).await? == 1)
}

/// What the relay itself saw of a request, added to its reservation. Nothing once the request was reported.
pub(crate) async fn note(
    tx: &Transaction<'_>,
    run: Uuid,
    id: Uuid,
    seen: &Value,
) -> Result<(), StoreError> {
    tx.execute(NOTE, &[&run, &id.to_string(), seen]).await?;
    Ok(())
}

/// Takes `id` off the run: it was reported in this transaction, or it never went out.
pub(crate) async fn take_off(tx: &Transaction<'_>, run: Uuid, id: Uuid) -> Result<(), StoreError> {
    tx.execute(TAKE_OFF, &[&run, &id.to_string()]).await?;
    Ok(())
}

/// The model the relay sent `id` for, when it still holds it.
pub(crate) async fn model_of(
    tx: &Transaction<'_>,
    run: Uuid,
    id: Uuid,
) -> Result<Option<String>, StoreError> {
    let row = tx.query_opt(MODEL, &[&run, &id.to_string()]).await?;
    Ok(row.and_then(|row| row.get(0)))
}

/// Writes the row of each request that went out for a run that has since ended without its report, but for those the
/// relay still `serving`: what it sees of them is kept first, and a later pass writes them. A run that fails is left as
/// it is, and the runs after it are settled all the same.
pub(crate) async fn settle(
    store: &Store,
    serving: impl Fn(Uuid, Uuid) -> bool + Copy,
) -> Result<(), StoreError> {
    let left = store
        .shared(async |tx| Ok(tx.query(LEFT, &[]).await?))
        .await?;
    for row in left {
        let (run, agent): (Uuid, String) = (row.get(0), row.get(1));
        let agent = AgentId::new(agent);
        let settled = store
            .scoped(&agent, async |tx| {
                settle_run(tx, &agent, run, serving).await
            })
            .await;
        if let Err(error) = settled {
            eprintln!("lina-core: the requests of run {run} were not settled: {error}");
        }
    }
    Ok(())
}

async fn settle_run(
    tx: &Transaction<'_>,
    agent: &AgentId,
    run: Uuid,
    serving: impl Fn(Uuid, Uuid) -> bool,
) -> Result<(), StoreError> {
    let Some(row) = tx.query_opt(ENDED, &[&run]).await? else {
        return Ok(());
    };
    let (requests, ended): (Value, SystemTime) = (row.try_get(0)?, row.get(1));
    for (key, request) in requests.as_object().into_iter().flatten() {
        let (Ok(id), Some(model), Some(call), Some(at)) = (
            key.parse::<Uuid>(),
            request["model"].as_str(),
            request["by"].as_str().and_then(by),
            request["at"].as_u64(),
        ) else {
            continue;
        };
        if request.get("sent").is_none() || serving(run, id) {
            continue;
        }
        let started = SystemTime::UNIX_EPOCH + Duration::from_millis(at);
        let course = Course {
            started,
            duration: request["ms"].as_u64().map_or_else(
                || ended.duration_since(started).unwrap_or_default(),
                Duration::from_millis,
            ),
            first_token: None,
            usage: request.get("usage").cloned(),
            failed: request["answered"] != true,
            texts: None,
        };
        let purpose = Purpose::Worker {
            agent,
            run,
            request: id,
            call,
        };
        let attempt = Attempt {
            response_model: request["named"].as_str(),
            status: request["status"]
                .as_u64()
                .and_then(|s| u16::try_from(s).ok())
                // HTTP carries up to 999, and the ledger refuses the whole run for one past 599.
                .filter(|s| (100..=599).contains(s)),
            ..Attempt::default()
        };
        // A row already there is the run's own report, which stays as it is.
        let _: Recorded = model::record_worker(tx, purpose, model, &course, None, attempt).await?;
        take_off(tx, run, id).await?;
    }
    Ok(())
}

/// What the relay saw of a request it sent: that it went out, how long it took, whether its whole answer passed, the
/// model the answer named, the usage it gave and the status of a refusal.
pub(crate) fn seen(
    took: Duration,
    answered: bool,
    named: Option<&str>,
    usage: Option<Value>,
    status: Option<u16>,
) -> Value {
    let mut seen = json!({"sent": true, "ms": u64::try_from(took.as_millis()).unwrap_or(u64::MAX)});
    if answered {
        seen["answered"] = json!(true);
    }
    if let Some(named) = named {
        seen["named"] = json!(named);
    }
    if let Some(usage) = usage {
        seen["usage"] = usage;
    }
    if let Some(status) = status {
        seen["status"] = json!(status);
    }
    seen
}
