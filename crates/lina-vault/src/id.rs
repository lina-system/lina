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
    /// The person whose vault an item is in.
    PersonId,
    AgentId,
    /// The task a sign-in is for.
    TaskId,
    /// Names a credential. It is not the account's name and says nothing about its value.
    CredentialId,
    GrantId,
}
