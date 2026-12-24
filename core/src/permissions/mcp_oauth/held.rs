//! The old access of ended sign-ins, held in memory for a short time so the core can try whether it still works and the
//! owner can have the provider revoke it. No route reads it, and it is never written to disk. Nothing here has `Debug`,
//! since all of it is secret.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::Value;
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

use super::ending::Revoked;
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

/// The tokens of one sign-in, with the client that got them.
#[derive(Clone)]
pub(super) struct Issued {
    pub(super) record: GrantRecord,
    /// What the provider answered when it was asked to revoke them.
    pub(super) revoked: Option<Revoked>,
}

/// The old access of one grant.
struct Kept {
    /// The ending it is part of.
    ending: Uuid,
    access: OldAccess,
    revoked: Option<Revoked>,
    /// Sign-ins whose tokens came after the ending. No one ever used them, so they are only revoked, never tried.
    late: Vec<Issued>,
    until: Instant,
    /// The same moment on the wall clock, because the other clock can stand still while the machine sleeps.
    until_at: i64,
}

/// The grants that are signed in and that a revocation of the old access of an ending could end.
struct Again {
    by: HashSet<GrantId>,
    /// The stored grants could not be read, so others can be signed in too. No sign-out lifts the mark then.
    unread: bool,
    until: Instant,
    until_at: i64,
}

impl Again {
    /// The mark of the ending that `kept` is part of. It lasts at least as long as that copy.
    fn of<'a>(again: &'a mut HashMap<Uuid, Self>, kept: &Kept) -> &'a mut Self {
        let mark = again.entry(kept.ending).or_insert_with(|| Self {
            by: HashSet::new(),
            unread: false,
            until: kept.until,
            until_at: kept.until_at,
        });
        mark.until = mark.until.max(kept.until);
        mark.until_at = mark.until_at.max(kept.until_at);
        mark
    }
}

#[derive(Default)]
struct State {
    /// At most one for each grant, each with its own end.
    copies: HashMap<GrantId, Kept>,
    /// By ending. It outlasts the copies, so the core can still say why it does not revoke.
    again: HashMap<Uuid, Again>,
    /// How many sign-ins were ended so far.
    sign_outs: u64,
}

/// The lock is taken last and never held across an await.
#[derive(Default)]
pub(super) struct Held(Mutex<State>);

