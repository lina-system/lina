//! Pre-send check boundary for conversation replies (lina#1953).
//!
//! When a turn needs a pre-send check (such as `bond_reply` in #179 or `quarrel_leak` in #181),
//! no answer fragment, in-progress history text, session line, notice, or completion event reaches
//! the client or store before the check passes.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use uuid::Uuid;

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

/// Pluggable pre-send boundary implemented by consuming checks (#179, #181).
pub trait Boundary: Send + Sync {
    /// Returns true when replies for `turn` must be buffered until [`Self::check`] passes.
    fn needs_check(&self, turn: &TurnContext) -> bool;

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

struct HeldReportsState {
    active: bool,
    reports: Vec<PendingReport>,
}

/// Buffers `report` tool publications so neither the report row, pointing message, nor outgoing
/// receipt is persisted or emitted before a pre-send check passes (lina#1953).
#[derive(Clone)]
pub struct HeldReports(Arc<Mutex<HeldReportsState>>);

impl HeldReports {
    pub fn new(active: bool) -> Self {
        Self(Arc::new(Mutex::new(HeldReportsState {
            active,
            reports: Vec::new(),
        })))
    }

    fn state(&self) -> MutexGuard<'_, HeldReportsState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_active(&self) -> bool {
        self.state().active
    }

    pub fn set_active(&self, active: bool) {
        self.state().active = active;
    }

    pub fn push_if_active(&self, report: PendingReport) -> bool {
        let mut state = self.state();
        if !state.active {
            return false;
        }
        state.reports.push(report);
        true
    }

    pub fn has_pending(&self) -> bool {
        !self.state().reports.is_empty()
    }

    pub fn draft_texts(&self) -> Vec<String> {
        self.state()
            .reports
            .iter()
            .map(PendingReport::draft_text)
            .collect()
    }

    pub fn take_all(&self) -> Vec<PendingReport> {
        std::mem::take(&mut self.state().reports)
    }

    pub fn discard(&self) {
        self.state().reports.clear();
    }
}

/// Default boundary used when no consuming pre-send check applies; turns stream unchanged.
pub struct Disabled;

impl Boundary for Disabled {
    fn needs_check(&self, _turn: &TurnContext) -> bool {
        false
    }

    fn check<'a>(
        &'a self,
        _turn: &'a TurnContext,
        _draft: &'a DraftReply,
    ) -> Pin<Box<dyn Future<Output = CheckOutcome> + Send + 'a>> {
        Box::pin(async { CheckOutcome::Unavailable })
    }
}
