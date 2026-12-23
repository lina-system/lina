//! Live delivery-time rechecks for mutable URL results promised to be current at handoff (lina#1688).
//!
//! Only tasks explicitly marked `at_delivery` with a `Condition::Url` check are rechecked before a
//! goal closes. Historical snapshots, file checks, command checks, Forge checks, and receipts of
//! earlier submissions (`goals.acts`) keep their original meaning. Rechecking is strictly read-only
//! and never re-runs a worker, repeats an outward act, or rewrites `goals.run_checks`.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use futures_util::future::join_all;
use reqwest::header::{CACHE_CONTROL, PRAGMA};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_postgres::types::Json;
use url::{Host, Url};
use uuid::Uuid;

use super::check::{self, Condition, Observation, Outcome, Reading};
use super::{GoalId, Kind, RunId, TaskId, emit, event, goal, lock};
use crate::permissions::policy::{private_host, private_ip};
use crate::store::{Store, StoreError, Transaction};

const GET_TIMEOUT: Duration = Duration::from_secs(10);
const READ_ALL_BUDGET: Duration = Duration::from_secs(20);
const MAX_CONCURRENT_READS: usize = 4;
const BODY_LIMIT: usize = 64 * 1024;

const TARGETS: &str = "SELECT t.task_id, t.n, t.title, t.done_when, t.needs,
        r.run_id,
        c.fingerprint AS check_fp,
        c.observation AS check_obs,
        floor(extract(epoch FROM c.observed_at))::bigint AS check_at
    FROM goals.tasks t
    LEFT JOIN LATERAL (
        SELECT run_id FROM goals.runs
        WHERE task_id = t.task_id AND state IN ('proven', 'accepted')
        ORDER BY state_at DESC, attempt DESC LIMIT 1
    ) r ON true
    LEFT JOIN goals.run_checks c ON c.run_id = r.run_id
    WHERE t.goal_id = $1
      AND t.state = 'done'
      AND t.needs -> 'at_delivery' = 'true'::jsonb
      AND NOT EXISTS (
          SELECT FROM goals.tasks newer
          WHERE newer.goal_id = t.goal_id
            AND newer.needs ->> 'replaces' = t.n::text
      )
    ORDER BY t.n";

const SAVE: &str = "UPDATE goals.tasks
    SET needs = jsonb_set(needs, '{delivery_check}', $2::jsonb, true)
    WHERE task_id = $1 AND state = 'done'";

/// Persisted status of the latest delivery-time read for a mutable URL task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Confirmed,
    Mismatch,
    Unconfirmed,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Mismatch => "mismatch",
            Self::Unconfirmed => "unconfirmed",
        }
    }
}

/// Persisted delivery-time check record stored in `goals.tasks.needs.delivery_check`.
///
/// `last_observation` and `last_observed_at` always reflect the latest real HTTP GET observation
/// (from `goals.run_checks` or an earlier delivery read); an unavailable read leaves them intact.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct DeliveryCheck {
    pub run_id: Uuid,
    pub fingerprint: String,
    pub status: DeliveryStatus,
    pub last_observation: Option<Reading>,
    pub last_observed_at: Option<i64>,
    pub attempted_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// One active `at_delivery` URL task that must be freshly confirmed before the goal closes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub task: TaskId,
    pub n: i32,
    pub title: String,
    pub run: Option<RunId>,
    pub done_when: String,
    pub fingerprint: String,
    pub url: String,
    pub last_observation: Option<Reading>,
    pub last_observed_at: Option<i64>,
}

/// Result of a single live read outside any transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadResult {
    pub reading: Reading,
    pub observed_at: i64,
}

/// Per-task outcome recorded during delivery recheck.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskOutcome {
    pub task: TaskId,
    pub n: i32,
    pub title: String,
    pub check: DeliveryCheck,
}

/// Witness created only inside [`record_and_evaluate`] after every active target matched a fresh read.
pub struct ConfirmedDelivery {
    goal: GoalId,
    checked: Vec<(TaskId, RunId, String)>,
}

