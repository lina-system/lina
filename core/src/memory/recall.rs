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
                quoted::block(&qs)
            })
    }
}
