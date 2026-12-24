//! Device observations, their provenance, expiry, and withdrawal.
//!
//! A source is a row of [`sources`], [`writer`] has the one writer of each kind of source, and [`coverage`] records
//! when a source really collected. Nothing here sends, replies or marks anything read.

pub mod coverage;
pub mod outside;
pub mod sources;
pub mod writer;

use chrono::{DateTime, SubsecRound as _, Utc};

use crate::store::StoreError;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("no such capture source")]
    Missing,
    #[error("the instance {0} is registered as another source")]
    Taken(String),
    /// The request breaks a rule. The message never repeats captured text.
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

impl From<tokio_postgres::Error> for CaptureError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Store(error.into())
    }
}

fn invalid(message: impl Into<String>) -> CaptureError {
    CaptureError::Invalid(message.into())
}

/// Cut to the store's microseconds, so a time compares equal to itself once it is stored.
pub fn time(name: &str, value: &str) -> Result<DateTime<Utc>, CaptureError> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.to_utc().trunc_subsecs(6))
        .map_err(|_| invalid(format!("{name} must be an RFC 3339 time with a time zone")))
}