impl ConfirmedDelivery {
    pub(super) async fn covers(
        &self,
        tx: &Transaction<'_>,
        goal: GoalId,
    ) -> Result<bool, StoreError> {
        if self.goal != goal {
            return Ok(false);
        }
        let current = targets(tx, goal).await?;
        if current.len() != self.checked.len() {
            return Ok(false);
        }
        Ok(current
            .iter()
            .zip(&self.checked)
            .all(|(t, (task, run, fp))| {
                t.task == *task && t.run == Some(*run) && t.fingerprint == *fp
            }))
    }
}

pub enum Evaluated {
    AllConfirmed(ConfirmedDelivery),
    Blocked {
        summary: String,
        tasks: Vec<TaskOutcome>,
    },
    Stale,
}

pub enum CloseOutcome {
    Closed,
    Blocked {
        summary: String,
        tasks: Vec<TaskOutcome>,
    },
    Stale,
    NotOpen,
    NotReady,
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .try_into()
        .unwrap_or(i64::MAX)
}

fn format_ts(secs: i64) -> String {
    DateTime::<Utc>::from_timestamp(secs, 0).map_or_else(
        || format!("{secs}"),
        |dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
    )
}

fn format_reading(reading: &Reading) -> String {
    match reading {
        Reading::Get {
            status,
            body_matches: true,
        } => format!("HTTP {status} (body matched)"),
        Reading::Get {
            status,
            body_matches: false,
        } => format!("HTTP {status} (body did not match)"),
        Reading::Unavailable { reason } => reason.clone(),
        _ => "non-HTTP observation".into(),
    }
}

/// One-line summary of a persisted delivery check shared by goal digests and `goal_set` refusals.
pub fn format_line(check: &DeliveryCheck) -> String {
    match check.status {
        DeliveryStatus::Confirmed => format!("confirmed at {}", format_ts(check.attempted_at)),
        DeliveryStatus::Mismatch | DeliveryStatus::Unconfirmed => {
            let reason = check
                .reason
                .as_deref()
                .unwrap_or("current result not confirmed");
            let prior = match (&check.last_observation, check.last_observed_at) {
                (Some(reading), Some(at)) => {
                    format!(
                        "last observed {} at {}",
                        format_reading(reading),
                        format_ts(at)
                    )
                }
                (Some(reading), None) => format!("last observed {}", format_reading(reading)),
                (None, _) => "no prior HTTP observation".into(),
            };
            format!("{} ({reason}); {prior}", check.status.as_str())
        }
    }
}

fn is_get(reading: &Reading) -> bool {
    matches!(reading, Reading::Get { .. })
}

fn prior_observation(
    stored: Option<&DeliveryCheck>,
    run: Option<RunId>,
    fingerprint: &str,
    check_fp: Option<&str>,
    check_obs: Option<Reading>,
    check_at: Option<i64>,
) -> (Option<Reading>, Option<i64>) {
    if let Some(run) = run
        && let Some(dc) = stored
        && dc.run_id == run.0
        && dc.fingerprint == fingerprint
        && let Some(obs) = dc.last_observation.as_ref().filter(|r| is_get(r))
    {
        return (Some(obs.clone()), dc.last_observed_at);
    }
    if check_fp == Some(fingerprint)
        && let Some(obs) = check_obs.filter(is_get)
    {
        return (Some(obs), check_at);
    }
    (None, None)
}

/// Lists active (done, non-replaced) tasks whose `at_delivery` flag applies to a `Condition::Url`.
pub async fn targets(tx: &Transaction<'_>, goal: GoalId) -> Result<Vec<Target>, StoreError> {
    let rows = tx.query(TARGETS, &[&goal.0]).await?;
    let mut out = Vec::new();
    for row in rows {
        let done_when: String = row.get("done_when");
        let Ok(Some(Condition::Url { url, .. })) = check::parse_condition(&done_when) else {
            continue;
        };
        let needs: Json<super::TaskNeeds> = row.get("needs");
        let run = row.get::<_, Option<Uuid>>("run_id").map(RunId);
        let fingerprint = check::fingerprint(&done_when);
        let check_fp: Option<&str> = row.get("check_fp");
        let check_obs = row
            .get::<_, Option<Json<Reading>>>("check_obs")
            .map(|Json(r)| r);
        let check_at: Option<i64> = row.get("check_at");
        let (last_observation, last_observed_at) = prior_observation(
            needs.0.delivery_check.as_ref(),
            run,
            &fingerprint,
            check_fp,
            check_obs,
            check_at,
        );
        out.push(Target {
            task: TaskId(row.get("task_id")),
            n: row.get("n"),
            title: row.get("title"),
            run,
            done_when,
            fingerprint,
            url,
            last_observation,
            last_observed_at,
        });
    }
    Ok(out)
}

