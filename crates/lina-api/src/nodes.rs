// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Work that a node runs, over the routes of `contracts/openapi/platform-node.yaml` that `apps/lina-node`
//! uses. The core keeps only the hash of a claim. Whoever shows another one is out of date.

use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use lina_goals::sdk::{Goal, GoalStatus, Outputs, StepState};

use crate::backend::*;
use crate::digest::{hex, sha256};
use crate::engine::{Core, Engine, Refusal, now};
use crate::json::Json;
use crate::telegram::{Origin, Own};

/// A node that could not prepare a job is not offered it again at once.
const HOLD_BACK: Duration = Duration::from_secs(10);

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Claim {
    node: String,
    hash: [u8; 32],
}

impl Claim {
    pub(crate) fn new(node: &str, claim: Uuid) -> Self {
        Self::hashed(node, sha256(&claim.bytes()))
    }

    pub(crate) fn hashed(node: &str, hash: [u8; 32]) -> Self {
        Self {
            node: node.to_owned(),
            hash,
        }
    }
}

enum State {
    Queued,
    /// Offered. The node prepares and has not been given the brief.
    Claimed(Claim),
    Started(Claim),
    Ended(Claim, JobEnd),
    Stopped,
}

pub(crate) struct Job {
    pub(crate) id: Uuid,
    pub(crate) goal: usize,
    /// The message whose reply asked for the work.
    pub(crate) origin: Uuid,
    draft: JobDraft,
    state: State,
    /// Counts the claims.
    generation: i64,
    next_seq: u64,
    /// A claim that is not renewed until then is lost.
    until: Instant,
    held_back: Option<(String, Instant)>,
}

impl Job {
    fn live(&self) -> Option<&Claim> {
        match &self.state {
            State::Claimed(claim) | State::Started(claim) => Some(claim),
            _ => None,
        }
    }

    /// The report of what came of it.
    pub(crate) fn report(&self) -> Uuid {
        Uuid::derived("report", self.id, 0)
    }

    /// Whether the current plan of its goal has the job.
    pub(crate) fn is_planned(&self, index: usize, goal: &Goal) -> bool {
        let plan = goal.plan_versions().last();
        self.goal == index
            && plan.is_some_and(|plan| plan.steps.iter().any(|step| step.id == self.draft.step))
    }

