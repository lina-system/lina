// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Names of records, checked once when they are made.

use std::fmt;

/// The text was empty, had space around it or held a control character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidId;

impl fmt::Display for InvalidId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an id needs text, without space around it or control characters")
    }
}

impl std::error::Error for InvalidId {}

macro_rules! id {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn new(text: impl Into<String>) -> Result<Self, InvalidId> {
                let text = text.into();
                if text.is_empty() || text.trim() != text || text.chars().any(char::is_control) {
                    return Err(InvalidId);
                }
                Ok(Self(text))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    )+};
}

id! {
    AgentId,
    /// An account of an outside service that something is sent from.
    AccountId,
    ProjectId,
    /// The task of a goal. It stays the same when another agent or run takes the work over.
    TaskId,
    /// Where an act lands: a mailbox service, a room, a repository, a payee.
    TargetId,
    RecipientId,
    /// A class of material the owner names, such as the final guides of a project.
    MaterialClass,
    ApprovalId,
    DelegationId,
    RepositoryId,
}
