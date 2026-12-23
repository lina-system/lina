use std::time::Duration;

use crate::USAGE;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("{0} must be set")]
    Unset(&'static str),
    /// Never names the variable: a token put there by mistake would be printed.
    #[error("the variable --bot names for {0} must hold its bot token, <bot id>:<secret>")]
    NoToken(String),
    #[error("each --bot needs its own agent and its own bot")]
    SharedBot,
    /// Bot API URLs carry the bot token, so `without_url()` strips it before logging.
    #[error("{0}")]
    Http(reqwest::Error),
    #[error("the Bot API refused {method}: {description}")]
    Refused {
        method: &'static str,
        description: String,
    },
    #[error("the Bot API failed on {method}: {description}")]
    Failed {
        method: &'static str,
        description: String,
    },
    /// Refused by flood control: the call may be made again after this time.
    #[error("Telegram asked to wait {0:?}")]
    Flooded(Duration),
    #[error("Telegram would not hand over the file ({0})")]
    Download(reqwest::StatusCode),
    #[error("{0} took too long")]
    TimedOut(&'static str),
    #[error("the bridge could not keep the file while it downloaded: {0}")]
    Spool(std::io::Error),
    #[error("that file is larger than the 5 GiB the large-file store takes")]
    TooBig,
    #[error("the large-file store {0}")]
    Store(String),
    #[error("the core refused the message: {0}")]
    Core(String),
    /// A 5xx, which like no answer leaves open whether the core took the message.
    #[error("the core failed: {0}")]
    CoreFailed(String),
    #[error("the core keeps failing, and it may or may not have your message")]
    KeepsFailing,
    #[error("the core keeps failing, and the answer may or may not have stopped")]
    StopFails,
    #[error("the core's answer broke off")]
    CutOff,
    #[error("the core has your message, but its turn ended without an answer")]
    Unanswered,
    /// The `cause` of the core's `error` event.
    #[error("the core could not finish the answer: {}", in_words(.0))]
    Failure(String),
    #[error("receipts file: {0}")]
    Receipts(#[from] std::io::Error),
}

fn in_words(cause: &str) -> &str {
    match cause {
        "refused" => "the model refused the request",
        "unreachable" => "the model could not be reached",
        "limit" => "the usage limit is reached",
        "ended_early" => "the model stopped in the middle",
        "repeated" => "the same call kept repeating",
        "store" => "the conversation could not be saved",
        other => other,
    }
}

impl Error {
    pub(crate) fn http(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }

    /// The call certainly had no effect, so making it again repeats nothing.
    pub(crate) fn had_no_effect(&self) -> bool {
        match self {
            Self::Http(error) => error.is_connect(),
            Self::Refused { .. } => true,
            _ => false,
        }
    }
}
