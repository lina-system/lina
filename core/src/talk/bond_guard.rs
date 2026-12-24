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

use serde_json::json;

use super::presend::{Boundary, CheckOutcome, DraftReply, NeedsCheck, SafePath, TurnContext};
use crate::model::Magpie;
use crate::platform::models::judge::{Asker, By, Case, Judge, Model, Point};
use crate::platform::settings;
use crate::store::{AgentId, Store};
use crate::world::bonds::{self, OWNER_PERSON_ID};
use crate::world::context::{self, Clock};
use crate::world::friendships;

/// Held and already-admitted lines of the inner layer, supplied by `#567` once wired. `held` is only what the inner
/// text of the request carries; held lines rendered outside it come with the attempt ([`TurnContext::held_lines`]).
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

/// Pre-send guard checking replies to the person at `Point::BondReply`.
pub struct BondReplyBoundary {
    store: Store,
    gateway: Arc<Magpie>,
    inner: Arc<dyn InnerStateReader>,
    clock: Clock,
}

impl BondReplyBoundary {
    pub fn new(
        store: Store,
        gateway: Arc<Magpie>,
        inner: Arc<dyn InnerStateReader>,
        clock: Clock,
    ) -> Self {
        Self {
            store,
            gateway,
            inner,
            clock,
        }
    }
}

impl Boundary for BondReplyBoundary {
    fn needs_check<'a>(&'a self, turn: &'a TurnContext) -> NeedsCheck<'a> {
        // Check only social replies and extra turns (`world::context::reply_is_checked`), even when
        // no mood holds, so protected work turns are never blocked and unprovoked upset replies
        // are still caught by `bond_reply`. An unheld attempt gets no private feeling
        // (`FeelingScope::Unchecked`), so a failed read here streams a reply without any.
        Box::pin(async move {
            turn.checked
                && self
                    .store
                    .scoped(&turn.agent, async |tx| context::feeling_is_live(tx).await)
                    .await
                    .unwrap_or_else(|error| {
                        crate::store::report(&error);
                        false
                    })
        })
    }

    fn check<'a>(
        &'a self,
        turn: &'a TurnContext,
        draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        Box::pin(async move {
            let now = (self.clock)();
            let Ok(read) = self
                .store
                .scoped(&turn.agent, async |tx| {
                    if !friendships::is_enabled(tx).await? {
                        return Ok(None);
                    }
                    let state = bonds::read(tx, &turn.agent, OWNER_PERSON_ID, now).await?;
                    Ok(Some((state, settings::judge_model(tx).await?)))
                })
                .await
            else {
                return CheckOutcome::Unavailable;
            };
            // With World off the reply was written with no feeling to check it against.
            let Some((state, model)) = read else {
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
            let mut held = turn.held_lines.clone();
            if turn.eligible_social {
                held.extend(inner.held);
            }
            let facts = json!({
                "reply": draft.joined(),
                "mood": mood_json,
                "inner": held,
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
            let model = model.map(|choice| Model {
                id: choice.model,
                effort: choice.reasoning_effort,
            });
            let ruling = Judge::new(Arc::clone(&self.gateway), model)
                .decide(&case, asker)
                .await;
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
