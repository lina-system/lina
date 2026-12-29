// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::{Error, Goal, GoalStatus, execution::*, review::Evidence};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ending {
    Completed,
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

impl Goal {
    pub fn status(&self) -> GoalStatus {
        match self.ending {
            None => GoalStatus::Open,
            Some(Ending::Completed) => GoalStatus::Done,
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
        let draft = self.runs.iter().rev().find(|r| {
            matches!(&r.state, RunState::Reported(o) if !o.is_empty()) && !unusable[r.id.index]
        });
        self.close(Ending::Unattainable(Unattainable {
            reason: reason.into(),
            proof: proof.into(),
            alternatives,
            draft: draft.map(|r| r.id),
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
