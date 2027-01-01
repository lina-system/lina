// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The conversation: taking a message, running its reply, stopping and correcting it.
//! This stays in LINA.

use std::sync::MutexGuard;
use std::time::Duration;

use lina_talk::sdk::{TurnId, TurnState};

use super::plan::{Plan, check};
use super::{Card, Core, Engine, Phase, Refusal, guarded, now};
use crate::backend::*;
use crate::jobs::Job;
use crate::telegram::{Note, Origin, Source, cut};

/// How many reports of finished work the next reply sees.
const REPORTS: usize = 10;

pub(crate) struct Turn {
    pub(crate) request: Uuid,
    pub(crate) text: String,
    corrects: Option<Uuid>,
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
    started: bool,
    /// Nothing runs for it any more.
    pub(crate) over: bool,
    /// It was stopped or replaced, but the runtime could not tell whether everything has ended.
    unsure: Option<Fault>,
}

/// What a stream of one reply still has to tell.
pub(crate) struct Progress {
    pub(crate) started: bool,
    pub(crate) deltas: Vec<String>,
    pub(crate) end: Option<End>,
}

pub(crate) enum End {
    Answered(String),
    Cancelled,
    Failed(&'static str, Fault),
}

pub(crate) struct Accepted {
    pub(crate) turn: usize,
    pub(crate) request: Uuid,
    pub(crate) duplicate: bool,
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
        self.turns.iter().any(|later| later.corrects == request)
    }

