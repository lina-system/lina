// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Place {
    Conversation(u64),
    Goal(u64),
}

pub struct Draft {
    pub text: String,
    pub position: usize,
    pub version: u64,
}

#[derive(Default)]
enum Session {
    #[default]
    SignedOut,
    Active(u64),
    Denied(u64),
}

/// One device keeps only the current account's drafts.
#[derive(Default)]
pub struct Drafts {
    session: Session,
    entries: BTreeMap<Place, Draft>,
}

impl Drafts {
    pub fn sign_in(&mut self, account: u64) {
        if !matches!(self.session, Session::Active(id) | Session::Denied(id) if id == account) {
            self.entries.clear();
        }
        self.session = Session::Active(account);
    }

    pub fn deny_token(&mut self) {
        if let Session::Active(id) = self.session {
            self.session = Session::Denied(id);
        }
    }

    pub fn logout(&mut self) {
        *self = Self::default();
    }

    pub fn save(&mut self, author: u64, place: Place, draft: Draft) -> bool {
        if !matches!(self.session, Session::Active(id) if id == author) {
            return false;
        }
        self.entries.insert(place, draft);
        true
    }

    pub fn restore(
        &self,
        place: Place,
        can_read: impl FnOnce(u64, Place) -> bool,
    ) -> Option<&Draft> {
        let Session::Active(id) = self.session else {
            return None;
        };
        self.entries.get(&place).filter(|_| can_read(id, place))
    }
}
