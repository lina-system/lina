// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! How a call to a part outside the core can fail.

use std::fmt;

/// The four ways a backend call can go wrong. Each asks for another reaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// Understood and declined. The same request is declined again.
    Refused,
    /// Nothing happened. The same request can work later.
    Transient,
    /// A part the core cannot work without has stopped.
    DependencyDown,
    /// It may have happened. Nobody repeats it to find out.
    OutcomeUnknown,
}

impl FaultKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Transient => "transient",
            Self::DependencyDown => "dependency_down",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub kind: FaultKind,
    pub message: String,
}

impl Fault {
    pub fn new(kind: FaultKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.code(), self.message)
    }
}

impl std::error::Error for Fault {}
