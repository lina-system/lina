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
