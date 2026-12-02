//! The guardrail of a turn: a call that keeps failing, or keeps giving the same result, halts the turn.

use std::collections::HashMap;

use serde_json::Value;

/// The count at which a call halts the turn.
const HALT: u32 = 5;

/// The calls of one turn so far, each by its signature: its last result and how often it made no progress.
#[derive(Default)]
pub struct Guard {
    calls: HashMap<(String, String), (Value, u32)>,
}

/// A call made no progress too often; the turn ends with a plain reply.
pub struct Halt {
    pub tool: String,
    pub count: u32,
}

impl Guard {
    /// Hears a call's result. The count goes up when the result is a failure or the same as the call's last, and
    /// starts again otherwise. A failure counts even when its text changes: read_file's refusal of a repeated read
    /// carries a rising count.
    pub fn after(&mut self, name: &str, arguments: &Value, result: &Value) -> Option<Halt> {
        let (last, count) = self
            .calls
            .entry((name.to_owned(), canonical(arguments)))
            .or_insert((Value::Null, 0));
        *count = if result.get("error").is_some() || last == result {
            *count + 1
        } else {
            1
        };
        *last = result.clone();
        (*count >= HALT).then(|| Halt {
            tool: name.to_owned(),
            count: *count,
        })
    }
}

impl Halt {
    /// The reply the person reads in place of the model's.
    pub fn reply(&self) -> String {
        format!(
            "I stopped retrying because I kept running {} {} times without making progress. Tell me how you'd like to proceed, or send `continue` and I'll try a different approach.",
            self.tool, self.count
        )
    }
}

/// The JSON text of a value with every object's keys sorted, so two arguments that differ only in key order are one.
pub fn canonical(value: &Value) -> String {
    sorted(value).to_string()
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            Value::Object(
                keys.into_iter()
                    .map(|key| (key.clone(), sorted(&map[key])))
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}
