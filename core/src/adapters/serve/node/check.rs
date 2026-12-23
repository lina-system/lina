use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use uuid::Uuid;

use super::Refusal;
use super::{App, AppState, Cause, KIND, Machine, Report, Res, recorded_cause, stale_claim};
use crate::goals::check::Submission;
use crate::goals::check::record::{self, Ended};
use crate::goals::delivery::{self, Identity, Late, Receipt};
use crate::goals::run_result::{Outcome, RunResult};
use crate::goals::{self, Claim, End, RunId, Wait, verify};
use crate::nodes::MachineId;
use crate::store::{self, StoreError, Transaction};
use axum::body::Bytes;
use axum::http::HeaderMap;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/runs/{run}/end",
            post(end).layer(axum::extract::DefaultBodyLimit::max(
                goals::resume::REPORT_LIMIT,
            )),
        )
        .route(
            "/runs/{run}/end-report",
            post(register).layer(axum::extract::DefaultBodyLimit::max(
                goals::resume::REPORT_LIMIT,
            )),
        )
        .route("/runs/{run}/check", post(submit))
}

async fn record_end(
    tx: &Transaction<'_>,
    run: RunId,
    machine: MachineId,
    report: Report,
) -> Result<Ended, StoreError> {
    let claim = Claim(report.claim);
    let Some((engine, ready)) = goals::resume::end_guard(tx, run, machine.0, claim).await? else {
        return Ok(Ended::Stale);
    };
    if engine
        && let Some(error) = report
            .resume_error
            .or((!ready).then_some(goals::resume::Failure::Confirmation))
    {
        let stopped = if matches!(
            error,
            goals::resume::Failure::Snapshot | goals::resume::Failure::Confirmation
        ) {
            goals::run_unstarted(tx, run, claim, error.cause()).await?
        } else {
            goals::resume::invalidate(tx, run, claim, error.cause()).await?
        };
        return Ok(if stopped {
            Ended::Skipped
        } else {
            Ended::Stale
        });
    }
    goals::run_read(tx, run, claim, &report.read).await?;
    let skipped = if let Some(leak) = &report.leak {
        let cause = format!(
            "secrets: the value of \"{}\" was in {}",
            leak.item, leak.file
        );
        goals::run_unstarted(tx, run, claim, &cause).await?
    } else if report.cause == Cause::RoundLimit {
        goals::run_round_limit(tx, run, claim).await?
    } else if report.cause == Cause::NotHanded {
        goals::run_not_handed(tx, run, claim).await?
    } else if let Some(until) = report.limit_until.filter(|_| report.cause == Cause::Exit) {
        let until = UNIX_EPOCH + Duration::from_secs(u64::try_from(until).unwrap_or(0));
        if engine {
            goals::resume::publish(tx, run, claim, until, report.checkpoint.as_ref()).await?
        } else {
            goals::run_waits(tx, run, claim, until, Wait::Limit).await?
        }
    } else {
        let kind = tx
            .query_opt(KIND, &[&run.0])
            .await?
            .map(|r| r.get::<_, String>(0))
            .unwrap_or_default();
        let stored = recorded_cause(&kind, engine, &report);
        let end = End {
            cause: &stored,
            exit_code: report.exit_code,
            result: report.result.as_deref(),
            head: report.head.as_deref(),
        };
        return record::end(
            tx,
            run,
            machine,
            claim,
            end,
            report.checks,
            report.resources.as_ref(),
        )
        .await;
    };
    Ok(if skipped {
        Ended::Skipped
    } else {
        Ended::Stale
    })
}

/// A run that failed, or a code run that pushed nothing, may have done so only because the core was away. A node that
/// does not repeat its last push reports the second.
fn late(report: &Report) -> Late {
    if report.limit_until.is_some() || report.leak.is_some() {
        return Late::Counts;
    }
    if report.cause != Cause::Exit || report.exit_code != Some(0) {
        return Late::Refused;
    }
    let blocked = report
        .result
        .as_deref()
        .and_then(RunResult::parse)
        .is_some_and(|r| r.result == Outcome::Blocked);
    if report.head.is_some() || blocked {
        Late::Counts
    } else {
        Late::UnlessCode
    }
}

fn unavailable() -> Refusal {
    Refusal::unavailable(
        "end_store_unavailable",
        "The end report could not be stored.",
    )
}

