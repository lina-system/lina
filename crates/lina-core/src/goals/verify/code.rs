use std::time::Duration;

use super::Found;
use crate::goals::End;
use crate::goals::run_result::{Outcome, RunResult};

const CHECK_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub(super) fn check(end: End<'_>, waited: Duration) -> Found {
    if waited >= CHECK_TIMEOUT {
        return Found::Rejected(format!(
            "verification timed out after {} seconds",
            waited.as_secs()
        ));
    }
    let cause = end.cause;
    if cause != "exit" {
        return Found::Rejected(format!("{cause}: the run did not exit cleanly"));
    }
    let Some(code) = end.exit_code else {
        return Found::Rejected("exit: the run has no exit code".into());
    };
    if code != 0 {
        return Found::Rejected(format!("exit: the run exited with code {code}"));
    }
    if let Some(report) = end.result.and_then(RunResult::parse)
        && report.result == Outcome::Blocked
    {
        return super::blocked(cause, &report.needs);
    }
    if end.head.is_none_or(|head| head.trim().is_empty()) {
        return Found::Rejected("exit: no branch head was pushed".into());
    }
    Found::Unverified("exit: the pushed branch needs review".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUSHED: End<'_> = End {
        cause: "exit",
        exit_code: Some(0),
        result: None,
        head: Some("0123abcd"),
    };

    #[test]
    fn only_a_clean_exit_with_a_head_goes_to_review_unless_blocked() {
        let review = check(PUSHED, Duration::ZERO);
        assert!(matches!(review, Found::Unverified(_)));
        for head in [None, Some("  ")] {
            let end = End { head, ..PUSHED };
            assert!(matches!(check(end, Duration::ZERO), Found::Rejected(_)));
        }
        let blocked = End {
            head: None,
            result: Some("result: blocked\nstands: Ready\nnext: Ask\nneeds: permission to push"),
            ..PUSHED
        };
        assert!(
            matches!(check(blocked, Duration::ZERO), Found::Unverified(c) if c.contains("permission to push"))
        );
        for (cause, exit_code) in [
            ("exit", Some(3)),
            ("exit", None),
            ("timeout", None),
            ("stopped", Some(0)),
        ] {
            for report in [PUSHED, blocked] {
                let end = End {
                    cause,
                    exit_code,
                    ..report
                };
                assert!(
                    matches!(check(end, Duration::ZERO), Found::Rejected(_)),
                    "{end:?}"
                );
            }
        }
    }

    #[test]
    fn the_check_deadline_overrides_a_report_and_records_the_actual_wait() {
        assert!(matches!(
            check(PUSHED, Duration::from_secs(299)),
            Found::Unverified(_)
        ));
        for seconds in [300, 317] {
            assert!(
                matches!(check(PUSHED, Duration::from_secs(seconds)), Found::Rejected(c)
                if c.contains("timed out") && c.contains(&seconds.to_string()))
            );
        }
    }
}
