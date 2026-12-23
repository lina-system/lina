//! Brings an agent's private inner layer (`memory.inner_notes`, lina#567) into live conversation. The World snapshot
//! and the notes belong to two domains that do not read each other, so they meet here.

use std::future::Future;
use std::pin::Pin;

use chrono::TimeDelta;

use crate::memory::inner::{self, InnerState};
use crate::store::{AgentId, Store, StoreError};
use crate::talk::bond_guard::{InnerLines, InnerStateReader};
use crate::world::bonds::OWNER_PERSON_ID;
use crate::world::context::{Clock, InnerUse, Live, Provider, SnapshotFuture};

/// How long after the message heavy news or reluctance stays a fact of the next requests.
const FACT_HOURS: i64 = 12;

/// The live World snapshot, with the inner layer wherever the snapshot may carry a private feeling.
pub struct LiveInner {
    store: Store,
    world: Live,
    clock: Clock,
}

impl LiveInner {
    pub fn new(store: Store, clock: Clock) -> Self {
        Self {
            world: Live::new(store.clone(), clock.clone()),
            store,
            clock,
        }
    }
}

impl Provider for LiveInner {
    fn snapshot<'a>(&'a self, agent: &'a AgentId) -> SnapshotFuture<'a> {
        Box::pin(async move {
            let mut snapshot = self.world.snapshot(agent).await?;
            if let Some(feeling) = snapshot.private_feeling.as_mut() {
                let notes = self
                    .store
                    .scoped(agent, async |tx| {
                        inner::list_current(tx, OWNER_PERSON_ID).await
                    })
                    .await?;
                let since = (self.clock)() - TimeDelta::hours(FACT_HOURS);
                if let Some(latest) = notes.iter().find(|n| n.state != InnerState::Withdrawn)
                    && latest.written_at >= since
                    && let Some(bond) = feeling.bond.as_mut()
                {
                    bond.heavy_news = latest.heavy_news;
                    bond.reluctant_reply = latest.reluctance;
                }
                if let Some(block) = inner::render_block(&notes) {
                    feeling.inner_text = Some(block.text);
                    feeling.inner_uses = block
                        .notes
                        .into_iter()
                        .map(|note| InnerUse {
                            note_id: note.id,
                            words: note.words,
                            source_message: note.source_message,
                        })
                        .collect();
                }
            }
            Ok(snapshot)
        })
    }
}

/// Reads the lines the pre-send check compares a reply with.
pub struct StoredInner(pub Store);

impl InnerStateReader for StoredInner {
    fn lines_for<'a>(
        &'a self,
        agent: &'a AgentId,
        person: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<InnerLines, StoreError>> + Send + 'a>> {
        Box::pin(async move {
            let notes = self
                .0
                .scoped(agent, async |tx| inner::list_current(tx, person).await)
                .await?;
            Ok(InnerLines {
                held: inner::render_block(&notes).map_or_else(Vec::new, |block| block.lines),
                admitted: notes
                    .into_iter()
                    .filter(|note| note.state == InnerState::Admitted)
                    .map(|note| note.held)
                    .collect(),
            })
        })
    }
}
