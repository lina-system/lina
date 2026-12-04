//! Why a turn failed: a cause from a fixed set, which is all the client is told, and the failure's own text, which
//! stays with the turn (memory.turns.error) and in the core's log (lina#1720).

use std::time::SystemTime;

use crate::store::StoreError;
use crate::turn;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The model refused the request.
    Refused,
    /// The model could not be reached.
    Unreachable,
    /// A usage limit; `resets` is when it lifts, when known.
    Limit { resets: Option<SystemTime> },
    /// The reply ended early.
    EndedEarly,
    /// The core could not store or read the turn.
    Store,
}

impl Cause {
    /// The name the talk route and memory.turns.cause give it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Unreachable => "unreachable",
            Self::Limit { .. } => "limit",
            Self::EndedEarly => "ended_early",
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

impl Failure {
    /// A store error, reported to the core's log.
    pub fn store(error: StoreError) -> Self {
        Self {
            cause: Cause::Store,
            text: turn::stored(error),
        }
    }
}
