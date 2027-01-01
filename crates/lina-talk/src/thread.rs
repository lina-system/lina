// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::{BTreeMap, btree_map::Entry};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnId {
    thread: u64,
    index: usize,
}

impl TurnId {
    /// The place of the turn among the turns of its thread.
    pub fn index(self) -> usize {
        self.index
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum TurnState {
    Pending {
        deadline: u64,
    },
    Answered(String),
    Superseded {
        answer: Option<String>,
    },
    /// The reply to the turn `into` answers this request too.
    Joined {
        into: TurnId,
    },
    TimedOut,
    Interrupted,
}

pub struct Turn {
    pub id: TurnId,
    pub request: String,
    pub state: TurnState,
}

impl Turn {
    fn is_pending(&self) -> bool {
        matches!(self.state, TurnState::Pending { .. })
    }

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

/// Several turns may be pending. Each gets one answer of its own. All times use the caller's clock.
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

    /// Takes the place of the turn before it, if that still waits for its answer.
    pub fn start(&mut self, request: &str, deadline: u64) -> TurnId {
        if let Some(turn) = self.turns.last_mut().filter(|turn| turn.is_pending()) {
            turn.state = TurnState::Superseded { answer: None };
        }
        self.queue(request, deadline)
    }

    /// Waits behind the turns that are pending already.
    pub fn queue(&mut self, request: &str, deadline: u64) -> TurnId {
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

    /// The turn whose answer counts for `id`.
    pub fn opener(&self, id: TurnId) -> TurnId {
        match self.get(id) {
            Some(Turn {
                state: TurnState::Joined { into },
                ..
            }) => *into,
            _ => id,
        }
    }

    /// The turns that the answer to `opener` covers, oldest first and with itself.
    pub fn members(&self, opener: TurnId) -> impl Iterator<Item = &Turn> {
        self.turns.iter().filter(move |turn| {
            turn.id == opener || turn.state == TurnState::Joined { into: opener }
        })
    }

    /// Everything that the answer to `opener` has to cover, in the order it was asked.
    pub fn request(&self, opener: TurnId) -> String {
        let requests: Vec<_> = self.members(opener).map(|turn| &*turn.request).collect();
        requests.join("\n")
    }

    /// The answer to `into` covers `id` from here on. What had joined `id` comes along.
    pub fn join(&mut self, id: TurnId, into: TurnId) -> bool {
        if id == into || !self.is_pending(self.opener(id)) || !self.is_pending(into) {
            return false;
        }
        self.turns[id.index].state = TurnState::Joined { into };
        self.hand_over(id, into);
        true
    }

    /// A joined turn gets an answer of its own again. What had joined with it comes along.
    pub fn reopen(&mut self, id: TurnId) -> bool {
        let opener = self.opener(id);
        if opener == id {
            return false;
        }
        // Work on it has not begun, so no time runs yet.
        self.turns[id.index].state = TurnState::Pending { deadline: u64::MAX };
        self.hand_over(opener, id);
        true
    }

    /// A joined turn is not asked any more, and the others go on without it.
    pub fn leave(&mut self, id: TurnId) -> bool {
        if self.opener(id) == id {
            return false;
        }
        self.turns[id.index].state = TurnState::Interrupted;
        true
    }

    fn hand_over(&mut self, opener: TurnId, into: TurnId) {
        let joined = TurnState::Joined { into: opener };
        for turn in self.turns.iter_mut().filter(|turn| turn.state == joined) {
            turn.state = TurnState::Joined { into };
        }
    }

    /// The time for the answer counts from the moment that work on it begins.
    pub fn begin(&mut self, id: TurnId, until: u64) -> bool {
        match self.pending(id) {
            Some(Turn {
                state: TurnState::Pending { deadline },
                ..
            }) => {
                *deadline = until;
                true
            }
            _ => false,
        }
    }

    /// Changes a request that has no answer yet.
    pub fn reword(&mut self, id: TurnId, request: &str) -> bool {
        if !self.is_pending(self.opener(id)) {
            return false;
        }
        self.turns[id.index].request = request.into();
        true
    }

    /// A correction targets the latest request and preserves its invalidated answer. The other
    /// requests of that answer still hold, so the answer to the correction covers them.
    pub fn correct(&mut self, id: TurnId, request: &str, deadline: u64) -> Option<TurnId> {
        self.turns.last().filter(|turn| turn.id == id)?;
        let opener = self.opener(id);
        let state = &mut self.turns[opener.index].state;
        let answer = match state {
            TurnState::Answered(answer) => Some(Some(std::mem::take(answer))),
            TurnState::Pending { .. } => Some(None),
            _ => None,
        };
        if opener != id || answer.is_some() {
            self.turns[id.index].state = TurnState::Superseded {
                answer: answer.flatten(),
            };
        }
        let new = self.queue(request, deadline);
        if opener != id {
            self.turns[opener.index].state = TurnState::Joined { into: new };
        }
        self.hand_over(opener, new);
        Some(new)
    }

    fn get(&self, id: TurnId) -> Option<&Turn> {
        self.turns.get(id.index).filter(|turn| turn.id == id)
    }

    pub fn is_pending(&self, id: TurnId) -> bool {
        self.get(id).is_some_and(Turn::is_pending)
    }

    fn pending(&mut self, id: TurnId) -> Option<&mut Turn> {
        let turn = self.turns.get_mut(id.index)?;
        (turn.id == id && turn.is_pending()).then_some(turn)
    }

    pub fn answer(&mut self, id: TurnId, now: u64, text: &str) -> bool {
        let Some(turn) = self.pending(id) else {
            return false;
        };
        if turn.expire(now) {
            return false;
        }
        turn.state = TurnState::Answered(text.into());
        true
    }

    pub fn expire(&mut self, id: TurnId, now: u64) -> bool {
        self.pending(id).is_some_and(|turn| turn.expire(now))
    }

    /// Close an unfinished reply without claiming external actions stopped.
    pub fn interrupt(&mut self, id: TurnId) -> bool {
        let Some(turn) = self.pending(id) else {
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
