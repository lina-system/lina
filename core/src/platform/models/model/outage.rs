//! Whether the gateway can serve the embedding index now (lina#1072). Embedding is the one capability of the core
//! pinned to a model: another model's vectors cannot stand in, so while its model does not answer the core runs
//! degraded and says so.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tokio::sync::watch;

use super::{Cause, Index, ModelError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Unreachable,
    UnknownModel,
    OtherModel,
    WrongWidth,
}

impl Reason {
    /// None for a text too long for the model: the model itself answered.
    fn of(error: &ModelError) -> Option<Self> {
        match error {
            ModelError::TooLong { .. } => None,
            ModelError::Width { .. } => Some(Self::WrongWidth),
            ModelError::OtherModel { .. } => Some(Self::OtherModel),
            ModelError::Final {
                cause: Cause::Refused,
                ..
            } => Some(Self::UnknownModel),
            ModelError::Final { .. } | ModelError::Retry { .. } => Some(Self::Unreachable),
        }
    }
}

/// One entry of `degraded` in `GET /api/lina/status/checks`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Degraded {
    pub capability: &'static str,
    pub model: String,
    pub reason: Reason,
    pub since: f64,
}

#[derive(Clone)]
struct Outage {
    index: Index,
    reason: Reason,
    since: SystemTime,
}

/// The outage of the index in use, if any; every clone of a client shares it.
#[derive(Clone)]
pub(super) struct Outages(Arc<watch::Sender<Option<Outage>>>);

impl Default for Outages {
    fn default() -> Self {
        Self(Arc::new(watch::Sender::new(None)))
    }
}

impl Outages {
    /// Takes in how one request to `index` ended.
    pub(super) fn note<T>(&self, index: &Index, ended: &Result<T, ModelError>) {
        let reason = match ended {
            Ok(_) => return self.clear_if(|out| out == index),
            Err(error) => Reason::of(error),
        };
        let Some(reason) = reason else { return };
        self.0.send_if_modified(|now| {
            let since = match now {
                Some(out) if out.index == *index && out.reason == reason => return false,
                Some(out) if out.index == *index => out.since,
                _ => SystemTime::now(),
            };
            *now = Some(Outage {
                index: index.clone(),
                reason,
                since,
            });
            true
        });
    }

    /// Drops the outage of an index that is no longer the served one.
    pub(super) fn serving(&self, index: &Index) {
        self.clear_if(|out| out != index);
    }

    fn clear_if(&self, over: impl FnOnce(&Index) -> bool) {
        self.0.send_if_modified(|now| {
            let ends = now.as_ref().is_some_and(|out| over(&out.index));
            if ends {
                *now = None;
            }
            ends
        });
    }

    /// Whether to send no stored text to `index` until a check finds it well: the gateway answers, but not with it.
    /// An unreachable one is asked again on every pass.
    pub(super) fn stops(&self, index: &Index) -> bool {
        self.0
            .borrow()
            .as_ref()
            .is_some_and(|out| out.index == *index && out.reason != Reason::Unreachable)
    }

    pub(super) fn holds(&self, index: &Index) -> bool {
        self.0
            .borrow()
            .as_ref()
            .is_some_and(|out| out.index == *index)
    }

    pub(super) fn degraded(&self) -> Vec<Degraded> {
        self.0
            .borrow()
            .iter()
            .map(|out| Degraded {
                capability: "embedding",
                model: out.index.model.clone(),
                reason: out.reason,
                since: out
                    .since
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64(),
            })
            .collect()
    }

    /// Returns once there is an outage (`true`) or none (`false`).
    pub(super) async fn until(&self, out: bool) {
        let mut changes = self.0.subscribe();
        // `self` holds the sender, so the wait cannot fail.
        let _ = changes.wait_for(|now| now.is_some() == out).await;
    }
}
