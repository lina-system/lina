// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Brings an agent's private inner layer (`memory.inner_notes`, lina#567) into live conversation. The World snapshot
//! and the notes belong to two domains that do not read each other, so they meet here.

use std::future::Future;
use std::pin::Pin;

use chrono::TimeDelta;

use crate::application::context::{Clock, InnerUse, Live, Provider, SnapshotFuture};
use crate::memory::bonds::OWNER_PERSON_ID;
use crate::memory::inner::{self, InnerState};
use crate::store::{AgentId, Store, StoreError};
use crate::talk::bond_guard::InnerStateReader;

/// How long heavy news stays a fact of the next requests, and the longest that reluctance does: that one goes with the
/// next note.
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
                let since = (self.clock)() - TimeDelta::hours(FACT_HOURS);
                let (notes, heavy_news) = self
                    .store
                    .scoped(agent, async |tx| {
                        let notes = inner::list_current(tx, OWNER_PERSON_ID).await?;
                        let heavy = inner::heavy_news_since(tx, OWNER_PERSON_ID, since).await?;
                        Ok((notes, heavy))
                    })
                    .await?;
                if let Some(bond) = feeling.bond.as_mut() {
                    bond.heavy_news = heavy_news;
                    bond.reluctant_reply = notes
                        .iter()
                        .find(|n| n.state != InnerState::Withdrawn)
                        .is_some_and(|latest| latest.reluctance && latest.written_at >= since);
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

/// Reads the admitted lines the pre-send check compares a reply with.
pub struct StoredInner(pub Store);

impl InnerStateReader for StoredInner {
    fn admitted_for<'a>(
        &'a self,
        agent: &'a AgentId,
        person: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, StoreError>> + Send + 'a>> {
        Box::pin(async move {
            let notes = self
                .0
                .scoped(agent, async |tx| inner::list_current(tx, person).await)
                .await?;
            Ok(notes
                .into_iter()
                .filter(|note| note.state == InnerState::Admitted && !note.held.is_empty())
                .map(|note| note.held)
                .collect())
        })
    }
}
