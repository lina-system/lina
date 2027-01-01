// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Shared types, work contracts and the core protocols for nodes and Telegram.

use std::{fmt, str::FromStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmptyId;

impl fmt::Display for EmptyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("identifier cannot be blank")
    }
}

impl std::error::Error for EmptyId {}

macro_rules! ids {
    ($($name:ident),+) => {$(
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, EmptyId> {
                let value = value.into();
                // IDs are opaque. Trimming could merge two distinct keys.
                if value.trim().is_empty() { Err(EmptyId) } else { Ok(Self(value)) }
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl FromStr for $name {
            type Err = EmptyId;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    )+};
}

ids!(
    GoalId,
    StepId,
    RunId,
    NodeId,
    AgentId,
    ConversationId,
    ApprovalId,
    OnceKey
);

/// Numeric release triple. Ordering alone does not establish compatibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProtocolVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl fmt::Display for ProtocolVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

impl FromStr for ProtocolVersion {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        const INVALID: &str = "expected a canonical major.minor.patch version";
        let mut fields = s.split('.');
        let mut next = || fields.next().ok_or(INVALID)?.parse().map_err(|_| INVALID);
        let version = Self {
            major: next()?,
            minor: next()?,
            patch: next()?,
        };
        if version.to_string() != s {
            return Err(INVALID);
        }
        Ok(version)
    }
}

pub mod backend;
pub mod channels;
pub mod delivery;
pub mod digest;
pub mod fault;
pub mod goals;
pub mod hex;
pub mod json;
pub mod node;
pub mod outward;
pub mod uuid;