pub(super) async fn has_targets(tx: &Transaction<'_>, goal: GoalId) -> Result<bool, StoreError> {
    Ok(!targets(tx, goal).await?.is_empty())
}

/// Summarizes an HTTP GET response for `target` without retaining the response body.
pub fn summarize_get(target: &Target, status: u16, body: &str) -> Reading {
    let Ok(Some(condition)) = check::parse_condition(&target.done_when) else {
        return Reading::Unavailable {
            reason: "the delivery check specification is invalid".into(),
        };
    };
    check::summarize(
        &condition,
        &Observation::Get {
            url: &target.url,
            status,
            body,
        },
    )
}

/// The name a test asks for a page on its own machine by. No DNS knows it (RFC 6761), and only a test build does.
const TEST_PAGE: &str = "page.lina.test";

/// The address to read, and for a name the addresses it may be read at.
async fn validate_public_url(raw: &str) -> Result<(Url, Vec<SocketAddr>), &'static str> {
    let url = Url::parse(raw).map_err(|_| "the check address is invalid")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("the check address must use http or https");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("the check address must not embed credentials");
    }
    let host = url.host().ok_or("the check address has no host")?;
    if private_host(&host) {
        return Err("the check address is private or local and cannot be read");
    }
    let addrs = match host {
        Host::Ipv4(_) | Host::Ipv6(_) => Vec::new(),
        Host::Domain(domain) => {
            let port = url
                .port_or_known_default()
                .ok_or("the check address has no port")?;
            if cfg!(any(test, feature = "test-tools")) && domain == TEST_PAGE {
                vec![SocketAddr::from(([127, 0, 0, 1], port))]
            } else {
                let resolved = tokio::net::lookup_host((domain, port))
                    .await
                    .map_err(|_| "the check host could not be resolved")?;
                public_addresses(resolved.collect())?
            }
        }
    };
    Ok((url, addrs))
}

/// The addresses a name resolved to, unless one of them is private: any of them could be the one connected to.
fn public_addresses(resolved: Vec<SocketAddr>) -> Result<Vec<SocketAddr>, &'static str> {
    if resolved.is_empty() {
        return Err("the check host resolved to no addresses");
    }
    if resolved.iter().any(|addr| private_ip(addr.ip())) {
        return Err("the check address resolved to a private or local host and cannot be read");
    }
    Ok(resolved)
}

async fn fetch_get(client: &reqwest::Client, url: Url) -> Result<(u16, String), &'static str> {
    let mut response = client
        .get(url)
        .header(CACHE_CONTROL, "no-cache")
        .header(PRAGMA, "no-cache")
        .send()
        .await
        .map_err(|error| {
            if error.is_timeout() {
                "the GET request timed out"
            } else {
                "the GET address could not be reached"
            }
        })?;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "the response body could not be read")?
    {
        if chunk.len() > BODY_LIMIT - body.len() {
            return Err("the response body exceeded 64 KiB");
        }
        body.extend_from_slice(&chunk);
    }
    Ok((
        response.status().as_u16(),
        String::from_utf8_lossy(&body).into_owned(),
    ))
}

/// Performs a live, read-only HTTP GET of a public address (no proxy, no redirects, no cached response, 64 KiB cap).
/// The name lookup and the request share one 10s limit.
pub async fn get_public(raw: &str) -> Result<(u16, String), &'static str> {
    let read = async {
        let (url, addrs) = validate_public_url(raw).await?;
        get_at(url, &addrs).await
    };
    timeout(GET_TIMEOUT, read)
        .await
        .map_err(|_| "the GET request timed out")?
}

