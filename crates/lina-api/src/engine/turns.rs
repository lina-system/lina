// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The conversation: taking a message, running its reply, stopping and correcting it.
//! This stays in LINA.

use std::sync::MutexGuard;
use std::time::Duration;

use lina_talk::sdk::{TurnId, TurnState};

use super::plan::{Plan, check};
use super::waiting::Edit;
use super::{Card, Core, Engine, Phase, Refusal, guarded, now};
use crate::backend::*;
use crate::jobs::Job;
use crate::telegram::{Note, Origin, Source, cut};

/// How many reports of finished work the next reply sees.
const REPORTS: usize = 10;

/// One message of the owner. The reply to it can answer further ones, which joined it.
pub(crate) struct Turn {
    pub(crate) request: Uuid,
    pub(crate) text: String,
    /// The text as it came, for a client that sends it again after an edit.
    sent: String,
    pub(super) corrects: Option<Uuid>,
    pub(crate) at: u64,
    pub(crate) ended_at: u64,
    pub(crate) deltas: Vec<String>,
    pub(crate) answer: Option<String>,
    /// What a reply had written when the person stopped it.
    kept: Option<String>,
    pub(crate) failure: Option<Fault>,
    pub(crate) telegram: Option<i64>,
    /// The owner withdrew the message, and the texts here only stand for what was there.
    pub(crate) withdrawn: bool,
    pub(super) id: TurnId,
    /// Its reply is being made, or ended.
    pub(crate) begun: bool,
    /// The model had it in a reply, whichever message opened that one.
    pub(super) given: bool,
    /// Its own reply ended, also when a correction took it up again later.
    pub(super) ended: bool,
    /// How often its reply began.
    pub(super) runs: usize,
    /// Since when it waits for its reply to begin.
    pub(super) since: u64,
    /// The owner wants it done after everything before it.
    pub(super) apart: bool,
    /// It joined a reply that had begun, because of what it says.
    pub(super) steered: bool,
    /// The running reply that it is not about.
    pub(super) sorted: Option<usize>,
    /// The messages whose replies the model made with this one.
    pub(super) answered_by: Vec<usize>,
    pub(super) edits: Vec<Edit>,
    pub(super) edit_version: u64,
    next_seq: u64,
    /// Nothing runs for it any more.
    pub(crate) over: bool,
    /// It was stopped or replaced, but the runtime could not tell whether everything has ended.
    unsure: Option<Fault>,
}

/// What a stream of one reply still has to tell.
pub(crate) struct Progress {
    /// How often the reply began.
    pub(crate) runs: usize,
    /// What the latest run wrote after the pieces that the stream had.
    pub(crate) deltas: Vec<String>,
    pub(crate) end: Option<End>,
}

pub(crate) enum End {
    Answered(String),
    /// The reply to another message answers it.
    Joined,
    Cancelled,
    Failed(&'static str, Fault),
}

pub(crate) struct Accepted {
    pub(crate) turn: usize,
    pub(crate) request: Uuid,
    pub(crate) duplicate: bool,
    /// Other messages are answered first.
    pub(crate) queued: bool,
}

/// The word the contract has for a failed reply.
pub(crate) fn cause(kind: FaultKind) -> &'static str {
    match kind {
        FaultKind::Refused => "refused",
        FaultKind::Transient | FaultKind::DependencyDown => "unreachable",
        FaultKind::OutcomeUnknown => "ended_early",
    }
}

impl Core {
    /// Whether a later message took the place of the message `turn`.
    pub(super) fn is_corrected(&self, turn: usize) -> bool {
        let request = Some(self.turns[turn].request);
        // A message with an answer only joins another one when something of it was corrected.
        self.opener(turn) != turn || self.turns.iter().any(|later| later.corrects == request)
    }