    pub(super) fn apply_asked(
        &mut self,
        request: Uuid,
        text: String,
        corrects: Option<Uuid>,
        at: u64,
        deadline: u64,
    ) -> Result<(), &'static str> {
        let id = match corrects {
            None => self.thread.start(&text, deadline),
            Some(old) => {
                let old = *self.by_request.get(&old).ok_or("no such turn to correct")?;
                let id = self
                    .thread
                    .correct(self.turns[old].id, &text, deadline)
                    .ok_or("only the latest turn can be corrected")?;
                self.turns[old].kept = None;
                self.hold_goals(old, at);
                id
            }
        };
        if let Some(last) = self.turns.len().checked_sub(1) {
            match &self.running {
                Some((running, stop)) if *running == last => stop.fire(),
                _ => self.turns[last].over = true,
            }
        }
        self.by_request.insert(request, self.turns.len());
        self.turns.push(Turn {
            request,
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
            started: false,
            unsure: None,
            over: false,
        });
        self.talk_changed(at);
        Ok(())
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
                if !self.pending(turn) || !self.thread.expire(at) {
                    return Err(LATE);
                }
            }
            Outcome::Stopped | Outcome::Interrupted | Outcome::Failed(_) => {
                if !self.pending(turn) || !self.thread.interrupt() {
                    return Err(LATE);
                }
                match outcome {
                    Outcome::Failed(fault) => self.turns[turn].failure = Some(fault),
                    Outcome::Stopped => {
                        let written = self.turns[turn].deltas.concat();
                        self.turns[turn].kept =
                            Some(written).filter(|text| !text.trim().is_empty());
                    }
                    _ => {}
                }
            }
        }
        // What a stopped reply has started can still run.
        self.turns[turn].over = !matches!(&self.running, Some((running, _)) if *running == turn);
        self.turns[turn].ended_at = at;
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

    fn request_of(&self, message: &str) -> Option<Uuid> {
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
    fn request(&self, turn: usize) -> Ask {
        let earlier = (0..turn).map(|i| Exchange {
            request_id: self.turns[i].request,
            request: self.turns[i].text.clone(),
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
                after: note.after.min(turn),
                text: cut(&note.text),
            })
            .collect();
        reports.reverse();
        let corrected = self.goals.iter().filter(|row| row.held);
        Ask {
            request_id: self.turns[turn].request,
            agent: self.config.agent.as_str().to_owned(),
            text: self.turns[turn].text.clone(),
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

    fn next_turn(&self) -> Option<usize> {
        let last = self.turns.len().checked_sub(1)?;
        (self.phase == Phase::Ready
            && self.running.is_none()
            && self.pending(last)
            && !self.turns[last].over)
            .then_some(last)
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
            let Some(turn) = core.next_turn() else {
                core = self.changed.wait(core).expect("core state");
                continue;
            };
            let TurnState::Pending { deadline } = core.thread.turns()[turn].state else {
                unreachable!("the next turn is pending")
            };
            let stop = Stop::new(Duration::from_millis(deadline.saturating_sub(now())));
            core.turns[turn].started = true;
            core.running = Some((turn, stop.clone()));
            let mut ask = core.request(turn);
            drop(core);
            self.changed.notify_all();
            let write = |seq, delta: &str| self.write(turn, &stop, seq, delta);
            let result = guarded(|| {
                if let Some(query) = self.runtime.search(&ask, &stop)? {
                    ask.found = Some(self.messengers.find(query));
                }
                self.runtime.reply(&ask, &ReplyLog::new(&write), &stop)
            });
            core = self.core();
            core.running = None;
            core.turns[turn].over = true;
            // Written nowhere on shutdown: the next start closes the turn as interrupted.
            if !core.closing && core.phase == Phase::Ready && core.pending(turn) {
                let at = now();
                let unsure = |fault: &Fault| fault.kind == FaultKind::OutcomeUnknown;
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
                core.turns[turn].unsure = result
                    .err()
                    .filter(|fault| fault.kind == FaultKind::OutcomeUnknown);
                core.talk_changed(now());
            }
            self.changed.notify_all();
        }
        false
    }

    fn write(&self, turn: usize, stop: &Stop, seq: u64, delta: &str) -> Result<(), Fault> {
        let mut core = self.core();
        if core.phase != Phase::Ready || stop.fired() || !core.pending(turn) {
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
        let key = LogKey {
            request_id: core.turns[turn].request,
            log_seq: seq,
        };
        let result = core.record(key, Entry::Delta(delta.to_owned()));
        drop(core);
        self.changed.notify_all();
        result
    }

    /// Takes a message once. `corrects` names the message it replaces, and `telegram`
    /// the bot it came through.
    pub(crate) fn ask(
        &self,
        id: Uuid,
        text: &str,
        corrects: Option<&str>,
        telegram: Option<i64>,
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
            if known.text != text || known.corrects != corrects {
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
        let entry = Entry::Asked {
            text: text.to_owned(),
            corrects,
            at,
            deadline: at.saturating_add(core.config.reply_limit.as_millis() as u64),
            telegram,
        };
        core.record(key, entry)?;
        let accepted = Accepted {
            turn: core.turns.len() - 1,
            request: id,
            duplicate: false,
            queued: core.running.is_some(),
        };
        drop(core);
        self.changed.notify_all();
        Ok(accepted)
    }

    /// Ends the pending reply where it is and keeps what it has written. Its run shows as
    /// running until everything under it has ended. An unknown or finished message changes nothing.
    pub(crate) fn stop(&self, message: Option<&str>) -> Result<(), Refusal> {
        let mut core = self.core();
        core.ready()?;
        let Some(last) = core.turns.len().checked_sub(1) else {
            return Ok(());
        };
        let named = message.is_none_or(|id| core.request_of(id) == Some(core.turns[last].request));
        if !named || !core.pending(last) {
            return Ok(());
        }
        if let Some((running, stop)) = &core.running
            && *running == last
        {
            stop.fire();
        }
        let ended = core.end_turn(last, Outcome::Stopped, now());
        drop(core);
        self.changed.notify_all();
        Ok(ended?)
    }

    /// Waits until the reply has something new after `seen` pieces.
    pub(crate) fn progress(&self, turn: usize, started: bool, seen: usize) -> Progress {
        let mut core = self.core();
        loop {
            let row = &core.turns[turn];
            let end = core.end(turn);
            if row.started != started || row.deltas.len() > seen || end.is_some() {
                return Progress {
                    started: row.started,
                    deltas: row.deltas[seen..].to_vec(),
                    end,
                };
            }
            core = self.changed.wait(core).expect("core state");
        }
    }

    /// Ends the reply that the last run left open, with what the runtime still has of it.
    pub(super) fn recover_turn<'a>(
        &'a self,
        mut core: MutexGuard<'a, Core>,
    ) -> Result<MutexGuard<'a, Core>, Fault> {
        if let Some(last) = core.turns.len().checked_sub(1)
            && core.pending(last)
        {
            let TurnState::Pending { deadline } = core.thread.turns()[last].state else {
                unreachable!("the last turn is pending")
            };
            let (request, withdrawn) = (core.turns[last].request, core.turns[last].withdrawn);
            drop(core);
            let recovered = match withdrawn {
                true => Ok(None),
                false => guarded(|| self.runtime.recover(request)),
            };
            core = self.core();
            let outcome = match recovered {
                Ok(Some(reply)) => {
                    check(&core, last, reply).map_or(Outcome::Interrupted, Outcome::Reply)
                }
                _ => Outcome::Interrupted,
            };
            // A recovered reply had ended in time. Only its entry comes late.
            let at = match outcome {
                Outcome::Reply(_) => now().min(deadline.saturating_sub(1)),
                _ => now(),
            };
            core.end_turn(last, outcome, at)?;
        }
        Ok(core)
    }
}
