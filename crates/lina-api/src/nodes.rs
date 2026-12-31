// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Work that a node runs, over the routes of `contracts/openapi/platform-node.yaml` that `apps/lina-node`
//! uses. The core keeps only the hash of a claim. Whoever shows another one is out of date.
//!
//! This is the part that Psyche's shared workers replace (decision 0038). An [`Assignment`] says
//! who holds a run and knows no goal. What its [`JobOutcome`] means for one is in `jobs.rs`.

use std::sync::MutexGuard;
use std::time::{Duration, Instant};

use crate::backend::*;
use crate::digest::sha256;
use crate::engine::{Core, Engine, Refusal, now};
use crate::json::Json;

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
    /// With the digest of the one report that counts.
    Ended(Claim, [u8; 32]),
    Stopped,
}

/// What a step of an assignment means to whoever asked for the work.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JobOutcome {
    /// Another claim holds the run, or none does.
    Moved,
    Started,
    /// Comes once for each run.
    Ended(JobEnd),
}

/// How a report compares with what the assignment knows.
#[derive(Debug, PartialEq, Eq)]
enum Receipt {
    New,
    Known,
    Changed,
    Stale,
}

/// Which node holds one run.
pub(crate) struct Assignment {
    state: State,
    /// Counts the claims.
    generation: i64,
    next_seq: u64,
    /// A claim that is not renewed until then is lost.
    until: Instant,
    held_back: Option<(String, Instant)>,
}

impl Assignment {
    pub(crate) fn new() -> Self {
        Self {
            state: State::Queued,
            generation: 0,
            next_seq: 0,
            until: Instant::now(),
            held_back: None,
        }
    }

