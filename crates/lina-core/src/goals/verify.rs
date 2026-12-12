//! Run verification (lina#1146): non-code runs are checked by RESULT.md and uploaded artifacts.
//! Checking runs stay `checking` until verified so a crash leaves work for the next pass.

use crate::goals::drive::{or_report, shared_or};
use crate::goals::run_result::{Outcome, RunResult};
use crate::goals::{self, Check, RunId, TaskKind};
use crate::store::{Store, StoreError};

const RUN: &str = "SELECT t.kind, r.result, ARRAY(SELECT a.name FROM goals.artifacts a WHERE a.run_id = r.run_id ORDER BY a.name), r.cause, r.exit_code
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

/// Verifies an ended run from its cause, result text, and uploaded artifact names; returns None for
/// code tasks (forge-checked) unless blocked for approval, which only the goal session can ask the person.
pub fn check(
    kind: &TaskKind,
    ended: &str,
    exit_code: Option<i32>,
    text: Option<&str>,
    uploaded: &[String],
) -> Option<Found> {
    let run_result = text.and_then(RunResult::parse);
    if matches!(kind, TaskKind::Code { .. }) {
        return run_result
            .as_ref()
            .and_then(|rr| blocked(ended, rr))
            .map(Found::Unverified);
    }
    let rr = match settled(ended, exit_code, run_result) {
        Ok(rr) => rr,
        Err(cause) => return Some(Found::Unverified(cause)),
    };
    Some(
        match rr.artifacts.iter().find(|name| !uploaded.contains(name)) {
            Some(name) => Found::Rejected(format!("{ended}: {name} was not uploaded")),
            None => Found::Proven,
        },
    )
}

fn blocked(ended: &str, rr: &RunResult) -> Option<String> {
    (rr.result == Outcome::Blocked).then(|| {
        if rr.needs.is_empty() {
            format!("{ended}: the run says it is blocked")
        } else {
            format!("{ended}: the run says it is blocked, needs {}", rr.needs)
        }
    })
}

/// The result a run's end must show before its work is looked at, whatever the task: a RESULT.md that parses and does
/// not say blocked, a clean exit, and exit code 0. Otherwise the cause a person reads, for an unverified run.
pub fn settled(
    ended: &str,
    exit_code: Option<i32>,
    run_result: Option<RunResult>,
) -> Result<RunResult, String> {
    if let Some(cause) = run_result.as_ref().and_then(|rr| blocked(ended, rr)) {
        return Err(cause);
    }
    let Some(rr) = run_result else {
        return Err(format!("{ended}: RESULT.md is missing or does not parse"));
    };
    if ended != "exit" && !ended.starts_with("exit ") {
        return Err(format!("{ended}: the run did not exit cleanly"));
    }
    match exit_code {
        Some(0) => Ok(rr),
        Some(c) => Err(format!("{ended}: the run exited with code {c}")),
        None => Err(format!("{ended}: the run has no exit code")),
    }
}

pub async fn one(store: &Store, run: RunId) -> Result<(), StoreError> {
    store
        .shared(async |tx| {
            let Some(r) = tx.query_opt(RUN, &[&run.0]).await? else {
                return Ok(());
            };
            let kind = if r.get::<_, &str>(0) == "code" {
                TaskKind::Code {
                    repo: String::new(),
                    base: None,
                }
            } else {
                TaskKind::Other { doer: None }
            };
            let (text, uploaded, ended, exit_code): (
                Option<String>,
                Vec<String>,
                String,
                Option<i32>,
            ) = (r.get(1), r.get(2), r.get(3), r.get(4));
            if let Some(found) = check(&kind, &ended, exit_code, text.as_deref(), &uploaded) {
                goals::run_check(tx, run, found.as_check()).await?;
            }
            Ok(())
        })
        .await
}

pub async fn drive(store: &Store) {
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
        or_report(one(store, run).await);
    }
}
