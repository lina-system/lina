use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use uuid::Uuid;

use super::{App, AppState, Cause, KIND, Machine, Report, Res, recorded_cause, stale_claim};
use crate::goals::check::Submission;
use crate::goals::check::record::{self, Ended};
use crate::goals::{self, Claim, End, RunId, Wait, verify};
use crate::store;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/runs/{run}/end",
            post(end).layer(axum::extract::DefaultBodyLimit::max(
                goals::resume::REPORT_LIMIT,
            )),
        )
        .route("/runs/{run}/check", post(submit))
}

async fn end(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    Json(report): Json<Report>,
) -> Res {
    if report
        .resources
        .as_ref()
        .is_some_and(|sample| !sample.valid())
    {
        return Err(super::Refusal::bad_request(
            "invalid_resources",
            "Send a nonblank class key of at most 256 bytes, nonnegative memory and CPU time, and positive wall time.",
        ));
    }
    let (run, claim) = (RunId(run), Claim(report.claim));
    let ended = app
        .shared(async |tx| {
            let Some((engine, ready)) = goals::resume::end_guard(tx, run, machine.0, claim).await?
            else {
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
                    goals::resume::publish(tx, run, claim, until, report.checkpoint.as_ref())
                        .await?
                } else {
                    goals::run_waits(tx, run, claim, until, Wait::Limit).await?
                }
            } else {
                let kind = tx
                    .query_opt(KIND, &[&run.0])
                    .await?
                    .map(|r| r.get::<_, String>(0))
                    .unwrap_or_default();
                let stored = recorded_cause(&kind, &report);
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
        })
        .await?;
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
