mod magpie;
mod stream;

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

/// Why a call failed, redacted and capped; safe to store and to show.
#[derive(Debug)]
pub struct ModelError {
    pub message: String,
}

pub trait Model: Send + Sync {
    fn complete(
        &self,
        request: Request<'_>,
        text: tokio::sync::mpsc::Sender<String>,
    ) -> impl Future<Output = Result<Completion, ModelError>> + Send;
}
