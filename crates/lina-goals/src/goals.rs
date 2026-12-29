// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::BTreeMap;

use crate::{Error, Goal, ending::Ending, execution::*, plan::StepId};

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
    pub fn current(&mut self, mut id: u64) -> Option<&mut Goal> {
        while let Some(Ending::Merged { into }) = self.goals.get(&id)?.ending() {
            id = *into;
        }
        self.goals.get_mut(&id)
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
}
