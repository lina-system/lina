// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The work that a goal gives to one of the owner's machines, and what its outcome means for the
//! goal: the step, the report to the person and the next cards. Which machine gets it is for the
//! [`WorkerBackend`] to decide.

use std::time::Duration;

use lina_goals::sdk::{Goal, GoalStatus, Outputs, StepState};

use crate::backend::*;
use crate::engine::{Core, Engine, Phase, now};
use crate::telegram::{Origin, Own};

/// How long a change that woke nobody can go unseen.
const LOOK: Duration = Duration::from_secs(1);

pub(crate) struct Job {
    pub(crate) id: Uuid,
    pub(crate) goal: usize,
    /// The message whose reply asked for the work.
    pub(crate) origin: Uuid,
    pub(crate) draft: JobDraft,
    /// The number of the last news that counted.
    taken: u64,
    /// Whether a machine has it right now.
    running: bool,
    /// Nobody gets it any more.
    stopped: bool,
    /// What came of it, once the goal has it.
    end: Option<JobEnd>,
}

impl Job {
    /// The report of what came of it.
    pub(crate) fn report(&self) -> Uuid {
        Uuid::derived("report", self.id, 0)
    }

    /// Whether the current plan of its goal has the job.
    pub(crate) fn is_planned(&self, index: usize, goal: &Goal) -> bool {
        let steps = &goal.plan().steps;
        self.goal == index && steps.iter().any(|step| step.id == self.draft.step)
    }
}

impl Core {
    pub(crate) fn push_job(&mut self, goal: usize, draft: JobDraft) {
        self.jobs.push(Job {
            id: Uuid::derived("run", self.goals[goal].id, draft.step),
            goal,
            origin: self.goals[goal].origin,
            draft,
            taken: 0,
            running: false,
            stopped: false,
            end: None,
        });
    }

    /// Nothing more is run for the goal.
    pub(crate) fn stop_jobs(&mut self, goal: usize) {
        for job in self.jobs.iter_mut().filter(|job| job.goal == goal) {
            job.stopped = true;
            job.running = false;
        }
    }

    /// Whether the goal still waits for the job to be done.
    fn wants_job(&self, job: &Job) -> bool {
        let goal = &self.goals[job.goal].work.goal;
        !job.stopped
            && goal.status() == GoalStatus::Open
            && matches!(
                goal.state(job.draft.step),
                StepState::Queued(_) | StepState::Running(_)
            )
    }

    fn wanted_work(&self) -> Vec<WorkOrder> {
        let wanted = self.jobs.iter().filter(|job| self.wants_job(job));
        let order = |job: &Job| WorkOrder {
            id: job.id,
            tool: job.draft.tool.clone(),
            brief: job.draft.brief.clone(),
        };
        wanted.map(order).collect()
    }

    /// Whether news about a job changes anything. What comes again, or about work that nobody
    /// waits for, does not.
    fn is_news(&self, job: &Job, number: u64, step: &JobStep) -> bool {
        let goal = &self.goals[job.goal].work.goal;
        let started = matches!(goal.state(job.draft.step), StepState::Running(_));
        number > job.taken
            && self.wants_job(job)
            && match step {
                JobStep::Started { .. } => !job.running,
                JobStep::Lost => job.running,
                JobStep::Ended(_) => started,
            }
    }

    /// Takes a step into the goal. The goal itself refuses a result before the start and a
    /// second one.
    pub(crate) fn apply_job(
        &mut self,
        key: LogKey,
        news: JobStep,
        at: u64,
    ) -> Result<(), &'static str> {
        let job = self.jobs.iter_mut().find(|job| job.id == key.request_id);
        let job = job.ok_or("no such job")?;
        job.taken = key.log_seq;
        job.running = matches!(news, JobStep::Started { .. });
        let (goal, step) = (job.goal, job.draft.step);
        let row = &mut self.goals[goal];
        let work = &mut row.work.goal;
        match news {
            JobStep::Lost => {}
            JobStep::Started { .. } => {
                // Lost work goes on as the same run.
                if !matches!(work.state(step), StepState::Running(_)) {
                    work.start(step).map_err(|_| "the step was not ready")?;
                }
            }
            JobStep::Ended(end) => {
                let StepState::Running(run) = work.state(step) else {
                    return Err("the step was not running");
                };
                if end.finished {
                    work.report(run, Outputs::new())
                } else {
                    // It may have done something, so nobody repeats it unasked.
                    work.outcome_unknown(run)
                }
                .map_err(|_| "the step took no result")?;
                let text = report(&end, &row.title);
                // A correction can change the title later.
                let own = Own::work(&end, &row.title);
                job.end = Some(end);
                let report = job.report();
                // What was cut off proves nothing, and the notice has it.
                let result = job.end.as_ref().filter(|end| end.finished);
                let result = result.and_then(|end| end.result.clone());
                self.add_result(goal, &result.unwrap_or_default(), None, at);
                self.push_note(report, text, Origin::Report, at);
                self.notes.last_mut().expect("the new note").own = Some(own);
                self.offer_cards(goal, at);
            }
        }
        self.goal_changed(goal, at);
        Ok(())
    }

    pub(crate) fn job_running(&self, goal: usize) -> bool {
        self.jobs.iter().any(|job| job.goal == goal && job.running)
    }

    /// What the jobs of a goal were asked and what they answered.
    pub(crate) fn job_texts(&self, goal: usize) -> impl Iterator<Item = &str> {
        let jobs = self.jobs.iter().filter(move |job| job.goal == goal);
        jobs.flat_map(|job| {
            let result = job.end.as_ref().and_then(|end| end.result.as_deref());
            [Some(job.draft.brief.as_str()), result]
        })
        .flatten()
    }

    /// The job of a step that has ended, with its end.
    fn ended_job(&self, goal: usize, step: StepId) -> Option<(&Job, &JobEnd)> {
        let of_step = |job: &&Job| job.goal == goal && job.draft.step == step;
        let job = self.jobs.iter().find(of_step)?;
        Some((job, job.end.as_ref()?))
    }

    /// Why the work of a step cannot go on by itself.
    pub(crate) fn job_failure(&self, goal: usize, step: StepId) -> Option<String> {
        let (_, end) = self.ended_job(goal, step)?;
        (!end.finished).then(|| failure(end))
    }

    pub(crate) fn job_result(&self, goal: usize, step: StepId) -> Option<StepResult> {
        let (job, end) = self.ended_job(goal, step)?;
        end.finished.then(|| StepResult::Job {
            step,
            tool: job.draft.tool.clone(),
            brief: job.draft.brief.clone(),
            report: end.result.clone().unwrap_or_default(),
            digest: end.digest,
        })
    }
}

