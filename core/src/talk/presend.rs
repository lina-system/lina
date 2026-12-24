//! Pre-send check boundary for conversation replies (lina#1953).
//!
//! When a turn needs a pre-send check (such as `bond_reply` in #179 or `quarrel_leak` in #181),
//! no answer fragment, in-progress history text, session line, notice, or completion event reaches
//! the client or store before the check passes.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

use super::NoticeId;
use super::picture::Picture;
use crate::store::AgentId;

/// Identifies the turn asking whether its reply needs a pre-send check.
#[derive(Clone, Debug)]
pub struct TurnContext {
    pub agent: AgentId,
    pub conversation: Uuid,
    pub turn_id: Uuid,
    pub message: String,
    pub routine: bool,
    pub owner_talk: bool,
    /// True only when `world::context::request_kind` classifies this turn as `EligibleSocial`.
    pub eligible_social: bool,
    /// True when the reply must pass the check: an eligible social turn, or an extra turn in the owner's talk, whose
    /// request carries no private feeling (`world::context::reply_is_checked`).
    pub checked: bool,
    /// The held lines this attempt's request carries.
    pub held_lines: Vec<String>,
    pub attempt: u32,
}

/// Complete candidate reply buffered before anything is stored or sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftReply {
    /// Non-empty assistant text segments emitted during this attempt, in order.
    pub messages: Vec<String>,
}

impl DraftReply {
    pub fn joined(&self) -> String {
        self.messages.join("\n\n")
    }
}

/// Safe fallback when a held reply cannot be delivered unchecked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SafePath {
    /// Discard the held reply and leave the turn interrupted with no stored text, notice, or receipt.
    HoldBack,
    /// Discard the held reply and store and deliver only this safe replacement message instead.
    Replace(String),
}

/// Result of running a consuming issue's pre-send check on a buffered reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckOutcome {
    /// Release the buffered reply to the store and client.
    Pass,
    /// Discard the buffered reply and re-run the turn from the clean session history.
    Retry,
    /// Discard the buffered reply and follow the consuming issue's safe path.
    SafePath(SafePath),
    /// The check could not be reached, timed out, or returned no valid verdict; never stream unchecked.
    Unavailable,
}

pub type NeedsCheck<'a> = Pin<Box<dyn Future<Output = bool> + Send + 'a>>;

/// Pluggable pre-send boundary implemented by consuming checks (#179, #181).
pub trait Boundary: Send + Sync {
    /// Returns true when replies for `turn` must be buffered until [`Self::check`] passes.
    fn needs_check<'a>(&'a self, turn: &'a TurnContext) -> NeedsCheck<'a>;

    /// Evaluates the buffered candidate reply before anything is persisted or emitted.
    fn check<'a>(
        &'a self,
        turn: &'a TurnContext,
        draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>>;

    /// Safe path followed when [`Self::check`] returns [`CheckOutcome::Unavailable`].
    /// Defaults to [`SafePath::HoldBack`] so an unchecked reply is never streamed.
    fn unavailable(&self, _turn: &TurnContext) -> SafePath {
        SafePath::HoldBack
    }
}

/// A report created by the `report` tool during a checked turn, held until the boundary passes.
pub struct PendingReport {
    pub id: String,
    pub call_id: String,
    pub title: String,
    pub summary: String,
    pub body: String,
    pub images: Vec<Picture>,
    pub line: String,
}

impl PendingReport {
    pub fn draft_text(&self) -> String {
        format!(
            "{}\n\n{}\n\n{}\n\n{}",
            self.title, self.summary, self.body, self.line
        )
    }
}

/// A view pointing card created by `view make`/`reuse` during a checked turn, held until approval.
pub struct PendingViewCard {
    pub call_id: String,
    pub view: String,
    pub title: String,
    pub line: String,
}

impl PendingViewCard {
    pub fn draft_text(&self) -> String {
        format!("{}\n\n{}", self.title, self.line)
    }
}

/// A word notice created by the `notice` tool during a checked turn, held until approval.
pub struct PendingNotice {
    pub id: NoticeId,
    pub line: String,
}

