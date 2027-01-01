// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The goals that replies open: their plans, their corrections and the review of finished work.
//! This stays in LINA.

use std::collections::HashMap;
use std::time::{Duration, Instant, UNIX_EPOCH};

use lina_goals::sdk::{GoalStatus, Outputs, StepState};

use super::plan::{Plan, renumber};
use super::reports::ReportVersion;
use super::{Core, Engine, Phase, RETRY, SELDOM, guarded, now};
use crate::backend::*;
use crate::{Review, Work};

pub(crate) struct GoalRow {
    pub(crate) id: Uuid,
    pub(crate) work: Work,
    /// The message that asked for it, or the latest correction of that message.
    pub(crate) turn: usize,
    /// The request was corrected. Nothing goes on until a reply brings the new plan.
    pub(crate) held: bool,
    /// The request in the owner's words.
    pub(crate) title: String,
    /// The title that the owner gave it instead.
    pub(super) name: Option<String>,
    pub(crate) area: Option<String>,
    /// The owner opened it since its last change.
    pub(super) seen: bool,
    /// The message whose reply brought the current plan.
    pub(crate) origin: Uuid,
    /// The owner withdrew that message, so the plan has no content any more.
    pub(super) withdrawn: bool,
    pub(super) sends: Vec<MailDraft>,
    /// What the reply with the current plan had looked up.
    research: Option<Research>,
    /// Oldest first.
    pub(crate) reports: Vec<ReportVersion>,
    pub(super) next_seq: u64,
    pub(crate) at: u64,
    pub(crate) changed: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Due {
    Check,
    Judgment,
}

impl GoalRow {
    pub(crate) fn shown_title(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.title)
    }
}

impl Core {
    /// The request of `turn` no longer holds as it was, so nothing more is done or sent for it.
    /// Its goal waits for the reply to the message that is about to come.
    pub(super) fn hold_goals(&mut self, turn: usize, at: u64) {
        for index in 0..self.goals.len() {
            let row = &mut self.goals[index];
            if row.turn != turn || row.work.goal.status() != GoalStatus::Open {
                continue;
            }
            let steps = row.work.goal.runs().iter().map(|run| run.step);
            if steps
                .into_iter()
                .any(|step| row.work.goal.state(step) == StepState::Unknown)
            {
                // Nobody knows what it did, so its plan cannot be replaced.
                self.stop_goal(index, at);
                continue;
            }
            row.held = true;
            row.turn = self.turns.len();
            self.end_goal_work(index, at);
        }
    }

    pub(super) fn stop_goal(&mut self, goal: usize, at: u64) {
        let row = &mut self.goals[goal];
        row.held = false;
        row.work.goal.stop();
        self.end_goal_work(goal, at);
    }

