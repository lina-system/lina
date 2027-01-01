// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Access decisions and grants.
//!
//! These are rules without storage. The core fills in an act from its own records, never from
//! what a model says of it, and calls [`sdk::Outbox`] in the transaction that stores the result.

mod approval;
mod commit_author;
mod delegation;
mod grant;
mod outbox;
mod receipt;

use lina_contract::outward::id;

/// Public operations available to the app API.
pub mod sdk {
    pub use crate::approval::{ApprovalState, SingleUseApproval};
    pub use crate::commit_author::{Commit, CommitAuthors, PushRefusal, WorkerBot};
    pub use crate::delegation::{Delegation, DelegationState, Scope};
    pub use crate::grant::{Asker, GrantError};
    pub use crate::id::*;
    pub use crate::outbox::{Blocked, Outbox};
    pub use crate::receipt::{
        ActKey, ActionReceipt, Attempt, Authority, ReceiptError, ReceiptState, ReceiverCheck,
        Report,
    };
    pub use lina_contract::outward::{
        Accounts, ActKind, Attachment, ContentDigest, Controller, Finding, Material, OutwardAct,
        Voice,
    };
}
