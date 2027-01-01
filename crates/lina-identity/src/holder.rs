// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Whose record it is, and who is asking.

use crate::account::Account;
use crate::evidence::EvidenceGrade;
use crate::id::{AgentId, GroupId, PersonId};

/// Whom a record belongs to. A group and its members are different holders.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Holder {
    /// The person this LINA belongs to.
    Owner,
    /// A connected person.
    Person(PersonId),
    Group(GroupId),
}

/// Where a request or a statement came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Actor {
    /// A registered, authenticated client of the owner.
    Owner,
    Agent(AgentId),
    /// A message from an outside account. It stays outside material when the account is linked to
    /// the owner, because a link says whose account it is and not who typed the message.
    External(Account),
}

impl Actor {
    /// The highest grade that evidence from here can have.
    pub fn grade(&self) -> EvidenceGrade {
        match self {
            Actor::Owner => EvidenceGrade::Owner,
            Actor::Agent(_) => EvidenceGrade::Agent,
            Actor::External(_) => EvidenceGrade::External,
        }
    }

    /// Refuses everyone but the owner, an account linked to the owner too.
    pub(crate) fn owner_or<E>(&self, refused: E) -> Result<(), E> {
        match self {
            Actor::Owner => Ok(()),
            Actor::Agent(_) | Actor::External(_) => Err(refused),
        }
    }
}
