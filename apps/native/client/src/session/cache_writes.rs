// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! When a session writes its cache, and when it throws it away.

use std::io;
use std::sync::Arc;

use lina_native_state::Snapshot;
use tokio::task::JoinSet;

use super::{Shared, not_a_panic};
use crate::{Cache, Generation, Stored};

/// The writes to the cache, at most one at a time.
#[derive(Default)]
pub(super) struct Writes {
    running: JoinSet<io::Result<Stored>>,
    /// The generation and the revision of the state that were written last. A new generation starts with no file.
    last: Option<(Generation, u64)>,
}

impl Writes {
    pub(super) fn is_idle(&self) -> bool {
        self.running.is_empty()
    }

    pub(super) async fn finish_one(&mut self) {
        match self.running.join_next().await.map(|write| write.map_err(not_a_panic)) {
            // After a stale write the generation is a new one, so the next round writes again.
            None | Some(Ok(Ok(Stored::Written | Stored::Stale)) | Err(_)) => {}
            Some(Ok(Err(error))) => report("writing", &error),
        }
    }
}

impl Shared {
    /// Writes the state to the cache when it is settled and differs from what was written last.
    pub(super) fn keep(&self, writes: &mut Writes) {
        let Some(cache) = &self.cache else {
            return;
        };
        // Before the snapshot: if a change comes between the two, the write is stale rather than wrong.
        let generation = cache.generation();
        let state = self.lock();
        let current = Some((generation, state.revision()));
        if writes.last == current {
            return;
        }
        if let Some(snapshot) = state.snapshot() {
            writes.last = current;
            let cache = Arc::clone(cache);
            writes
                .running
                .spawn_blocking(move || cache.store(generation, &snapshot));
        }
    }

    /// Deletes the file before it returns. In a task of its own the deletion could outlive the session's loops and
    /// take the file that `close` writes last.
    pub(super) fn drop_cache(&self) {
        if let Some(cache) = &self.cache {
            if let Err(error) = cache.invalidate() {
                report("deleting", &error);
            }
            self.reads.notify_one();
        }
    }
}

/// What was shown last.
pub(super) fn load(cache: &Cache) -> Option<Snapshot> {
    cache.load().unwrap_or_else(|error| {
        report("reading", &error);
        None
    })
}

/// The app works without its cache, so a failure is told and not returned.
fn report(doing: &str, error: &io::Error) {
    eprintln!("lina-native-client: {doing} the display cache: {error}");
}
