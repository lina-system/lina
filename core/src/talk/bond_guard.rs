// SPDX-License-Identifier: LicenseRef-LINA-Module-1.1
//! Pre-send `bond_reply` guard wiring `memory::bonds` into the #1953 delivery boundary (lina#179).
//!
//! Because `Point::BondReply` carries a fixed default of `"ok"`, this guard requires
//! `ruling.by == By::Judge && ruling.answer == "ok"` before letting a reply through. Any `cruel`
//! or `unheld` verdict retries the turn once with the mood and inner layer omitted (`attempt == 0 -> Retry`,
//! `attempt >= 1 -> HoldBack`), and any fallback verdict returns `CheckOutcome::Unavailable` so
//! nothing streams unchecked.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::json;

use super::presend::{Boundary, CheckOutcome, DraftReply, NeedsCheck, SafePath, TurnContext};
use crate::application::affection;
use crate::application::context::{self, Clock};
use crate::memory::bonds::OWNER_PERSON_ID;
use crate::model::Magpie;
use crate::platform::models::judge::{Asker, By, Case, Judge, Model, Point};
use crate::platform::settings;
use crate::store::{AgentId, Store, StoreError};
use crate::world::switch;

/// Supplies the held lines the agent has already admitted, which a reply may not say again.
pub trait InnerStateReader: Send + Sync {
    fn admitted_for<'a>(
        &'a self,
        agent: &'a AgentId,
        person: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<String>, StoreError>> + Send + 'a>>;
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
        // Check only social replies and extra turns (`application::context::reply_is_checked`), even when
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
                    if !switch::is_enabled(tx).await? {
                        return Ok(None);
                    }
                    let state = affection::read(tx, &turn.agent, OWNER_PERSON_ID, now).await?;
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
            let Ok(admitted) = self.inner.admitted_for(&turn.agent, OWNER_PERSON_ID).await else {
                return CheckOutcome::Unavailable;
            };
            // The retry was written without the mood, so it may not show it.
            let mood_json = match &state.mood {
                Some(mood) if turn.attempt == 0 => json!({
                    "name": mood.name.as_str(),
                    "strength": mood.strength.as_str(),
                    "about": mood.about.as_deref().unwrap_or(""),
                }),
                _ => serde_json::Value::Null,
            };
            let facts = json!({
                "reply": draft.joined(),
                "mood": mood_json,
                "inner": turn.held_lines,
                "admitted": admitted,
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
