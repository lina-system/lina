// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Messages before their reply begins: which ones one reply answers, when it begins, and editing
//! them meanwhile. This stays in LINA.

use std::time::Duration;

use super::{Core, Engine, Phase, Refusal, guarded, now};
use crate::backend::*;

/// How long the question may take whether a message is about the running request.
const SORTING: Duration = Duration::from_secs(60);

/// An edit of a waiting message under the id that the client gave it.
pub(super) struct Edit {
    id: String,
    state: EditState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditState {
    Held,
    Saved,
    Cancelled,
}

/// What became of an edit.
pub(crate) struct Edited {
    pub(crate) state: EditState,
    pub(crate) message: String,
    pub(crate) edit: String,
    /// The text of the message after a save.
    pub(crate) text: Option<String>,
    /// The edit had ended before this request.
    pub(crate) replayed: bool,
}

fn conflict(code: &'static str, message: &str) -> Refusal {
    Refusal::new(409, code, message)
}

fn cancelled() -> Refusal {
    conflict("edit_cancelled", "this edit was cancelled before")
}

impl Core {
    /// The message whose reply answers `turn` too. It can be `turn` itself.
    pub(crate) fn opener(&self, turn: usize) -> usize {
        self.thread.opener(self.turns[turn].id).index()
    }

    /// The messages that the reply to `opener` answers, in order and with itself.
    pub(crate) fn members(&self, opener: usize) -> impl Iterator<Item = usize> {
        let members = self.thread.members(self.turns[opener].id);
        members.map(|turn| turn.id.index())
    }

    /// Everything that the reply to `opener` answers.
    pub(super) fn whole_request(&self, opener: usize) -> String {
        self.thread.request(self.turns[opener].id)
    }

    /// The messages whose replies covered the message `turn` and can repeat it.
    pub(super) fn repeated_by(&self, turn: usize) -> Vec<Uuid> {
        let openers = self.turns[turn].answered_by.iter();
        let openers = openers.map(|opener| &self.turns[*opener]);
        let left = openers.filter(|opener| !opener.withdrawn);
        left.map(|opener| opener.request).collect()
    }

    /// The replies that are still there although a message which they covered was withdrawn while
    /// the core was not running.
    pub(super) fn left_behind(&self) -> Vec<Uuid> {
        let gone = (0..self.turns.len()).filter(|turn| self.turns[*turn].withdrawn);
        gone.flat_map(|turn| self.repeated_by(turn)).collect()
    }

    /// The messages that had joined `opener` before it was withdrawn still want a reply. What an
    /// earlier reply had, or a stop has ended, cannot open it.
    pub(super) fn leave_behind(&mut self, opener: usize) {
        let new = self.members(opener).find(|&turn| {
            let row = &self.turns[turn];
            turn != opener && row.runs == 0 && !row.ended
        });
        let Some(new) = new else {
            return;
        };
        self.thread.reopen(self.turns[new].id);
        self.gathered(new);
    }

    /// Whether its reply still has to begin, or to begin again.
    pub(super) fn is_waiting(&self, opener: usize) -> bool {
        self.pending(opener) && !self.turns[opener].begun
    }

    fn is_edited_now(&self, turn: usize) -> bool {
        let row = &self.turns[turn];
        let held = row.edits.last().is_some_and(|e| e.state == EditState::Held);
        held && !row.withdrawn
    }

    fn is_held(&self, opener: usize) -> bool {
        self.members(opener).any(|turn| self.is_edited_now(turn))
    }

    /// The reply that is being made, unless it was stopped or replaced.
    fn busy(&self) -> Option<usize> {
        let (turn, _) = self.running.as_ref()?;
        (self.pending(*turn) && self.turns[*turn].begun).then_some(*turn)
    }

    /// The reply begins once nothing more has come for a while, and at last when the time is up.
    fn begins_at(&self, opener: usize) -> u64 {
        let millis = |time: Duration| time.as_millis() as u64;
        let newest = self.members(opener).map(|turn| self.turns[turn].at).max();
        let quiet = newest
            .unwrap_or_default()
            .saturating_add(millis(self.config.quiet));
        let limit = self.turns[opener].since;
        quiet.min(limit.saturating_add(millis(self.config.quiet_limit)))
    }

