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

impl Failure {
    pub fn store(error: StoreError) -> Self {
        Self {
            cause: Cause::Store,
            text: store::stored(error),
        }
    }
}