    /// The hash of the runtime inputs, as the node computes it for a tool without a checkout or kit.
    fn setup(&self) -> String {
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

/// A node that asks for work with nothing left to run, or renews what it runs.
pub(crate) struct Poll {
    pub(crate) current: bool,
    pub(crate) room: bool,
    pub(crate) waits: bool,
    pub(crate) tools: Vec<String>,
    /// Each run with its claim.
    pub(crate) claims: Vec<(Uuid, Uuid)>,
}

pub(crate) fn stale() -> Refusal {
    Refusal::new(409, "stale_claim", "the claim no longer holds the run")
}

impl Core {
    pub(crate) fn push_job(&mut self, goal: usize, draft: JobDraft) {
        self.jobs.push(Job {
            id: Uuid::derived("run", self.goals[goal].id, draft.step),
            goal,
            origin: self.goals[goal].origin,
            draft,
            state: State::Queued,
            generation: 0,
            next_seq: 0,
            until: Instant::now(),
            held_back: None,
        });
    }

    /// Nothing more is run for the goal. A node that still works on it is told to stop.
    pub(crate) fn stop_jobs(&mut self, goal: usize) {
        for job in &mut self.jobs {
            if job.goal == goal && !matches!(job.state, State::Ended(..)) {
                job.state = State::Stopped;
            }
        }
    }

    pub(crate) fn apply_job(
        &mut self,
        id: Uuid,
        step: JobStep,
        at: u64,
    ) -> Result<(), &'static str> {
        let index = self.jobs.iter().position(|job| job.id == id);
        let index = index.ok_or("no such job")?;
        let lease = self.config.node_lease;
        let job = &mut self.jobs[index];
        let goal = job.goal;
        let work = &mut self.goals[goal].work;
        job.next_seq += 1;
        let old = std::mem::replace(&mut job.state, State::Queued);
        match (old, step) {
            (State::Queued | State::Claimed(_), JobStep::Claimed { node, claim_hash }) => {
                job.state = State::Claimed(Claim::hashed(&node, claim_hash));
                job.generation += 1;
                job.until = Instant::now() + lease;
            }
            (State::Claimed(claim), JobStep::Started) => {
                // A lost claim leaves its run to the next one.
                if !matches!(work.goal.state(job.draft.step), StepState::Running(_)) {
                    work.goal
                        .start(job.draft.step)
                        .map_err(|_| "the step was not ready")?;
                }
                job.state = State::Started(claim);
                job.until = Instant::now() + lease;
            }
            (State::Claimed(_), JobStep::Released)
            | (State::Claimed(_) | State::Started(_), JobStep::Lost) => {}
            (State::Started(claim), JobStep::Ended(end)) => {
                let StepState::Running(run) = work.goal.state(job.draft.step) else {
                    return Err("the step was not running");
                };
                let text = if end.finished {
                    work.goal.report(run, Outputs::new())
                } else {
                    // It may have done something, so nobody repeats it unasked.
                    work.goal.outcome_unknown(run)
                }
                .map(|()| end.report(&self.goals[goal].title))
                .map_err(|_| "the step took no result")?;
                // A correction can change the title later.
                let own = Own::work(&end, &self.goals[goal].title);
                job.state = State::Ended(claim, end);
                let report = job.report();
                self.push_note(report, text, Origin::Report, at);
                self.notes.last_mut().expect("the new note").own = Some(own);
                self.offer_cards(goal, at);
            }
            _ => return Err("the job was in another state"),
        }
        self.goal_changed(goal, at);
        Ok(())
    }

    fn record_job(&mut self, job: usize, step: JobStep) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.jobs[job].id,
            log_seq: self.jobs[job].next_seq,
        };
        self.record(key, Entry::Job { step, at: now() })
    }

    fn held(&self, run: Uuid, claim: &Claim) -> Option<usize> {
        self.jobs
            .iter()
            .position(|job| job.id == run && job.live() == Some(claim))
    }

    fn next_job(&self, node: &str, tools: &[String]) -> Option<usize> {
        let now = Instant::now();
        // The node has one slot. Its lost work counts until the lease ends.
        let busy = |job: &Job| matches!(&job.state, State::Started(claim) if claim.node == node);
        if self.jobs.iter().any(busy) {
            return None;
        }
        self.jobs.iter().position(|job| {
            let free = match &job.state {
                State::Queued => true,
                // The node asks again, so it has dropped an offer it did not start.
                State::Claimed(claim) => claim.node == node || job.until <= now,
                _ => false,
            };
            let goal = &self.goals[job.goal].work.goal;
            free && tools.contains(&job.draft.tool)
                && goal.status() == GoalStatus::Open
                && matches!(
                    goal.state(job.draft.step),
                    StepState::Queued(_) | StepState::Running(_)
                )
                && !job
                    .held_back
                    .as_ref()
                    .is_some_and(|(other, until)| other == node && *until > now)
        })
    }

    pub(crate) fn job_running(&self, goal: usize) -> bool {
        self.jobs
            .iter()
            .any(|job| job.goal == goal && matches!(job.state, State::Started(_)))
    }

    /// Why the work of a step cannot go on by itself.
    pub(crate) fn job_failure(&self, goal: usize, step: StepId) -> Option<String> {
        let job = self
            .jobs
            .iter()
            .find(|job| job.goal == goal && job.draft.step == step)?;
        match &job.state {
            State::Ended(_, end) if !end.finished => Some(end.failure()),
            _ => None,
        }
    }

    pub(crate) fn job_result(&self, goal: usize, step: StepId) -> Option<StepResult> {
        self.jobs
            .iter()
            .find(|job| (job.goal, job.draft.step) == (goal, step))
            .and_then(|job| match &job.state {
                State::Ended(_, end) if end.finished => Some(StepResult::Job {
                    step,
                    tool: job.draft.tool.clone(),
                    brief: job.draft.brief.clone(),
                    report: end.result.clone().unwrap_or_default(),
                    digest: end.digest,
                }),
                _ => None,
            })
    }

    fn poll_answer(&self, run: Json, stop: Vec<Uuid>) -> Json {
        let stop: Vec<Json> = stop.iter().map(|run| run.to_string().into()).collect();
        Json::object([
            ("run", run),
            ("stop", stop.into()),
            ("notes", vec![].into()),
            ("lease", Json::Float(self.config.node_lease.as_secs_f64())),
        ])
    }

    fn job_ids(&self, job: usize, claim: Uuid) -> Json {
        let job = &self.jobs[job];
        let goal = self.goals[job.goal].id;
        let task = Uuid::derived("task", goal, job.draft.step);
        Json::object([
            ("run", job.id.to_string().into()),
            ("claim", claim.to_string().into()),
            ("claim_generation", Json::Int(job.generation)),
            ("task", task.to_string().into()),
            ("goal", goal.to_string().into()),
            ("tool", job.draft.tool.as_str().into()),
            ("repo", Json::Null),
            ("base", Json::Null),
            ("gpu", Json::Null),
            ("branch", Json::Null),
            ("branch_pushed", false.into()),
            ("branch_at", Json::Null),
        ])
    }
}

impl JobEnd {
    fn failure(&self) -> String {
        match self.exit_code {
            Some(code) => format!("the work ended with exit code {code}"),
            None => "the work was cut off".into(),
        }
    }

    fn report(&self, title: &str) -> String {
        let result = self.result.as_deref().unwrap_or_default().trim();
        let head = if self.finished {
            format!("Finished \"{title}\".")
        } else {
            format!("Could not finish \"{title}\": {}.", self.failure())
        };
        if result.is_empty() {
            head
        } else {
            format!("{head}\n{result}")
        }
    }
}

