//! The runner protocol (docs/api/runner.yaml): a work machine joins with its join code, polls for a run, which renews
//! the leases of the runs it holds, and reports each run's end under its claim. It authenticates by its machine token,
//! not the app token. And the lost-machine rule, which its own tick applies to a run whose lease ran out.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use uuid::Uuid;

use super::{App, Refusal};
use crate::turn;
use crate::work::{self, Claim, Claimed, End, FailingTool, NewRun, RunId, StartedBy};

#[derive(Deserialize)]
struct Join {
    code: String,
    /// The machine's slots.
    room: u32,
}

#[derive(Serialize)]
struct Joined {
    machine: Uuid,
    token: String,
}

#[derive(Deserialize)]
struct Poll {
    /// The runner's free slots; with none it takes no run.
    room: u32,
    /// The tools that passed their proof run.
    tools: Vec<String>,
    claims: Vec<Held>,
    /// The tools that failed it. They take no runs, and an older runner sends none.
    #[serde(default)]
    failing: Vec<Failing>,
}

#[derive(Deserialize)]
struct Failing {
    tool: String,
    why: String,
    recommend: String,
}

#[derive(Deserialize)]
struct Held {
    run: Uuid,
    claim: Uuid,
}

#[derive(Serialize)]
struct Answer {
    run: Option<Given>,
    /// The run of each sent claim that no longer holds it.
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

/// How often the lapsed leases are looked for.
const TICK: Duration = Duration::from_secs(10);

fn unauthorized() -> Refusal {
    Refusal::new(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "the machine token is missing or wrong",
    )
}

fn bad_code() -> Refusal {
    Refusal::new(
        StatusCode::UNAUTHORIZED,
        "bad_code",
        "the join code is unknown, used or past its time",
    )
}

/// The claim does not hold the run: it was cancelled, lost or ended.
fn stale_claim() -> Refusal {
    Refusal::new(
        StatusCode::CONFLICT,
        "stale_claim",
        "the claim does not hold the run",
    )
}

/// Under `/api/lina/runner`, outside the app's token check.
pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/join", post(join))
        .route("/poll", post(poll))
        .route("/runs/{run}/end", post(end))
}

fn bearer(headers: &HeaderMap) -> Result<&str, Refusal> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or_else(unauthorized)
}

/// A new machine token: 32 random bytes, hex-encoded.
fn mint() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the system random source");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Trades a join code for the machine's token, which only this answer carries.
async fn join(
    State(app): State<Arc<App>>,
    Json(join): Json<Join>,
) -> Result<Json<Joined>, Refusal> {
    let token = mint();
    let machine = app
        .services
        .store
        .shared(async |transaction| {
            work::machine_join(transaction, &join.code, &token, join.room).await
        })
        .await
        .map_err(Refusal::store)?
        .ok_or_else(bad_code)?;
    Ok(Json(Joined {
        machine: machine.0,
        token,
    }))
}

async fn poll(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Json(poll): Json<Poll>,
) -> Result<Json<Answer>, Refusal> {
    let token = bearer(&headers)?;
    let (stop, claimed) = app
        .services
        .store
        .shared(async |transaction| {
            let Some(machine) = work::machine_by_token(transaction, token).await? else {
                return Ok(None);
            };
            work::machine_seen(transaction, machine, &poll.tools).await?;
            let failing: Vec<_> = poll
                .failing
                .iter()
                .map(|failed| FailingTool {
                    tool: &failed.tool,
                    why: &failed.why,
                    recommend: &failed.recommend,
                })
                .collect();
            work::machine_tools(transaction, machine, &poll.tools, &failing).await?;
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
        .ok_or_else(unauthorized)?;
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
        .services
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
        .ok_or_else(unauthorized)?;
    if !ended {
        return Err(stale_claim());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Applies the lost-machine rule every TICK, the first one lease after the core started. The leases ran on while the
/// core was down, so a runner that only the core held up gets a whole lease to poll again before its runs are lost.
pub(super) async fn leases(app: Arc<App>) {
    let mut interval = tokio::time::interval_at(Instant::now() + app.lease, TICK);
    loop {
        interval.tick().await;
        lost(&app).await;
    }
}

/// The lost-machine rule: a running run whose lease ran out is rejected with cause lost, and its task's next attempt
/// is queued for any machine with the same brief, in one commit.
async fn lost(app: &App) {
    let lost = app
        .services
        .store
        .shared(async |transaction| {
            for lapsed in work::runs_lapsed(transaction).await? {
                if work::run_lost(transaction, lapsed.run).await? {
                    let next = NewRun {
                        brief: &lapsed.brief,
                        started_by: StartedBy::Rule,
                        tool: lapsed.tool.as_deref(),
                    };
                    work::run_queue(transaction, lapsed.task, next).await?;
                }
            }
            Ok(())
        })
        .await;
    if let Err(error) = lost {
        turn::report(&error);
    }
}
