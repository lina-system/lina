use std::time::Duration;

use chrono::{DateTime, Utc};
use serde_json::Value;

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
    #[error("That question is not waiting for a reply now, so yours changed nothing.")]
    Settled,
    #[error(
        "I can no longer tell which card that message shows, so your reply changed nothing. Please answer on the card \
         in the app."
    )]
    UnknownCard,
    /// A 5xx, which like no answer leaves open whether the core took the message.
    #[error("the core failed: {0}")]
    CoreFailed(String),
    #[error("the core keeps failing, and it may or may not have your message")]
    KeepsFailing,
    #[error("the core did not confirm the stop, and the answer may still be running")]
    StopFails,
    #[error("the core's answer broke off")]
    CutOff,
    #[error("the core has your message, but its turn ended without an answer")]
    Unanswered,
    #[error("the answer broke off: {}", in_words(.cause, .resets.as_ref()))]
    Failure {
        cause: String,
        resets: Option<DateTime<Utc>>,
    },
    #[error("receipts file: {0}")]
    Receipts(#[from] std::io::Error),
}

fn in_words(cause: &str, resets: Option<&DateTime<Utc>>) -> String {
    if let ("limit", Some(at)) = (cause, resets) {
        return format!(
            "the usage limit is reached until {}",
            at.format("%Y-%m-%d %H:%M UTC")
        );
    }
    match cause {
        "refused" => "the model refused the request",
        "unreachable" => "the model could not be reached",
        "limit" => "the usage limit is reached",
        "ended_early" => "the model stopped in the middle",
        "repeated" => "the same call kept repeating",
        "store" => "the conversation could not be saved",
        other => other,
    }
    .to_owned()
}

impl Error {
    /// Why a turn failed, as the core's `error` event and the message in its history both tell it.
    pub(crate) fn failure(told: &Value) -> Self {
        Self::Failure {
            cause: told["cause"].as_str().unwrap_or_default().to_owned(),
            resets: told["resets_at"]
                .as_i64()
                .and_then(|at| DateTime::from_timestamp(at, 0)),
        }
    }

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
