//! Turn failure cause (client-visible) and detail text (kept on talk.turns.error and core log, lina#1720).

use std::time::SystemTime;

use crate::store::{self, StoreError};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    Refused,
    Unreachable,
    Limit { resets: Option<SystemTime> },
    EndedEarly,
    Repeated,
    Store,
}

impl Cause {
    pub fn name(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Unreachable => "unreachable",
            Self::Limit { .. } => "limit",
            Self::EndedEarly => "ended_early",
            Self::Repeated => "repeated",
            Self::Store => "store",
        }
    }

    pub fn resets(self) -> Option<SystemTime> {
        match self {
            Self::Limit { resets } => resets,
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct Failure {
    pub cause: Cause,
    pub text: String,
}

/// What the core keeps of a provider's refusal of a request (HTTP 400 or 413). The message of such a refusal can
/// repeat what the request held, so only its size is kept, with the status and whether the request was too long.
pub fn refusal(status: u16, too_long: bool, message: &str) -> String {
    let why = if too_long { " as too long" } else { "" };
    format!(
        "HTTP {status}: the provider refused the request{why}; its message of {} characters is not kept",
        message.chars().count()
    )
}

impl Failure {
    pub fn store(error: StoreError) -> Self {
        Self {
            cause: Cause::Store,
            text: store::stored(error),
        }
    }
}
