// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Trusted, in-memory core assembly. Authentication, clocks, provider records
//! and verified evidence come from the host, never from a model response.

use lina_capture::sdk::{CaptureError, EventId, OriginalId, SourceRegistry, WithdrawalTarget};
use lina_channels::sdk::{ConversationHandoff, OriginalRef};
use lina_goals::sdk::{self as goals, Goal, GoalStatus, Step};
use lina_identity::sdk::{Account, Actor, AgentId, Agents, Evidence, PersonId};
use lina_permissions::sdk as permit;
use lina_talk::sdk::{Drafts, Thread, TurnId};
use lina_vault::sdk as vault;
use std::collections::HashMap;
use std::time::SystemTime;

pub mod backend;
mod channels;
pub mod client;
mod commands;
mod delivery;
mod digest;
mod engine;
mod feed;
mod http;
mod ids;
mod jobs;
mod nodes;
mod server;
mod telegram;
mod views;
mod ws;
pub use channels::{Collected, Collector, Collectors};
pub use commands::{Commands, HELP as MESSENGER_HELP};
pub use delivery::Delivery;
pub use engine::{Config, NodeAccess};
pub use ids::random_token;
pub use lina_contract::json;
pub use server::Server;

#[derive(Default)]
pub struct LinaCoreService {
    pub agents: Agents,
    pub drafts: Drafts,
    pub capture: SourceRegistry,
    pub routines: goals::Routines,
    pub vault: vault::Vault,
    pub outbox: permit::Outbox,
    capture_approvals: HashMap<EventId, Vec<permit::ApprovalId>>,
    next_goal: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum WorkError {
    Capture(CaptureError),
    Grant(permit::GrantError),
    StaleTurn,
    UnknownAgent,
    WrongTask,
    Goal(goals::Error),
    Blocked(permit::Blocked),
    Receipt(permit::ReceiptError),
}

/// The task key is stable across retries and agent handoffs.
pub struct Work {
    pub goal: Goal,
    owner: vault::PersonId,
    task: vault::TaskId,
}

#[derive(Debug, PartialEq, Eq)]
pub enum AssignmentError<E> {
    NotQueued,
    Claim(E),
}

pub enum Review<'a> {
    Core(goals::Evidence),
    Agent(&'a AgentId, bool),
}

impl Work {
    fn executor(&self, run: &goals::Run) -> &str {
        let step = self.goal.plan_versions()[run.version - 1]
            .steps
            .iter()
            .find(|s| s.id == run.step)
            .expect("run belongs to its plan");
        match &step.kind {
            goals::StepKind::Worker => self.goal.agent(),
            goals::StepKind::Delegated(agent) => agent,
        }
    }

    /// The node host reserves capacity first. A refusal leaves the run queued.
    /// Runs are append-only, so a retry gets a distinct protocol identifier.
    pub fn assign<C, E>(
        &mut self,
        step: goals::StepId,
        claim: impl FnOnce(&str) -> Result<C, E>,
    ) -> Result<(goals::RunId, C), AssignmentError<E>> {
        let goals::StepState::Queued(id) = self.goal.state(step) else {
            return Err(AssignmentError::NotQueued);
        };
        let index = self
            .goal
            .runs()
            .iter()
            .position(|run| run.id == id)
            .expect("queued run");
        let claim =
            claim(&format!("{}/run-{index}", self.task())).map_err(AssignmentError::Claim)?;
        let run = self
            .goal
            .start(step)
            .expect("exclusively borrowed queued step");
        Ok((run, claim))
    }

    pub fn task(&self) -> &str {
        self.task.as_str()
    }
}

/// Retain this handoff with the turn. The messenger retains the original.
pub struct ChannelTurn {
    pub id: TurnId,
    pub source: ConversationHandoff,
    pub evidence: Evidence,
}

impl LinaCoreService {
    pub fn channel_turn(
        thread: &mut Thread,
        sender: &Account,
        original: &OriginalRef,
        deadline: u64,
    ) -> ChannelTurn {
        ChannelTurn {
            id: thread.start("Messenger message", deadline),
            source: original.handoff(),
            evidence: Evidence::from_source(&Actor::External(sender.clone())),
        }
    }

    /// Only the owner's card approves the act. The original records which
    /// decision to withdraw if the owner later forgets its source.
    pub fn approve_using(
        &mut self,
        by: &permit::Asker,
        id: permit::ApprovalId,
        act: permit::OutwardAct,
        original: &OriginalId,
    ) -> Result<(), WorkError> {
        if !self.capture.is_kept(original) {
            return Err(WorkError::Capture(CaptureError::UnknownOriginal));
        }
        self.outbox
            .approve(by, id.clone(), act)
            .map_err(WorkError::Grant)?;
        self.capture_approvals
            .entry(original.event.clone())
            .or_default()
            .push(id);
        Ok(())
    }

