// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use super::message::{ChannelMessage, SourceId};

/// Why a pass is incomplete. A fixed set, so no text of a plugin or provider,
/// which may quote a credential, reaches a log or a store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassCode {
    // A plugin reports these.
    AuthExpired,
    CredentialMissing,
    GrantRefused,
    RateLimited,
    Unavailable,
    /// The plugin gave another code or none.
    Other,
    // The host finds these.
    NotStarted,
    TimedOut,
    /// The output ended before its status line.
    Truncated,
    /// Lines that do not follow the contract, or messages with impossible times.
    Malformed,
    TooLarge,
    UnsupportedVersion,
    WrongSource,
}

impl PassCode {
    /// The code whose [`as_str`](Self::as_str) this is, for a store that reads it back.
    pub fn parse(code: &str) -> Option<Self> {
        [
            Self::AuthExpired,
            Self::CredentialMissing,
            Self::GrantRefused,
            Self::RateLimited,
            Self::Unavailable,
            Self::Other,
            Self::NotStarted,
            Self::TimedOut,
            Self::Truncated,
            Self::Malformed,
            Self::TooLarge,
            Self::UnsupportedVersion,
            Self::WrongSource,
        ]
        .into_iter()
        .find(|known| known.as_str() == code)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AuthExpired => "auth_expired",
            Self::CredentialMissing => "credential_missing",
            Self::GrantRefused => "grant_refused",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::Other => "other",
            Self::NotStarted => "not_started",
            Self::TimedOut => "timed_out",
            Self::Truncated => "truncated",
            Self::Malformed => "malformed",
            Self::TooLarge => "too_large",
            Self::UnsupportedVersion => "unsupported_version",
            Self::WrongSource => "wrong_source",
        }
    }

    /// Whether only the owner can repair it, by signing in again.
    pub fn needs_sign_in(self) -> bool {
        matches!(self, Self::AuthExpired | Self::CredentialMissing)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassStatus {
    Complete,
    /// Something is missing. A plugin may report it without a message to show,
    /// when the part it could read held none.
    Partial(PassCode),
    /// Nothing was read. This never means that there are no messages.
    Failed(PassCode),
}

/// What one pass over one source brought in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginBatch {
    pub source: SourceId,
    pub messages: Vec<ChannelMessage>,
    pub status: PassStatus,
    /// Where the plugin wants to go on. Store it only together with the messages.
    pub cursor: Option<String>,
    /// Whether the plugin has more to read from `cursor` on. `None` when it does not say.
    pub has_more: Option<bool>,
    /// Items refused as malformed or with an impossible time.
    pub rejected: u64,
    /// Items dropped unread because the owner excluded their room or source.
    pub excluded: u64,
}

impl PluginBatch {
    /// A pass that read nothing.
    pub fn failed(source: SourceId, code: PassCode) -> Self {
        Self {
            source,
            messages: vec![],
            status: PassStatus::Failed(code),
            cursor: None,
            has_more: None,
            rejected: 0,
            excluded: 0,
        }
    }
}
