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

pub(crate) fn checked(text: String) -> Result<String, InvalidId> {
    if text.is_empty() || text.trim() != text || text.chars().any(char::is_control) {
        return Err(InvalidId);
    }
    Ok(text)
}

macro_rules! id {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            pub fn new(text: impl Into<String>) -> Result<Self, InvalidId> {
                checked(text.into()).map(Self)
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
    /// A person the owner knows, or who uses LINA with the owner.
    PersonId,
    /// A group of people. A right of the group is not a right of each member.
    GroupId,
    /// One agent. It stays the same through a new name or persona.
    AgentId,
}
