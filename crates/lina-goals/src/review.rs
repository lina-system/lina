// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A revision of the result is a plan version: a complete result only changes with a new one.

use crate::{Error, Goal, GoalStatus, ending::Ending, execution::*, plan::StepId};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Evidence {
    Verified(String),
    Missing,
    Unreadable,
}

impl Evidence {
    pub(crate) fn reference(&self) -> Option<&str> {
        match self {
            Self::Verified(reference) if !reference.trim().is_empty() => Some(reference),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct Judgment {
    pub version: usize,
    pub agent: String,
    pub accepted: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Delivered {
    pub version: usize,
    pub recipient: String,
    pub proof: Evidence,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Approval {
    pub version: usize,
    pub accepted: bool,
}

/// The latest record of each fact about one revision. None of them implies another.
#[derive(Debug)]
pub struct RevisionRecord<'a> {
    pub delivery: Option<&'a Delivered>,
    pub verification: Option<&'a Evidence>,
    pub review: Option<&'a Judgment>,
    pub approval: Option<&'a Approval>,
}

/// Skipped steps count nowhere. All three agree once the goal is done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub reported: usize,
    pub verified: usize,
    pub planned: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WrongValue {
    /// The revision that used the value.
    pub version: usize,
    pub run: RunId,
    pub field: String,
    pub proof: String,
    /// Steps whose results rest on the value, starting with its own.
    pub affected: Vec<StepId>,
    /// The goal that makes the corrected copy of a finished result.
    pub copy: Option<u64>,
}

impl Goal {
    pub fn evidence(&self) -> &[(usize, Evidence)] {
        &self.evidence
    }
    pub fn judgments(&self) -> &[Judgment] {
        &self.judgments
    }
    pub fn wrong_values(&self) -> &[WrongValue] {
        &self.wrong
    }

    pub fn record(&self, version: usize) -> RevisionRecord<'_> {
        RevisionRecord {
            delivery: self.deliveries.iter().rfind(|d| d.version == version),
            verification: self
                .evidence
                .iter()
                .rfind(|(v, _)| *v == version)
                .map(|(_, proof)| proof),
            review: self.judgments.iter().rfind(|j| j.version == version),
            approval: self.approvals.iter().rfind(|a| a.version == version),
        }
    }

    fn reviewable(&self, version: usize) -> Result<(), Error> {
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
        self.ensure_open()?;
        self.reviewable(version)?;
        self.evidence.push((version, proof));
        self.check_completion();
        Ok(())
    }

    pub fn judge(&mut self, agent: &str, version: usize, accepted: bool) -> Result<(), Error> {
        self.ensure_open()?;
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

    /// The core supplies the receipt. It may arrive late, even after the goal
    /// ended, and stays with the revision that was sent.
    pub fn record_delivery(
        &mut self,
        version: usize,
        recipient: &str,
        proof: Evidence,
    ) -> Result<(), Error> {
        if !(1..=self.plans.len()).contains(&version) || recipient.trim().is_empty() {
            return Err(Error::NotReviewable);
        }
        self.deliveries.push(Delivered {
            version,
            recipient: recipient.into(),
            proof,
        });
        Ok(())
    }

    /// Only the owner approves, and only the current revision. A refusal keeps
    /// that revision from completing, but never reopens a finished goal.
    pub fn approve(&mut self, owner: &str, version: usize, accepted: bool) -> Result<(), Error> {
        if self.status() == GoalStatus::Stopped {
            return Err(Error::Closed);
        }
        self.reviewable(version)?;
        if owner != self.owner {
            return Err(Error::WrongAgent);
        }
        self.approvals.push(Approval { version, accepted });
        if self.ending.is_none() {
            self.check_completion();
        }
        Ok(())
    }

    /// One rule for both completion and the count, so they cannot disagree.
    fn is_verified(&self) -> bool {
        let version = self.plans.len();
        self.reviewable(version).is_ok()
            && self
                .record(version)
                .verification
                .is_some_and(|proof| proof.reference().is_some())
    }

    pub fn progress(&self) -> Progress {
        let count = |wanted: fn(&StepState) -> bool| {
            self.states.values().filter(|state| wanted(state)).count()
        };
        let reported = count(|s| matches!(s, StepState::Reported(_)));
        Progress {
            reported,
            verified: if self.is_verified() { reported } else { 0 },
            planned: count(|s| !matches!(s, StepState::Skipped(_))),
        }
    }

    fn check_completion(&mut self) {
        self.offer = None;
        let version = self.plans.len();
        if self.is_verified()
            && self.judgments[self.review_start..]
                .last()
                .is_some_and(|j| j.version == version && j.accepted)
            && self.record(version).approval.is_none_or(|a| a.accepted)
        {
            self.ending = Some(Ending::Completed);
        }
    }

    /// A value behind the current result proved wrong. An open goal redoes the
    /// affected steps in a new revision. A finished goal stays finished and only
    /// marks those results: `Goals::correct` makes the corrected copy.
    pub fn value_proved_wrong(
        &mut self,
        run: RunId,
        field: &str,
        proof: &Evidence,
    ) -> Result<(), Error> {
        if self.status() == GoalStatus::Stopped {
            return Err(Error::Closed);
        }
        let source = self.run(run).ok_or(Error::NotReady)?;
        let RunState::Reported(outputs) = &source.state else {
            return Err(Error::NotReady);
        };
        // A result that was already replaced says nothing about the current one.
        if !outputs.contains_key(field) || self.state(source.step) != StepState::Reported(run) {
            return Err(Error::NotReady);
        }
        let known = |w: &WrongValue| w.run == run && w.field == field;
        if self.wrong.iter().any(known) {
            return Err(Error::NotReady);
        }
        let proof = proof.reference().ok_or(Error::Unproven)?.into();
        let tainted = self.resting_on(|id| id == run);
        let affected = self.plan().steps.iter().map(|step| step.id);
        let affected = affected
            .filter(|&id| matches!(self.state(id), StepState::Reported(r) if tainted[r.index]))
            .collect();
        self.wrong.push(WrongValue {
            version: self.plans.len(),
            run,
            field: field.into(),
            proof,
            affected,
            copy: None,
        });
        if self.ending.is_none() {
            self.next_revision();
        }
        Ok(())
    }

    /// The same plan again. Records of the last revision do not count for it.
    pub(crate) fn next_revision(&mut self) {
        self.plans.push(self.plan().clone());
        self.advance();
    }

    pub(crate) fn is_wrong(&self, run: RunId) -> bool {
        self.wrong.iter().any(|w| w.run == run)
    }

    /// Marks, by index, the given runs and all that used their outputs.
    /// A run's inputs always precede it.
    pub(crate) fn resting_on(&self, source: impl Fn(RunId) -> bool) -> Vec<bool> {
        let mut marked = Vec::with_capacity(self.runs.len());
        for run in &self.runs {
            marked.push(source(run.id) || run.inputs.values().any(|i| marked[i.index]));
        }
        marked
    }
}