/// Connects to `addrs` when there are any, so a second DNS answer cannot move the request.
async fn get_at(url: Url, addrs: &[SocketAddr]) -> Result<(u16, String), &'static str> {
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(Policy::none());
    if let (Some(host), false) = (url.host_str(), addrs.is_empty()) {
        builder = builder.resolve_to_addrs(host, addrs);
    }
    let client = builder
        .build()
        .map_err(|_| "the HTTP client could not start")?;
    fetch_get(&client, url).await
}

/// Reads `target.url` with [`get_public`]. Never sends credentials or leaks raw bodies.
pub async fn read_http(target: &Target) -> ReadResult {
    let observed_at = unix_now();
    if target.run.is_none() {
        return ReadResult {
            reading: Reading::Unavailable {
                reason: "the task has no proven or accepted run".into(),
            },
            observed_at,
        };
    }
    let reading = match get_public(&target.url).await {
        Ok((status, body)) => summarize_get(target, status, &body),
        Err(reason) => Reading::Unavailable {
            reason: reason.into(),
        },
    };
    ReadResult {
        reading,
        observed_at: unix_now(),
    }
}

/// Reads every active delivery target outside any database transaction with bounded concurrency
/// and an overall time budget so slow or failing targets never exhaust the enclosing tool deadline.
pub async fn read_all(
    targets: &[Target],
    read: impl AsyncFn(&Target) -> ReadResult,
) -> Vec<(Target, ReadResult)> {
    read_all_bounded(targets, read, READ_ALL_BUDGET).await
}

async fn read_all_bounded(
    targets: &[Target],
    read: impl AsyncFn(&Target) -> ReadResult,
    budget: Duration,
) -> Vec<(Target, ReadResult)> {
    let deadline = Instant::now() + budget;
    let semaphore = Semaphore::new(MAX_CONCURRENT_READS);
    let read_ref = &read;
    let futures = targets.iter().map(|target| {
        let sem = &semaphore;
        async move {
            let res = if target.run.is_none() {
                ReadResult {
                    reading: Reading::Unavailable {
                        reason: "the task has no proven or accepted run".into(),
                    },
                    observed_at: unix_now(),
                }
            } else {
                let attempt = async {
                    let _permit = sem.acquire().await.ok()?;
                    Some(read_ref(target).await)
                };
                match timeout_at(deadline, attempt).await {
                    Ok(Some(res)) => res,
                    _ => ReadResult {
                        reading: Reading::Unavailable {
                            reason: "the delivery check timed out before completing".into(),
                        },
                        observed_at: unix_now(),
                    },
                }
            };
            (target.clone(), res)
        }
    });
    join_all(futures).await
}

fn evaluate_reading(target: &Target, obs: &ReadResult) -> (DeliveryStatus, Option<String>) {
    let Ok(Some(condition)) = check::parse_condition(&target.done_when) else {
        return (
            DeliveryStatus::Unconfirmed,
            Some("the delivery check specification is invalid".into()),
        );
    };
    match check::evaluate(&condition, &Observation::Node(&obs.reading)) {
        Outcome::Passed => (DeliveryStatus::Confirmed, None),
        Outcome::Failed(why) => (DeliveryStatus::Mismatch, Some(why)),
        Outcome::Unavailable(why) => (DeliveryStatus::Unconfirmed, Some(why)),
    }
}

fn next_record(target: &Target, run: RunId, obs: &ReadResult) -> (DeliveryCheck, bool) {
    let (status, reason) = evaluate_reading(target, obs);
    let (last_observation, last_observed_at) = if is_get(&obs.reading) {
        (Some(obs.reading.clone()), Some(obs.observed_at))
    } else {
        // Preserve the last real HTTP observation and its timestamp when the read is unavailable.
        (target.last_observation.clone(), target.last_observed_at)
    };
    let next = DeliveryCheck {
        run_id: run.0,
        fingerprint: target.fingerprint.clone(),
        status,
        last_observation,
        last_observed_at,
        attempted_at: obs.observed_at,
        reason,
    };
    (next, status == DeliveryStatus::Confirmed)
}

fn same_target_set(current: &[Target], observed: &[(Target, ReadResult)]) -> bool {
    current.len() == observed.len()
        && current
            .iter()
            .zip(observed)
            .all(|(a, (b, _))| a.task == b.task && a.run == b.run && a.fingerprint == b.fingerprint)
}