    /// Takes a step of the journal. One that does not fit changes nothing.
    pub(crate) fn apply(
        &mut self,
        step: JobStep,
        lease: Duration,
    ) -> Result<JobOutcome, &'static str> {
        let (state, outcome) = match (&self.state, step) {
            (State::Queued | State::Claimed(_), JobStep::Claimed { node, claim_hash }) => {
                self.generation += 1;
                self.renew(lease);
                let claim = Claim::hashed(&node, claim_hash);
                (State::Claimed(claim), JobOutcome::Moved)
            }
            (State::Claimed(claim), JobStep::Started) => {
                let claim = claim.clone();
                self.renew(lease);
                (State::Started(claim), JobOutcome::Started)
            }
            (State::Claimed(_), JobStep::Released)
            | (State::Claimed(_) | State::Started(_), JobStep::Lost) => {
                (State::Queued, JobOutcome::Moved)
            }
            (State::Started(claim), JobStep::Ended(end)) => (
                State::Ended(claim.clone(), end.digest),
                JobOutcome::Ended(end),
            ),
            _ => return Err("the job was in another state"),
        };
        self.state = state;
        self.next_seq += 1;
        Ok(outcome)
    }

    /// Nobody gets the run any more. A node that still works on it is told to stop.
    pub(crate) fn stop(&mut self) {
        if !matches!(self.state, State::Ended(..)) {
            self.state = State::Stopped;
        }
    }

    pub(crate) fn running(&self) -> bool {
        matches!(self.state, State::Started(_))
    }

    fn renew(&mut self, lease: Duration) {
        self.until = Instant::now() + lease;
    }

    fn live(&self) -> Option<&Claim> {
        match &self.state {
            State::Claimed(claim) | State::Started(claim) => Some(claim),
            _ => None,
        }
    }

    /// The node has one slot. Its lost work counts until the lease ends.
    fn occupies(&self, node: &str) -> bool {
        matches!(&self.state, State::Started(claim) if claim.node == node)
    }

    fn free_for(&self, node: &str, now: Instant) -> bool {
        let free = match &self.state {
            State::Queued => true,
            // The node asks again, so it has dropped an offer it did not start.
            State::Claimed(claim) => claim.node == node || self.until <= now,
            _ => false,
        };
        free && !self
            .held_back
            .as_ref()
            .is_some_and(|(other, until)| other == node && *until > now)
    }

    fn receipt(&self, claim: &Claim, digest: [u8; 32]) -> Receipt {
        match &self.state {
            State::Started(current) if current == claim => Receipt::New,
            State::Ended(current, known) if current == claim => {
                if *known == digest {
                    Receipt::Known
                } else {
                    Receipt::Changed
                }
            }
            _ => Receipt::Stale,
        }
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
    fn record_job(&mut self, job: usize, step: JobStep) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.jobs[job].id,
            log_seq: self.jobs[job].assignment.next_seq,
        };
        self.record(key, Entry::Job { step, at: now() })
    }

    fn held(&self, run: Uuid, claim: &Claim) -> Option<usize> {
        self.jobs
            .iter()
            .position(|job| job.id == run && job.assignment.live() == Some(claim))
    }

    fn next_job(&self, node: &str, tools: &[String]) -> Option<usize> {
        let now = Instant::now();
        if self.jobs.iter().any(|job| job.assignment.occupies(node)) {
            return None;
        }
        self.jobs.iter().position(|job| {
            job.assignment.free_for(node, now)
                && tools.contains(&job.draft.tool)
                && self.wants_job(job)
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
            ("claim_generation", Json::Int(job.assignment.generation)),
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

impl Engine {
    /// The core without the claims whose lease has ended. Nothing may renew or use one first.
    fn leased(&self) -> Result<MutexGuard<'_, Core>, Refusal> {
        let mut core = self.core();
        core.ready()?;
        for job in 0..core.jobs.len() {
            let row = &core.jobs[job].assignment;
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
                Some(job) => {
                    let lease = core.config.node_lease;
                    core.jobs[job].assignment.renew(lease);
                }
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
        if matches!(core.jobs[job].assignment.state, State::Claimed(_)) {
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
            && matches!(core.jobs[job].assignment.state, State::Claimed(_))
        {
            core.record_job(job, JobStep::Released)?;
            let until = Instant::now() + HOLD_BACK;
            core.jobs[job].assignment.held_back = Some((node.to_owned(), until));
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
        match core.jobs[job].assignment.receipt(claim, end.digest) {
            Receipt::New => {}
            Receipt::Known => return Ok(()),
            Receipt::Changed => {
                return Err(Refusal::new(
                    409,
                    "changed_report",
                    "the run has another result",
                ));
            }
            Receipt::Stale => return Err(stale()),
        }
        core.record_job(job, JobStep::Ended(end))?;
        drop(core);
        self.notify();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEASE: Duration = Duration::from_secs(15);

    fn claimed(node: &str, hash: u8) -> JobStep {
        JobStep::Claimed {
            node: node.into(),
            claim_hash: [hash; 32],
        }
    }

    fn end(digest: u8) -> JobEnd {
        JobEnd {
            digest: [digest; 32],
            finished: true,
            exit_code: Some(0),
            result: Some("done".into()),
        }
    }

    #[test]
    fn an_assignment_ends_once_and_only_under_the_claim_that_started_it() {
        let mut run = Assignment::new();
        let (old, new) = (Claim::hashed("a", [1; 32]), Claim::hashed("b", [2; 32]));
        for early in [JobStep::Started, JobStep::Lost, JobStep::Ended(end(7))] {
            assert!(run.apply(early, LEASE).is_err(), "nobody holds it");
        }
        for (step, outcome) in [
            (claimed("a", 1), JobOutcome::Moved),
            (JobStep::Started, JobOutcome::Started),
            (JobStep::Lost, JobOutcome::Moved),
            (claimed("b", 2), JobOutcome::Moved),
        ] {
            assert_eq!(run.apply(step, LEASE), Ok(outcome));
        }
        assert!(run.apply(JobStep::Ended(end(7)), LEASE).is_err());
        assert_eq!(run.receipt(&new, [7; 32]), Receipt::Stale, "not started");
        assert_eq!(run.apply(JobStep::Started, LEASE), Ok(JobOutcome::Started));
        assert_eq!(run.receipt(&old, [7; 32]), Receipt::Stale);
        assert_eq!(run.receipt(&new, [7; 32]), Receipt::New);
        let ended = run.apply(JobStep::Ended(end(7)), LEASE);
        assert_eq!(ended, Ok(JobOutcome::Ended(end(7))));

        for late in [JobStep::Ended(end(7)), JobStep::Lost, claimed("a", 3)] {
            assert!(run.apply(late, LEASE).is_err(), "it has ended");
        }
        run.stop();
        assert_eq!(run.receipt(&new, [7; 32]), Receipt::Known);
        assert_eq!(run.receipt(&new, [8; 32]), Receipt::Changed);
        assert_eq!(run.receipt(&old, [7; 32]), Receipt::Stale);
    }
}
