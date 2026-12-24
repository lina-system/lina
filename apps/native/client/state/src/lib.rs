// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What a native LINA app shows, as plain owned data.
//!
//! This crate has no network, file system, clock, thread or async code, so it builds for every target of the apps.
//! [`ClientState`] is the whole of it. The layer around it (`lina-native-client`):
//!
//! 1. passes socket messages to [`ClientState::ingest_change`],
//! 2. runs what [`ClientState::begin_reads`] asks for and hands each answer to [`ClientState::ingest`] or
//!    [`ClientState::fail`],
//! 3. lets the UI take batched changes with [`ClientState::drain_changes`] and look at the state again.
#![warn(missing_docs)]

mod change;
mod conversation;
mod freshness;
mod id;
mod item;
mod read;
mod resource;
mod state;
mod talk;

pub use change::{Change, ChangeEvent, ChangeMessage, EventSource};
pub use conversation::{Conversation, ConversationKey, SavedConversation};
pub use freshness::{LoadStatus, ReadFailure, ReadId};
pub use id::{AgentId, Cursor, ItemId, MessageId};
pub use item::{
    Agent, AgentList, AnsweredBy, Approval, ApprovalDecision, ApprovalWords, Goal, GoalWait, Item, ItemDetail,
    ItemList, ItemState, OpenedBy, Todo,
};
pub use read::{Payload, Read, ReadRequest};
pub use state::{ClientState, Connection, Snapshot};
pub use talk::{
    FailureCause, Message, MessagePart, MessageState, PartialReply, Question, QuestionState, Role, TalkPage,
};
