// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::BTreeMap;

use crate::{Error, Goal, GoalStatus, ending::Ending, execution::*, plan::StepId, review::*};

/// All goals, including ended ones. No goal's state limits what another may do.
#[derive(Default)]
pub struct Goals {
    goals: BTreeMap<u64, Goal>,
}

impl Goals {
    /// Goals that wait for an answer never count against a new one.
    pub fn open(&mut self, goal: Goal) -> Result<(), Error> {
        if self.goals.contains_key(&goal.id) {
            return Err(Error::DuplicateGoal);
        }
        self.goals.insert(goal.id, goal);
        Ok(())
    }

    /// The goal as it was recorded, even after a merge.
    pub fn get(&self, id: u64) -> Option<&Goal> {
        self.goals.get(&id)
    }

    /// The goal that carries the work now. A correction sent to a merged goal lands here.
    pub fn current(&mut self, id: u64) -> Option<&mut Goal> {
        let id = self.survivor(id)?.id;
        self.goals.get_mut(&id)
    }

    fn survivor(&self, id: u64) -> Option<&Goal> {
        let mut goal = self.goals.get(&id)?;
        while let Some(Ending::Merged { into }) = goal.ending() {
            goal = self.goals.get(into)?;
        }
        Some(goal)
    }

    /// Wrong values behind a finished result that no finished copy has corrected yet.
    pub fn needs_recheck(&self, id: u64) -> impl Iterator<Item = &WrongValue> {
        let goal = self.goals.get(&id);
        goal.filter(|goal| goal.status() == GoalStatus::Done)
            .into_iter()
            .flat_map(|goal| &goal.wrong)
            .filter(move |wrong| goal.is_some_and(|goal| self.is_uncorrected(goal, wrong)))
    }

    /// The result still uses the value. A rerun in the goal itself or a finished copy ends that.
    fn is_uncorrected(&self, goal: &Goal, wrong: &WrongValue) -> bool {
        let used = goal.runs[wrong.run.index].step;
        goal.state(used) == StepState::Reported(wrong.run)
            && self.copy_status(wrong) != Some(GoalStatus::Done)
    }

    fn copy_status(&self, wrong: &WrongValue) -> Option<GoalStatus> {
        self.survivor(wrong.copy?).map(Goal::status)
    }

    /// Opens goal `copy` to correct a finished goal beside the original, which
    /// stays as it is. Results that do not rest on a wrong value carry over.
    pub fn correct(&mut self, agent: &str, id: u64, copy: u64) -> Result<(), Error> {
        let original = self.goals.get(&id).ok_or(Error::UnknownGoal)?;
        if agent != original.agent {
            return Err(Error::WrongAgent);
        }
        if self.goals.contains_key(&copy) {
            return Err(Error::DuplicateGoal);
        }
        if self.needs_recheck(id).next().is_none()
            || original
                .wrong
                .iter()
                .any(|w| self.copy_status(w) == Some(GoalStatus::Open))
        {
            return Err(Error::NotReady);
        }
        let open: Vec<bool> = original
            .wrong
            .iter()
            .map(|w| self.is_uncorrected(original, w))
            .collect();
        let corrected = original.corrected_copy(copy);
        self.goals.insert(copy, corrected);
        let original = self.goals.get_mut(&id).expect("found above");
        for (wrong, open) in original.wrong.iter_mut().zip(open) {
            if open {
                wrong.copy = Some(copy);
            }
        }
        Ok(())
    }

    /// Every step that can start now, whatever the other goals wait for.
    pub fn ready(&self) -> impl Iterator<Item = (u64, StepId)> + '_ {
        self.goals.values().flat_map(|goal| {
            goal.states
                .iter()
                .filter(|(_, state)| matches!(state, StepState::Queued(_)))
                .map(|(&step, _)| (goal.id, step))
        })
    }

    /// The responsible agent has judged both to be the same work. The goal that
    /// dispatched work survives, otherwise the older one. Returns the survivor.
    pub fn merge(&mut self, agent: &str, one: u64, other: u64) -> Result<u64, Error> {
        let find = |id| self.goals.get(&id).ok_or(Error::UnknownGoal);
        let (a, b) = (find(one)?, find(other)?);
        if one == other {
            return Err(Error::DuplicateGoal);
        }
        a.ensure_open()?;
        b.ensure_open()?;
        if a.agent != agent || b.agent != agent || a.owner != b.owner {
            return Err(Error::WrongAgent);
        }
        let started = |goal: &Goal| goal.runs.iter().any(Run::started);
        let (keep, fold) = match (started(a), started(b)) {
            (true, true) => return Err(Error::BothStarted),
            (true, false) => (one, other),
            (false, true) => (other, one),
            (false, false) => (one.min(other), one.max(other)),
        };
        let folded = self.goals.get_mut(&fold).expect("found above");
        folded.close(Ending::Merged { into: keep });
        let kept = self.goals.get_mut(&keep).expect("found above");
        kept.absorbed.push(fold);
        // Neither an offer nor a judgment made before covers the added request.
        kept.offer = None;
        kept.review_start = kept.judgments.len();
        Ok(keep)
    }
}

impl Goal {
    /// Goals folded into this one. `Goals::get` still has their requests and history.
    pub fn absorbed(&self) -> &[u64] {
        &self.absorbed
    }

    /// The finished goal whose result this one corrects.
    pub fn corrects(&self) -> Option<u64> {
        self.corrects
    }

    fn corrected_copy(&self, id: u64) -> Self {
        let own = |run: RunId| RunId { goal: id, ..run };
        let mut runs = self.runs.clone();
        for run in &mut runs {
            run.id = own(run.id);
            run.inputs
                .values_mut()
                .for_each(|input| *input = own(*input));
        }
        let mut wrong = self.wrong.clone();
        for value in &mut wrong {
            value.run = own(value.run);
            value.copy = None;
        }
        let mut copy = Self {
            id,
            owner: self.owner.clone(),
            agent: self.agent.clone(),
            expected: self.expected.clone(),
            ending: None,
            offer: None,
            sequence: 0,
            plans: self.plans.clone(),
            runs,
            reports: self.reports.iter().copied().map(own).collect(),
            states: BTreeMap::new(),
            incidents: BTreeMap::new(),
            evidence: vec![],
            judgments: vec![],
            review_start: 0,
            deliveries: vec![],
            approvals: vec![],
            wrong,
            absorbed: vec![],
            corrects: Some(self.id),
        };
        copy.next_revision();
        copy
    }
}
