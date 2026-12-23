//! The old access of ended sign-ins, held in memory for a short time so the core can try whether it still works. No route
//! reads it, and it is never written to disk. Nothing here has `Debug`, since all of it is secret.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::Value;
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

use super::proxy::now_epoch_secs;
use super::store::{GrantId, GrantRecord, TokenPair};

/// How long the core holds the old access of an ended sign-in at most. Provisional: 10 minutes.
const HELD_FOR: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
pub(super) struct OldAccess {
    pub(super) record: GrantRecord,
    /// The headers of the server's entry when the sign-in ended. None when the entry no longer was the one the account
    /// had signed in to.
    pub(super) headers: Option<Value>,
}

/// What one act ended.
struct Ending {
    until: Instant,
    /// The same moment on the wall clock, because the other clock can stand still while the machine sleeps.
    until_at: i64,
    copies: HashMap<GrantId, OldAccess>,
}

/// By the ID of the ending. The lock is taken last and never held across an await.
#[derive(Default)]
pub(super) struct Held(Mutex<HashMap<Uuid, Ending>>);

impl Held {
    /// What is still held now.
    fn current(&self) -> MutexGuard<'_, HashMap<Uuid, Ending>> {
        let mut held = self.0.lock().expect("held lock");
        let (now, at) = (Instant::now(), now_epoch_secs());
        held.retain(|_, ending| now < ending.until && at < ending.until_at);
        held
    }

    /// Holds `access` as part of the ending `id`. A copy that is already held stays: the file a repeat finds can be
    /// older than it.
    pub(super) fn keep(self: &Arc<Self>, id: Uuid, access: OldAccess) {
        let mut held = self.current();
        let ending = held.entry(id).or_insert_with(|| {
            let until = Instant::now() + HELD_FOR;
            let held = Arc::downgrade(self);
            tokio::spawn(async move {
                sleep_until(until).await;
                if let Some(held) = held.upgrade() {
                    drop(held.current());
                }
            });
            Ending {
                until,
                until_at: now_epoch_secs().saturating_add(HELD_FOR.as_secs() as i64),
                copies: HashMap::new(),
            }
        });
        ending
            .copies
            .entry(access.record.grant_id)
            .or_insert(access);
    }

    pub(super) fn get(&self, id: Uuid, grant_id: GrantId) -> Option<OldAccess> {
        self.current().get(&id)?.copies.get(&grant_id).cloned()
    }

    /// The ending that holds a copy of this grant.
    pub(super) fn ending_of(&self, grant_id: GrantId) -> Option<Uuid> {
        self.current()
            .iter()
            .find(|(_, ending)| ending.copies.contains_key(&grant_id))
            .map(|(id, _)| *id)
    }

    /// Takes the tokens of a refresh that was still running when the sign-in of `refreshed` ended.
    pub(super) fn renew(&self, refreshed: &GrantRecord, tokens: TokenPair) {
        let mut held = self.current();
        let copy = held
            .values_mut()
            .find_map(|ending| ending.copies.get_mut(&refreshed.grant_id))
            .filter(|copy| copy.record.sign_in == refreshed.sign_in);
        if let Some(copy) = copy {
            copy.record.tokens = tokens;
        }
    }

    pub(super) fn forget(&self, grant_id: GrantId) {
        self.current().retain(|_, ending| {
            ending.copies.remove(&grant_id);
            !ending.copies.is_empty()
        });
    }
}
