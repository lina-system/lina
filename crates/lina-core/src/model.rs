mod magpie;
mod stream;

use std::time::Duration;

pub use magpie::Magpie;

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub model: &'a str,
    /// The turn's `reasoning_effort` column; the table's CHECK already validated it.
    pub effort: &'a str,
    /// Sent as the `session-id` header.
    pub conversation: &'a str,
    pub system: &'a str,
    pub messages: &'a [Message],
}

pub struct Completion {
    /// Everything sent on the channel, concatenated.
    pub text: String,
    /// Magpie's last `usage` object, as it sent it.
    pub usage: Option<serde_json::Value>,
}

/// Why a call failed; the message is redacted and capped, safe to store and to show.
#[derive(Debug)]
pub enum ModelError {
    /// No text reached the caller. The loop may call again.
    Retry {
        after: Option<Duration>,
        message: String,
    },
    Final {
        message: String,
    },
}

impl ModelError {
    pub fn into_message(self) -> String {
        match self {
            Self::Retry { message, .. } | Self::Final { message } => message,
        }
    }
}

pub trait Model: Send + Sync {
    fn complete(
        &self,
        request: Request<'_>,
        text: tokio::sync::mpsc::Sender<String>,
    ) -> impl Future<Output = Result<Completion, ModelError>> + Send;
}
