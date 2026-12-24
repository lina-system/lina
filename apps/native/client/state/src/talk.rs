// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Messages of a conversation, as the core's history holds them (`contracts/openapi/talk.yaml`).
//!
//! A value this build does not know reads as `Other`, so a newer core does not blank the conversation.

use serde::{Deserialize, Serialize};

use crate::{AgentId, ApprovalWords, MessageId};

/// One page of a conversation (`AgentTalkHistory`), oldest message first.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct TalkPage {
    /// The agent whose conversation it is.
    pub agent: AgentId,
    /// The messages.
    pub messages: Vec<Message>,
    /// What to ask for the messages before this page with. Absent when there are none.
    pub next_before: Option<MessageId>,
    /// What the agent has written of a reply it has not finished.
    #[serde(default)]
    pub reply: Vec<PartialReply>,
}

/// A part of a reply that is still being written.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PartialReply {
    /// The id of the part.
    pub id: String,
    /// The text so far.
    pub content: String,
}

/// One entry of a conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Its id.
    pub id: MessageId,
    /// Who wrote it, or what card it is.
    pub role: Role,
    /// The whole text, with what the core added to the owner's words.
    pub content: String,
    /// On the owner's message: only what they typed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Unix seconds.
    pub timestamp: Option<f64>,
    /// How far the turn this message opened is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<MessageState>,
    /// Why the turn failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<FailureCause>,
    /// The agent message this one answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<MessageId>,
    /// The owner's message goes to one of the agent's goals and opens no turn of the chat.
    #[serde(default)]
    pub to_goal: bool,
    /// The owner's pictures, files and references, in the order they were sent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<MessagePart>,
    /// The question a `clarify` card asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<Question>,
    /// What an `approval` card asks for, in the owner's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub words: Option<ApprovalWords>,
}

impl Message {
    /// The text to draw: the owner's own words where the core kept them, else the whole text.
    pub fn shown_text(&self) -> &str {
        self.text.as_deref().unwrap_or(&self.content)
    }
}

/// Who wrote a message, or what card it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The owner.
    User,
    /// The agent.
    Assistant,
    /// A question to the owner.
    Clarify,
    /// A request for the owner's approval.
    Approval,
    /// A role this build does not know.
    #[serde(other)]
    Other,
}

/// How far the turn a message opened is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageState {
    /// It waits for an earlier turn.
    Queued,
    /// The agent works on it.
    Running,
    /// It ended.
    Complete,
    /// It failed. The message's `cause` says why.
    Failed,
    /// It was stopped.
    Interrupted,
    /// A state this build does not know.
    #[serde(other)]
    Other,
}

/// Why a turn failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCause {
    /// The model refused the request.
    Refused,
    /// The model could not be reached.
    Unreachable,
    /// A usage limit was hit.
    Limit,
    /// The reply ended before it was whole.
    EndedEarly,
    /// The turn repeated itself.
    Repeated,
    /// The core could not store it.
    Store,
    /// A cause this build does not know.
    #[serde(other)]
    Other,
}

/// Something the owner attached to a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum MessagePart {
    /// A picture.
    Image,
    /// A picture of the client's screen.
    ScreenCapture,
    /// A file.
    File {
        /// Its name.
        name: String,
        /// Its media type.
        media_type: String,
        /// Its size in bytes.
        size: u64,
    },
    /// A file of the agent, a web address or a view.
    Reference {
        /// Which of the three it is.
        kind: String,
        /// What it points to.
        target: String,
    },
    /// Text pasted from another source.
    Pasted {
        /// Where it came from.
        source: Option<String>,
        /// The start of it.
        preview: Option<String>,
    },
    /// A part this build does not know.
    #[serde(other)]
    Other,
}

/// The question of a `clarify` card.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    /// The offered answers.
    pub options: Vec<String>,
    /// The answer the agent recommends.
    pub recommend: Option<String>,
    /// Whether it still waits for an answer.
    pub state: QuestionState,
    /// The answer.
    pub answer: Option<String>,
}

/// Whether a question still waits for an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    /// It waits.
    Open,
    /// It was answered.
    Answered,
    /// It closed without an answer.
    Unanswered,
    /// A state this build does not know.
    #[serde(other)]
    Other,
}
