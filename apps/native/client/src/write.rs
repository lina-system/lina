// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app sends to the core.

use lina_native_state::{AgentId, Approval, MessageId};
use serde::Serialize;
use uuid::Uuid;

/// A message of the owner. It keeps the id it was made with, so sending the same value again never posts it twice.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct OutgoingMessage {
    id: Uuid,
    parts: [TextPart; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    expected_agent: Option<AgentId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to: Option<MessageId>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    after_this: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename = "text")]
struct TextPart {
    text: String,
}

impl OutgoingMessage {
    /// A new message with what the owner typed.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            parts: [TextPart { text: text.into() }],
            expected_agent: None,
            reply_to: None,
            after_this: false,
        }
    }

    /// To a goal: names the agent it was shown with. The core refuses the message if another agent has the goal now.
    #[must_use]
    pub fn expecting(mut self, agent: AgentId) -> Self {
        self.expected_agent = Some(agent);
        self
    }

    /// Answers one message of the agent.
    #[must_use]
    pub fn replying_to(mut self, message: MessageId) -> Self {
        self.reply_to = Some(message);
        self
    }

    /// Waits for the running turn to end instead of joining it.
    #[must_use]
    pub fn after_this_turn(mut self) -> Self {
        self.after_this = true;
        self
    }

    /// The id its entry has in the history of `agent` (`SentMessageId` in `contracts/openapi/talk.yaml`), so the app
    /// knows a message that arrived although its answer was lost.
    pub fn id_in_history(&self, agent: &AgentId) -> MessageId {
        MessageId::new(format!("agent:{}:{}", agent.as_str(), self.id.simple()))
    }

    /// The typed text, to put back in the text field when sending failed.
    pub fn text(&self) -> &str {
        let [part] = &self.parts;
        &part.text
    }
}

/// The owner's answer to a to-do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Answer {
    /// One of the offered answers. For an approval card use [`Answer::approval`].
    Option {
        /// The answer, as offered.
        option: String,
        /// The action that was shown.
        #[serde(skip_serializing_if = "Option::is_none")]
        action: Option<String>,
        /// The target that was shown.
        #[serde(skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// The version of the target that was shown.
        #[serde(skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
        /// The decision that was shown.
        #[serde(skip_serializing_if = "Option::is_none")]
        decision_id: Option<i64>,
    },
    /// The owner's own words. Empty ticks off a to-do that is `endable`.
    Text {
        /// The words.
        text: String,
    },
}

impl Answer {
    /// One of the offered answers of a question.
    pub fn option(option: impl Into<String>) -> Self {
        Self::Option {
            option: option.into(),
            action: None,
            target: None,
            revision: None,
            decision_id: None,
        }
    }

    /// The owner's own words.
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }

    /// Approves or rejects exactly what the card showed. The core refuses it if the request changed since.
    pub fn approval(shown: &Approval, approve: bool) -> Self {
        Self::Option {
            option: if approve { "approve" } else { "reject" }.to_owned(),
            action: shown.action.clone(),
            target: Some(shown.target.clone()),
            revision: shown.revision.clone(),
            decision_id: shown.decision.as_ref().map(|decision| decision.id),
        }
    }
}

/// A to-do the owner adds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NewItem {
    /// What to do.
    pub text: String,
    /// The agent that keeps it, or the core's choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<AgentId>,
    /// The day it is due, as `YYYY-MM-DD`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_knows_the_id_the_contract_gives_it() {
        let mut message = OutgoingMessage::new("hi");
        message.id = Uuid::parse_str("0B9D1F8E-6A52-4C1E-9D3B-7F2A4C5E8B10").unwrap();
        assert_eq!(
            message.id_in_history(&AgentId::new("alpha")).as_str(),
            "agent:alpha:0b9d1f8e6a524c1e9d3b7f2a4c5e8b10"
        );
    }
}
