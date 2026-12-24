// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::Value;
use uuid::Uuid;

use crate::quoted::{self, Quoted};
use crate::store::{StoreError, Transaction};

pub(crate) const RECORD_CHARS: usize = lina_cognition::recall::RECORD_CHARS;

const HITS: &str = "SELECT ref FROM memory.search($1, NULL, NULL, 50)";

pub(crate) async fn search_finds(
    tx: &Transaction<'_>,
    terms: &[&str],
    wanted: &str,
) -> Result<bool, StoreError> {
    let hits = tx.query(HITS, &[&terms]).await?;
    Ok(hits.iter().any(|hit| hit.get::<_, &str>(0) == wanted))
}

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<Uuid, Session>>);

#[derive(Default, Clone)]
pub(crate) struct Session {
    seen: lina_cognition::recall::Session,
    pending: Arc<Mutex<HashMap<String, Vec<String>>>>,
}

pub(crate) struct Search<'a>(lina_cognition::recall::Search<'a>);

pub(crate) enum Hit<'a> {
    Plain(Value),
    Outside(Quoted<'a>),
}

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

impl Session {
    pub(crate) fn begin(&self) -> Search<'_> {
        Search(self.seen.begin())
    }

    pub(crate) fn compacted(&self, system: &str, lines: &[String]) {
        self.seen.compacted(system, lines);
    }

    pub(crate) fn remember_call(&self, call_id: &str, refs: Vec<String>) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(call_id.to_owned(), refs);
    }

    pub(crate) fn commit_call(&self, call_id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(call_id);
    }

    pub(crate) fn rollback_call(&self, call_id: &str) {
        let refs = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(call_id);
        if let Some(refs) = refs {
            self.seen.forget_refs(&refs);
        }
    }
}

impl Search<'_> {
    pub(crate) fn pack_with_refs<'a>(
        self,
        hits: impl Iterator<Item = Hit<'a>>,
        remaining: i32,
        missing: Option<String>,
        byte_limit: usize,
    ) -> (Value, Vec<String>) {
        let mapped = hits.map(|hit| match hit {
            Hit::Plain(v) => lina_cognition::recall::Hit::Plain(v),
            Hit::Outside(q) => {
                lina_cognition::recall::Hit::Outside(lina_cognition::recall::QuotedItem {
                    source: q.source,
                    date: q.date,
                    origin: q.origin,
                    text: q.text,
                })
            }
        });
        self.0
            .pack_with_refs(mapped, remaining, missing, byte_limit, |items| {
                let qs: Vec<Quoted<'_>> = items
                    .iter()
                    .map(|item| Quoted {
                        source: item.source,
                        date: item.date,
                        origin: item.origin,
                        text: item.text,
                    })
                    .collect();
                if qs.iter().any(|q| q.source.starts_with("finding:")) {
                    if qs.iter().all(|q| q.source.starts_with("finding:")) {
                        quoted::block_noted(crate::memory::learn::findings::FINDINGS_NOTE, &qs)
                    } else {
                        let note = format!(
                            "{} {}",
                            quoted::NOTE,
                            crate::memory::learn::findings::FINDINGS_NOTE
                        );
                        quoted::block_noted(&note, &qs)
                    }
                } else {
                    quoted::block(&qs)
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::learn::findings::FINDINGS_NOTE;

    fn pack(hits: Vec<Hit<'_>>) -> Value {
        let session = Session::default();
        session
            .begin()
            .pack_with_refs(hits.into_iter(), 10, None, 32 * 1024)
            .0
    }

    #[test]
    fn pack_with_refs_selects_note_matching_quoted_hit_kinds() {
        let outside_only = pack(vec![Hit::Outside(Quoted {
            source: "msg:m1",
            date: "2026-12-22T00:00:00Z",
            origin: "mail",
            text: "hello",
        })]);
        let ext = outside_only["external"].as_str().unwrap();
        assert!(!ext.contains(FINDINGS_NOTE), "{ext}");
        assert!(ext.contains("outside sources"), "{ext}");

        let finding_only = pack(vec![Hit::Outside(Quoted {
            source: "finding:00000000-0000-0000-0000-000000000001@v1",
            date: "2026-12-22T00:00:00Z",
            origin: "span:1; source:file:a",
            text: "Summary: check totals",
        })]);
        let ext = finding_only["external"].as_str().unwrap();
        assert!(ext.contains(FINDINGS_NOTE), "{ext}");
        assert!(!ext.contains("outside sources"), "{ext}");

        let mixed = pack(vec![
            Hit::Outside(Quoted {
                source: "msg:m1",
                date: "2026-12-22T00:00:00Z",
                origin: "mail",
                text: "hello",
            }),
            Hit::Outside(Quoted {
                source: "finding:00000000-0000-0000-0000-000000000001@v1",
                date: "2026-12-22T00:00:00Z",
                origin: "span:1; source:file:a",
                text: "Summary: check totals",
            }),
        ]);
        let ext = mixed["external"].as_str().unwrap();
        assert!(ext.contains("outside sources"), "{ext}");
        assert!(ext.contains(FINDINGS_NOTE), "{ext}");
    }
}
