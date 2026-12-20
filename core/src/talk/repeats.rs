//! The core's count of a turn's tool calls by tool and arguments (lina#259, docs/core/engine.md): the third identical
//! call runs with a note, the fourth is refused, and the second refusal ends the turn.

use std::collections::HashMap;

use serde_json::Value;

use super::failure::{Cause, Failure};
use crate::permissions::ask::todo::content_version;

const WARN_AT: u32 = 3;
const END_AT: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Run,
    Warn,
    Refuse,
    End,
}

/// Each call of a turn comes here once: at its `tool_call` or `ask`, or, when it failed before any gate asked about it,
/// at its `unasked` frame. A search's later asks about the files it found and a subagent's `tool_call` after its own
/// `ask` are not calls.
#[derive(Default)]
pub(crate) struct Repeats {
    calls: HashMap<String, u32>,
    refused: HashMap<String, u32>,
}

impl Repeats {
    pub(crate) fn call(&mut self, tool: &str, args: &Value) -> Step {
        let signature = content_version(tool, args);
        let count = self.calls.entry(signature.clone()).or_default();
        *count += 1;
        match *count {
            n if n < WARN_AT => Step::Run,
            WARN_AT => Step::Warn,
            _ => {
                let refusals = self.refused.entry(signature).or_default();
                *refusals += 1;
                if *refusals >= END_AT {
                    Step::End
                } else {
                    Step::Refuse
                }
            }
        }
    }
}

pub(crate) fn note(tool: &str) -> String {
    format!(
        "Note: this is the third identical `{tool}` call in this turn. A fourth will not run, and a fifth ends the turn."
    )
}

pub(crate) fn refusal(tool: &str) -> String {
    format!(
        "This call did not run: this turn already made the same `{tool}` call three times. Change what you ask, use another tool, or answer with what you have. Another repeat ends the turn."
    )
}

/// The cause is the one place a change of how a repeating turn is recorded touches.
pub(crate) fn failure(tool: &str) -> Failure {
    Failure {
        cause: Cause::Repeated,
        text: format!(
            "the turn ended because `{tool}` was called again and again with the same arguments"
        ),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn steps(repeats: &mut Repeats, tool: &str, args: &Value, from: usize, to: usize) -> Vec<Step> {
        (from..=to).map(|_| repeats.call(tool, args)).collect()
    }

    #[test]
    fn a_call_runs_twice_warns_once_is_refused_once_and_then_ends_the_turn() {
        let mut repeats = Repeats::default();
        assert_eq!(
            steps(&mut repeats, "read", &json!({"path": "a"}), 1, 6),
            [
                Step::Run,
                Step::Run,
                Step::Warn,
                Step::Refuse,
                Step::End,
                Step::End
            ]
        );
    }

    #[test]
    fn the_order_of_the_arguments_keys_does_not_matter() {
        let mut repeats = Repeats::default();
        let first = json!({"path": "a", "limit": 1});
        let again = json!({"limit": 1, "path": "a"});
        repeats.call("read", &first);
        repeats.call("read", &again);
        assert_eq!(repeats.call("read", &first), Step::Warn);
        assert_eq!(repeats.call("read", &json!({"path": "b"})), Step::Run);
    }

    #[test]
    fn a_cycle_ends_at_the_fifth_call_of_its_first_member() {
        let mut repeats = Repeats::default();
        let (a, b) = (json!({"path": "a"}), json!({"path": "b"}));
        let mut ended = None;
        for round in 1..=5 {
            for (name, args) in [("a", &a), ("b", &b)] {
                if repeats.call("read", args) == Step::End {
                    ended.get_or_insert(format!("{name}{round}"));
                }
            }
        }
        assert_eq!(ended.as_deref(), Some("a5"));
    }
}
