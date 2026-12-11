//! The core's count of a turn's tool calls by tool and arguments (lina#259, docs/core/engine.md): the third identical
//! call runs with a note, the fourth is refused, and the second refusal ends the turn.

use std::collections::HashMap;

use serde_json::Value;

use super::failure::{Cause, Failure};
use crate::model::Call;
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

#[derive(Default)]
pub(crate) struct Repeats {
    calls: HashMap<String, u32>,
    refused: HashMap<String, u32>,
    /// A call id counts once: the search gate asks again, with the same id, for halves of a refused call, and they
    /// must get the same answer.
    seen: HashMap<String, Step>,
    /// Calls of assistant lines until their results show whether a gate counted them.
    made: HashMap<String, (String, Value)>,
}

impl Repeats {
    pub(crate) fn call(&mut self, id: &str, tool: &str, args: &Value) -> Step {
        if let Some(step) = self.seen.get(id) {
            return *step;
        }
        let signature = content_version(tool, args);
        let count = self.calls.entry(signature.clone()).or_default();
        *count += 1;
        let step = match *count {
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
        };
        self.seen.insert(id.to_owned(), step);
        step
    }

    pub(crate) fn made(&mut self, call: &Call) {
        let args = serde_json::from_str(&call.arguments)
            .unwrap_or_else(|_| Value::String(call.arguments.clone()));
        self.made.insert(call.id.clone(), (call.name.clone(), args));
    }

    /// Counts a call whose result arrived and that no gate saw (an unknown tool, bad arguments, a denial by the
    /// engine itself): it ran or failed already, so only the end of the turn can follow.
    pub(crate) fn finished(&mut self, id: &str) -> Option<Step> {
        let (tool, args) = self.made.remove(id)?;
        (!self.seen.contains_key(id)).then(|| self.call(id, &tool, &args))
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
        (from..=to)
            .map(|i| repeats.call(&format!("{tool}{i}"), tool, args))
            .collect()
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
        repeats.call("c1", "read", &first);
        repeats.call("c2", "read", &again);
        assert_eq!(repeats.call("c3", "read", &first), Step::Warn);
        assert_eq!(repeats.call("c4", "read", &json!({"path": "b"})), Step::Run);
    }

    #[test]
    fn a_call_id_counts_once_and_keeps_its_answer() {
        let mut repeats = Repeats::default();
        let args = json!({"path": "a"});
        steps(&mut repeats, "read", &args, 1, 3);
        let refused = repeats.call("again", "read", &args);
        assert_eq!(refused, Step::Refuse);
        for _ in 0..3 {
            assert_eq!(repeats.call("again", "read", &args), Step::Refuse);
        }
        assert_eq!(repeats.call("later", "read", &args), Step::End);
    }

    #[test]
    fn a_cycle_ends_at_the_fifth_call_of_its_first_member() {
        let mut repeats = Repeats::default();
        let (a, b) = (json!({"path": "a"}), json!({"path": "b"}));
        let mut ended = None;
        for round in 1..=5 {
            for (name, args) in [("a", &a), ("b", &b)] {
                if repeats.call(&format!("{name}{round}"), "read", args) == Step::End {
                    ended.get_or_insert(format!("{name}{round}"));
                }
            }
        }
        assert_eq!(ended.as_deref(), Some("a5"));
    }

    #[test]
    fn a_call_no_gate_saw_counts_from_its_result() {
        let mut repeats = Repeats::default();
        let made = |id: &str| Call {
            id: id.into(),
            name: "nope".into(),
            arguments: "{\"x\":1}".into(),
        };
        let mut ends = Vec::new();
        for i in 1..=5 {
            let id = format!("c{i}");
            repeats.made(&made(&id));
            ends.push(repeats.finished(&id));
        }
        assert_eq!(ends[4], Some(Step::End));
        repeats.made(&made("gated"));
        repeats.call("gated", "nope", &json!({"x": 1}));
        assert_eq!(repeats.finished("gated"), None);
    }
}