/// Persists live delivery-check results under `events::LOCK`, guarding against concurrent plan
/// changes. Leaves `goals.run_checks`, `goals.runs`, `goals.acts`, and unrelated tasks untouched.
pub async fn record_and_evaluate(
    tx: &Transaction<'_>,
    goal: GoalId,
    observed: &[(Target, ReadResult)],
) -> Result<Evaluated, StoreError> {
    lock(tx).await?;
    let current = targets(tx, goal).await?;
    if !same_target_set(&current, observed) {
        return Ok(Evaluated::Stale);
    }
    let mut checked = Vec::with_capacity(current.len());
    let mut blocked = Vec::new();
    let mut summary_lines = Vec::new();
    for (target, obs) in current.iter().zip(observed.iter().map(|(_, r)| r)) {
        let Some(run) = target.run else {
            let check = DeliveryCheck {
                run_id: Uuid::nil(),
                fingerprint: target.fingerprint.clone(),
                status: DeliveryStatus::Unconfirmed,
                last_observation: target.last_observation.clone(),
                last_observed_at: target.last_observed_at,
                attempted_at: obs.observed_at,
                reason: Some("the task has no proven or accepted run".into()),
            };
            summary_lines.push(format!(
                "task {} ({}): {}",
                target.n,
                target.title,
                format_line(&check)
            ));
            blocked.push(TaskOutcome {
                task: target.task,
                n: target.n,
                title: target.title.clone(),
                check,
            });
            continue;
        };
        let (record, confirmed) = next_record(target, run, obs);
        let prev_row: Option<Json<super::TaskNeeds>> = tx
            .query_opt(
                "SELECT needs FROM goals.tasks WHERE task_id = $1",
                &[&target.task.0],
            )
            .await?
            .map(|r| r.get(0));
        let changed = prev_row
            .and_then(|Json(n)| n.delivery_check)
            .is_none_or(|prev| {
                prev.run_id != record.run_id
                    || prev.fingerprint != record.fingerprint
                    || prev.status != record.status
                    || prev.last_observation != record.last_observation
                    || prev.reason != record.reason
            });
        tx.execute(SAVE, &[&target.task.0, &Json(&record)]).await?;
        if changed {
            // Wake/touch only on a substantive change so repeated identical failures never mask stuck goals.
            emit(tx, Kind::Task, target.task.0, Some(goal.0)).await?;
        } else {
            event(tx, Kind::Task, target.task.0).await?;
        }
        if confirmed {
            checked.push((target.task, run, target.fingerprint.clone()));
        } else {
            summary_lines.push(format!(
                "task {} ({}): {}",
                target.n,
                target.title,
                format_line(&record)
            ));
            blocked.push(TaskOutcome {
                task: target.task,
                n: target.n,
                title: target.title.clone(),
                check: record,
            });
        }
    }
    if blocked.is_empty() {
        return Ok(Evaluated::AllConfirmed(ConfirmedDelivery { goal, checked }));
    }
    let summary = format!(
        "The goal stays open because a mutable published result is not confirmed current: {}. Recheck after restoring the expected result; do not republish.",
        summary_lines.join("; ")
    );
    Ok(Evaluated::Blocked {
        summary,
        tasks: blocked,
    })
}

/// Runs delivery rechecks for `goal` outside any transaction and persists their outcomes without
/// closing the goal or repeating any outward act.
pub async fn recheck_with(
    store: &Store,
    goal: GoalId,
    read: impl AsyncFn(&Target) -> ReadResult,
) -> Result<Evaluated, StoreError> {
    let loaded = store.shared(async |tx| targets(tx, goal).await).await?;
    if loaded.is_empty() {
        return Ok(Evaluated::AllConfirmed(ConfirmedDelivery {
            goal,
            checked: Vec::new(),
        }));
    }
    let observed = read_all(&loaded, read).await;
    store
        .shared(async |tx| record_and_evaluate(tx, goal, &observed).await)
        .await
}