    pub(super) fn apply_asked(
        &mut self,
        request: Uuid,
        text: String,
        corrects: Option<Uuid>,
        arrival: Arrival,
        at: u64,
        deadline: u64,
    ) -> Result<(), &'static str> {
        let id = match corrects {
            None if arrival == Arrival::Replaced => {
                if let Some(last) = self.turns.len().checked_sub(1) {
                    self.turns[last].over = true;
                }
                self.thread.start(&text, deadline)
            }
            None => self.thread.queue(&text, deadline),
            Some(old) => {
                let old = *self.by_request.get(&old).ok_or("no such turn to correct")?;
                let opener = self.opener(old);
                let id = self
                    .thread
                    .correct(self.turns[old].id, &text, deadline)
                    .ok_or("only the latest turn can be corrected")?;
                self.turns[opener].kept = None;
                self.hold_goals(opener, at);
                self.end_edits(old);
                self.turns[old].over = true;
                if self.turns[opener].begun && !self.turns[opener].over {
                    self.turns[opener].ended_at = at;
                }
                match &self.running {
                    Some((running, stop)) if *running == opener => {
                        self.turns[opener].over = false;
                        stop.fire();
                    }
                    _ => self.turns[opener].over = true,
                }
                id
            }
        };
        let begun = arrival == Arrival::Replaced;
        let apart = corrects.is_some_and(|old| self.turns[self.by_request[&old]].apart);
        self.by_request.insert(request, self.turns.len());
        self.turns.push(Turn {
            request,
            sent: text.clone(),
            text,
            corrects,
            at,
            ended_at: at,
            deltas: vec![],
            answer: None,
            kept: None,
            failure: None,
            telegram: None,
            withdrawn: false,
            id,
            begun,
            given: begun,
            ended: false,
            runs: usize::from(begun),
            since: at,
            apart: arrival == Arrival::Apart || apart,
            steered: false,
            sorted: None,
            answered_by: vec![],
            edits: vec![],
            edit_version: 0,
            next_seq: 1,
            unsure: None,
            over: false,
        });
        self.talk_changed(at);
        Ok(())
    }

    /// Every entry of a message but the first and the last comes through here, also in a replay.
    pub(super) fn took(&mut self, key: LogKey) -> Result<usize, &'static str> {
        let turn = *self.by_request.get(&key.request_id).ok_or("no such turn")?;
        self.turns[turn].next_seq = key.log_seq + 1;
        Ok(turn)
    }

    pub(super) fn next_key(&self, turn: usize) -> LogKey {
        LogKey {
            request_id: self.turns[turn].request,
            log_seq: self.turns[turn].next_seq,
        }
    }

    pub(super) fn apply_ended(
        &mut self,
        turn: usize,
        outcome: Outcome,
        at: u64,
        withdrawn: bool,
    ) -> Result<(), &'static str> {
        const LATE: &str = "the turn had ended";
        let id = self.turns[turn].id;
        // Ahead of the approvals that the reply speaks of.
        if self.turns[turn].telegram.is_some() && outcome != Outcome::Stopped {
            self.push_alert(self.turns[turn].request, Source::Reply(turn));
        }
        match outcome {
            Outcome::Reply(reply) => {
                let text = reply.text().to_owned();
                match Plan::of(reply) {
                    None => {
                        if !self.thread.answer(id, at, &text) {
                            return Err(LATE);
                        }
                        // The corrected request asks for no work any more.
                        if let Some(goal) = self.corrected_by(turn) {
                            self.stop_goal(goal, at);
                        }
                    }
                    Some(plan) => match self.target(turn, plan.revises)? {
                        None => self.open_goal(turn, plan, at, withdrawn)?,
                        Some(goal) => self.revise_goal(goal, turn, plan, at, withdrawn)?,
                    },
                }
                self.turns[turn].answer = Some(text);
            }
            Outcome::TimedOut => {
                if !self.pending(turn) || !self.thread.expire(id, at) {
                    return Err(LATE);
                }
            }
            Outcome::Stopped | Outcome::Interrupted | Outcome::Failed(_) => {
                if !self.pending(turn) || !self.thread.interrupt(id) {
                    return Err(LATE);
                }
                match outcome {
                    Outcome::Failed(fault) => self.turns[turn].failure = Some(fault),
                    // What a reply had that was to begin again does not count any more.
                    Outcome::Stopped if self.turns[turn].begun => {
                        let written = self.turns[turn].deltas.concat();
                        self.turns[turn].kept =
                            Some(written).filter(|text| !text.trim().is_empty());
                    }
                    Outcome::Interrupted => self.leave_behind(turn),
                    _ => {}
                }
            }
        }
        self.turns[turn].ended = true;
        // What a stopped reply has started can still run.
        self.turns[turn].over = !matches!(&self.running, Some((running, _)) if *running == turn);
        self.turns[turn].ended_at = at;
        for member in self.members(turn).collect::<Vec<_>>() {
            self.end_edits(member);
        }
        self.talk_changed(at);
        Ok(())
    }

    pub(crate) fn talk_changed(&mut self, at: u64) {
        let agent = self.config.agent.as_str().to_owned();
        self.feed.push("talk", "message", agent, at);
    }

    pub(crate) fn pending(&self, turn: usize) -> bool {
        matches!(self.thread.turns()[turn].state, TurnState::Pending { .. })
    }

    pub(crate) fn message_id(&self, request: Uuid) -> String {
        format!("agent:{}:{}", self.config.agent, request.simple())
    }

    pub(super) fn request_of(&self, message: &str) -> Option<Uuid> {
        let hex = message
            .strip_prefix("agent:")?
            .strip_prefix(self.config.agent.as_str())?
            .strip_prefix(':')?;
        Uuid::from_simple(hex)
    }

    pub(super) fn end_turn(&mut self, turn: usize, outcome: Outcome, at: u64) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.turns[turn].request,
            log_seq: LogKey::END,
        };
        self.record_or_stop(key, Entry::Ended { outcome, at })
    }

    pub(crate) fn knows(&self, request: Uuid) -> bool {
        self.by_request.contains_key(&request)
    }

    /// Everything the reply to `turn` can build on, apart from messenger messages.
    pub(super) fn request(&self, turn: usize) -> Ask {
        // A reply that never began left nothing to build on.
        let mut before: Vec<_> = (0..self.turns.len())
            .filter(|&i| i != turn && self.opener(i) == i && !self.pending(i))
            .filter(|&i| self.turns[i].runs > 0)
            .collect();
        // A held message lets later ones go first.
        before.sort_by_key(|&i| self.turns[i].ended_at);
        let earlier = before.iter().map(|&i| Exchange {
            request_id: self.turns[i].request,
            request: self.whole_request(i),
            answer: self.shown_answer(i).map(str::to_owned),
            stopped: self.turns[i].kept.is_some(),
        });
        let is_report = |note: &&Note| matches!(note.origin, Origin::Report);
        let mut reports: Vec<_> = self
            .notes
            .iter()
            .rev()
            .filter(is_report)
            .take(REPORTS)
            .map(|note| WorkReport {
                id: note.id,
                origin: self.reported(note.id),
                after: before.iter().filter(|&&i| i < note.after).count(),
                text: cut(&note.text),
            })
            .collect();
        reports.reverse();
        let corrected = self.goals.iter().filter(|row| row.held);
        Ask {
            request_id: self.turns[turn].request,
            agent: self.config.agent.as_str().to_owned(),
            text: self.whole_request(turn),
            again: self.turns[turn].runs > 1,
            earlier: earlier.collect(),
            reports,
            corrected: corrected
                .map(|row| CorrectedGoal {
                    goal: row.id,
                    request: row.title.clone(),
                    steps: row.work.goal.plan().steps.clone(),
                })
                .collect(),
            found: None,
        }
    }

    /// The message whose reply asked for the work that the report `id` is about.
    fn reported(&self, id: Uuid) -> Option<Uuid> {
        let card = |card: &&Card| card.question() == id || card.altered() == id;
        let job = |job: &&Job| job.report() == id;
        let card = self.cards.iter().find(card).map(|card| card.origin);
        card.or_else(|| self.jobs.iter().find(job).map(|job| job.origin))
    }

    /// `None` for a reply that was replaced, so an old answer never comes back.
    pub(crate) fn answer(&self, turn: usize) -> Option<&str> {
        matches!(self.thread.turns()[turn].state, TurnState::Answered(_))
            .then_some(self.turns[turn].answer.as_deref())
            .flatten()
    }

    /// The answer, or what a stopped reply had written.
    pub(crate) fn shown_answer(&self, turn: usize) -> Option<&str> {
        self.answer(turn).or(self.turns[turn].kept.as_deref())
    }

    fn end(&self, turn: usize) -> Option<End> {
        if let Phase::Down(fault) = &self.phase {
            return Some(End::Failed("store", fault.clone()));
        }
        if self.closing {
            let fault = Fault::new(FaultKind::Transient, "the core is shutting down");
            return Some(End::Failed("ended_early", fault));
        }
        // Once its own reply had begun, its stream tells how that one ended. Until the other reply
        // has it, the message can still get one of its own.
        let opener = self.opener(turn);
        if opener != turn && self.turns[turn].runs == 0 {
            let settled = self.turns[turn].given || !self.pending(opener);
            return settled.then_some(End::Joined);
        }
        if !self.turns[turn].over {
            return None;
        }
        Some(match &self.thread.turns()[turn].state {
            TurnState::Answered(_) => End::Answered(self.answer(turn)?.to_owned()),
            TurnState::TimedOut => End::Failed(
                "ended_early",
                Fault::new(FaultKind::Transient, "the reply took too long"),
            ),
            _ => match self.turns[turn]
                .failure
                .as_ref()
                .or(self.turns[turn].unsure.as_ref())
            {
                Some(fault) => End::Failed(cause(fault.kind), fault.clone()),
                None => End::Cancelled,
            },
        })
    }
}

