// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use uuid::Uuid;

const RECORDS: usize = 6;
pub const RECORD_CHARS: usize = 2_400;
const SUMMARY_CHARS: usize = 500;
const PACK_CHARS: usize = 9_000;

pub struct QuotedItem<'a> {
    pub source: &'a str,
    pub date: &'a str,
    pub origin: &'a str,
    pub text: &'a str,
}

#[derive(Default)]
pub struct Sessions(Mutex<HashMap<Uuid, Session>>);

#[derive(Default, Clone)]
pub struct Session(Arc<Mutex<Seen>>);

#[derive(Default)]
struct Seen {
    epoch: u64,
    refs: HashSet<String>,
}

pub struct Search<'a> {
    session: &'a Session,
    epoch: u64,
}

impl Sessions {
    pub fn conversation(&self, id: Uuid) -> Session {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id)
            .or_default()
            .clone()
    }
}

pub enum Hit<'a> {
    Plain(Value),
    Outside(QuotedItem<'a>),
}

impl Session {
    pub fn begin(&self) -> Search<'_> {
        Search {
            session: self,
            epoch: self.0.lock().unwrap_or_else(PoisonError::into_inner).epoch,
        }
    }

    pub fn compacted(&self, system: &str, lines: &[String]) {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.epoch += 1;
        seen.refs.retain(|reference| {
            contains_ref(system, reference)
                || lines.iter().any(|line| contains_ref(line, reference))
        });
    }

    /// Drops refs returned only by a discarded search attempt so its retry can return them again.
    pub fn forget_refs(&self, refs: &[String]) {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for reference in refs {
            seen.refs.remove(reference);
        }
    }
}

fn contains_ref(text: &str, reference: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, ':' | '-' | '_');
    text.match_indices(reference).any(|(at, _)| {
        let before = &text[..at];
        (!before.ends_with(part) || before.ends_with("\\n") || before.ends_with("\\t"))
            && !text[at + reference.len()..].starts_with(part)
    })
}

impl Search<'_> {
    pub fn pack_with_refs<'a>(
        self,
        hits: impl Iterator<Item = Hit<'a>>,
        mut remaining: i32,
        missing: Option<String>,
        byte_limit: usize,
        format_outside: impl Fn(&[QuotedItem<'_>]) -> String,
    ) -> (Value, Vec<String>) {
        let mut answer = json!({"hits": []});
        let mut refs = Vec::new();
        if let Some(why) = missing {
            answer["vector_leg"] = json!(format!("missing: {why}"));
            if !fits(&answer, byte_limit) {
                answer["vector_leg"] = json!("missing");
            }
        }
        let mut seen = self
            .session
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if seen.epoch != self.epoch {
            return (answer, refs);
        }
        let mut outside = Vec::new();
        let mut memories = 0;
        for hit in hits {
            let (reference, memory) = match &hit {
                Hit::Outside(q) => (q.source, true),
                Hit::Plain(v) => (
                    v["ref"].as_str().unwrap(),
                    matches!(v["kind"].as_str(), Some("msg" | "sum" | "line" | "page")),
                ),
            };
            if memory && (memories == RECORDS || seen.refs.contains(reference)) {
                continue;
            }
            let reference = reference.to_owned();
            let mut next = answer.clone();
            let quoted = matches!(hit, Hit::Outside(_));
            match hit {
                Hit::Plain(value) => {
                    let cap = if value["kind"] == "sum" {
                        SUMMARY_CHARS
                    } else {
                        RECORD_CHARS
                    };
                    if value.to_string().chars().count() > cap {
                        continue;
                    }
                    next["hits"].as_array_mut().unwrap().push(value);
                }
                Hit::Outside(item) => {
                    if format_outside(std::slice::from_ref(&item)).chars().count() > RECORD_CHARS {
                        continue;
                    }
                    outside.push(item);
                    next["external"] = json!(format_outside(&outside));
                }
            }
            if !fits(&next, byte_limit) {
                if quoted {
                    outside.pop();
                }
                continue;
            }
            if memory {
                seen.refs.insert(reference.clone());
                memories += 1;
            }
            refs.push(reference);
            answer = next;
            remaining -= 1;
            if remaining == 0 {
                break;
            }
        }
        (answer, refs)
    }
}