#[derive(Default)]
pub struct TakenOutputs {
    pub reports: Vec<PendingReport>,
    pub view_cards: Vec<PendingViewCard>,
    pub notices: Vec<PendingNotice>,
}

struct HeldOutputsState {
    active: bool,
    reports: Vec<PendingReport>,
    view_cards: Vec<PendingViewCard>,
    notices: Vec<PendingNotice>,
}

/// Buffers `report`, `view` pointing cards, and `notice` tool publications so no row, pointing
/// message, event, or outgoing receipt is persisted or emitted before a pre-send check passes
/// (lina#1953).
#[derive(Clone)]
pub struct HeldOutputs(Arc<Mutex<HeldOutputsState>>);

impl HeldOutputs {
    pub fn new(active: bool) -> Self {
        Self(Arc::new(Mutex::new(HeldOutputsState {
            active,
            reports: Vec::new(),
            view_cards: Vec::new(),
            notices: Vec::new(),
        })))
    }

    fn state(&self) -> MutexGuard<'_, HeldOutputsState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_active(&self) -> bool {
        self.state().active
    }

    pub fn set_active(&self, active: bool) {
        self.state().active = active;
    }

    pub fn push_report_if_active(&self, report: PendingReport) -> bool {
        let mut state = self.state();
        if !state.active {
            return false;
        }
        state.reports.push(report);
        true
    }

    pub fn push_view_card_if_active(&self, card: PendingViewCard) -> bool {
        let mut state = self.state();
        if !state.active {
            return false;
        }
        state.view_cards.push(card);
        true
    }

    pub fn push_notice_if_active(&self, notice: PendingNotice) -> bool {
        let mut state = self.state();
        if !state.active {
            return false;
        }
        state.notices.push(notice);
        true
    }

    pub fn has_pending(&self) -> bool {
        let state = self.state();
        !state.reports.is_empty() || !state.view_cards.is_empty() || !state.notices.is_empty()
    }

    pub fn draft_texts(&self) -> Vec<String> {
        let state = self.state();
        state
            .reports
            .iter()
            .map(PendingReport::draft_text)
            .chain(state.view_cards.iter().map(PendingViewCard::draft_text))
            .chain(state.notices.iter().map(|n| n.line.clone()))
            .collect()
    }

    pub fn take_all(&self) -> TakenOutputs {
        let mut state = self.state();
        TakenOutputs {
            reports: std::mem::take(&mut state.reports),
            view_cards: std::mem::take(&mut state.view_cards),
            notices: std::mem::take(&mut state.notices),
        }
    }

    pub fn discard(&self) {
        let mut state = self.state();
        state.reports.clear();
        state.view_cards.clear();
        state.notices.clear();
    }
}

/// Default boundary used when no consuming pre-send check applies; turns stream unchanged.
pub struct Disabled;

impl Boundary for Disabled {
    fn needs_check<'a>(&'a self, _turn: &'a TurnContext) -> NeedsCheck<'a> {
        Box::pin(async { false })
    }

    fn check<'a>(
        &'a self,
        _turn: &'a TurnContext,
        _draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        Box::pin(async { CheckOutcome::Unavailable })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_outputs_buffers_view_cards_in_draft_and_discards_cleanly() {
        let outputs = HeldOutputs::new(true);
        assert!(outputs.push_view_card_if_active(PendingViewCard {
            call_id: "v1".to_owned(),
            view: "view_1".to_owned(),
            title: "Harbor board".to_owned(),
            line: "Open the harbor board.".to_owned(),
        }));
        assert!(outputs.has_pending());
        assert_eq!(
            outputs.draft_texts(),
            vec!["Harbor board\n\nOpen the harbor board.".to_owned()]
        );
        outputs.discard();
        assert!(!outputs.has_pending());
        assert!(outputs.draft_texts().is_empty());

        outputs.set_active(false);
        assert!(!outputs.push_view_card_if_active(PendingViewCard {
            call_id: "v2".to_owned(),
            view: "view_2".to_owned(),
            title: "Second board".to_owned(),
            line: "Open it.".to_owned(),
        }));
        assert!(!outputs.has_pending());
    }
}