impl Held {
    /// What is still held now.
    fn current(&self) -> MutexGuard<'_, State> {
        let mut held = self.0.lock().expect("held lock");
        let State { copies, again, .. } = &mut *held;
        let (now, at) = (Instant::now(), now_epoch_secs());
        copies.retain(|_, kept| now < kept.until && at < kept.until_at);
        again.retain(|ending, again| {
            (now < again.until && at < again.until_at)
                || copies.values().any(|kept| kept.ending == *ending)
        });
        held
    }

    /// Holds `access` as part of `ending`. A copy of the same sign-in stays, with its end: the file a repeat finds can
    /// be older than it. A copy of another sign-in is replaced.
    pub(super) fn keep(self: &Arc<Self>, ending: Uuid, access: OldAccess) {
        let mut held = self.current();
        if held
            .copies
            .get(&access.record.grant_id)
            .is_some_and(|kept| kept.access.record.sign_in == access.record.sign_in)
        {
            return;
        }
        let until = Instant::now() + HELD_FOR;
        let kept = Kept {
            ending,
            access,
            revoked: None,
            late: Vec::new(),
            until,
            until_at: now_epoch_secs().saturating_add(HELD_FOR.as_secs() as i64),
        };
        held.copies.insert(kept.access.record.grant_id, kept);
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
            .copies
            .get(&grant_id)
            .filter(|kept| kept.ending == ending)
            .map(|kept| kept.access.clone())
    }

    /// Everything the provider can be asked to revoke of this grant, the access that was used first.
    pub(super) fn issued(&self, ending: Uuid, grant_id: GrantId) -> Vec<Issued> {
        let held = self.current();
        let kept = held.copies.get(&grant_id);
        kept.filter(|kept| kept.ending == ending)
            .into_iter()
            .flat_map(|kept| {
                let used = Issued {
                    record: kept.access.record.clone(),
                    revoked: kept.revoked,
                };
                std::iter::once(used).chain(kept.late.iter().cloned())
            })
            .collect()
    }

    /// Notes what the provider answered for `asked`. A copy that was replaced meanwhile is another one and stays as it
    /// is.
    pub(super) fn revoked(&self, grant_id: GrantId, asked: &[Issued]) {
        let mut held = self.current();
        let Some(kept) = held.copies.get_mut(&grant_id) else {
            return;
        };
        for one in asked {
            if kept.access.record == one.record {
                kept.revoked = one.revoked;
            }
            for late in &mut kept.late {
                if late.record == one.record {
                    late.revoked = one.revoked;
                }
            }
        }
    }

    /// Whether the core holds old access of this grant that it may ask the provider to revoke.
    pub(super) fn revocable(&self, ending: Uuid, grant_id: GrantId) -> bool {
        !self.made_again(ending)
            && self
                .issued(ending, grant_id)
                .iter()
                .any(|one| one.record.revocation_endpoint.is_some())
    }

    /// Whether a sign-in was made since `ending` that a revocation could end too.
    pub(super) fn made_again(&self, ending: Uuid) -> bool {
        self.current().again.contains_key(&ending)
    }

    /// The ending that holds a copy of this grant.
    pub(super) fn ending_of(&self, grant_id: GrantId) -> Option<Uuid> {
        self.current().copies.get(&grant_id).map(|kept| kept.ending)
    }

    /// Takes the tokens of a refresh that was still running when the sign-in of `refreshed` ended.
    pub(super) fn renew(&self, refreshed: &GrantRecord, tokens: TokenPair) {
        let mut held = self.current();
        let kept = held
            .copies
            .get_mut(&refreshed.grant_id)
            .filter(|kept| kept.access.record.sign_in == refreshed.sign_in);
        if let Some(kept) = kept {
            kept.access.record.tokens = tokens;
        }
    }

    /// Adds a sign-in that ended before its tokens came. Returns the ending it is now part of and the sign-in that was
    /// used; None when no old access of the grant is held.
    pub(super) fn add_late(&self, record: GrantRecord) -> Option<(Uuid, GrantRecord)> {
        let mut held = self.current();
        let kept = held.copies.get_mut(&record.grant_id)?;
        kept.late.push(Issued {
            record,
            revoked: None,
        });
        Some((kept.ending, kept.access.record.clone()))
    }

    pub(super) fn sign_outs(&self) -> u64 {
        self.current().sign_outs
    }

    /// Marks `ending`, which a late sign-in joined, for the `others` that are signed in as the same client. They were
    /// read from the store after `sign_outs` was; None when they could not be read. Returns the grants of the copies
    /// in the ending if it was marked, and None when a sign-in was ended since, because it can be one of `others`.
    pub(super) fn shared(
        &self,
        ending: Uuid,
        others: Option<&HashSet<GrantId>>,
        sign_outs: u64,
    ) -> Option<Vec<GrantId>> {
        let mut held = self.current();
        if held.sign_outs != sign_outs {
            return None;
        }
        let mut left = Vec::new();
        if others.is_some_and(HashSet::is_empty) {
            return Some(left);
        }
        let State { copies, again, .. } = &mut *held;
        for (grant_id, kept) in copies.iter().filter(|(_, kept)| kept.ending == ending) {
            let mark = Again::of(again, kept);
            match others {
                Some(others) => mark.by.extend(others),
                None => mark.unread = true,
            }
            left.push(*grant_id);
        }
        Some(left)
    }

    /// Drops the copy of a grant that was signed in again as `record`, and marks every ending whose revocation could end
    /// that sign-in: `before`, the one the grant had until then, and those that hold access of the same client. Returns
    /// the grants of the copies that are left in marked endings.
    pub(super) fn signed_in(&self, record: &GrantRecord, before: Option<Uuid>) -> Vec<GrantId> {
        let mut held = self.current();
        let State { copies, again, .. } = &mut *held;
        for (grant_id, kept) in copies.iter() {
            let mut records = std::iter::once(&kept.access.record)
                .chain(kept.late.iter().map(|late| &late.record));
            let endangers = *grant_id == record.grant_id
                || before == Some(kept.ending)
                || records.any(|old| old.same_client(record));
            if endangers {
                Again::of(again, kept).by.insert(record.grant_id);
            }
        }
        copies.remove(&record.grant_id);
        copies
            .iter()
            .filter(|(_, kept)| again.contains_key(&kept.ending))
            .map(|(grant_id, _)| *grant_id)
            .collect()
    }

    /// A sign-in that is ended again needs no protection from a revocation. Its file must have been written by
    /// then, or the write must have failed.
    pub(super) fn signed_out(&self, grant_id: GrantId) {
        let mut held = self.current();
        held.sign_outs += 1;
        held.again.retain(|_, again| {
            again.by.remove(&grant_id);
            again.unread || !again.by.is_empty()
        });
    }

    pub(super) fn forget(&self, ending: Uuid, grant_id: GrantId) {
        self.current()
            .copies
            .retain(|id, kept| *id != grant_id || kept.ending != ending);
    }
}