    pub(super) fn apply_dropped(&mut self, id: Uuid, at: u64) -> Result<(), &'static str> {
        let goal = self.goals.iter().position(|row| row.id == id);
        let goal = goal.ok_or("no such goal")?;
        self.goals[goal].next_seq += 1;
        self.stop_goal(goal, at);
        Ok(())
    }

    pub(super) fn end_goal_work(&mut self, goal: usize, at: u64) {
        self.stop_jobs(goal);
        if let Some((reviewed, stop)) = &self.reviewing
            && *reviewed == goal
        {
            stop.fire();
        }
        self.withdraw_cards(goal, at);
        self.goal_changed(goal, at);
    }

    /// The goal whose request the message `turn` corrects.
    pub(super) fn corrected_by(&self, turn: usize) -> Option<usize> {
        self.goals
            .iter()
            .position(|row| row.held && row.turn == turn)
    }

    /// The goal that gets the plan of a reply to `turn`. `None` opens one.
    pub(super) fn target(
        &self,
        turn: usize,
        revises: Option<Uuid>,
    ) -> Result<Option<usize>, &'static str> {
        let named = revises
            .map(|id| {
                let held = |row: &GoalRow| row.held && row.id == id;
                let goal = self.goals.iter().position(held);
                goal.ok_or("the goal does not wait for a plan")
            })
            .transpose()?;
        match (self.corrected_by(turn), named) {
            (Some(own), Some(named)) if own != named => {
                Err("the reply is about the goal of another message")
            }
            (own, named) => Ok(own.or(named)),
        }
    }

    pub(super) fn open_goal(
        &mut self,
        turn: usize,
        plan: Plan,
        at: u64,
        withdrawn: bool,
    ) -> Result<(), &'static str> {
        let work = self
            .service
            .open_goal(
                &mut self.thread,
                self.turns[turn].id,
                at,
                &self.config.owner,
                &self.config.agent,
                plan.steps,
            )
            .map_err(|_| "the goal cannot be opened")?;
        let id = Uuid::derived("goal", self.turns[turn].request, 0);
        self.goals.push(GoalRow {
            id,
            work,
            turn,
            held: false,
            title: self.whole_request(turn),
            name: None,
            area: None,
            seen: false,
            origin: self.turns[turn].request,
            withdrawn,
            sends: plan.sends,
            research: None,
            reports: vec![],
            next_seq: 0,
            at,
            changed: at,
        });
        for job in plan.jobs {
            self.push_job(self.goals.len() - 1, job);
        }
        self.report_research(self.goals.len() - 1, plan.research, at)?;
        self.offer_cards(self.goals.len() - 1, at);
        self.feed.push("goals", "item", id.to_string(), at);
        Ok(())
    }

    /// The corrected request goes on in the same goal, under a new plan.
    pub(super) fn revise_goal(
        &mut self,
        goal: usize,
        turn: usize,
        mut plan: Plan,
        at: u64,
        withdrawn: bool,
    ) -> Result<(), &'static str> {
        const BROKEN: &str = "the goal cannot take the plan";
        // Another message can bring the plan after a correction that got no reply of its own.
        let request = self.whole_request(self.goals[goal].turn);
        let row = &mut self.goals[goal];
        renumber(&row.work.goal, &mut plan).ok_or(BROKEN)?;
        row.work
            .goal
            .correct_request(&request, plan.steps)
            .map_err(|_| BROKEN)?;
        if !self.thread.answer(self.turns[turn].id, at, row.work.task()) {
            return Err("the turn had ended");
        }
        row.title = request;
        row.turn = turn;
        row.held = false;
        row.origin = self.turns[turn].request;
        row.withdrawn = withdrawn;
        row.sends = plan.sends;
        for job in plan.jobs {
            self.push_job(goal, job);
        }
        self.report_research(goal, plan.research, at)?;
        self.offer_cards(goal, at);
        self.goal_changed(goal, at);
        Ok(())
    }

    /// The step of the research is over with the reply. Nothing says yet that its result holds.
    fn report_research(
        &mut self,
        goal: usize,
        research: Option<Research>,
        at: u64,
    ) -> Result<(), &'static str> {
        const BROKEN: &str = "the goal cannot take the research";
        let row = &mut self.goals[goal];
        if let Some(research) = &research {
            let run = row.work.goal.start(research.step).map_err(|_| BROKEN)?;
            let reported = row.work.goal.report(run, Outputs::new());
            reported.map_err(|_| BROKEN)?;
        }
        row.research = research.clone();
        if let Some(found) = &research {
            // The pages count also when the worker said nothing about them.
            let silent = found.report.trim().is_empty();
            let result = match silent {
                true => "The worker wrote no report.".to_owned(),
                false => found.report.clone(),
            };
            self.add_result(goal, &result, research, at);
        }
        Ok(())
    }

    /// A receipt or the word of the owner can prove the whole plan of the goal.
    pub(super) fn prove_send(&mut self, goal: usize, reference: String, at: u64) {
        let GoalRow { work, research, .. } = &mut self.goals[goal];
        // What a node did or a worker read needs a check of its own.
        if research.is_none() && !self.jobs.iter().any(|job| job.is_planned(goal, &work.goal)) {
            let version = work.goal.plan_version();
            // The receipt proves the plan only once its last step has reported.
            let _ = self.service.review(
                work,
                version,
                Review::Core(Evidence::Verified(reference)),
                UNIX_EPOCH + Duration::from_millis(at),
            );
        }
    }

    pub(super) fn apply_review(
        &mut self,
        id: Uuid,
        review: Review,
        at: u64,
    ) -> Result<(), &'static str> {
        let goal = self.goals.iter().position(|row| row.id == id);
        let goal = goal.ok_or("no such goal")?;
        let row = &mut self.goals[goal];
        row.next_seq += 1;
        let version = row.work.goal.plan_version();
        let time = UNIX_EPOCH + Duration::from_millis(at);
        self.service
            .review(&mut row.work, version, review, time)
            .map_err(|_| "the goal had no finished result")?;
        self.goal_changed(goal, at);
        Ok(())
    }

    /// What a goal needs before it can be done. The check comes first, and only a verified
    /// result is judged.
    fn review_due(&self, goal: usize) -> Option<Due> {
        let row = &self.goals[goal];
        let plan = row.work.goal.plan();
        let ended = |step: &Step| {
            matches!(
                row.work.goal.state(step.id),
                StepState::Reported(_) | StepState::Skipped(_)
            )
        };
        if row.held
            || row.work.goal.status() != GoalStatus::Open
            // An older core accepted such a plan, and its review could not be applied.
            || plan.steps.is_empty()
            || !plan.steps.iter().all(ended)
        {
            return None;
        }
        let record = row.work.goal.record(row.work.goal.plan_version());
        match (record.verification, record.review) {
            (None, _) => Some(Due::Check),
            (Some(Evidence::Verified(_)), None) => Some(Due::Judgment),
            _ => None,
        }
    }

    fn finished(&self, goal: usize) -> Finished {
        let row = &self.goals[goal];
        let steps = &row.work.goal.plan().steps;
        let results = steps.iter().filter_map(|step| {
            let research = row.research.as_ref();
            let research = research.filter(|research| research.step == step.id);
            self.job_result(goal, step.id)
                .or_else(|| research.cloned().map(StepResult::Research))
                .or_else(|| self.send_result(goal, step.id))
        });
        Finished {
            goal: row.id,
            request: row.title.clone(),
            results: results.collect(),
        }
    }

    pub(crate) fn goal_changed(&mut self, goal: usize, at: u64) {
        let row = &mut self.goals[goal];
        row.changed = at;
        row.seen = false;
        self.feed.push("goals", "item", row.id.to_string(), at);
    }

    /// Stops the open goals whose request was withdrawn. It is written down, so that every later
    /// start stops them at the same place in the journal.
    pub(super) fn drop_withdrawn_goals(&mut self) -> Result<(), Fault> {
        for goal in 0..self.goals.len() {
            let row = &self.goals[goal];
            if !row.withdrawn || row.work.goal.status() != GoalStatus::Open {
                continue;
            }
            let key = LogKey {
                request_id: row.id,
                log_seq: row.next_seq,
            };
            self.record_or_stop(key, Entry::Dropped { at: now() })?;
        }
        Ok(())
    }
}

