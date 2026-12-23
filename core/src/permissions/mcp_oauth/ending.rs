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
    /// What came of trying the old access, None before the first try has ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Check>,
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
    /// Whether the old access can be tried, while the core holds it.
    pub(crate) fn can_check(&self, held: bool) -> bool {
        held && self
            .check
            .as_ref()
            .is_none_or(|check| check.outcome == Outcome::Unchecked)
    }

    /// What is left to do.
    pub(crate) fn remaining(&self, held: bool) -> Vec<&'static str> {
        let check = self.can_check(held).then_some("check");
        // Only the owner can do this one: the core asked the provider for nothing.
        check.into_iter().chain(["at_provider"]).collect()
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