impl Engine {
    /// Runs replies until the core closes. Returns whether the journal has to be read again first.
    pub(super) fn converse(&self) -> bool {
        let mut core = self.core();
        while !core.closing {
            if core.reread {
                return true;
            }
            let time = now();
            let turn = match core.next_turn(time) {
                Ok(turn) => turn,
                Err(Some(at)) => {
                    core = self.wait(core, Duration::from_millis(at - time));
                    continue;
                }
                Err(None) => {
                    core = self.changed.wait(core).expect("core state");
                    continue;
                }
            };
            let limit = core.config.reply_limit;
            let deadline = time.saturating_add(limit.as_millis() as u64);
            let gone = core.members(turn).map(|member| &core.turns[member]);
            let gone = gone.filter(|member| member.withdrawn);
            let without = gone.map(|member| member.request).collect();
            let step = TurnStep::Begun { deadline, without };
            if core.record_turn(turn, step).is_err() {
                // The phase has the fault.
                continue;
            }
            let run = core.turns[turn].runs;
            let stop = Stop::new(limit);
            core.running = Some((turn, stop.clone()));
            let mut ask = core.request(turn);
            drop(core);
            self.changed.notify_all();
            let write = |seq, delta: &str| self.write((turn, run), &stop, seq, delta);
            let result = guarded(|| {
                if let Some(query) = self.runtime.search(&ask, &stop)? {
                    ask.found = Some(self.messengers.find(query));
                }
                self.runtime.reply(&ask, &ReplyLog::new(&write), &stop)
            });
            core = self.core();
            core.running = None;
            if let Some(stop) = &core.sorting {
                stop.fire();
            }
            let unsure = |fault: &Fault| fault.kind == FaultKind::OutcomeUnknown;
            let live = !core.closing && core.phase == Phase::Ready && core.pending(turn);
            core.turns[turn].over = !live;
            if live && core.is_waiting(turn) && !result.as_ref().is_err_and(unsure) {
                // A message joined it, and the reply begins again with that one. While something
                // may still run it must not, and the turn fails below.
                core.talk_changed(now());
            } else if live {
                // Written nowhere on shutdown: the next start closes the turn as interrupted.
                let at = now();
                // Being out of time says nothing about what may still run.
                let outcome = if at >= deadline && !result.as_ref().is_err_and(unsure) {
                    Outcome::TimedOut
                } else {
                    result
                        .and_then(|reply| match check(&core, turn, reply) {
                            Ok(reply) => Ok(Outcome::Reply(reply)),
                            Err(reason) => Err(Fault::new(FaultKind::Refused, reason)),
                        })
                        .unwrap_or_else(Outcome::Failed)
                };
                // A failure is kept in the phase, which every reader sees.
                let _ = core.end_turn(turn, outcome, at);
            } else {
                // Stopped or replaced before. Only now has everything under it ended, if the
                // runtime can tell.
                let fault = result.err().filter(unsure);
                let opener = core.opener(turn);
                if let Some(fault) = &fault
                    && opener != turn
                    && core.phase == Phase::Ready
                    && !core.closing
                    && core.is_waiting(opener)
                {
                    // A correction kept this request, and it must not run beside itself.
                    let _ = core.end_turn(opener, Outcome::Failed(fault.clone()), now());
                }
                core.turns[turn].unsure = fault;
                core.talk_changed(now());
            }
            self.changed.notify_all();
        }
        false
    }

