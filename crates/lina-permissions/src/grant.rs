// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Who may change what is allowed.

use std::fmt;

use crate::id::AgentId;

/// Who asks for a change to what is allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asker {
    /// The owner, on the card of this one question in an authenticated client. An ordinary reply
    /// is not one.
    OwnerCard,
    Agent(AgentId),
    /// A message, a page, a file or the output of a tool.
    Outside,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantError {
    /// Only the owner's own card gives or withdraws a permission.
    NotOwner,
    /// The id was used before. Reusing it would bring back what was closed.
    Taken,
    Unknown,
    ProjectEnded,
}

impl fmt::Display for GrantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            GrantError::NotOwner => "only the owner gives or withdraws a permission",
            GrantError::Taken => "this id was used before",
            GrantError::Unknown => "there is no permission with this id",
            GrantError::ProjectEnded => "the project has ended",
        })
    }
}

impl std::error::Error for GrantError {}

pub(crate) fn owner_only(by: &Asker) -> Result<(), GrantError> {
    match by {
        Asker::OwnerCard => Ok(()),
        Asker::Agent(_) | Asker::Outside => Err(GrantError::NotOwner),
    }
}
