// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The work that a goal gives to a node, and what its outcome means for the goal: the step, the
//! report to the person and the next cards. Which node holds the run is in `nodes.rs`.

use lina_goals::sdk::{Goal, GoalStatus, Outputs, StepState};

use crate::backend::*;
use crate::digest::{hex, sha256};
use crate::engine::Core;
use crate::json::Json;
use crate::nodes::{Assignment, JobOutcome};
use crate::telegram::{Origin, Own};

pub(crate) struct Job {
    pub(crate) id: Uuid,
    pub(crate) goal: usize,
    /// The message whose reply asked for the work.
    pub(crate) origin: Uuid,
    pub(crate) draft: JobDraft,
    pub(crate) assignment: Assignment,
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

    /// The hash of the runtime inputs, as the node computes it for a tool without a checkout or kit.
    pub(crate) fn setup(&self) -> String {
        let inputs = Json::List(vec![
            self.draft.tool.as_str().into(),
            Json::Null,
            Json::Null,
            Json::Null,
            Json::Null,
        ]);
        hex(&sha256(inputs.to_string().as_bytes()))
    }
}

impl Core {
    pub(crate) fn push_job(&mut self, goal: usize, draft: JobDraft) {
        self.jobs.push(Job {
            id: Uuid::derived("run", self.goals[goal].id, draft.step),
            goal,
            origin: self.goals[goal].origin,
            draft,
            assignment: Assignment::new(),
            end: None,
        });
    }

    /// Nothing more is run for the goal.
    pub(crate) fn stop_jobs(&mut self, goal: usize) {
        for job in self.jobs.iter_mut().filter(|job| job.goal == goal) {
            job.assignment.stop();
        }
    }

    /// Whether the goal still waits for the job to be done.
    pub(crate) fn wants_job(&self, job: &Job) -> bool {
        let goal = &self.goals[job.goal].work.goal;
        goal.status() == GoalStatus::Open
            && matches!(
                goal.state(job.draft.step),
                StepState::Queued(_) | StepState::Running(_)
            )
    }

    pub(crate) fn apply_job(
        &mut self,
        id: Uuid,
        step: JobStep,
        at: u64,
    ) -> Result<(), &'static str> {
        let job = self.jobs.iter().position(|job| job.id == id);
        let job = job.ok_or("no such job")?;
        let lease = self.config.node_lease;
        let outcome = self.jobs[job].assignment.apply(step, lease)?;
        self.reflect_job(job, outcome, at)
    }

    /// Takes an outcome into the goal. The goal itself refuses a result before the start and a
    /// second one, whoever assigns the work.
    fn reflect_job(
        &mut self,
        index: usize,
        outcome: JobOutcome,
        at: u64,
    ) -> Result<(), &'static str> {
        let job = &mut self.jobs[index];
        let (goal, step) = (job.goal, job.draft.step);
        let row = &mut self.goals[goal];
        let work = &mut row.work.goal;
        match outcome {
            JobOutcome::Moved => {}
            JobOutcome::Started => {
                // A lost claim leaves its run to the next one.
                if !matches!(work.state(step), StepState::Running(_)) {
                    work.start(step).map_err(|_| "the step was not ready")?;
                }
            }
            JobOutcome::Ended(end) => {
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
        self.jobs
            .iter()
            .any(|job| job.goal == goal && job.assignment.running())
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

    /// An assigner that delivers twice or out of order must not make a goal count work twice.
    #[test]
    fn a_goal_takes_a_result_once_and_only_after_the_start() {
        for finished in [true, false] {
            let engine = Engine::new(
                Config::default(),
                Box::new(MemoryStore::default()),
                Box::new(MemoryChannels::default()),
                Box::new(Sends::default()),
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
            let ended = |result: &str| {
                JobOutcome::Ended(JobEnd {
                    digest: [7; 32],
                    finished,
                    exit_code: Some(0),
                    result: Some(result.into()),
                })
            };

            assert!(core.reflect_job(0, ended("early"), 2).is_err());
            assert!(core.notes.is_empty());
            // The first claim was lost after its start.
            for outcome in [JobOutcome::Started, JobOutcome::Moved, JobOutcome::Started] {
                core.reflect_job(0, outcome, 3).unwrap();
            }
            core.reflect_job(0, ended("first"), 4).unwrap();
            assert!(core.reflect_job(0, ended("second"), 5).is_err());

            let [note] = &core.notes[..] else {
                panic!("one report");
            };
            assert!(note.text.ends_with("first"));
            assert_eq!(core.goals[0].changed, 4);
            assert_eq!(core.job_result(0, 1).is_some(), finished);
            assert_eq!(core.job_failure(0, 1).is_some(), !finished);
        }
    }
}
