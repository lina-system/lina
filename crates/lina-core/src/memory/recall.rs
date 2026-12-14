use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};
use uuid::Uuid;

use crate::quoted::{self, Quoted};

const RECORDS: usize = 6;
const RECORD_CHARS: usize = 2_400;
const SUMMARY_CHARS: usize = 500;
const PACK_CHARS: usize = 9_000;

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<Uuid, Session>>);

#[derive(Default, Clone)]
pub(crate) struct Session(Arc<Mutex<HashSet<String>>>);

impl Sessions {
    pub(crate) fn conversation(&self, id: Uuid) -> Session {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(id)
            .or_default()
            .clone()
    }
}

pub(crate) enum Hit<'a> {
    Plain(Value),
    Outside(Quoted<'a>),
}

impl Session {
    pub(crate) fn pack_with_refs<'a>(
        &self,
        hits: impl Iterator<Item = Hit<'a>>,
        mut remaining: i32,
        missing: Option<String>,
        byte_limit: usize,
    ) -> (Value, Vec<String>) {
        let mut answer = json!({"hits": []});
        let mut refs = Vec::new();
        if let Some(why) = missing {
            answer["vector_leg"] = json!(format!("missing: {why}"));
            if !fits(&answer, byte_limit) {
                answer["vector_leg"] = json!("missing");
            }
        }
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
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
            if memory && (memories == RECORDS || seen.contains(reference)) {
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
                    if quoted::block(std::slice::from_ref(&item)).chars().count() > RECORD_CHARS {
                        continue;
                    }
                    outside.push(item);
                    next["external"] = json!(quoted::block(&outside));
                }
            }
            if !fits(&next, byte_limit) {
                if quoted {
                    outside.pop();
                }
                continue;
            }
            if memory {
                seen.insert(reference.clone());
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
    use crate::tools::RESULT_MAX;

    fn hit(kind: &str, n: usize, text: &str) -> Hit<'static> {
        Hit::Plain(json!({"kind":kind,"ref":format!("{kind}:{n}"),"excerpt":text}))
    }

    #[test]
    fn recall_counts_the_encoded_result_and_only_marks_what_fit() {
        for (symbol, expected) in [('a', 4), ('\u{10000}', 3)] {
            let session = Session::default();
            let text = symbol.to_string().repeat(2100);
            let pack = || {
                session
                    .pack_with_refs((0..6).map(|n| hit("line", n, &text)), 10, None, RESULT_MAX)
                    .0
            };
            let first = pack();
            assert_eq!(first["hits"].as_array().unwrap().len(), expected);
            assert!(first.to_string().chars().count() <= 9000);
            assert!(first.to_string().len() < RESULT_MAX);
            assert_eq!(pack()["hits"].as_array().unwrap().len(), 6 - expected);
            assert_eq!(pack(), json!({"hits":[]}));
        }
    }

    #[test]
    fn recall_applies_the_requested_limit_to_work_and_quoted_hits_together() {
        let session = Session::default();
        let pack = || {
            session
                .pack_with_refs(
                    [
                        hit("goal", 1, "Work."),
                        Hit::Outside(Quoted {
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
                    RESULT_MAX,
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
                .pack_with_refs(
                    [
                        hit("sum", 1, &"x".repeat(500)),
                        hit("sum", 2, "Short."),
                        hit("line", 3, &"x".repeat(2400)),
                        Hit::Outside(Quoted {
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
                    RESULT_MAX,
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
