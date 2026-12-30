// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::{BTreeMap, BTreeSet};

use crate::{Error, Goal, plan::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunId {
    pub(crate) goal: u64,
    pub(crate) index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunState {
    Queued,
    Running,
    Reported(Outputs),
    InvalidOutput,
    AccessLost(Access),
    Unknown,
    NotSent,
    Cancelled { started: bool },
}

#[derive(Clone, Debug)]
pub struct Run {
    pub id: RunId,
    pub step: StepId,
    pub version: usize,
    /// References immutable outputs, keyed by the dependency as written.
    pub inputs: BTreeMap<StepId, RunId>,
    pub state: RunState,
}

impl Run {
    pub(crate) fn cancel(&mut self) {
        if matches!(self.state, RunState::Queued | RunState::Running) {
            self.state = RunState::Cancelled {
                started: self.state == RunState::Running,
            };
        }
    }

    pub(crate) fn started(&self) -> bool {
        !matches!(
            self.state,
            RunState::Queued | RunState::Cancelled { started: false }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Condition,
    Dependency(StepId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepState {
    Waiting(StepId),
    Skipped(Skip),
    Held(Access),
    Queued(RunId),
    Running(RunId),
    Reported(RunId),
    InvalidOutput,
    Unknown,
    NeedsReview,
    KindChanged,
    Removed,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessPrompt {
    pub owner: String,
    pub access: Access,
    pub incident: RunId,
}

pub(crate) struct Incident {
    prompt: AccessPrompt,
    failed: BTreeSet<StepId>,
    pending: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Request(AccessPrompt),
    Notify(AccessPrompt),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    Requested,
    Automatic,
}

impl Goal {
    pub fn runs(&self) -> &[Run] {
        &self.runs
    }
    pub fn run(&self, id: RunId) -> Option<&Run> {
        self.runs.get(id.index).filter(|r| r.id == id)
    }

    pub fn state(&self, step: StepId) -> StepState {
        self.states
            .get(&step)
            .cloned()
            .unwrap_or(StepState::Removed)
    }

    /// The current plan. A goal starts with one and never loses it.
    pub fn plan(&self) -> &PlanVersion {
        self.plans.last().unwrap()
    }

    /// The number of the current plan, counted from one.
    pub fn plan_version(&self) -> usize {
        self.plans.len()
    }

    /// Supply the whole graph in dependency order. Reject invalid edits before cancelling anything.
    pub fn revise(&mut self, steps: Vec<Step>) -> Result<(), Error> {
        self.ensure_open()?;
        let next = PlanVersion::build(&self.plans, steps)?;
        // A corrected copy works with the access the finished goal already had.
        if self.corrects.is_some() {
            let steps = self.plans.iter().flat_map(|p| &p.steps);
            let held: BTreeSet<_> = steps.flat_map(|s| &s.needs).collect();
            if next
                .steps
                .iter()
                .flat_map(|s| &s.needs)
                .any(|a| !held.contains(a))
            {
                return Err(Error::WrongAccess);
            }
        }
        for run in &self.runs {
            if run.state == RunState::Unknown && next.step(run.step).is_none() {
                return Err(Error::NotReady);
            }
        }
        for run in &mut self.runs {
            if next.step(run.step).is_none() {
                run.cancel();
            }
        }
        self.incidents.retain(|_, incident| {
            incident.failed.retain(|&id| next.step(id).is_some());
            !incident.failed.is_empty()
        });
        self.plans.push(next);
        self.advance();
        Ok(())
    }

    /// The owner corrected what they asked for. The goal goes on with the new request
    /// and plan, and keeps its history.
    pub fn correct_request(&mut self, expected: &str, steps: Vec<Step>) -> Result<(), Error> {
        if expected.trim().is_empty() {
            return Err(Error::InvalidPlan);
        }
        self.revise(steps)?;
        self.expected = expected.into();
        Ok(())
    }

    pub(crate) fn outputs(&self, id: RunId) -> &Outputs {
        let RunState::Reported(values) = &self.runs[id.index].state else {
            unreachable!()
        };
        values
    }

    fn inputs(&self, step: &Step) -> Result<BTreeMap<StepId, RunId>, StepState> {
        let mut inputs = BTreeMap::new();
        let mut waiting = None;
        for &id in &step.after {
            let Some(&current) = self.plan().current.get(&id) else {
                waiting = Some(id);
                continue;
            };
            match self.state(current) {
                StepState::Skipped(_) => return Err(StepState::Skipped(Skip::Dependency(id))),
                StepState::Reported(run) => {
                    inputs.insert(id, run);
                }
                _ => waiting = Some(id),
            }
        }
        if let Some(c) = &step.when
            && let Some(&run) = inputs.get(&c.step)
            && self.outputs(run)[&c.field] != c.equals
        {
            return Err(StepState::Skipped(Skip::Condition));
        }
        if let Some(id) = waiting {
            return Err(StepState::Waiting(id));
        }
        Ok(inputs)
    }

    fn queue(&mut self, step: StepId, inputs: BTreeMap<StepId, RunId>) -> StepState {
        let id = RunId {
            goal: self.id,
            index: self.runs.len(),
        };
        self.runs.push(Run {
            id,
            step,
            version: self.plans.len(),
            inputs,
            state: RunState::Queued,
        });
        StepState::Queued(id)
    }

    // Every mutation that can affect dispatch runs this pass. Earlier dependencies
    // are already current, including skips that disappeared after a correction.
    pub(crate) fn advance(&mut self) {
        self.offer = None;
        self.states.clear();
        for i in 0..self.plan().steps.len() {
            let step = &self.plan().steps[i];
            let id = step.id;
            let inputs = self.inputs(step);
            let mut latest = self.runs.iter_mut().rev().find(|r| r.step == id);
            if let Some(run) = latest.as_mut()
                && inputs.as_ref().ok() != Some(&run.inputs)
            {
                run.cancel();
            }
            let latest = latest.map(|r| r.id);
            let state = self.next_state(id, latest, inputs);
            self.states.insert(id, state);
        }
    }

    fn next_state(
        &mut self,
        id: StepId,
        latest: Option<RunId>,
        inputs: Result<BTreeMap<StepId, RunId>, StepState>,
    ) -> StepState {
        let run = latest.map(|r| &self.runs[r.index]);
        if run.is_some_and(|r| r.state == RunState::Unknown) {
            return StepState::Unknown;
        }
        let inputs = match inputs {
            Ok(inputs) => inputs,
            Err(reason) => return reason,
        };
        if let Some(r) = run
            && r.inputs == inputs
        {
            match r.state {
                RunState::Running => return StepState::Running(r.id),
                // Only a requested retry replaces it: the step may have acted outside.
                RunState::Reported(_) if self.is_wrong(r.id) => return StepState::NeedsReview,
                RunState::Reported(_) => return StepState::Reported(r.id),
                _ => {}
            }
        }

        let step = self.plan().step(id).unwrap();
        if let Some(need) = step.needs.iter().find(|a| self.incidents.contains_key(a)) {
            return StepState::Held(need.clone());
        }
        if let Some(r) = run {
            // A cancelled queue entry may itself be a retry of dispatched work.
            if r.inputs != inputs && self.runs.iter().any(|a| a.step == id && a.started()) {
                return StepState::NeedsReview;
            }
            match r.state {
                RunState::Queued => return StepState::Queued(r.id),
                RunState::InvalidOutput => return StepState::InvalidOutput,
                _ => {}
            }
        }
        if self.runs.iter().any(|r| {
            self.plan().current.get(&r.step) == Some(&id)
                && r.started()
                && self.plans[r.version - 1].step(r.step).unwrap().kind != step.kind
        }) {
            return StepState::KindChanged;
        }
        self.queue(id, inputs)
    }

    pub fn start(&mut self, step: StepId) -> Result<RunId, Error> {
        self.ensure_open()?;
        let StepState::Queued(id) = self.state(step) else {
            return Err(Error::NotReady);
        };
        self.runs[id.index].state = RunState::Running;
        self.states.insert(step, StepState::Running(id));
        self.offer = None;
        Ok(id)
    }

    fn running(&self, id: RunId) -> Result<&Run, Error> {
        self.run(id)
            .filter(|r| r.state == RunState::Running)
            .ok_or(Error::NotRunning)
    }

    pub fn report(&mut self, id: RunId, outputs: Outputs) -> Result<(), Error> {
        self.running(id)?;
        self.finish(id, outputs)
    }

    fn finish(&mut self, id: RunId, outputs: Outputs) -> Result<(), Error> {
        let run = &self.runs[id.index];
        let step = self.plan().step(run.step).unwrap();
        let valid = step.accepts(&outputs)
            && step
                .uses
                .iter()
                .all(|i| outputs[&i.repeat_as] == self.outputs(run.inputs[&i.step])[&i.field]);
        // A malformed receipt cannot turn an uncertain send into a retryable failure.
        if !valid && run.state == RunState::Unknown {
            return Err(Error::InvalidOutput);
        }
        self.runs[id.index].state = if valid {
            self.reports.push(id);
            RunState::Reported(outputs)
        } else {
            RunState::InvalidOutput
        };
        self.advance();
        if valid {
            Ok(())
        } else {
            Err(Error::InvalidOutput)
        }
    }

    pub fn retry(&mut self, step: StepId, by: Retry) -> Result<(), Error> {
        self.ensure_open()?;
        let &id = self.plan().current.get(&step).ok_or(Error::NotReady)?;
        if !matches!(
            (self.state(id), by),
            (StepState::InvalidOutput, _) | (StepState::NeedsReview, Retry::Requested)
        ) {
            return Err(Error::NotReady);
        }
        let inputs = self
            .inputs(self.plan().step(id).unwrap())
            .map_err(|_| Error::NotReady)?;
        self.queue(id, inputs);
        self.advance();
        Ok(())
    }

    pub fn outcome_unknown(&mut self, id: RunId) -> Result<(), Error> {
        self.running(id)?;
        self.runs[id.index].state = RunState::Unknown;
        self.advance();
        Ok(())
    }

    /// Some records the receiver's confirmed outcome. None confirms no send occurred.
    pub fn settle(&mut self, id: RunId, confirmed: Option<Outputs>) -> Result<(), Error> {
        self.ensure_open()?;
        if !self.run(id).is_some_and(|r| r.state == RunState::Unknown) {
            return Err(Error::NotReady);
        }
        if let Some(values) = confirmed {
            return self.finish(id, values);
        }
        self.runs[id.index].state = RunState::NotSent;
        self.advance();
        Ok(())
    }

    pub fn lose_access(&mut self, id: RunId, access: Access) -> Result<(), Error> {
        let step = self.running(id)?.step;
        if !self.plan().step(step).unwrap().needs.contains(&access) {
            return Err(Error::WrongAccess);
        }
        self.runs[id.index].state = RunState::AccessLost(access.clone());
        let incident = self
            .incidents
            .entry(access.clone())
            .or_insert_with(|| Incident {
                prompt: AccessPrompt {
                    owner: self.owner.clone(),
                    access,
                    incident: id,
                },
                failed: BTreeSet::new(),
                pending: true,
            });
        incident.failed.insert(step);
        self.advance();
        Ok(())
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        let mut events = vec![];
        for incident in self.incidents.values_mut() {
            if std::mem::take(&mut incident.pending) {
                events.push(Event::Request(incident.prompt.clone()));
                events.push(Event::Notify(incident.prompt.clone()));
            }
        }
        events
    }

    pub fn resolve(&mut self, prompt: &AccessPrompt) -> Result<(), Error> {
        self.ensure_open()?;
        if self.incidents.get(&prompt.access).map(|i| &i.prompt) != Some(prompt) {
            return Err(Error::WrongAccess);
        }
        self.incidents.remove(&prompt.access);
        self.advance();
        Ok(())
    }
}