    /// The reply that begins next, or when it is worth looking again. A held message keeps only its
    /// own reply back, because a client that is gone may never release it.
    pub(super) fn next_turn(&self, now: u64) -> Result<usize, Option<u64>> {
        if self.phase != Phase::Ready || self.running.is_some() {
            return Err(None);
        }
        let next =
            (0..self.turns.len()).find(|turn| self.is_waiting(*turn) && !self.is_held(*turn));
        let next = next.ok_or(None)?;
        match self.begins_at(next) {
            at if at > now => Err(Some(at)),
            _ => Ok(next),
        }
    }

    /// The waiting message that one which comes now through the bot `telegram` joins.
    pub(super) fn gathers(&self, now: u64, telegram: Option<i64>) -> Option<usize> {
        let turns = 0..self.turns.len();
        let last = turns.rev().find(|turn| self.is_waiting(*turn))?;
        if let Some(running) = self.busy() {
            let row = &self.turns[last];
            let sorted = row.sorted.is_some_and(|(to, _)| to == running);
            // The new one can still be about the running request, unlike the one that waits.
            if sorted || row.apart || now >= self.begins_at(last) {
                return None;
            }
        }
        (!self.is_held(last) && self.same_chat(last, telegram)).then_some(last)
    }

    /// One reply goes to one bot.
    fn same_chat(&self, turn: usize, telegram: Option<i64>) -> bool {
        let bot = self.turns[turn].telegram;
        bot.is_none() || telegram.is_none() || bot == telegram
    }

    /// The message right before `turn` that also waits for a reply of its own, if `turn` followed
    /// it within the quiet time.
    fn followed(&self, turn: usize) -> Option<usize> {
        let before = (0..turn).rev().find(|before| self.is_waiting(*before))?;
        let row = &self.turns[turn];
        let soon = row.at < self.begins_at(before);
        (soon && !self.is_held(before) && self.same_chat(before, row.telegram)).then_some(before)
    }

    /// The message of a running reply, and the one that waits without anybody knowing yet whether
    /// it is about the same.
    fn unsorted(&self) -> Option<(usize, usize)> {
        if self.phase != Phase::Ready {
            return None;
        }
        let running = self.busy()?;
        let waiting = (0..self.turns.len()).find(|&turn| {
            let row = &self.turns[turn];
            self.is_waiting(turn)
                // A correction has stopped the reply that it is about.
                && row.corrects.is_none()
                && !row.apart
                && !self.is_held(turn)
                && self.same_chat(running, row.telegram)
                && row.sorted != Some((running, self.members(turn).count()))
        });
        Some((running, waiting?))
    }

    /// One reply answers `turn` with what `into` has. A reply that had begun starts over.
    pub(super) fn join(&mut self, turn: usize, into: Uuid, at: u64) -> Result<(), &'static str> {
        let into = *self.by_request.get(&into).ok_or("no such turn to join")?;
        let into = self.opener(into);
        if !self.thread.join(self.turns[turn].id, self.turns[into].id) {
            return Err("the turn cannot join");
        }
        self.gathered(into);
        if self.turns[into].begun {
            self.turns[into].begun = false;
            self.turns[into].since = at;
            if let Some((running, stop)) = &self.running
                && *running == into
            {
                stop.fire();
            }
        }
        Ok(())
    }

    /// The reply to `opener` goes to the bot that any of its messages came through.
    pub(super) fn gathered(&mut self, opener: usize) {
        let members: Vec<_> = self
            .members(opener)
            .filter(|turn| *turn != opener)
            .collect();
        for turn in members {
            let bot = self.turns[turn].telegram;
            let row = &mut self.turns[opener];
            row.telegram = row.telegram.or(bot);
        }
    }

