// SPDX-License-Identifier: LicenseRef-LINA-Module-1.0
//! Pre-send `bond_reply` guard wiring `world::bonds` into the #1953 delivery boundary (lina#179).
//!
//! Because `Point::BondReply` carries a fixed default of `"ok"`, this guard requires
//! `ruling.by == By::Judge && ruling.answer == "ok"` before letting a reply through. Any `cruel`
//! or `unheld` verdict retries the turn once with the mood omitted (`attempt == 0 -> Retry`,
//! `attempt >= 1 -> HoldBack`), and any fallback verdict returns `CheckOutcome::Unavailable` so
//! nothing streams unchecked.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use serde_json::json;

use super::presend::{Boundary, CheckOutcome, DraftReply, SafePath, TurnContext};
use crate::platform::models::judge::{Asker, By, Case, Judge, Point};
use crate::store::{AgentId, Store};
use crate::world::bonds::{self, OWNER_PERSON_ID};
use crate::world::friendships;

/// Snapshot of held and already-admitted inner lines supplied by `#567` once wired.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InnerLines {
    pub held: Vec<String>,
    pub admitted: Vec<String>,
}

/// Supplies inner-layer held and admitted lines for `bond_reply` without coupling `talk` to a
/// specific `#567` storage layout.
pub trait InnerStateReader: Send + Sync {
    fn lines_for<'a>(
        &'a self,
        agent: &'a AgentId,
        person: &'a str,
    ) -> Pin<Box<dyn Future<Output = InnerLines> + Send + 'a>>;
}

/// Default empty inner-state reader used until `#567` attaches the persistent inner layer.
pub struct EmptyInner;

impl InnerStateReader for EmptyInner {
    fn lines_for<'a>(
        &'a self,
        _agent: &'a AgentId,
        _person: &'a str,
    ) -> Pin<Box<dyn Future<Output = InnerLines> + Send + 'a>> {
        Box::pin(async { InnerLines::default() })
    }
}

/// Clock hook enabling deterministic quiet-hours decay during tests.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Pre-send guard checking eligible social replies at `Point::BondReply`.
pub struct BondReplyBoundary {
    store: Store,
    judge: Arc<Judge>,
    inner: Arc<dyn InnerStateReader>,
    clock: Clock,
    enabled: bool,
}

impl BondReplyBoundary {
    pub fn new(
        store: Store,
        judge: Arc<Judge>,
        inner: Arc<dyn InnerStateReader>,
        enabled: bool,
    ) -> Self {
        Self {
            store,
            judge,
            inner,
            clock: Arc::new(|| DateTime::<Utc>::from(std::time::SystemTime::now())),
            enabled,
        }
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }
}

impl Boundary for BondReplyBoundary {
    fn needs_check(&self, turn: &TurnContext) -> bool {
        // Check only eligible social requests (matching `world::context::request_kind`), even when
        // no mood holds, so protected work turns are never blocked and unprovoked upset replies on
        // social turns are still caught by `bond_reply`.
        self.enabled && turn.eligible_social
    }

    fn check<'a>(
        &'a self,
        turn: &'a TurnContext,
        draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        Box::pin(async move {
            let now = (self.clock)();
            let Ok(state) = self
                .store
                .scoped(&turn.agent, async |tx| {
                    if !friendships::is_enabled(tx).await? {
                        return Ok(None);
                    }
                    bonds::read(tx, &turn.agent, OWNER_PERSON_ID, now)
                        .await
                        .map(Some)
                })
                .await
            else {
                return CheckOutcome::Unavailable;
            };
            // With World off the reply was written with no feeling to check it against.
            let Some(state) = state else {
                return CheckOutcome::Pass;
            };
            let inner = self.inner.lines_for(&turn.agent, OWNER_PERSON_ID).await;
            let mood_json = if turn.attempt > 0 {
                serde_json::Value::Null
            } else {
                match &state.mood {
                    Some(mood) => json!({
                        "name": mood.name.as_str(),
                        "strength": mood.strength.as_str(),
                        "about": mood.about.as_deref().unwrap_or(""),
                    }),
                    None => serde_json::Value::Null,
                }
            };
            let facts = json!({
                "reply": draft.joined(),
                "mood": mood_json,
                "inner": inner.held,
                "admitted": inner.admitted,
            });
            let Ok(case) = Case::fixed(Point::BondReply, facts) else {
                return CheckOutcome::Unavailable;
            };
            let asker = Asker {
                agent: Some(&turn.agent),
                turn: Some(turn.turn_id),
                goal: None,
            };
            let ruling = self.judge.decide(&case, asker).await;
            // Fixed default on `bond_reply` is "ok", so only an authentic judge verdict may pass.
            if ruling.by != By::Judge {
                return CheckOutcome::Unavailable;
            }
            match ruling.answer.as_str() {
                "ok" => CheckOutcome::Pass,
                "cruel" | "unheld" => {
                    if turn.attempt == 0 {
                        CheckOutcome::Retry
                    } else {
                        CheckOutcome::SafePath(SafePath::HoldBack)
                    }
                }
                _ => CheckOutcome::Unavailable,
            }
        })
    }

    fn unavailable(&self, _turn: &TurnContext) -> SafePath {
        SafePath::HoldBack
    }
}