    fn write(
        &self,
        (turn, run): (usize, usize),
        stop: &Stop,
        seq: u64,
        delta: &str,
    ) -> Result<(), Fault> {
        let mut core = self.core();
        let goes_on = core.pending(turn) && core.turns[turn].runs == run;
        if core.phase != Phase::Ready || stop.fired() || !goes_on {
            return Err(Fault::new(FaultKind::Refused, "the reply was stopped"));
        }
        let written = core.turns[turn].deltas.len() as u64;
        if (1..=written).contains(&seq) {
            return Ok(());
        }
        if seq != written + 1 {
            return Err(Fault::new(
                FaultKind::Refused,
                "a piece of the reply is missing",
            ));
        }
        let key = core.next_key(turn);
        let result = core.record(key, Entry::Delta(delta.to_owned()));
        drop(core);
        self.changed.notify_all();
        result
    }

    /// Takes a message once. `corrects` names the message it replaces, `telegram` the bot it came
    /// through, and `after_this` keeps it apart from everything before it.
    pub(crate) fn ask(
        &self,
        id: Uuid,
        text: &str,
        corrects: Option<&str>,
        telegram: Option<i64>,
        after_this: bool,
    ) -> Result<Accepted, Refusal> {
        let mut core = self.core();
        core.ready()?;
        let corrects = match corrects {
            None => None,
            Some(message) => Some(
                core.request_of(message)
                    .filter(|old| core.by_request.contains_key(old))
                    .ok_or_else(|| Refusal::new(404, "unknown_message", "no such message"))?,
            ),
        };
        if let Some(&turn) = core.by_request.get(&id) {
            let known = &core.turns[turn];
            if (known.sent != text && known.text != text) || known.corrects != corrects {
                return Err(Refusal::new(
                    409,
                    "id_in_use",
                    "this id belongs to another message",
                ));
            }
            return Ok(Accepted {
                turn,
                request: id,
                duplicate: true,
                queued: false,
            });
        }
        if corrects.is_some() && corrects != core.turns.last().map(|turn| turn.request) {
            return Err(Refusal::new(
                409,
                "not_latest",
                "only the latest message can be corrected",
            ));
        }
        let at = now();
        let key = LogKey {
            request_id: id,
            log_seq: 0,
        };
        let arrival = match core.gathers(at, telegram) {
            _ if after_this => Arrival::Apart,
            Some(opener) if corrects.is_none() => Arrival::Joined(core.turns[opener].request),
            _ => Arrival::Queued,
        };
        let entry = Entry::Asked {
            text: text.to_owned(),
            corrects,
            arrival,
            at,
            deadline: at.saturating_add(core.config.reply_limit.as_millis() as u64),
            telegram,
        };
        core.record(key, entry)?;
        let turn = core.turns.len() - 1;
        let accepted = Accepted {
            turn,
            request: id,
            duplicate: false,
            queued: core.running.is_some() || (0..turn).any(|before| core.pending(before)),
        };
        drop(core);
        self.changed.notify_all();
        Ok(accepted)
    }