    pub(super) fn apply_turn(
        &mut self,
        turn: usize,
        step: TurnStep,
        at: u64,
    ) -> Result<(), &'static str> {
        let end = |core: &mut Self, edit: &str, state| {
            let edits = core.turns[turn].edits.iter_mut();
            let mut held = edits.filter(|e| e.id == edit && e.state == EditState::Held);
            held.next().ok_or("no such edit")?.state = state;
            Ok(())
        };
        match step {
            TurnStep::Joined { opener } => self.join(turn, opener, at)?,
            TurnStep::Begun { deadline } => {
                if !self.thread.begin(self.turns[turn].id, deadline) {
                    return Err("the turn had ended");
                }
                let row = &mut self.turns[turn];
                row.begun = true;
                row.runs += 1;
                row.deltas.clear();
                for member in self.members(turn).collect::<Vec<_>>() {
                    let row = &mut self.turns[member];
                    row.given = true;
                    if member != turn && !row.answered_by.contains(&turn) {
                        row.answered_by.push(turn);
                    }
                }
            }
            TurnStep::Held { edit } => {
                let state = EditState::Held;
                self.turns[turn].edits.push(Edit { id: edit, state });
            }
            TurnStep::Edited { edit, text } => {
                end(self, &edit, EditState::Saved)?;
                if !self.thread.reword(self.turns[turn].id, &text) {
                    return Err("the turn had ended");
                }
                let row = &mut self.turns[turn];
                row.edit_version += 1;
                row.text = text;
                let opener = self.opener(turn);
                self.turns[opener].sorted = None;
            }
            TurnStep::EditCancelled { edit } => end(self, &edit, EditState::Cancelled)?,
        }
        self.talk_changed(at);
        Ok(())
    }

    /// The messages of a reply that ended cannot be edited any more.
    pub(super) fn end_edits(&mut self, turn: usize) {
        for edit in &mut self.turns[turn].edits {
            if edit.state == EditState::Held {
                edit.state = EditState::Cancelled;
            }
        }
    }

    pub(super) fn record_turn(&mut self, turn: usize, step: TurnStep) -> Result<(), Fault> {
        let key = self.next_key(turn);
        self.record_or_stop(key, Entry::Turn { step, at: now() })
    }

    /// The client repeats an edit after a fault.
    fn record_edit(&mut self, turn: usize, step: TurnStep) -> Result<(), Fault> {
        let key = self.next_key(turn);
        self.record(key, Entry::Turn { step, at: now() })
    }

    /// Whether `turn` is held for editing, and how often it was edited.
    pub(crate) fn editing(&self, turn: usize) -> (bool, u64) {
        (self.is_edited_now(turn), self.turns[turn].edit_version)
    }

    fn edit_of(&self, edit: &str) -> Option<(usize, EditState)> {
        self.turns.iter().enumerate().find_map(|(turn, row)| {
            let edit = row.edits.iter().find(|known| known.id == edit)?;
            Some((turn, edit.state))
        })
    }

    fn message_of(&self, message: &str) -> Result<usize, Refusal> {
        let request = self.request_of(message);
        let turn = request.and_then(|request| self.by_request.get(&request));
        let turn = turn.filter(|turn| !self.turns[**turn].withdrawn);
        let turn = turn.ok_or_else(|| Refusal::new(404, "unknown_message", "no such message"))?;
        Ok(*turn)
    }

    fn edited(&self, turn: usize, edit: &str, state: EditState, replayed: bool) -> Edited {
        let row = &self.turns[turn];
        Edited {
            state,
            message: self.message_id(row.request),
            edit: edit.to_owned(),
            text: (state == EditState::Saved).then(|| row.text.clone()),
            replayed,
        }
    }

    /// The state of the edit, if it is one of this message.
    fn known_edit(&self, message: &str, edit: &str) -> Result<(usize, EditState), Refusal> {
        let turn = self.message_of(message)?;
        let known = self.edit_of(edit).filter(|(of, _)| *of == turn);
        known.ok_or_else(|| conflict("edit_conflict", "this edit does not hold the message"))
    }
}

