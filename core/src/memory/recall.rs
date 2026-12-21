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
pub(crate) struct Sessions(lina_cognition::recall::Sessions);

#[derive(Default, Clone)]
pub(crate) struct Session(lina_cognition::recall::Session);

pub(crate) struct Search<'a>(lina_cognition::recall::Search<'a>);

pub(crate) enum Hit<'a> {
    Plain(Value),
    Outside(Quoted<'a>),
}

impl Sessions {
    pub(crate) fn conversation(&self, id: Uuid) -> Session {
        Session(self.0.conversation(id))
    }
}

impl Session {
    pub(crate) fn begin(&self) -> Search<'_> {
        Search(self.0.begin())
    }

    pub(crate) fn compacted(&self, system: &str, lines: &[String]) {
        self.0.compacted(system, lines);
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