    /// Ends the reply to a message where it is, keeps what it has written, and lets nothing begin
    /// that waits behind it. Its run shows as running until everything under it has ended. Without
    /// a message everything pending ends. An unknown or finished one changes nothing.
    pub(crate) fn stop(&self, message: Option<&str>) -> Result<(), Refusal> {
        let mut core = self.core();
        core.ready()?;
        let first = match message {
            None => 0,
            Some(message) => {
                let request = core.request_of(message);
                let turn = request.and_then(|request| core.by_request.get(&request));
                match turn.map(|turn| core.opener(*turn)) {
                    Some(opener) if core.pending(opener) => opener,
                    _ => return Ok(()),
                }
            }
        };
        let pending: Vec<_> = (first..core.turns.len())
            .filter(|turn| core.pending(*turn))
            .collect();
        if let Some((running, stop)) = &core.running
            && pending.contains(running)
        {
            stop.fire();
        }
        let mut ended = pending.into_iter();
        let ended = ended.try_for_each(|turn| core.end_turn(turn, Outcome::Stopped, now()));
        drop(core);
        self.changed.notify_all();
        Ok(ended?)
    }

    /// Waits until the reply has something new after `seen` pieces of its run number `runs`.
    pub(crate) fn progress(&self, turn: usize, runs: usize, seen: usize) -> Progress {
        let mut core = self.core();
        loop {
            let row = &core.turns[turn];
            let end = core.end(turn);
            let seen = if row.runs == runs { seen } else { 0 };
            if row.runs != runs || row.deltas.len() > seen || end.is_some() {
                return Progress {
                    runs: row.runs,
                    deltas: row.deltas[seen..].to_vec(),
                    end,
                };
            }
            core = self.changed.wait(core).expect("core state");
        }
    }