impl Engine {
    /// Keeps the reply to a waiting message back while the owner edits it.
    pub(crate) fn hold_message(&self, message: &str, edit: &str) -> Result<Edited, Refusal> {
        self.edit(|core| {
            let turn = core.message_of(message)?;
            match core.edit_of(edit) {
                Some((of, _)) if of != turn => {
                    return Err(conflict(
                        "edit_id_in_use",
                        "this edit_id belongs to another message",
                    ));
                }
                Some((_, EditState::Held)) => {}
                Some((_, EditState::Cancelled)) => return Err(cancelled()),
                Some((_, EditState::Saved)) => {
                    return Err(conflict("edit_saved", "this edit was saved before"));
                }
                None if core.turns[turn].given || !core.is_waiting(core.opener(turn)) => {
                    return Err(conflict(
                        "turn_not_queued",
                        "only a message that waits for its reply can be edited",
                    ));
                }
                None if core.is_edited_now(turn) => {
                    return Err(conflict("edit_held", "another edit holds this message"));
                }
                None => core.record_edit(turn, TurnStep::Held { edit: edit.into() })?,
            }
            Ok(core.edited(turn, edit, EditState::Held, false))
        })
    }

    pub(crate) fn save_message(
        &self,
        message: &str,
        edit: &str,
        text: &str,
    ) -> Result<Edited, Refusal> {
        self.edit(|core| {
            let (turn, state) = core.known_edit(message, edit)?;
            match state {
                EditState::Cancelled => return Err(cancelled()),
                EditState::Saved => {}
                EditState::Held => {
                    let (edit, text) = (edit.to_owned(), text.to_owned());
                    core.record_edit(turn, TurnStep::Edited { edit, text })?;
                }
            }
            Ok(core.edited(turn, edit, EditState::Saved, state == EditState::Saved))
        })
    }

    pub(crate) fn release_message(&self, message: &str, edit: &str) -> Result<Edited, Refusal> {
        self.edit(|core| {
            let (turn, state) = core.known_edit(message, edit)?;
            match state {
                EditState::Saved => {
                    return Err(conflict("edit_saved", "this edit was saved before"));
                }
                EditState::Cancelled => {}
                EditState::Held => {
                    core.record_edit(turn, TurnStep::EditCancelled { edit: edit.into() })?;
                }
            }
            let replayed = state == EditState::Cancelled;
            Ok(core.edited(turn, edit, EditState::Cancelled, replayed))
        })
    }

    fn edit(
        &self,
        act: impl FnOnce(&mut Core) -> Result<Edited, Refusal>,
    ) -> Result<Edited, Refusal> {
        let mut core = self.core();
        core.ready()?;
        let edited = act(&mut core);
        drop(core);
        self.notify();
        edited
    }

    /// Asks about each message that comes during a reply whether it is about the same request.
    /// Then that reply begins again with both. Anything else waits for its own reply.
    pub(super) fn sort_messages(&self) {
        let mut core = self.core();
        while !core.closing {
            let Some((running, waiting)) = core.unsorted() else {
                core = self.changed.wait(core).expect("core state");
                continue;
            };
            let run = core.turns[running].runs;
            let (ask, message) = (core.request(running), core.whole_request(waiting));
            let stop = Stop::new(SORTING);
            core.sorting = Some(stop.clone());
            drop(core);
            let result = guarded(|| self.runtime.is_about(&ask, &message, &stop));
            core = self.core();
            core.sorting = None;
            // The reply can have ended meanwhile, and the message can have been edited.
            if core.closing
                || core.unsorted() != Some((running, waiting))
                || core.turns[running].runs != run
                || core.whole_request(waiting) != message
            {
                continue;
            }
            if let Ok(true) = result {
                let opener = core.turns[running].request;
                // A failure is kept in the phase, which every reader sees.
                let _ = core.record_turn(waiting, TurnStep::Joined { opener });
            } else {
                let mut opener = waiting;
                if let Some(before) = core.followed(waiting) {
                    let step = TurnStep::Joined {
                        opener: core.turns[before].request,
                    };
                    if core.record_turn(waiting, step).is_err() {
                        continue;
                    }
                    opener = before;
                }
                let count = core.members(opener).count();
                core.turns[opener].sorted = Some((running, count));
            }
            self.changed.notify_all();
        }
    }
}
