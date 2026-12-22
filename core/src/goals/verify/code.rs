use super::Found;
use crate::goals::kit::steps::StepError;
use crate::goals::run_result::{Outcome, RunResult};
use crate::goals::{CodeRun, End, node_tools};

pub(in crate::goals) const FULL_HEAD: &str = "^([0-9a-f]{40}|[0-9a-f]{64})$";
pub(crate) const INCOMPLETE_CHECKOUT: &str =
    "could not verify a clean task folder at the pushed commit";
pub(crate) const INVALID_PLAYBOOK_PREFIX: &str = "invalid playbook evidence (exit ";
const CHECK_TIMEOUT_SECS: i64 = 5 * 60;

pub(crate) fn playbook_evidence_cause(exit_code: Option<i32>, error: &StepError) -> String {
    let code = exit_code.map_or_else(|| "unknown".to_owned(), |c| c.to_string());
    let mut cause = format!("{INVALID_PLAYBOOK_PREFIX}{code}): {error}");
    if matches!(error.reason, "invalid playbook skip" | "missing Steps") {
        cause.push_str(
            ". Code tasks require implementation steps and a push. \
             For read-only review, replace this task with kind other and review_of set to the accepted code task number",
        );
    }
    cause
}

/// Parallel fast checks suspend the same clock, so subtract their wall time once.
/// A job queued after the deadline cannot revive an expired run.
pub(in crate::goals) async fn verification_timeout(
    tx: &crate::store::Transaction<'_>,
    run: crate::goals::RunId,
    waited: i64,
    at: Option<std::time::SystemTime>,
) -> Result<Option<Found>, crate::store::StoreError> {
    if waited < CHECK_TIMEOUT_SECS {
        return Ok(None);
    }
    let row = tx
        .query_one(
            "SELECT coalesce(floor(extract(epoch FROM
            max(coalesce(finished_at, coalesce($2::timestamptz, statement_timestamp()))) - min(queued_at))),0)::bigint
         FROM goals.forge_jobs WHERE run_id=$1 AND NOT candidate",
            &[&run.0, &at],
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
        (cause, _) if cause.starts_with(INVALID_PLAYBOOK_PREFIX) => {
            Some(Found::Rejected(cause.to_owned()))
        }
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
        (Ok(report), red) => {
            if let Some(error) = invalid_steps(run.tool.as_deref(), &report) {
                Found::Rejected(playbook_evidence_cause(run.exit_code, &error))
            } else if let Some(name) = red {
                Found::Rejected(format!("required check red: {name}"))
            } else {
                Found::Unverified(format!(
                    "{}: the pushed branch passed its checks and needs review",
                    run.cause
                ))
            }
        }
    }
}

fn invalid_steps(tool: Option<&str>, report: &RunResult) -> Option<StepError> {
    (tool == Some(node_tools::ENGINE) && report.body.starts_with("Steps"))
        .then(|| crate::goals::kit::steps::lines(&report.body).err())
        .flatten()
}

pub(super) fn check(end: End<'_>, tool: Option<&str>, pushed: bool) -> Found {
    if let Some(failure) = exit_failure(end.cause, end.exit_code) {
        return failure;
    }
    if (pushed || end.head.is_none())
        && let Some(report) = end.result.and_then(RunResult::parse)
    {
        if report.result == Outcome::Blocked {
            return super::blocked(end.cause, &report.needs);
        }
        if let Some(error) = invalid_steps(tool, &report) {
            return Found::Rejected(playbook_evidence_cause(end.exit_code, &error));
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
            assert!(
                matches!(
                    check(end, Some(node_tools::ENGINE), true),
                    Found::Rejected(_)
                ),
                "{line}"
            );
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
            matches!(check(blocked, Some(node_tools::ENGINE), false), Found::Unverified(c) if c.contains("permission to push"))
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
            assert!(
                matches!(
                    check(end, Some(node_tools::ENGINE), false),
                    Found::Rejected(_)
                ),
                "{end:?}"
            );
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

    #[test]
    fn omo_code_run_with_free_form_steps_is_not_rejected() {
        let memo = "result: done\nstands: Fixed.\nnext: Review.\nproof 1: passed 2, failed 0, by cargo test\n\nSteps\n- cargo build && cargo test\n- git commit";
        let head = "0123456789012345678901234567890123456789";
        let end = End {
            cause: "exit",
            exit_code: Some(0),
            head: Some(head),
            result: Some(memo),
        };
        assert_eq!(
            check(end, Some(node_tools::OMO), true),
            Found::Unverified("exit: the pushed branch needs review".into())
        );
        assert_eq!(
            check(end, Some(node_tools::OMO), false),
            Found::Rejected("exit: no branch head was pushed".into())
        );
        assert!(matches!(
            check(end, Some(node_tools::ENGINE), true),
            Found::Rejected(cause) if cause.contains("open or incomplete step") && cause.contains("cargo build && cargo test")
        ));
        let branch = CodeRun {
            run: crate::goals::RunId(uuid::Uuid::nil()),
            task: crate::goals::TaskId(uuid::Uuid::nil()),
            branch: "lina/task".into(),
            repo: "example/chairs".into(),
            base: None,
            head: head.into(),
            cause: "exit".into(),
            exit_code: Some(0),
            result: Some(memo.into()),
            paths: Vec::new(),
            tool: Some(node_tools::OMO.into()),
        };
        assert_eq!(
            checked_branch(&branch, None),
            Found::Unverified("exit: the pushed branch passed its checks and needs review".into())
        );
        assert_eq!(
            checked_branch(&branch, Some("ci")),
            Found::Rejected("required check red: ci".into())
        );
        let engine_branch = CodeRun {
            tool: Some(node_tools::ENGINE.into()),
            ..branch
        };
        assert!(matches!(
            checked_branch(&engine_branch, None),
            Found::Rejected(cause) if cause.contains("open or incomplete step") && cause.contains("cargo build && cargo test")
        ));
    }

    #[test]
    fn malformed_playbook_evidence_keeps_exit_code_and_differs_from_nonzero_exit() {
        let memo =
            "result: done\nstands: Edited\nnext: Review\n\nSteps\n- Ran debloat: removed helper";
        let end = End {
            cause: "exit",
            exit_code: Some(0),
            head: Some("0123456789012345678901234567890123456789"),
            result: Some(memo),
        };
        let malformed = check(end, Some(node_tools::ENGINE), true);
        let nonzero = check(
            End {
                exit_code: Some(1),
                ..end
            },
            Some(node_tools::ENGINE),
            true,
        );
        let Found::Rejected(malformed_cause) = malformed else {
            panic!("expected rejection for malformed evidence, got {malformed:?}");
        };
        let Found::Rejected(nonzero_cause) = nonzero else {
            panic!("expected rejection for nonzero exit, got {nonzero:?}");
        };
        assert_ne!(malformed_cause, nonzero_cause);
        assert!(malformed_cause.contains("exit 0"), "{malformed_cause}");
        assert!(
            malformed_cause.contains("missing step or detail"),
            "{malformed_cause}"
        );
        assert!(
            malformed_cause.contains("Ran debloat: removed helper"),
            "{malformed_cause}"
        );
        assert!(nonzero_cause.contains("code 1"), "{nonzero_cause}");
        // Preserved verbatim when recorded on `runs.cause` by serve/node.rs.
        assert_eq!(
            check(
                End {
                    cause: &malformed_cause,
                    ..end
                },
                Some(node_tools::ENGINE),
                true,
            ),
            Found::Rejected(malformed_cause.clone())
        );
        assert!(!malformed_cause.contains("did not exit cleanly"));
    }
}
