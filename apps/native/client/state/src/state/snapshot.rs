// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What is kept of the state for the next start.

use serde::{Deserialize, Serialize};

use super::ClientState;
use crate::resource::Resource;
use crate::{Agent, Change, Conversation, Cursor, Item, SavedConversation};

/// What is kept for the next start. It holds everything up to its cursor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    cursor: Cursor,
    agents: Vec<Agent>,
    items: Vec<Item>,
    conversation: Option<SavedConversation>,
}

impl ClientState {
    /// The state as it was saved. It reads only what the core says changed since.
    pub fn restore(snapshot: Snapshot) -> Self {
        let mut state = Self {
            cursor: Some(snapshot.cursor),
            agents: Resource::restored(snapshot.agents),
            items: Resource::restored(snapshot.items),
            conversation: snapshot.conversation.map(Conversation::restore),
            ..Self::new()
        };
        for change in [Change::Agents, Change::Items, Change::Conversation] {
            state.note(change);
        }
        state
    }

    /// What to keep for the next start. None while the lists are behind the cursor.
    pub fn snapshot(&self) -> Option<Snapshot> {
        Some(Snapshot {
            cursor: self.cursor.clone()?,
            agents: self.agents.settled()?.clone(),
            items: self.items.settled()?.clone(),
            conversation: self.conversation.as_ref().and_then(Conversation::save),
        })
    }
}
