// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Conversations and their turns.

mod drafts;
mod thread;

/// The event of `contracts/openapi/talk.yaml` that opens every reply stream.
pub const STARTED_EVENT: &str = "talk.started";

/// Public operations available to the app API.
pub mod sdk {
    pub use crate::STARTED_EVENT;
    pub use crate::drafts::{Draft, Drafts, Place};
    pub use crate::thread::{Alert, Promise, Report, Thread, Turn, TurnId, TurnState};
}