async fn register(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Res {
    let id = Identity {
        run: RunId(run),
        machine,
        claim: super::header_claim(&headers)?,
        digest: goals::resume::hash(&body),
    };
    let payload = delivery::Key::open(&app.services.home)
        .and_then(|k| k.seal(&id.binding(), &body))
        .map_err(|_| unavailable())?;
    deliver(&app, id, &body, Some(&payload), true).await
}

async fn end(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
    body: Bytes,
) -> Res {
    let claim = if headers.contains_key("x-lina-claim") {
        super::header_claim(&headers)?
    } else {
        #[derive(serde::Deserialize)]
        struct Envelope {
            claim: Uuid,
        }
        let value: Envelope = serde_json::from_slice(&body)
            .map_err(|_| Refusal::unprocessable("invalid_end", "Invalid end report."))?;
        Claim(value.claim)
    };
    let id = Identity {
        run: RunId(run),
        machine,
        claim,
        digest: goals::resume::hash(&body),
    };
    deliver(&app, id, &body, None, false).await
}

async fn deliver(
    app: &Arc<App>,
    id: Identity,
    body: &[u8],
    payload: Option<&[u8]>,
    registered: bool,
) -> Res {
    let run = id.run;
    let report = serde_json::from_slice::<Report>(body).ok();
    if report.as_ref().is_some_and(|r| r.claim != id.claim.0) {
        return Err(stale_claim());
    }
    if report
        .as_ref()
        .and_then(|r| r.resources.as_ref())
        .is_some_and(|sample| !sample.valid())
    {
        return Err(Refusal::bad_request(
            "invalid_resources",
            "Send a nonblank class key of at most 256 bytes, nonnegative memory and CPU time, and positive wall time.",
        ));
    }
    let late = report.as_ref().map_or(Late::Refused, late);
    let result = app
        .shared(async |tx| {
            let receipt = id.receive(tx, payload, registered, late).await?;
            match receipt {
                Receipt::Stale | Receipt::Registered | Receipt::Unknown | Receipt::Conflict => {
                    return Ok((receipt, Ended::Skipped));
                }
                Receipt::Recorded => {
                    let check = record::pending(tx, run, id.machine, id.claim).await?;
                    return Ok((receipt, check.map_or(Ended::Skipped, Ended::Check)));
                }
                Receipt::Legacy => {
                    let Some(report) = report else {
                        return Ok((receipt, Ended::Stale));
                    };
                    return Ok((receipt, record_end(tx, run, id.machine, report).await?));
                }
                Receipt::Pending => {}
            }
            if !goals::run_renew(tx, run, id.claim, app.lease).await? {
                return Ok((Receipt::Stale, Ended::Stale));
            }
            let Some(report) = report else {
                if !goals::run_unstarted(tx, run, id.claim, delivery::UNKNOWN).await? {
                    return Ok((Receipt::Stale, Ended::Stale));
                }
                id.finish(tx, true).await?;
                return Ok((Receipt::Unknown, Ended::Skipped));
            };
            let ended = record_end(tx, run, id.machine, report).await?;
            if matches!(ended, Ended::Stale) {
                return Ok((Receipt::Stale, ended));
            }
            id.finish(tx, false).await?;
            Ok((Receipt::Recorded, ended))
        })
        .await?;
    let (receipt, ended) = result;
    let outcome = match receipt {
        Receipt::Conflict => {
            return Err(Refusal::conflict(
                "end_changed",
                "The registered report differs.",
            ));
        }
        Receipt::Stale => return Err(stale_claim()),
        Receipt::Legacy
            if matches!(ended, Ended::Stale) && serde_json::from_slice::<Report>(body).is_err() =>
        {
            return Err(Refusal::unprocessable("invalid_end", "Invalid end report."));
        }
        Receipt::Legacy => return respond(app.clone(), run, ended),
        Receipt::Registered => "pending",
        Receipt::Unknown => "unknown",
        Receipt::Recorded => "recorded",
        Receipt::Pending => unreachable!(),
    };
    let mut response = if outcome == "pending" {
        StatusCode::ACCEPTED.into_response()
    } else {
        respond(app.clone(), run, ended)?
    };
    response
        .headers_mut()
        .insert(delivery::DIGEST, id.digest.parse().expect("hex digest"));
    response
        .headers_mut()
        .insert(delivery::OUTCOME, outcome.parse().expect("static outcome"));
    Ok(response)
}

pub(in crate::adapters::serve) async fn recover(
    app: &Arc<App>,
    after: &mut (std::time::SystemTime, Uuid, Uuid),
) {
    let sql = "SELECT run_id,node_id,claim,digest,payload,registered_at FROM goals.end_reports
        WHERE state='pending' AND registered_at < now()-interval '30 seconds'
        ORDER BY (registered_at,run_id,claim) <= ($1,$2,$3), registered_at,run_id,claim LIMIT 1";
    let row = app
        .shared(async |tx| {
            tx.query_opt(sql, &[&after.0, &after.1, &after.2])
                .await
                .map_err(Into::into)
        })
        .await;
    if let Ok(Some(row)) = row {
        *after = (row.get(5), row.get(0), row.get(2));
        let id = Identity {
            run: RunId(row.get(0)),
            machine: MachineId(row.get(1)),
            claim: Claim(row.get(2)),
            digest: row.get(3),
        };
        let Ok(body) =
            delivery::Key::open(&app.services.home).and_then(|k| k.read(&id.binding(), row.get(4)))
        else {
            return;
        };
        let _ = deliver(app, id, &body, None, true).await;
    }
}

fn respond(app: Arc<App>, run: RunId, ended: Ended) -> Res {
    match ended {
        Ended::Stale => return Err(stale_claim()),
        Ended::Check(request) => return Ok(Json(request).into_response()),
        Ended::Complete => {
            tokio::spawn(async move {
                if let Err(error) = verify::one(
                    &app.services.store,
                    &app.services.home,
                    run,
                    app.services.forge.as_deref(),
                )
                .await
                {
                    store::report(&error);
                }
            });
        }
        Ended::Skipped => {}
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn submit(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    Json(result): Json<Submission>,
) -> Res<StatusCode> {
    let run = RunId(run);
    if !app
        .shared(async |tx| record::submit(tx, run, machine, &result).await)
        .await?
    {
        return Err(stale_claim());
    }
    let s = &app.services;
    verify::one(&s.store, &s.home, run, s.forge.as_deref())
        .await
        .map_err(super::Refusal::store)?;
    Ok(StatusCode::NO_CONTENT)
}
