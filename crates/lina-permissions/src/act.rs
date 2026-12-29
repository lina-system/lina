// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! An act outside LINA, exactly as it will go out.

use std::collections::BTreeSet;

use crate::id::{AccountId, AgentId, MaterialClass, ProjectId, RecipientId, TargetId, TaskId};

/// The SHA-256 of a text or a file, which the caller computes from what will be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ContentDigest(pub [u8; 32]);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Attachment {
    pub name: String,
    /// The media type, such as `application/pdf`.
    pub mime: String,
    pub digest: ContentDigest,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ActKind {
    /// A message or a file to named recipients. The only kind an agent may be entrusted with.
    Send,
    Publish,
    /// A payment, an order or a subscription.
    Spend,
    /// Something no backup brings back.
    Irreversible,
}

/// In whose name an act goes out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Voice {
    Owner,
    /// The agent of the act, from an account of its own.
    Agent,
}

/// What the owner's delegation is compared with. The core reads it from the artifact's record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Material {
    pub project: ProjectId,
    pub class: MaterialClass,
    /// Whether this exact version is marked final.
    pub is_final: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutwardAct {
    pub kind: ActKind,
    pub task: TaskId,
    /// The agent that is responsible for the task now.
    pub agent: AgentId,
    pub voice: Voice,
    pub account: AccountId,
    pub target: TargetId,
    pub recipients: BTreeSet<RecipientId>,
    /// Empty for a message without one.
    pub subject: String,
    /// Covers everything the person reads on the card, an amount included.
    pub body: ContentDigest,
    pub attachments: Vec<Attachment>,
    pub material: Option<Material>,
}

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