    /// Revoke linked approvals and deliver the withdrawal to the host's other
    /// in-memory stores.
    pub fn forget(
        &mut self,
        by: &permit::Asker,
        event: &EventId,
        mut withdraw: impl FnMut(&EventId, WithdrawalTarget),
    ) -> Result<(), WorkError> {
        if by != &permit::Asker::OwnerCard {
            return Err(WorkError::Grant(permit::GrantError::NotOwner));
        }
        let plan = self.capture.forget(event).map_err(WorkError::Capture)?;
        for target in plan.targets {
            if target == WithdrawalTarget::DependentDecisions
                && let Some(ids) = self.capture_approvals.get(event)
            {
                for id in ids {
                    self.outbox
                        .withdraw_approval(by, id)
                        .map_err(WorkError::Grant)?;
                }
                self.capture_approvals.remove(event);
            }
            withdraw(&plan.event, target);
        }
        Ok(())
    }

    /// Only acknowledge a live turn once its plan and responsible agent are valid.
    pub fn open_goal(
        &mut self,
        thread: &mut Thread,
        turn: TurnId,
        now: u64,
        owner: &PersonId,
        agent: &AgentId,
        steps: Vec<Step>,
    ) -> Result<Work, WorkError> {
        let agent = self.agents.get(agent).ok_or(WorkError::UnknownAgent)?;
        let request = thread
            .turns()
            .last()
            .filter(|t| t.id == turn)
            .ok_or(WorkError::StaleTurn)?;
        let id = self.next_goal;
        let goal = Goal::new(
            id,
            owner.as_str(),
            agent.id().as_str(),
            &request.request,
            steps,
        )
        .map_err(WorkError::Goal)?;
        let task = vault::TaskId::new(format!("goal-{id}")).expect("numeric goal key");
        let owner = vault::PersonId::new(owner.as_str()).expect("validated person id");
        if !thread.answer(turn, now, task.as_str()) {
            return Err(WorkError::StaleTurn);
        }
        self.next_goal += 1;
        Ok(Work { goal, owner, task })
    }

    /// Filling a form does not prove login succeeded. Resolve the access prompt
    /// through the goal SDK only after the host confirms access.
    pub fn sign_in(
        &mut self,
        work: &Work,
        incident: goals::RunId,
        grant: &vault::GrantId,
        at: SystemTime,
        source: &dyn vault::Source,
        form: &mut dyn vault::SignInForm,
    ) -> Result<(), vault::VaultError> {
        let denied = vault::VaultError::NotGranted;
        let run = work.goal.run(incident).ok_or(denied)?;
        let goals::RunState::AccessLost(access @ goals::Access::Login(_)) = &run.state else {
            return Err(denied);
        };
        let latest = work
            .goal
            .runs()
            .iter()
            .rev()
            .find(|other| other.step == run.step);
        if latest.map(|r| r.id) != Some(incident)
            || work.goal.state(run.step) != goals::StepState::Held(access.clone())
        {
            return Err(vault::VaultError::NotGranted);
        }
        let attempt = vault::SignInAttempt {
            holder: work.owner.clone(),
            grant: grant.clone(),
            task: work.task.clone(),
            agent: vault::AgentId::new(work.executor(run))
                .map_err(|_| vault::VaultError::NotGranted)?,
        };
        self.vault.sign_in(at, &attempt, source, form)
    }

    pub fn review(
        &mut self,
        work: &mut Work,
        version: usize,
        review: Review<'_>,
        at: SystemTime,
    ) -> Result<(), goals::Error> {
        match review {
            Review::Core(proof) => work.goal.record_evidence(version, proof)?,
            Review::Agent(agent, accepted) => work.goal.judge(agent.as_str(), version, accepted)?,
        }
        if work.goal.status() == GoalStatus::Done {
            self.vault.end_task(at, &work.task);
        }
        Ok(())
    }

    /// The owner accepts the result as it is. Like any other end, this ends the task's sign-ins.
    pub fn mark_done(&mut self, work: &mut Work, at: SystemTime) -> Result<(), goals::Error> {
        let since = at
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        work.goal.mark_done(since.as_millis() as u64)?;
        self.vault.end_task(at, &work.task);
        Ok(())
    }

    /// Exercise the offline conversation-to-work boundary on a disposable instance.
    pub fn check_assembly(mut self) -> Result<(), &'static str> {
        let agent = AgentId::new("self-check").map_err(|_| "invalid diagnostic agent")?;
        let owner = PersonId::new("self-check").map_err(|_| "invalid diagnostic owner")?;
        self.agents
            .add(&Actor::Owner, agent.clone(), "Self check", "")
            .map_err(|_| "cannot register diagnostic agent")?;
        let mut thread = Thread::new(0);
        let turn = thread.start("check assembly", 1);
        self.open_goal(&mut thread, turn, 0, &owner, &agent, vec![Step::new(1)])
            .map_err(|_| "cannot open diagnostic goal")?
            .goal
            .start(1)
            .map_err(|_| "cannot start diagnostic step")?;
        Ok(())
    }
}