impl Engine {
    /// Tells the machines what is wanted whenever that changes, until the core closes.
    pub(crate) fn give_work(&self) {
        let mut given = None;
        let mut core = self.core();
        while !core.closing {
            // A core that reads its journal again wants nothing yet, which must not stop the work.
            if core.phase == Phase::Ready {
                let wanted = core.wanted_work();
                if given.as_ref() != Some(&wanted) {
                    self.workers.keep(wanted.clone());
                    given = Some(wanted);
                }
            }
            core = self.wait(core, LOOK);
        }
        drop(core);
        self.workers.close();
    }
}

impl WorkInbox for Engine {
    fn accept(&self, order: Uuid, number: u64, step: JobStep) -> Result<(), Fault> {
        let mut core = self.core();
        if core.phase != Phase::Ready {
            return Err(Fault::new(FaultKind::Transient, "the core is not ready"));
        }
        let job = core.jobs.iter().find(|job| job.id == order);
        if !job.is_some_and(|job| core.is_news(job, number, &step)) {
            return Ok(());
        }
        let key = LogKey {
            request_id: order,
            log_seq: number,
        };
        core.record(key, Entry::Job { step, at: now() })?;
        drop(core);
        self.notify();
        Ok(())
    }
}

fn failure(end: &JobEnd) -> String {
    match end.exit_code {
        Some(code) => format!("the work ended with exit code {code}"),
        None => "the work was cut off".into(),
    }
}

fn report(end: &JobEnd, title: &str) -> String {
    let result = end.result.as_deref().unwrap_or_default().trim();
    let head = if end.finished {
        format!("Finished \"{title}\".")
    } else {
        format!("Could not finish \"{title}\": {}.", failure(end))
    };
    if result.is_empty() {
        head
    } else {
        format!("{head}\n{result}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::Sends;
    use crate::engine::{Config, Engine};
    use lina_goals::sdk::Step;

    /// Workers that deliver twice or out of order must not make a goal count work twice.
    #[test]
    fn a_goal_takes_a_result_once_and_only_after_the_start() {
        for finished in [true, false] {
            let engine = Engine::new(
                Config::default(),
                Box::new(MemoryStore::default()),
                Box::new(MemoryChannels::default()),
                Box::new(Sends::default()),
                Box::new(NoWorkers),
            )
            .unwrap();
            engine.start().unwrap();
            engine
                .ask(Uuid::NIL, "sort them", None, None, false)
                .unwrap();
            let mut core = engine.core();
            let reply = Reply::Goal {
                text: "I started on it.".into(),
                revises: None,
                steps: vec![Step::new(1)],
                sends: vec![],
                jobs: vec![JobDraft {
                    step: 1,
                    tool: "demo".into(),
                    brief: "sort".into(),
                }],
            };
            let key = LogKey {
                request_id: Uuid::NIL,
                log_seq: LogKey::END,
            };
            let outcome = Outcome::Reply(reply);
            core.record(key, Entry::Ended { outcome, at: 1 }).unwrap();
            let job = core.jobs[0].id;
            drop(core);
            let started = || JobStep::Started { node: "a".into() };
            let ended = |result: &str| {
                JobStep::Ended(JobEnd {
                    digest: [7; 32],
                    finished,
                    exit_code: Some(0),
                    result: Some(result.into()),
                })
            };
            let news = [
                (1, ended("early")),
                (2, started()),
                (2, started()),
                (3, JobStep::Lost),
                (2, started()),
                (4, started()),
                (3, ended("old")),
                (5, ended("first")),
                (5, ended("first")),
                (6, ended("second")),
                (7, started()),
            ];
            for (number, step) in news {
                engine.accept(job, number, step).unwrap();
            }
            engine.accept(Uuid::NIL, 1, ended("other")).unwrap();

            let core = engine.core();
            assert!(core.wanted_work().is_empty());
            let [note] = &core.notes[..] else {
                panic!("one report");
            };
            assert!(note.text.ends_with("first"));
            assert_eq!(core.job_result(0, 1).is_some(), finished);
            assert_eq!(core.job_failure(0, 1).is_some(), !finished);
        }
    }
}
