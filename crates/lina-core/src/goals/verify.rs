//! Checking runs stay `checking` until verified so a crash leaves work for the next pass.

pub(crate) mod code;

use std::collections::HashMap;

use tokio_postgres::types::Json;

use crate::forge::Git;
use crate::goals::check::record::{self, Evidence};
use crate::goals::check::{self, Condition, Observation};
use crate::goals::drive::{or_report, shared_or};
use crate::goals::run_result::{Outcome, RunResult};
use crate::goals::{self, Check, End, RunId};
use crate::store::{Store, StoreError};

const RUN: &str = "SELECT t.kind, t.repo, t.done_when, r.cause, r.exit_code, r.result,
        t.proof @> '[{\"kind\":\"test\"}]'::jsonb AS needs_test,
        r.head, coalesce(r.head ~ $2, false) AS pushed,
        floor(extract(epoch FROM statement_timestamp() - r.state_at))::bigint AS waited,
        (SELECT coalesce(json_object_agg(a.name, a.bytes), '{}') FROM goals.artifacts a WHERE a.run_id = r.run_id) AS uploaded
    FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE r.run_id = $1 AND r.state = 'checking'";
const CHECKING: &str = "SELECT run_id FROM goals.runs WHERE state = 'checking' ORDER BY state_at";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Proven,
    Rejected(String),
    Unverified(String),
}

impl Found {
    pub fn as_check(&self) -> Check<'_> {
        match self {
            Found::Proven => Check::Proven,
            Found::Rejected(cause) => Check::Rejected(cause),
            Found::Unverified(cause) => Check::Unverified(cause),
        }
    }
}

fn blocked(cause: &str, needs: &str) -> Found {
    Found::Unverified(if needs.is_empty() {
        format!("{cause}: the run says it is blocked")
    } else {
        format!("{cause}: the run says it is blocked, needs {needs}")
    })
}

fn worker_failure(cause: &str) -> Option<Found> {
    matches!(
        cause,
        "authentication" | "permission denied" | "executable not found"
    )
    .then(|| Found::Unverified(cause.to_owned()))
}

fn reported(ended: &str, report: Option<RunResult>) -> Result<RunResult, Found> {
    let Some(rr) = report else {
        return Err(Found::Unverified(format!(
            "{ended}: RESULT.md is missing or does not parse"
        )));
    };
    if rr.result == Outcome::Blocked {
        return Err(blocked(ended, &rr.needs));
    }
    Ok(rr)
}

fn check(
    ended: &str,
    exit_code: Option<i32>,
    report: Option<RunResult>,
    done_when: &str,
    uploaded: &HashMap<String, i64>,
    evidence: &Evidence,
) -> Found {
    let rr = match reported(ended, report) {
        Ok(rr) => rr,
        Err(found) => return found,
    };
    if ended != "exit" && !ended.starts_with("exit ") {
        return Found::Unverified(format!("{ended}: the run did not exit cleanly"));
    }
    match exit_code {
        Some(0) => {}
        Some(c) => return Found::Unverified(format!("{ended}: the run exited with code {c}")),
        None => return Found::Unverified(format!("{ended}: the run has no exit code")),
    }
    if let Some(name) = rr
        .artifacts
        .iter()
        .find(|name| !uploaded.contains_key(*name))
    {
        return Found::Rejected(format!("{ended}: {name} was not uploaded"));
    }
    let condition = check::parse_condition(done_when).ok().flatten();
    if rr.artifacts.is_empty() && matches!(condition, None | Some(Condition::NonemptyFiles(_))) {
        return Found::Unverified(format!("{ended}: RESULT.md names no files"));
    }
    let Some(condition) = condition else {
        return Found::Unverified(format!(
            "{ended}: done_when needs review by the goal session"
        ));
    };
    let observation = match (evidence, &condition) {
        (Evidence::Ready(reading), _) => Observation::Node(reading),
        (_, Condition::NonemptyFiles(_)) => Observation::Uploads {
            named: &rr.artifacts,
            bytes: uploaded,
        },
        (_, Condition::Command { .. }) => {
            Observation::Unavailable("no command result from the node")
        }
        (_, Condition::File { .. }) => {
            Observation::Unavailable("no file observation from the node")
        }
        (_, Condition::Url { .. }) => Observation::Unavailable("no GET response from the node"),
        (_, Condition::ForgeChecks(_)) => Observation::Unavailable("no Forge checks for this run"),
    };
    match check::evaluate(&condition, &observation) {
        check::Outcome::Passed => Found::Proven,
        check::Outcome::Failed(why) => Found::Rejected(format!("{ended}: {why}")),
        check::Outcome::Unavailable(why) => Found::Unverified(format!("{ended}: {why}")),
    }
}

pub(super) fn with_branch_check(found: Found, spec: &str, evidence: &Evidence) -> Found {
    if let Found::Unverified(cause) = &found
        && let Evidence::Ready(reading) = evidence
        && let Ok(Some(condition)) = check::parse_condition(spec)
    {
        return match check::evaluate(&condition, &Observation::Node(reading)) {
            check::Outcome::Failed(why) => Found::Rejected(why),
            check::Outcome::Unavailable(why) => Found::Unverified(format!("{cause}. {why}")),
            check::Outcome::Passed => found,
        };
    }
    found
}

pub async fn one(store: &Store, run: RunId, forge: Option<&Git>) -> Result<(), StoreError> {
    store
        .shared(async |tx| {
            goals::lock(tx).await?;
            let Some(r) = tx.query_opt(RUN, &[&run.0, &code::FULL_HEAD]).await? else {
                return Ok(());
            };
            let spec: &str = r.get("done_when");
            let evidence = record::read(tx, run, spec).await?;
            if matches!(evidence, Evidence::Pending) {
                return Ok(());
            }
            let end = End {
                cause: r.get("cause"),
                exit_code: r.get("exit_code"),
                result: r.get("result"),
                head: r.get("head"),
            };
            let found = if r.get::<_, &str>("kind") == "code" {
                let pushed = r.get("pushed");
                if let Some(timeout) = code::expired(r.get("waited")) {
                    timeout
                } else if pushed
                    && let Some(repo) = forge.and_then(|git| git.repo_named(r.get("repo")))
                    && goals::area_repos(tx).await?.contains(&repo)
                {
                    // The Forge records the checks, pull request and decision in one transaction.
                    return Ok(());
                } else {
                    with_branch_check(code::check(end, pushed), spec, &evidence)
                }
            } else if let Some(failure) = worker_failure(end.cause) {
                failure
            } else {
                let Json(uploaded) = r.get("uploaded");
                check(
                    end.cause,
                    end.exit_code,
                    end.result.and_then(RunResult::parse),
                    spec,
                    &uploaded,
                    &evidence,
                )
            };
            let found = if matches!(found, Found::Proven)
                && r.get::<_, bool>("needs_test")
                && let Some(why) = goals::proof_missing(tx, run).await?.first()
            {
                Found::Unverified(format!("{}: {why}", end.cause))
            } else {
                found
            };
            goals::run_check(tx, run, found.as_check()).await?;
            Ok(())
        })
        .await
}

pub async fn drive(store: &Store, forge: Option<&Git>) {
    for run in shared_or(store, async |tx| {
        Ok(tx
            .query(CHECKING, &[])
            .await?
            .iter()
            .map(|r| RunId(r.get(0)))
            .collect::<Vec<_>>())
    })
    .await
    {
        or_report(one(store, run, forge).await);
    }
}
