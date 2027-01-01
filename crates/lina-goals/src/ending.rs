// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::{Error, Goal, GoalStatus, execution::*, review::Evidence};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    Completed,
    /// The owner accepted the result as it is, whatever its checks say.
    MarkedDone {
        /// In Unix milliseconds.
        at: u64,
    },
    Stopped,
    Unattainable(Unattainable),
    /// The same work goes on in another goal. This one keeps its own history.
    Merged {
        into: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unattainable {
    pub reason: String,
    /// What the core confirmed, such as the notice that cancelled the event.
    pub proof: String,
    /// Empty when the agent found none.
    pub alternatives: Vec<String>,
    /// The latest output that does not rest on a value proved wrong.
    pub draft: Option<RunId>,
}

/// How long the owner can take a done mark back, in milliseconds. It corrects a slip of the hand.
pub const UNDO_LIMIT: u64 = 10 * 60 * 1000;

impl Goal {
    pub(crate) fn nothing_left(&self) -> bool {
        let over = |s: &StepState| matches!(s, StepState::Reported(_) | StepState::Skipped(_));
        self.states.values().all(over)
    }

    /// Whether the owner can mark it done: nothing in its plan is left to do.
    pub fn can_be_marked_done(&self) -> bool {
        self.ending.is_none() && self.nothing_left()
    }

    pub fn mark_done(&mut self, at: u64) -> Result<(), Error> {
        self.ensure_open()?;
        if !self.can_be_marked_done() {
            return Err(Error::NotReady);
        }
        self.close(Ending::MarkedDone { at });
        Ok(())
    }

    /// Whether the owner's own done mark still stands and can be taken back.
    pub fn can_undo_done(&self, at: u64) -> Result<(), Error> {
        let Some(Ending::MarkedDone { at: marked }) = self.ending else {
            return Err(Error::NotReady);
        };
        // A wrong value found since has its own way: a corrected copy beside this goal.
        if self.wrong.iter().any(|w| w.version == self.plans.len()) {
            return Err(Error::NotReady);
        }
        if at.saturating_sub(marked) >= UNDO_LIMIT {
            return Err(Error::Expired);
        }
        Ok(())
    }

    /// The goal is open again, with the checks it had before the mark.
    pub fn undo_done(&mut self, at: u64) -> Result<(), Error> {
        self.can_undo_done(at)?;
        self.ending = None;
        Ok(())
    }

    pub fn status(&self) -> GoalStatus {
        match self.ending {
            None => GoalStatus::Open,
            Some(Ending::Completed | Ending::MarkedDone { .. }) => GoalStatus::Done,
            Some(_) => GoalStatus::Stopped,
        }
    }

    pub fn ending(&self) -> Option<&Ending> {
        self.ending.as_ref()
    }

    pub fn stop(&mut self) {
        if self.ending.is_none() {
            self.close(Ending::Stopped);
        }
    }

    /// The responsible agent ends a goal that nothing can fulfil any more.
    pub fn end_unattainable(
        &mut self,
        agent: &str,
        reason: &str,
        proof: &Evidence,
        alternatives: Vec<String>,
    ) -> Result<(), Error> {
        self.ensure_open()?;
        if agent != self.agent {
            return Err(Error::WrongAgent);
        }
        let proof = proof.reference().ok_or(Error::Unproven)?;
        if reason.trim().is_empty() {
            return Err(Error::Unproven);
        }
        // An act whose outcome is unknown may already have fulfilled the goal.
        if self.runs.iter().any(|r| r.state == RunState::Unknown) {
            return Err(Error::NotReady);
        }
        let unusable = self.resting_on(|id| self.is_wrong(id));
        let draft = self.reports.iter().rev().copied();
        let draft = draft
            .filter(|id| !unusable[id.index])
            .find(|&id| !self.outputs(id).is_empty());
        self.close(Ending::Unattainable(Unattainable {
            reason: reason.into(),
            proof: proof.into(),
            alternatives,
            draft,
        }));
        Ok(())
    }

    pub(crate) fn close(&mut self, ending: Ending) {
        self.ending = Some(ending);
        self.offer = None;
        self.incidents.clear();
        for run in &mut self.runs {
            run.cancel();
        }
        for state in self.states.values_mut() {
            if !matches!(
                state,
                StepState::Reported(_) | StepState::Skipped(_) | StepState::Unknown
            ) {
                *state = StepState::Stopped;
            }
        }
    }
}
