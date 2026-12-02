//! The runner protocol (docs/api/runner.yaml): a work machine polls for a run, which renews the leases of the runs it
//! holds, and reports each run's end under its claim. It authenticates by its machine token, not the app token. And
//! the lost-machine rule, which the tick applies to a run whose lease ran out.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use super::App;
use crate::store::StoreError;
use crate::turn;
use crate::work::{self, Claim, Claimed, End, NewRun, RunId, StartedBy};

#[derive(Deserialize)]
struct Poll {
    /// The runner's free slots; with none it takes no run.
    room: u32,
    tools: Vec<String>,
    claims: Vec<Held>,
}

#[derive(Deserialize)]
struct Held {
    run: Uuid,
    claim: Uuid,
}

#[derive(Serialize)]
struct Answer {
    run: Option<Given>,
    /// The sent claims that no longer hold their run.
    stop: Vec<Uuid>,
    /// The lease in seconds, which paces the runner's polls.
    lease: f64,
}

#[derive(Serialize)]
struct Given {
    run: Uuid,
    claim: Uuid,
    task: Uuid,
    tool: Option<String>,
    brief: String,
    repo: Option<String>,
    base: Option<String>,
}

impl From<Claimed> for Given {
    fn from(claimed: Claimed) -> Self {
        Given {
            run: claimed.run.0,
            claim: claimed.claim.0,
            task: claimed.task.0,
            tool: claimed.tool,
            brief: claimed.brief,
            repo: claimed.repo,
            base: claimed.base,
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Cause {
    Exit,
    Timeout,
    Stopped,
}

impl Cause {
    fn as_str(self) -> &'static str {
        match self {
            Cause::Exit => "exit",
            Cause::Timeout => "timeout",
            Cause::Stopped => "stopped",
        }
    }
}

#[derive(Deserialize)]
struct Report {
    claim: Uuid,
    cause: Cause,
    exit_code: Option<i32>,
    memo: Option<String>,
    head: Option<String>,
}

enum Refusal {
    Unauthorized,
    /// The claim does not hold the run: it was cancelled, lost or ended.
    Stale,
    Store,
}

impl Refusal {
    fn store(error: StoreError) -> Self {
        turn::report(&error);
        Self::Store
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "the machine token is missing or wrong",
            ),
            Self::Stale => (
                StatusCode::CONFLICT,
                "stale_claim",
                "the claim does not hold the run",
            ),
            Self::Store => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                turn::STORE_FAILED,
            ),
        };
        let body = json!({"error": {"code": code, "message": message}});
        (status, Json(body)).into_response()
    }
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/api/lina/runner/poll", post(poll))
        .route("/api/lina/runner/runs/{run}/end", post(end))
}

fn bearer(headers: &HeaderMap) -> Result<&str, Refusal> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(Refusal::Unauthorized)
}

async fn poll(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(poll): Json<Poll>,
) -> Result<Json<Answer>, Refusal> {
    let token = bearer(&headers)?;
    let (stop, claimed) = app
        .store
        .shared(async |transaction| {
            let Some(machine) = work::machine_by_token(transaction, token).await? else {
                return Ok(None);
            };
            let mut stop = Vec::new();
            for held in &poll.claims {
                let renewed =
                    work::run_renew(transaction, RunId(held.run), Claim(held.claim), app.lease)
                        .await?;
                if !renewed {
                    stop.push(held.run);
                }
            }
            let claimed = if poll.room > 0 && !poll.tools.is_empty() {
                work::run_claim(transaction, machine, &poll.tools, app.lease).await?
            } else {
                None
            };
            Ok(Some((stop, claimed)))
        })
        .await
        .map_err(Refusal::store)?
        .ok_or(Refusal::Unauthorized)?;
    if claimed.is_some() {
        app.store.appended();
    }
    Ok(Json(Answer {
        run: claimed.map(Given::from),
        stop,
        lease: app.lease.as_secs_f64(),
    }))
}

async fn end(
    State(app): State<Arc<App>>,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
    Json(report): Json<Report>,
) -> Result<StatusCode, Refusal> {
    let token = bearer(&headers)?;
    let ended = app
        .store
        .shared(async |transaction| {
            if work::machine_by_token(transaction, token).await?.is_none() {
                return Ok(None);
            }
            let end = End {
                cause: report.cause.as_str(),
                exit_code: report.exit_code,
                memo: report.memo.as_deref(),
                head: report.head.as_deref(),
            };
            Ok(Some(
                work::run_end(transaction, RunId(run), Claim(report.claim), end).await?,
            ))
        })
        .await
        .map_err(Refusal::store)?
        .ok_or(Refusal::Unauthorized)?;
    if !ended {
        return Err(Refusal::Stale);
    }
    app.store.appended();
    Ok(StatusCode::NO_CONTENT)
}

/// The lost-machine rule: a running run whose lease ran out is rejected with cause lost, and its task's next attempt
/// is queued for any machine with the same brief, in one commit.
pub(super) async fn lost(app: &App) {
    let lost = app
        .store
        .shared(async |transaction| {
            let mut lost = false;
            for lapsed in work::runs_lapsed(transaction).await? {
                if work::run_lost(transaction, lapsed.run).await? {
                    let next = NewRun {
                        brief: &lapsed.brief,
                        started_by: StartedBy::Rule,
                        tool: lapsed.tool.as_deref(),
                    };
                    work::run_queue(transaction, lapsed.task, next).await?;
                    lost = true;
                }
            }
            Ok(lost)
        })
        .await;
    match lost {
        Ok(true) => app.store.appended(),
        Ok(false) => {}
        Err(error) => turn::report(&error),
    }
}
