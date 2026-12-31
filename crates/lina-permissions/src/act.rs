// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Who may send in whose name.

pub use lina_contract::outward::{ActKind, Attachment, ContentDigest, Material, OutwardAct, Voice};

use crate::id::{AccountId, AgentId};

/// Who controls an outside account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Controller {
    Owner,
    Agent(AgentId),
}

/// Asks the provider of an account who controls it. An act names its sender, and that name proves
/// nothing until this confirms it.
pub trait Accounts {
    /// `None` when the provider does not confirm anyone, or cannot be asked.
    fn controller(&self, account: &AccountId) -> Option<Controller>;
}