/// Rechecks every active `at_delivery` URL task outside any transaction, then atomically records
/// the results and closes `goal` only if every live read confirmed its expected outcome.
pub async fn close_with(
    store: &Store,
    goal: GoalId,
    line: Option<&str>,
    worked: &[String],
    failed: &[String],
    read: impl AsyncFn(&Target) -> ReadResult,
) -> Result<CloseOutcome, StoreError> {
    let (is_open, loaded) = store
        .shared(async |tx| {
            let open = tx
                .query_opt(
                    "SELECT FROM goals.goals WHERE goal_id = $1 AND state = 'open'",
                    &[&goal.0],
                )
                .await?
                .is_some();
            let loaded = if open {
                targets(tx, goal).await?
            } else {
                Vec::new()
            };
            Ok((open, loaded))
        })
        .await?;
    if !is_open {
        return Ok(CloseOutcome::NotOpen);
    }
    let observed = read_all(&loaded, read).await;
    store
        .shared(async |tx| {
            lock(tx).await?;
            let open = tx
                .query_opt(
                    "SELECT FROM goals.goals WHERE goal_id = $1 AND state = 'open'",
                    &[&goal.0],
                )
                .await?
                .is_some();
            if !open {
                return Ok(CloseOutcome::NotOpen);
            }
            match record_and_evaluate(tx, goal, &observed).await? {
                Evaluated::Stale => Ok(CloseOutcome::Stale),
                Evaluated::Blocked { summary, tasks } => {
                    Ok(CloseOutcome::Blocked { summary, tasks })
                }
                Evaluated::AllConfirmed(confirmed) => {
                    if goal::goal_done_rechecked(tx, goal, line, worked, failed, &confirmed).await?
                    {
                        Ok(CloseOutcome::Closed)
                    } else {
                        Ok(CloseOutcome::NotReady)
                    }
                }
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(url: &str, body: &str, last: Option<(Reading, i64)>) -> Target {
        let done_when = serde_json::json!({
            "url": {"url": url, "status": 200, "body": body}
        })
        .to_string();
        let (last_observation, last_observed_at) = match last {
            Some((r, at)) => (Some(r), Some(at)),
            None => (None, None),
        };
        Target {
            task: TaskId(Uuid::new_v4()),
            n: 2,
            title: "Published total".into(),
            run: Some(RunId(Uuid::new_v4())),
            fingerprint: check::fingerprint(&done_when),
            done_when,
            url: url.into(),
            last_observation,
            last_observed_at,
        }
    }

    #[test]
    fn unavailable_read_preserves_prior_observation_and_time() {
        let run = RunId(Uuid::new_v4());
        let prior = Reading::Get {
            status: 200,
            body_matches: true,
        };
        let t = target(
            "https://example.org/total",
            "total=42",
            Some((prior.clone(), 1_700_000_000)),
        );
        let unavail = ReadResult {
            reading: Reading::Unavailable {
                reason: "the GET address could not be reached".into(),
            },
            observed_at: 1_700_000_120,
        };
        let (dc, confirmed) = next_record(&t, run, &unavail);
        assert!(!confirmed);
        assert_eq!(dc.status, DeliveryStatus::Unconfirmed);
        assert_eq!(dc.last_observation, Some(prior));
        assert_eq!(dc.last_observed_at, Some(1_700_000_000));
        assert_eq!(dc.attempted_at, 1_700_000_120);
        let line = format_line(&dc);
        assert!(line.contains("unconfirmed"), "{line}");
        assert!(line.contains("2023-11-14T22:13:20Z"), "{line}");
        assert!(line.contains("HTTP 200 (body matched)"), "{line}");
    }

    #[test]
    fn mismatch_replaces_last_observation_and_subsequent_unavailable_keeps_it() {
        let run = RunId(Uuid::new_v4());
        let t = target(
            "https://example.org/total",
            "total=42",
            Some((
                Reading::Get {
                    status: 200,
                    body_matches: true,
                },
                1_700_000_000,
            )),
        );
        let mismatch = ReadResult {
            reading: summarize_get(&t, 200, "total=99"),
            observed_at: 1_700_000_050,
        };
        let (dc_mismatch, confirmed) = next_record(&t, run, &mismatch);
        assert!(!confirmed);
        assert_eq!(dc_mismatch.status, DeliveryStatus::Mismatch);
        assert_eq!(
            dc_mismatch.last_observation,
            Some(Reading::Get {
                status: 200,
                body_matches: false,
            })
        );
        assert_eq!(dc_mismatch.last_observed_at, Some(1_700_000_050));

        let mut t2 = t.clone();
        t2.last_observation = dc_mismatch.last_observation.clone();
        t2.last_observed_at = dc_mismatch.last_observed_at;
        let unavail = ReadResult {
            reading: Reading::Unavailable {
                reason: "the GET request timed out".into(),
            },
            observed_at: 1_700_000_100,
        };
        let (dc_unavail, confirmed) = next_record(&t2, run, &unavail);
        assert!(!confirmed);
        assert_eq!(dc_unavail.status, DeliveryStatus::Unconfirmed);
        assert_eq!(dc_unavail.last_observation, dc_mismatch.last_observation);
        assert_eq!(dc_unavail.last_observed_at, Some(1_700_000_050));
    }

    #[tokio::test]
    async fn read_http_rejects_private_credentialed_and_non_http_urls() {
        for bad in [
            "http://127.0.0.1:8080/total",
            "http://169.254.169.254/latest/meta-data/",
            "http://localhost/total",
            "https://user:secret@example.org/total",
            "ftp://example.org/total",
        ] {
            let t = target(bad, "total=42", None);
            let res = read_http(&t).await;
            let Reading::Unavailable { reason } = res.reading else {
                panic!("expected unavailable for {bad}, got {:?}", res.reading);
            };
            assert!(!reason.contains("secret"), "{reason}");
            assert!(!reason.contains("127.0.0.1"), "{reason}");
            assert!(!reason.contains("169.254.169.254"), "{reason}");
        }
    }

    #[test]
    fn a_name_with_one_private_address_among_several_is_refused() {
        let at = |addrs: &[&str]| {
            public_addresses(addrs.iter().map(|addr| addr.parse().unwrap()).collect())
        };
        let public = ["8.8.8.8:80", "[2001:4860:4860::8888]:80"];
        assert_eq!(at(&public).unwrap().len(), 2);
        for private in ["10.0.0.1:80", "[::1]:80", "[64:ff9b::7f00:1]:80"] {
            let refused = at(&[public[0], private, public[1]]).unwrap_err();
            assert!(refused.contains("private or local"), "{private}: {refused}");
        }
        assert!(at(&[]).is_err());
    }

    #[tokio::test]
    async fn a_checked_name_is_read_at_its_checked_address_without_a_second_lookup() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route("/", axum::routing::get(async || "checked"));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        // No DNS answers for `.invalid`, so only the given address can lead to the page.
        let url = Url::parse(&format!("http://moved.invalid:{}/", addr.port())).unwrap();
        let read = get_at(url.clone(), &[addr]).await;
        let looked_up = get_at(url, &[]).await;
        server.abort();
        assert_eq!(read, Ok((200, "checked".to_owned())));
        assert!(looked_up.is_err());
    }

    #[tokio::test]
    async fn read_all_bounds_total_time_and_marks_unfinished_targets_unavailable() {
        let targets: Vec<_> = (0..6)
            .map(|i| target(&format!("https://example.org/total-{i}"), "total=42", None))
            .collect();
        let start = Instant::now();
        let results = read_all_bounded(
            &targets,
            async |t| {
                if t.url.ends_with("-0") {
                    ReadResult {
                        reading: Reading::Get {
                            status: 200,
                            body_matches: true,
                        },
                        observed_at: 1_700_000_001,
                    }
                } else {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    ReadResult {
                        reading: Reading::Get {
                            status: 200,
                            body_matches: true,
                        },
                        observed_at: 1_700_000_002,
                    }
                }
            },
            Duration::from_millis(80),
        )
        .await;
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(results.len(), targets.len());
        assert_eq!(
            results[0].1.reading,
            Reading::Get {
                status: 200,
                body_matches: true,
            }
        );
        for (idx, (t, res)) in results.iter().enumerate().skip(1) {
            assert_eq!(t.url, targets[idx].url);
            assert!(
                matches!(res.reading, Reading::Unavailable { .. }),
                "target {idx} should time out as unavailable, got {:?}",
                res.reading
            );
        }
    }
}
