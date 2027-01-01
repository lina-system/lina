// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::collections::BTreeMap;

use crate::{Goal, plan::Step};

const MIN_INTERVAL: u64 = 15 * 60;
const ACTIVE_LIMIT: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutineError {
    TooFrequent,
    Limit,
    Inactive,
    InvalidRun,
    InvalidGoal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutineState {
    Active,
    Paused,
    Removed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FireState {
    Waiting,
    Started(u64),
    Cancelled,
}

pub struct Fire {
    pub queued_at: u64,
    pub state: FireState,
}

#[derive(Default)]
pub struct Routines(Vec<Routine>);

impl Routines {
    pub fn register(&mut self, agent: &str, interval_seconds: u64) -> Result<usize, RoutineError> {
        if interval_seconds < MIN_INTERVAL {
            return Err(RoutineError::TooFrequent);
        }
        if self
            .0
            .iter()
            .filter(|r| r.agent == agent && r.state != RoutineState::Removed)
            .count()
            >= ACTIVE_LIMIT
        {
            return Err(RoutineError::Limit);
        }
        let id = self.0.len();
        self.0.push(Routine {
            agent: agent.into(),
            interval_seconds,
            state: RoutineState::Active,
            last_slot: None,
            active_from: 0,
            history: vec![],
            goals: BTreeMap::new(),
            first_live_fire: 0,
        });
        Ok(id)
    }

    pub fn get_mut(&mut self, id: usize) -> Option<&mut Routine> {
        self.0.get_mut(id)
    }
}

/// Routine-local fire numbers never change, including across a pause.
pub struct Routine {
    agent: String,
    interval_seconds: u64,
    state: RoutineState,
    active_from: u64,
    last_slot: Option<(u64, usize)>,
    history: Vec<Fire>,
    goals: BTreeMap<u64, Goal>,
    first_live_fire: usize,
}

impl Routine {
    pub fn state(&self) -> RoutineState {
        self.state
    }
    pub fn history(&self) -> &[Fire] {
        &self.history
    }
    pub fn goal(&self, id: u64) -> Option<&Goal> {
        self.goals.get(&id)
    }
    pub fn goal_mut(&mut self, id: u64) -> Option<&mut Goal> {
        self.goals.get_mut(&id)
    }

    fn active(&self) -> Result<(), RoutineError> {
        if self.state == RoutineState::Active {
            Ok(())
        } else {
            Err(RoutineError::Inactive)
        }
    }

    /// The scheduler supplies the latest due slot. An overdue slot uses the current clock.
    pub fn due(&mut self, slot: u64, now: u64) -> Result<usize, RoutineError> {
        self.active()?;
        if slot > now || slot < self.active_from {
            return Err(RoutineError::InvalidRun);
        }
        if let Some((last, fire)) = self.last_slot
            && slot.saturating_sub(last) < self.interval_seconds
            // A pause took that fire back, so it cannot stand for a slot after it.
            && self.history[fire].state != FireState::Cancelled
        {
            return Ok(fire);
        }
        let fire = self.queue(now)?;
        self.last_slot = Some((slot, fire));
        Ok(fire)
    }

    /// Manual and scheduled requests share one queue and one clock, in seconds.
    pub fn queue(&mut self, now: u64) -> Result<usize, RoutineError> {
        self.active()?;
        if now < self.active_from {
            return Err(RoutineError::InvalidRun);
        }
        if let Some((id, fire)) = self
            .history
            .iter()
            .enumerate()
            .rev()
            .find(|(_, f)| f.state != FireState::Cancelled)
        {
            match fire.state {
                FireState::Waiting => return Ok(id),
                FireState::Started(at) if now.saturating_sub(at) < MIN_INTERVAL => return Ok(id),
                _ => {}
            }
        }
        let id = self.history.len();
        self.history.push(Fire {
            queued_at: now,
            state: FireState::Waiting,
        });
        Ok(id)
    }

    pub fn start(&mut self, fire: usize, now: u64) -> Result<(), RoutineError> {
        self.active()?;
        let pending = self
            .history
            .get_mut(fire)
            .filter(|f| f.state == FireState::Waiting && f.queued_at <= now)
            .ok_or(RoutineError::InvalidRun)?;
        pending.state = FireState::Started(now);
        Ok(())
    }

    /// Create the goal inside its originating routine so a stop cannot reach unrelated goals.
    pub fn open_goal(
        &mut self,
        fire: usize,
        id: u64,
        owner: &str,
        expected: &str,
        steps: Vec<Step>,
    ) -> Result<&mut Goal, RoutineError> {
        self.active()?;
        if fire < self.first_live_fire
            || !matches!(
                self.history.get(fire).map(|f| f.state),
                Some(FireState::Started(_))
            )
        {
            return Err(RoutineError::InvalidRun);
        }
        let std::collections::btree_map::Entry::Vacant(slot) = self.goals.entry(id) else {
            return Err(RoutineError::InvalidGoal);
        };
        let goal = Goal::new(id, owner, &self.agent, expected, steps)
            .map_err(|_| RoutineError::InvalidGoal)?;
        Ok(slot.insert(goal))
    }

    pub fn stop(&mut self, state: RoutineState) -> Result<(), RoutineError> {
        if self.state == RoutineState::Removed || state == RoutineState::Active {
            return Err(RoutineError::Inactive);
        }
        self.state = state;
        self.first_live_fire = self.history.len();
        for fire in &mut self.history {
            if fire.state == FireState::Waiting {
                fire.state = FireState::Cancelled;
            }
        }
        for goal in self.goals.values_mut() {
            goal.stop();
        }
        Ok(())
    }

    pub fn resume(&mut self, now: u64) -> Result<(), RoutineError> {
        if self.state != RoutineState::Paused {
            return Err(RoutineError::Inactive);
        }
        self.active_from = now;
        self.state = RoutineState::Active;
        Ok(())
    }
}
