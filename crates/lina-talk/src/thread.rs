// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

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
    /// The opener and the place of every joined turn, so nothing has to read the whole thread.
    joined: BTreeSet<(usize, usize)>,
    reports: BTreeMap<Promise, Report>,
}

impl Thread {
    pub fn new(id: u64) -> Self {
        Self {
            id,
            turns: Vec::new(),
            joined: BTreeSet::new(),
            reports: BTreeMap::new(),
        }
    }

    pub fn turns(&self) -> &[Turn] {
        &self.turns
    }

    /// Takes the place of the turn before it, if that still waits for its answer.
    pub fn start(&mut self, request: &str, deadline: u64) -> TurnId {
        if let Some(last) = self.turns.last() {
            self.settle(last.id, TurnState::Superseded { answer: None });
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
        self.get(opener).into_iter().flat_map(|turn| {
            let at = turn.id.index;
            let joined = |from, to| self.joined.range(from..to).map(|&(_, i)| &self.turns[i]);
            let earlier = joined((at, 0), (at, at));
            earlier.chain([turn]).chain(joined((at, at), (at + 1, 0)))
        })
    }

    /// Everything that the answer to `opener` has to cover, in the order it was asked.
    pub fn request(&self, opener: TurnId) -> String {
        let requests: Vec<_> = self.members(opener).map(|turn| &*turn.request).collect();
        requests.join("\n")
    }

    /// The answer to `into` covers `id` from here on. What had joined `id` comes along.
    pub fn join(&mut self, id: TurnId, into: TurnId) -> bool {
        let open = self.is_pending(id) || self.opener(id) != id;
        if id == into || !open || !self.is_pending(into) {
            return false;
        }
        self.set(id.index, TurnState::Joined { into });
        self.hand_over(id, into);
        true
    }

    /// A joined turn gets an answer of its own again.
    pub fn reopen(&mut self, id: TurnId) -> bool {
        // Work on it has not begun, so no time runs yet.
        self.part(id, TurnState::Pending { deadline: u64::MAX })
    }

    /// A joined turn is not asked any more, and the others go on without it.
    pub fn leave(&mut self, id: TurnId) -> bool {
        self.part(id, TurnState::Interrupted)
    }

    fn part(&mut self, id: TurnId, state: TurnState) -> bool {
        let joined = self.opener(id) != id;
        if joined {
            self.set(id.index, state);
        }
        joined
    }

    fn hand_over(&mut self, opener: TurnId, into: TurnId) {
        let joined = self.joined.range((opener.index, 0)..(opener.index + 1, 0));
        for (_, turn) in joined.copied().collect::<Vec<_>>() {
            self.set(turn, TurnState::Joined { into });
        }
    }

    /// Every change of a state comes through here, so `joined` always agrees with it.
    fn set(&mut self, turn: usize, state: TurnState) {
        let old = std::mem::replace(&mut self.turns[turn].state, state);
        // First the old place, because a turn can join the same opener again.
        if let TurnState::Joined { into } = old {
            self.joined.remove(&(into.index, turn));
        }
        if let TurnState::Joined { into } = self.turns[turn].state {
            self.joined.insert((into.index, turn));
        }
    }

    /// The time for the answer counts from the moment that work on it begins.
    pub fn begin(&mut self, id: TurnId, until: u64) -> bool {
        self.settle(id, TurnState::Pending { deadline: until })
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
        let (open, answer) = match &mut self.turns[opener.index].state {
            TurnState::Answered(answer) => (true, Some(std::mem::take(answer))),
            state => (matches!(state, TurnState::Pending { .. }), None),
        };
        if opener != id || open {
            self.set(id.index, TurnState::Superseded { answer });
        }
        let new = self.queue(request, deadline);
        if opener != id {
            self.set(opener.index, TurnState::Joined { into: new });
        }
        self.hand_over(opener, new);
        Some(new)
    }

    fn get(&self, id: TurnId) -> Option<&Turn> {
        self.turns.get(id.index).filter(|turn| turn.id == id)
    }

    pub fn is_pending(&self, id: TurnId) -> bool {
        let state = self.get(id).map(|turn| &turn.state);
        matches!(state, Some(TurnState::Pending { .. }))
    }

    fn settle(&mut self, id: TurnId, state: TurnState) -> bool {
        let pending = self.is_pending(id);
        if pending {
            self.set(id.index, state);
        }
        pending
    }

    pub fn answer(&mut self, id: TurnId, now: u64, text: &str) -> bool {
        !self.expire(id, now) && self.settle(id, TurnState::Answered(text.into()))
    }

    pub fn expire(&mut self, id: TurnId, now: u64) -> bool {
        let state = self.get(id).map(|turn| &turn.state);
        let due = matches!(state, Some(TurnState::Pending { deadline }) if now >= *deadline);
        due && self.settle(id, TurnState::TimedOut)
    }

    /// Close an unfinished reply without claiming external actions stopped.
    pub fn interrupt(&mut self, id: TurnId) -> bool {
        self.settle(id, TurnState::Interrupted)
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
