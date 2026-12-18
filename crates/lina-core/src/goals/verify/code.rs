use super::Found;
use crate::goals::run_result::{Outcome, RunResult};
use crate::goals::{CodeRun, End};

pub(in crate::goals) const FULL_HEAD: &str = "^([0-9a-f]{40}|[0-9a-f]{64})$";
pub(crate) const INCOMPLETE_CHECKOUT: &str =
    "could not verify a clean task folder at the pushed commit";
const CHECK_TIMEOUT_SECS: i64 = 5 * 60;

/// Parallel fast checks suspend the same clock, so subtract their wall time once.
/// A job queued after the deadline cannot revive an expired run.
pub(in crate::goals) async fn verification_timeout(
    tx: &crate::store::Transaction<'_>,
    run: crate::goals::RunId,
    waited: i64,
) -> Result<Option<Found>, crate::store::StoreError> {
    if waited < CHECK_TIMEOUT_SECS {
        return Ok(None);
    }
    let row = tx
        .query_one(
            "SELECT coalesce(floor(extract(epoch FROM
            max(coalesce(finished_at,statement_timestamp())) - min(queued_at))),0)::bigint
         FROM goals.forge_jobs WHERE run_id=$1 AND NOT candidate",
            &[&run.0],
        )
        .await?;
    Ok(expired(waited.saturating_sub(row.get(0))))
}

pub(in crate::goals) fn expired(waited: i64) -> Option<Found> {
    (waited >= CHECK_TIMEOUT_SECS)
        .then(|| Found::Rejected(format!("verification timed out after {waited} seconds")))
}

fn exit_failure(cause: &str, exit_code: Option<i32>) -> Option<Found> {
    if let Some(failure) = super::worker_failure(cause) {
        return Some(failure);
    }
    match (cause, exit_code) {
        (INCOMPLETE_CHECKOUT, _) => Some(Found::Rejected(cause.to_owned())),
        ("exit", Some(0)) => None,
        ("exit", Some(code)) => Some(Found::Rejected(format!(
            "exit: the run exited with code {code}"
        ))),
        ("exit", None) => Some(Found::Rejected("exit: the run has no exit code".into())),
        _ => Some(Found::Rejected(format!(
            "{cause}: the run did not exit cleanly"
        ))),
    }
}

pub(crate) fn checked_branch(run: &CodeRun, red: Option<&str>) -> Found {
    if let Some(failure) = exit_failure(&run.cause, run.exit_code) {
        return failure;
    }
    let report = run.result.as_deref().and_then(RunResult::parse);
    match (super::reported(&run.cause, report), red) {
        (Err(found), _) => found,
        (Ok(report), _) if invalid_steps(&report) => {
            Found::Rejected("exit: invalid playbook steps".into())
        }
        (Ok(_), Some(name)) => Found::Rejected(format!("required check red: {name}")),
        (Ok(_), None) => Found::Unverified(format!(
            "{}: the pushed branch passed its checks and needs review",
            run.cause
        )),
    }
}

fn invalid_steps(report: &RunResult) -> bool {
    report.body.starts_with("Steps") && crate::goals::kit::steps::lines(&report.body).is_err()
}

pub(super) fn check(end: End<'_>, pushed: bool) -> Found {
    if let Some(failure) = exit_failure(end.cause, end.exit_code) {
        return failure;
    }
    if (pushed || end.head.is_none())
        && let Some(report) = end.result.and_then(RunResult::parse)
    {
        if report.result == Outcome::Blocked {
            return super::blocked(end.cause, &report.needs);
        }
        if invalid_steps(&report) {
            return Found::Rejected("exit: invalid playbook steps".into());
        }
    }
    if !pushed {
        return Found::Rejected("exit: no branch head was pushed".into());
    }
    Found::Unverified("exit: the pushed branch needs review".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retry_cannot_skip_a_required_step_for_a_small_diff() {
        for line in [
            "Skipped 3 debloat: absent, a small diff",
            "Skipped 2 scoped edits: already done, previous attempt",
            "Open 1 architect",
        ] {
            let result = format!("result: done\nstands: Edited\nnext: Review\n\nSteps\n- {line}");
            let end = End {
                cause: "exit",
                exit_code: Some(0),
                head: Some("0123456789012345678901234567890123456789"),
                result: Some(&result),
            };
            assert!(matches!(check(end, true), Found::Rejected(_)), "{line}");
        }
    }

    #[test]
    fn a_blocked_report_cannot_hide_a_failed_exit() {
        let blocked = End {
            cause: "exit",
            exit_code: Some(0),
            head: None,
            result: Some("result: blocked\nstands: Ready\nnext: Ask\nneeds: permission to push"),
        };
        assert!(
            matches!(check(blocked, false), Found::Unverified(c) if c.contains("permission to push"))
        );
        for (cause, exit_code) in [
            ("exit", Some(3)),
            ("exit", None),
            ("timeout", None),
            ("stopped", Some(0)),
        ] {
            let end = End {
                cause,
                exit_code,
                ..blocked
            };
            assert!(matches!(check(end, false), Found::Rejected(_)), "{end:?}");
        }
    }

    #[test]
    fn the_check_deadline_records_the_actual_wait() {
        assert_eq!(expired(299), None);
        for seconds in [300, 317] {
            assert_eq!(
                expired(seconds),
                Some(Found::Rejected(format!(
                    "verification timed out after {seconds} seconds"
                )))
            );
        }
    }
}
