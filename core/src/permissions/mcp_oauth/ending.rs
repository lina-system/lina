//! What the core keeps of a sign-in it ended: when, and what is still left to do. The tokens themselves are gone.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::store::{GrantKey, GrantRecord};

/// How long the list of connections names an ended sign-in, in seconds. Provisional: 30 days.
const LISTED_FOR: i64 = 30 * 24 * 60 * 60;

/// How a sign-in was ended. It stays in the grant's file, beside the emptied tokens, until the account is signed in
/// again.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    /// The same for all sign-ins that one act ended.
    pub id: Uuid,
    pub at: i64,
    /// When the access token expires at the provider; None when the provider gave no lifetime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_expires_at: Option<i64>,
    /// What the provider answered when it was asked to revoke the old access; None while it was not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoke: Option<Revocation>,
    /// What came of trying the old access, None before the first try has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    pub at: i64,
    pub outcome: Revoked,
    /// Whether a check ran after it. The times are in seconds and cannot tell.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checked: bool,
}

/// The provider's answer to a revocation, from the best to the worst. A sign-in with several copies of old access has
/// the worst of their answers.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Revoked {
    /// It took the request, which it also does for a token it does not know.
    Taken,
    /// The same request cannot succeed later.
    Refused,
    /// It did not decide, so the request can be repeated.
    Failed,
}

/// One try of the old access. It holds nothing the server said.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub at: i64,
    pub outcome: Outcome,
    /// Why nothing was found out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<Why>,
    /// Whether a refused token had expired by then anyway; None when the provider gave no lifetime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expired: Option<bool>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Refused,
    Accepted,
    Unchecked,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// Refused, but the core could not use the entry's headers, so the request lacked them.
    EntryChanged,
    Unreachable,
    /// The address may not be asked: it is not HTTPS, or a public name leads to a private address.
    Blocked,
    /// An answer that says nothing about the token.
    Unclear,
}

impl Ended {
    pub(crate) fn revoked(&self) -> Option<Revoked> {
        self.revoke.as_ref().map(|revoke| revoke.outcome)
    }

    /// Whether the old access can be tried, while the core holds it.
    pub(crate) fn can_check(&self, held: bool) -> bool {
        held && match self.check.as_ref().map(|check| check.outcome) {
            None | Some(Outcome::Unchecked) => true,
            // A server can hear of a revocation later than the provider.
            Some(Outcome::Accepted) => self.revoked() == Some(Revoked::Taken),
            Some(Outcome::Refused) => false,
        }
    }

    /// Whether the provider can be asked to revoke the old access. `revocable` says that the core holds it, may still
    /// ask, and knows where.
    pub(crate) fn can_revoke(&self, revocable: bool) -> bool {
        revocable && matches!(self.revoked(), None | Some(Revoked::Failed))
    }

    /// What is left to do. Nothing only after a revocation that the provider took and a later check that proves it.
    pub(crate) fn remaining(&self, held: bool, revocable: bool) -> Vec<&'static str> {
        let revoke = self.can_revoke(revocable);
        let proved = self.revoked() == Some(Revoked::Taken)
            && self.revoke.as_ref().is_some_and(|revoke| revoke.checked)
            && self.check.as_ref().is_some_and(|check| {
                check.outcome == Outcome::Refused && check.expired == Some(false)
            });
        [
            ("revoke", revoke),
            ("check", self.can_check(held)),
            ("at_provider", !revoke && !proved),
        ]
        .into_iter()
        .filter_map(|(step, left)| left.then_some(step))
        .collect()
    }
}

/// The ended sign-ins the list still names: none whose agent is signed in to the account again, under whatever
/// registration, and none for longer than [`LISTED_FOR`].
pub(crate) fn listed<'a>(
    grants: impl IntoIterator<Item = &'a GrantRecord>,
    signed_in: &[GrantKey],
    now: i64,
) -> Vec<&'a GrantRecord> {
    let again = |key: &GrantKey| {
        signed_in.iter().any(|other| {
            other.agent == key.agent && other.route == key.route && other.account == key.account
        })
    };
    grants
        .into_iter()
        .filter(|grant| {
            grant
                .ended
                .as_ref()
                .is_some_and(|ended| now.saturating_sub(ended.at) < LISTED_FOR)
        })
        .filter(|grant| !again(&grant.key))
        .collect()
}