impl Engine {
    /// The core without the claims whose lease has ended. Nothing may renew or use one first.
    fn leased(&self) -> Result<MutexGuard<'_, Core>, Refusal> {
        let mut core = self.core();
        core.ready()?;
        for job in 0..core.jobs.len() {
            let row = &core.jobs[job];
            if row.live().is_some() && row.until <= Instant::now() {
                core.record_job(job, JobStep::Lost)?;
                self.notify();
            }
        }
        Ok(core)
    }

    pub(crate) fn node_poll(&self, node: &str, poll: Poll) -> Result<Json, Refusal> {
        let mut core = self.leased()?;
        if !poll.current && poll.claims.is_empty() {
            return Err(Refusal::new(
                426,
                "node_version",
                format!("run the node of version {}", env!("CARGO_PKG_VERSION")),
            ));
        }
        let mut stop = vec![];
        for (run, claim) in &poll.claims {
            match core.held(*run, &Claim::new(node, *claim)) {
                Some(job) => core.jobs[job].until = Instant::now() + core.config.node_lease,
                None => stop.push(*run),
            }
        }
        core.empty_polls.remove(node);
        let mut answer = core.poll_answer(Json::Null, stop);
        if poll.current && poll.room && poll.claims.is_empty() {
            let random = || {
                Uuid::random().map_err(|error| Refusal::new(503, "transient", error.to_string()))
            };
            if let Some(job) = core.next_job(node, &poll.tools) {
                let claim = random()?;
                let step = JobStep::Claimed {
                    node: node.to_owned(),
                    claim_hash: sha256(&claim.bytes()),
                };
                core.record_job(job, step)?;
                let offer = core
                    .job_ids(job, claim)
                    .with("setup", core.jobs[job].setup());
                answer = answer.with("prepare", offer);
            } else if poll.waits {
                let epoch = random()?;
                answer = answer.with("queue_epoch", epoch.to_string());
                core.empty_polls
                    .insert(node.to_owned(), (epoch, poll.tools));
            }
        }
        drop(core);
        self.notify();
        Ok(answer)
    }

    /// Hands out the brief. A node that lost the answer gets it again for the same claim.
    pub(crate) fn node_start(
        &self,
        node: &str,
        run: Uuid,
        claim: Uuid,
        setup: Option<&str>,
    ) -> Result<Json, Refusal> {
        let mut core = self.leased()?;
        let Some(job) = core.held(run, &Claim::new(node, claim)) else {
            return Ok(core.poll_answer(Json::Null, vec![run]));
        };
        if setup != Some(&core.jobs[job].setup()) {
            return Err(Refusal::new(
                422,
                "invalid_poll",
                "the node prepared another setup",
            ));
        }
        if matches!(core.jobs[job].state, State::Claimed(_)) {
            core.record_job(job, JobStep::Started)?;
        }
        let given = core
            .job_ids(job, claim)
            .with("brief", core.jobs[job].draft.brief.as_str())
            .with("answers", vec![])
            .with("skills", Json::Null)
            .with("secrets", vec![])
            .with("after", vec![])
            .with("supports_end_report", false);
        let answer = core.poll_answer(given, vec![]);
        drop(core);
        self.notify();
        Ok(answer)
    }

    pub(crate) fn node_release(&self, node: &str, run: Uuid, claim: Uuid) -> Result<Json, Refusal> {
        let mut core = self.leased()?;
        if let Some(job) = core.held(run, &Claim::new(node, claim))
            && matches!(core.jobs[job].state, State::Claimed(_))
        {
            core.record_job(job, JobStep::Released)?;
            core.jobs[job].held_back = Some((node.to_owned(), Instant::now() + HOLD_BACK));
        }
        let answer = core.poll_answer(Json::Null, vec![]);
        drop(core);
        self.notify();
        Ok(answer)
    }

    /// Holds an empty poll's epoch until there is work for the node.
    pub(crate) fn node_wait(&self, node: &str, epoch: Uuid) -> Result<Json, Refusal> {
        let mut core = self.core();
        let until = Instant::now() + core.config.node_lease / 3;
        loop {
            core.ready()?;
            let left = until.saturating_duration_since(Instant::now());
            let Some((_, tools)) = core
                .empty_polls
                .get(node)
                .filter(|(current, _)| *current == epoch && !left.is_zero() && !core.closing)
            else {
                return Ok(Json::Null);
            };
            if core.next_job(node, tools).is_some() {
                core.empty_polls.remove(node);
                return Ok(epoch.to_string().into());
            }
            core = self.wait(core, left);
        }
    }

    /// Takes a result once. The same bytes again only confirm it.
    pub(crate) fn node_end(&self, run: Uuid, claim: &Claim, end: JobEnd) -> Result<(), Refusal> {
        let mut core = self.leased()?;
        let job = core.jobs.iter().position(|job| job.id == run);
        let job = job.ok_or_else(stale)?;
        match &core.jobs[job].state {
            State::Started(current) if current == claim => {}
            State::Ended(current, known) if current == claim => {
                return if known.digest == end.digest {
                    Ok(())
                } else {
                    Err(Refusal::new(
                        409,
                        "changed_report",
                        "the run has another result",
                    ))
                };
            }
            _ => return Err(stale()),
        }
        core.record_job(job, JobStep::Ended(end))?;
        drop(core);
        self.notify();
        Ok(())
    }
}
