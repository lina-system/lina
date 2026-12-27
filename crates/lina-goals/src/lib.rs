// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Goals, recurring work and routines.

mod execution;
mod plan;
mod routines;

/// Public operations available to the app API.
pub mod sdk {
    pub use crate::execution::*;
    pub use crate::plan::*;
    pub use crate::routines::*;
    pub use crate::{Error, Evidence, Goal, GoalStatus, Handoff, Judgment};
}

use execution::*;
use plan::*;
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
    Closed,
}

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

#[derive(Debug, PartialEq, Eq)]
pub enum Evidence {
    Verified(String),
    Missing,
    Unreadable,
}

#[derive(Debug)]
pub struct Judgment {
    pub version: usize,
    pub agent: String,
    pub accepted: bool,
}

pub struct Goal {
    id: u64,
    owner: String,
    agent: String,
    expected: String,
    status: GoalStatus,
    offer: Option<Handoff>,
    sequence: usize,
    plans: Vec<PlanVersion>,
    runs: Vec<Run>,
    states: BTreeMap<StepId, StepState>,
    incidents: BTreeMap<Access, Incident>,
    evidence: Vec<(usize, Evidence)>,
    judgments: Vec<Judgment>,
    review_start: usize,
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
        let mut goal = Self {
            id,
            owner: owner.into(),
            agent: agent.into(),
            expected: expected.into(),
            status: GoalStatus::Open,
            offer: None,
            sequence: 0,
            plans: vec![],
            runs: vec![],
            states: BTreeMap::new(),
            incidents: BTreeMap::new(),
            evidence: vec![],
            judgments: vec![],
            review_start: 0,
        };
        goal.revise(steps)?;
        Ok(goal)
    }

    pub fn status(&self) -> GoalStatus {
        self.status
    }
    pub fn agent(&self) -> &str {
        &self.agent
    }
    pub fn plan_versions(&self) -> &[PlanVersion] {
        &self.plans
    }
    pub fn evidence(&self) -> &[(usize, Evidence)] {
        &self.evidence
    }
    pub fn judgments(&self) -> &[Judgment] {
        &self.judgments
    }

    fn ensure_open(&self) -> Result<(), Error> {
        if self.status == GoalStatus::Open {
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

    fn reviewable(&self, version: usize) -> Result<(), Error> {
        self.ensure_open()?;
        if self.plans.len() != version
            || self.states.is_empty()
            || !self
                .states
                .values()
                .all(|s| matches!(s, StepState::Reported(_) | StepState::Skipped(_)))
        {
            return Err(Error::NotReviewable);
        }
        Ok(())
    }

    /// The trusted core supplies the outcome of checking the current result.
    pub fn record_evidence(&mut self, version: usize, proof: Evidence) -> Result<(), Error> {
        self.reviewable(version)?;
        self.evidence.push((version, proof));
        self.check_completion();
        Ok(())
    }

    pub fn judge(&mut self, agent: &str, version: usize, accepted: bool) -> Result<(), Error> {
        self.reviewable(version)?;
        if agent != self.agent {
            return Err(Error::WrongAgent);
        }
        self.judgments.push(Judgment {
            version,
            agent: agent.into(),
            accepted,
        });
        self.check_completion();
        Ok(())
    }

    fn check_completion(&mut self) {
        self.offer = None;
        let verified = matches!(self.evidence.last(), Some((v, Evidence::Verified(reference))) if *v == self.plans.len() && !reference.trim().is_empty());
        if verified
            && self.judgments[self.review_start..]
                .last()
                .is_some_and(|j| j.version == self.plans.len() && j.accepted)
        {
            self.status = GoalStatus::Done;
        }
    }
}
