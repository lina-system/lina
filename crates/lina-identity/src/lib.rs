// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! People, agents, assignments and account links.
//!
//! These are rules without storage. The caller says who asks ([`sdk::Actor`]) after it has
//! authenticated the request, and keeps the result.

mod account;
mod agent;
mod evidence;
mod holder;
mod id;

/// Public operations available to the app API.
pub mod sdk {
    pub use crate::account::{Account, Answer, LinkError, Proposal, Roster, Sign};
    pub use crate::agent::{Agent, AgentError, Agents};
    pub use crate::evidence::{Evidence, EvidenceError, EvidenceGrade};
    pub use crate::holder::{Actor, Holder};
    pub use crate::id::{AgentId, GroupId, InvalidId, PersonId};
}
