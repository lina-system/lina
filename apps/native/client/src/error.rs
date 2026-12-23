// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Why a call to the core failed.

use std::error::Error;

/// Why a call to the core failed. A refused token and a core that does not answer are never the same case.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// 401 from the core: the token is missing, wrong or revoked, or a pairing code is wrong or used. Trying again does
    /// not help. A 401 from something in front of the core is [`Refused`](Self::Refused).
    #[error("the core does not accept this token or code")]
    Unauthorized,
    /// No answer came. Whether the core took a write is unknown, and a message may be sent again as it is.
    #[error("the core did not answer")]
    Unreachable(#[source] Box<dyn Error + Send + Sync>),
    /// The core, or something in front of it, answered with an error.
    #[error("the core refused the request with {status} {code}")]
    Refused {
        /// The HTTP status.
        status: u16,
        /// The core's name for the reason, such as `unknown_agent`. Empty when the answer was not the core's.
        code: String,
        /// The core's sentence about it.
        message: String,
    },
    /// The core let the message in but did not keep it: the turn it was to join was stopped or failed.
    #[error("the core gave the message up")]
    GivenUp,
    /// The answer does not follow the contract this build was made for.
    #[error("this build cannot read the core's answer")]
    Contract(#[source] Box<dyn Error + Send + Sync>),
}

impl ApiError {
    /// The address is left out, because the one of the events socket holds a ticket.
    pub(crate) fn unreachable(error: reqwest::Error) -> Self {
        Self::Unreachable(Box::new(error.without_url()))
    }

    pub(crate) fn contract(error: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self::Contract(error.into())
    }
}