impl Engine {
    /// Checks finished goals and has them judged, one at a time.
    pub(super) fn review_goals(&self) {
        // For each result: a new plan does not wait for the retry of the old one.
        let mut waits: HashMap<(Uuid, usize), (Instant, Duration)> = HashMap::new();
        let mut core = self.core();
        while !core.closing {
            let due = (0..core.goals.len())
                .filter(|_| core.phase == Phase::Ready)
                .filter_map(|goal| Some((goal, core.review_due(goal)?)))
                .map(|(goal, due)| {
                    let row = &core.goals[goal];
                    let result = (row.id, row.work.goal.plan_version());
                    let wait = waits.get(&result);
                    let left = wait.map(|(at, _)| at.saturating_duration_since(Instant::now()));
                    (left.unwrap_or_default(), goal, due)
                })
                .min_by_key(|(left, ..)| *left);
            let Some((left, goal, due)) = due else {
                core = self.changed.wait(core).expect("core state");
                continue;
            };
            if !left.is_zero() {
                core = self.wait(core, left);
                continue;
            }
            let work = core.finished(goal);
            let version = core.goals[goal].work.goal.plan_version();
            let stop = Stop::new(core.config.reply_limit);
            core.reviewing = Some((goal, stop.clone()));
            drop(core);
            let result = guarded(|| match due {
                Due::Check => self
                    .runtime
                    .verify(&work, &stop)
                    .map(|proof| Entry::Checked {
                        proof: match proof {
                            Evidence::Verified(reference) if reference.trim().is_empty() => {
                                Evidence::Missing
                            }
                            proof => proof,
                        },
                        at: now(),
                    }),
                Due::Judgment => self
                    .runtime
                    .judge(&work, &stop)
                    .map(|accepted| Entry::Judged {
                        accepted,
                        at: now(),
                    }),
            });
            core = self.core();
            core.reviewing = None;
            // A correction may have replaced the result meanwhile.
            if core.closing
                || core.phase != Phase::Ready
                || core.review_due(goal) != Some(due)
                || core.goals[goal].work.goal.plan_version() != version
            {
                continue;
            }
            let entry = match (result, due) {
                (Ok(entry), _) => entry,
                // The same question gets the same refusal, so this is the answer.
                (Err(fault), Due::Check) if fault.kind == FaultKind::Refused => Entry::Checked {
                    proof: Evidence::Unreadable,
                    at: now(),
                },
                (Err(fault), Due::Judgment) if fault.kind == FaultKind::Refused => Entry::Judged {
                    accepted: false,
                    at: now(),
                },
                (Err(_), _) => {
                    let wait = waits.get(&(work.goal, version));
                    let pause = wait.map_or(RETRY, |(_, pause)| (*pause * 2).min(SELDOM));
                    waits.insert((work.goal, version), (Instant::now() + pause, pause));
                    continue;
                }
            };
            waits.remove(&(work.goal, version));
            let key = LogKey {
                request_id: work.goal,
                log_seq: core.goals[goal].next_seq,
            };
            // A failure is kept in the phase, which every reader sees.
            let _ = core.record_or_stop(key, entry);
            self.changed.notify_all();
        }
    }
}
