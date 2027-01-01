// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Goals, recurring work and routines.

mod ending;
mod execution;
mod goals;
mod plan;
mod review;
mod routines;
mod todo;

/// Public operations available to the app API.
pub mod sdk {
    pub use crate::ending::*;
    pub use crate::execution::*;
    pub use crate::goals::*;
    pub use crate::plan::*;
    pub use crate::review::*;
    pub use crate::routines::*;
    pub use crate::todo::*;
    pub use crate::{Error, Goal, GoalStatus, Handoff};
}

use ending::*;
use execution::*;
use plan::*;
use review::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidPlan,
    NotReady,
    NotRunning,
    InvalidOutput,
    WrongAccess,
    StaleHandoff,
    WrongAgent,
    NotReviewable,
    /// The core has not confirmed the claim. A missing or unreadable source proves nothing.
    Unproven,
    UnknownGoal,
    DuplicateGoal,
    /// Both goals already dispatched work, so folding one could repeat it.
    BothStarted,
    Closed,
    /// The time in which it could be taken back is over.
    Expired,
}

/// The coarse state. `Goal::ending` tells the reasons for stopping apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoalStatus {
    Open,
    Done,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    pub goal: u64,
    pub from: String,
    pub to: String,
    pub expected: String,
    pub version: usize,
    sequence: usize,
}

pub struct Goal {
    id: u64,
    owner: String,
    agent: String,
    expected: String,
    ending: Option<Ending>,
    offer: Option<Handoff>,
    sequence: usize,
    plans: Vec<PlanVersion>,
    runs: Vec<Run>,
    /// Accepted reports in the order they arrived. Runs are in queue order.
    reports: Vec<RunId>,
    states: BTreeMap<StepId, StepState>,
    incidents: BTreeMap<Access, Incident>,
    evidence: Vec<(usize, Evidence)>,
    judgments: Vec<Judgment>,
    review_start: usize,
    deliveries: Vec<Delivered>,
    approvals: Vec<Approval>,
    wrong: Vec<WrongValue>,
    absorbed: Vec<u64>,
    corrects: Option<u64>,
}

impl Goal {
    pub fn new(
        id: u64,
        owner: &str,
        agent: &str,
        expected: &str,
        steps: Vec<Step>,
    ) -> Result<Self, Error> {
        if [owner, agent, expected].iter().any(|s| s.trim().is_empty()) {
            return Err(Error::InvalidPlan);
        }
        let mut goal = Self::blank(id, owner, agent, expected);
        goal.revise(steps)?;
        Ok(goal)
    }

    fn blank(id: u64, owner: &str, agent: &str, expected: &str) -> Self {
        Self {
            id,
            owner: owner.into(),
            agent: agent.into(),
            expected: expected.into(),
            ending: None,
            offer: None,
            sequence: 0,
            plans: vec![],
            runs: vec![],
            reports: vec![],
            states: BTreeMap::new(),
            incidents: BTreeMap::new(),
            evidence: vec![],
            judgments: vec![],
            review_start: 0,
            deliveries: vec![],
            approvals: vec![],
            wrong: vec![],
            absorbed: vec![],
            corrects: None,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn agent(&self) -> &str {
        &self.agent
    }
    pub fn plan_versions(&self) -> &[PlanVersion] {
        &self.plans
    }

    fn ensure_open(&self) -> Result<(), Error> {
        if self.ending.is_none() {
            Ok(())
        } else {
            Err(Error::Closed)
        }
    }

    pub fn offer(&mut self, from: &str, to: &str) -> Result<Handoff, Error> {
        self.ensure_open()?;
        if from != self.agent || from == to || to.trim().is_empty() {
            return Err(Error::WrongAgent);
        }
        self.sequence += 1;
        let offer = Handoff {
            goal: self.id,
            from: from.into(),
            to: to.into(),
            expected: self.expected.clone(),
            version: self.plans.len(),
            sequence: self.sequence,
        };
        self.offer = Some(offer.clone());
        Ok(offer)
    }

    pub fn accept(&mut self, recipient: &str, offer: &Handoff) -> Result<(), Error> {
        self.ensure_open()?;
        if recipient != offer.to || self.offer.as_ref() != Some(offer) {
            return Err(Error::StaleHandoff);
        }
        self.agent = recipient.into();
        self.offer = None;
        self.review_start = self.judgments.len();
        Ok(())
    }
}