fn fits(answer: &Value, byte_limit: usize) -> bool {
    let text = answer.to_string();
    text.len() < byte_limit && text.chars().count() <= PACK_CHARS
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_RESULT_MAX: usize = 32 * 1024;

    fn fmt(items: &[QuotedItem<'_>]) -> String {
        items
            .iter()
            .enumerate()
            .map(|(n, item)| {
                format!(
                    "[{}] source: {} | date: {} | from: {}\n> {}",
                    n + 1,
                    item.source,
                    item.date,
                    item.origin,
                    item.text
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn hit(kind: &str, n: usize, text: &str) -> Hit<'static> {
        Hit::Plain(json!({"kind":kind,"ref":format!("{kind}:{n}"),"excerpt":text}))
    }

    #[test]
    fn a_late_search_cannot_restore_a_withdrawn_hit_or_hide_its_revision() {
        let session = Session::default();
        let stale = session.begin();
        session.compacted("", &[]);
        let (answer, receipts) = stale.pack_with_refs(
            [hit("line", 7, "Old version"), hit("line", 8, "Withdrawn")].into_iter(),
            6,
            None,
            TEST_RESULT_MAX,
            fmt,
        );
        let (next, refs) = session.begin().pack_with_refs(
            [hit("line", 7, "Revised")].into_iter(),
            6,
            None,
            TEST_RESULT_MAX,
            fmt,
        );
        assert_eq!(refs, ["line:7"]);
        assert_eq!(next["hits"][0]["excerpt"], "Revised");
        assert_eq!(answer["hits"], json!([]));
        assert!(receipts.is_empty());
    }

    #[test]
    fn recall_counts_the_encoded_result_and_only_marks_what_fit() {
        for (symbol, expected) in [('a', 4), ('\u{10000}', 3)] {
            let session = Session::default();
            let text = symbol.to_string().repeat(2100);
            let pack = || {
                session
                    .begin()
                    .pack_with_refs(
                        (0..6).map(|n| hit("line", n, &text)),
                        10,
                        None,
                        TEST_RESULT_MAX,
                        fmt,
                    )
                    .0
            };
            let first = pack();
            assert_eq!(first["hits"].as_array().unwrap().len(), expected);
            assert!(first.to_string().chars().count() <= 9000);
            assert!(first.to_string().len() < TEST_RESULT_MAX);
            assert_eq!(pack()["hits"].as_array().unwrap().len(), 6 - expected);
            assert_eq!(pack(), json!({"hits":[]}));
        }
    }

    #[test]
    fn recall_applies_the_requested_limit_to_work_and_quoted_hits_together() {
        let session = Session::default();
        let pack = || {
            session
                .begin()
                .pack_with_refs(
                    [
                        hit("goal", 1, "Work."),
                        Hit::Outside(QuotedItem {
                            source: "msg:a",
                            date: "2031-05-08",
                            origin: "sample",
                            text: "Outside.",
                        }),
                        hit("todo", 2, "Check."),
                        hit("decision", 3, "Keep."),
                    ]
                    .into_iter(),
                    2,
                    None,
                    TEST_RESULT_MAX,
                    fmt,
                )
                .0
        };
        let first = pack();
        assert_eq!(first["hits"].as_array().unwrap().len(), 1);
        assert_eq!(first["hits"][0]["ref"], "goal:1");
        assert!(
            first["external"]
                .as_str()
                .unwrap()
                .contains("source: msg:a")
        );
        let next = pack();
        assert!(next.get("external").is_none());
        assert_eq!(next["hits"].as_array().unwrap().len(), 2);
        assert_eq!(next["hits"][0]["ref"], "goal:1");
        assert_eq!(next["hits"][1]["ref"], "todo:2");
    }

    #[test]
    fn recall_caps_summaries_and_quotes_external_text_once() {
        let session = Session::default();
        let pack = || {
            session
                .begin()
                .pack_with_refs(
                    [
                        hit("sum", 1, &"x".repeat(500)),
                        hit("sum", 2, "Short."),
                        hit("line", 3, &"x".repeat(2400)),
                        Hit::Outside(QuotedItem {
                            source: "line:4",
                            date: "2031-05-08",
                            origin: "sample",
                            text: "Sample.",
                        }),
                        hit("goal", 1, "Work."),
                    ]
                    .into_iter(),
                    10,
                    None,
                    TEST_RESULT_MAX,
                    fmt,
                )
                .0
        };
        let first = pack();
        assert_eq!(first["hits"].as_array().unwrap().len(), 2);
        assert_eq!(first["hits"][0]["ref"], "sum:2");
        assert!(
            first["external"]
                .as_str()
                .unwrap()
                .contains("source: line:4")
        );
        assert_eq!(
            pack(),
            json!({"hits":[{"kind":"goal","ref":"goal:1","excerpt":"Work."}]})
        );
    }
}
