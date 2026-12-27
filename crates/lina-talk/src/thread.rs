// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::{BTreeMap, btree_map::Entry};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnId {
    thread: u64,
    index: usize,
}

#[derive(Debug, Eq, PartialEq)]
pub enum TurnState {
    Pending { deadline: u64 },
    Answered(String),
    Superseded { answer: Option<String> },
    TimedOut,
    Interrupted,
}

pub struct Turn {
    pub id: TurnId,
    pub request: String,
    pub state: TurnState,
}

impl Turn {
    fn expire(&mut self, now: u64) -> bool {
        if !matches!(self.state, TurnState::Pending { deadline } if now >= deadline) {
            return false;
        }
        self.state = TurnState::TimedOut;
        true
    }
}

/// A recurring promise has a distinct occurrence at each agreed time.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Promise {
    pub id: u64,
    pub due: u64,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Alert {
    Pending,
    Suppressed,
    Claimed,
}

pub struct Report {
    pub text: String,
    pub alert: Alert,
}

/// Only the last turn may be pending. All times use the caller's clock.
pub struct Thread {
    id: u64,
    turns: Vec<Turn>,
    reports: BTreeMap<Promise, Report>,
}

impl Thread {
    pub fn new(id: u64) -> Self {
        Self {
            id,
            turns: Vec::new(),
            reports: BTreeMap::new(),
        }
    }

    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    pub fn start(&mut self, request: &str, deadline: u64) -> TurnId {
        if let Some(turn) = self.pending() {
            turn.state = TurnState::Superseded { answer: None };
        }
        let id = TurnId {
            thread: self.id,
            index: self.turns.len(),
        };
        self.turns.push(Turn {
            id,
            request: request.into(),
            state: TurnState::Pending { deadline },
        });
        id
    }

    /// A correction targets the latest request and preserves its invalidated answer.
    pub fn correct(&mut self, id: TurnId, request: &str, deadline: u64) -> Option<TurnId> {
        let turn = self.turns.last_mut().filter(|turn| turn.id == id)?;
        if let TurnState::Answered(answer) = &mut turn.state {
            turn.state = TurnState::Superseded {
                answer: Some(std::mem::take(answer)),
            };
        }
        Some(self.start(request, deadline))
    }

    fn pending(&mut self) -> Option<&mut Turn> {
        self.turns
            .last_mut()
            .filter(|turn| matches!(turn.state, TurnState::Pending { .. }))
    }

    pub fn answer(&mut self, id: TurnId, now: u64, text: &str) -> bool {
        let Some(turn) = self.pending().filter(|turn| turn.id == id) else {
            return false;
        };
        if turn.expire(now) {
            return false;
        }
        turn.state = TurnState::Answered(text.into());
        true
    }

    pub fn expire(&mut self, now: u64) -> bool {
        self.turns.last_mut().is_some_and(|turn| turn.expire(now))
    }

    /// On recovery, close an unfinished reply without claiming external actions stopped.
    pub fn interrupt(&mut self) -> bool {
        let Some(turn) = self.pending() else {
            return false;
        };
        turn.state = TurnState::Interrupted;
        true
    }

    pub fn reports(&self) -> &BTreeMap<Promise, Report> {
        &self.reports
    }

    pub fn record(&mut self, promise: Promise, now: u64, text: &str, notify: bool) -> bool {
        if now < promise.due {
            return false;
        }
        let Entry::Vacant(slot) = self.reports.entry(promise) else {
            return false;
        };
        slot.insert(Report {
            text: text.into(),
            alert: if notify {
                Alert::Pending
            } else {
                Alert::Suppressed
            },
        });
        true
    }

    /// Check current settings per delivery. Silenced alerts never build up for later.
    pub fn take_alert(
        &mut self,
        promise: Promise,
        allowed: impl FnOnce(Promise) -> bool,
    ) -> Option<&str> {
        let report = self.reports.get_mut(&promise)?;
        if report.alert != Alert::Pending {
            return None;
        }
        if !allowed(promise) {
            report.alert = Alert::Suppressed;
            return None;
        }
        report.alert = Alert::Claimed;
        Some(&report.text)
    }
}
