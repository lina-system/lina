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
    /// The headers of the server's entry when the sign-in ended. None when the core could not use that entry.
    pub(super) headers: Option<Value>,
}

/// The old access of one grant.
struct Kept {
    /// The ending it is part of.
    ending: Uuid,
    access: OldAccess,
    until: Instant,
    /// The same moment on the wall clock, because the other clock can stand still while the machine sleeps.
    until_at: i64,
}

/// At most one copy for each grant, each with its own end. The lock is taken last and never held across an await.
#[derive(Default)]
pub(super) struct Held(Mutex<HashMap<GrantId, Kept>>);

impl Held {
    /// What is still held now.
    fn current(&self) -> MutexGuard<'_, HashMap<GrantId, Kept>> {
        let mut held = self.0.lock().expect("held lock");
        let (now, at) = (Instant::now(), now_epoch_secs());
        held.retain(|_, kept| now < kept.until && at < kept.until_at);
        held
    }

    /// Holds `access` as part of `ending`. A copy of the same sign-in stays, with its end: the file a repeat finds can
    /// be older than it. A copy of another sign-in is replaced.
    pub(super) fn keep(self: &Arc<Self>, ending: Uuid, access: OldAccess) {
        let mut held = self.current();
        if held
            .get(&access.record.grant_id)
            .is_some_and(|kept| kept.access.record.sign_in == access.record.sign_in)
        {
            return;
        }
        let until = Instant::now() + HELD_FOR;
        let kept = Kept {
            ending,
            access,
            until,
            until_at: now_epoch_secs().saturating_add(HELD_FOR.as_secs() as i64),
        };
        held.insert(kept.access.record.grant_id, kept);
        let held = Arc::downgrade(self);
        tokio::spawn(async move {
            sleep_until(until).await;
            if let Some(held) = held.upgrade() {
                drop(held.current());
            }
        });
    }

    pub(super) fn get(&self, ending: Uuid, grant_id: GrantId) -> Option<OldAccess> {
        self.current()
            .get(&grant_id)
            .filter(|kept| kept.ending == ending)
            .map(|kept| kept.access.clone())
    }

    /// The ending that holds a copy of this grant.
    pub(super) fn ending_of(&self, grant_id: GrantId) -> Option<Uuid> {
        self.current().get(&grant_id).map(|kept| kept.ending)
    }

    /// Takes the tokens of a refresh that was still running when the sign-in of `refreshed` ended.
    pub(super) fn renew(&self, refreshed: &GrantRecord, tokens: TokenPair) {
        let mut held = self.current();
        let kept = held
            .get_mut(&refreshed.grant_id)
            .filter(|kept| kept.access.record.sign_in == refreshed.sign_in);
        if let Some(kept) = kept {
            kept.access.record.tokens = tokens;
        }
    }

    pub(super) fn forget(&self, grant_id: GrantId) {
        self.current().remove(&grant_id);
    }
}