    /// Ends the reply that the last run left open, with what the runtime still has of it. What had
    /// not begun waits on. A reply that was to begin again does not, because nobody knows whether
    /// its first run had ended. What had joined it since then gets a reply of its own.
    pub(super) fn recover_turns<'a>(
        &'a self,
        mut core: MutexGuard<'a, Core>,
    ) -> Result<MutexGuard<'a, Core>, Fault> {
        let open = |core: &Core| {
            let mut turns = core.thread.turns().iter().zip(&core.turns).enumerate();
            turns.find_map(|(turn, (state, row))| match state.state {
                TurnState::Pending { deadline } if row.runs > 0 || row.withdrawn => {
                    Some((turn, deadline))
                }
                _ => None,
            })
        };
        while let Some((turn, deadline)) = open(&core) {
            let row = &core.turns[turn];
            let (request, withdrawn) = (row.request, row.withdrawn);
            // The runtime could still have the answer to only a part of the request.
            let whole = row.begun && row.runs == 1;
            drop(core);
            let recovered = match withdrawn || !whole {
                true => Ok(None),
                false => guarded(|| self.runtime.recover(request)),
            };
            core = self.core();
            let outcome = match recovered {
                Ok(Some(reply)) => {
                    check(&core, turn, reply).map_or(Outcome::Interrupted, Outcome::Reply)
                }
                _ => Outcome::Interrupted,
            };
            // A recovered reply had ended in time. Only its entry comes late.
            let at = match outcome {
                Outcome::Reply(_) => now().min(deadline.saturating_sub(1)),
                _ => now(),
            };
            core.end_turn(turn, outcome, at)?;
        }
        Ok(core)
    }
}
