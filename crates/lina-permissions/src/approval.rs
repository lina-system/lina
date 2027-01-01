// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The owner's approval of one exact act (LINA 0004, Psyche 0002).

use lina_contract::outward::OutwardAct;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalState {
    Open,
    /// It started its act. It starts nothing more, however that act ended.
    Used,
    /// The act changed after the owner saw it.
    Void,
    Withdrawn,
}

/// It covers the act as the owner saw it, so any difference voids it: another target, body,
/// recipient or attachment, and also another agent after a handoff.
#[derive(Clone, Debug)]
pub struct SingleUseApproval {
    act: OutwardAct,
    state: ApprovalState,
}

impl SingleUseApproval {
    pub(crate) fn new(act: OutwardAct) -> Self {
        Self {
            act,
            state: ApprovalState::Open,
        }
    }

    pub fn act(&self) -> &OutwardAct {
        &self.act
    }

    pub fn state(&self) -> ApprovalState {
        self.state
    }

    /// Uses the approval for `act`. The error is the state that stopped it.
    pub(crate) fn spend(&mut self, act: &OutwardAct) -> Result<(), ApprovalState> {
        if self.state != ApprovalState::Open {
            return Err(self.state);
        }
        if self.act != *act {
            self.state = ApprovalState::Void;
            return Err(ApprovalState::Void);
        }
        self.state = ApprovalState::Used;
        Ok(())
    }

    pub(crate) fn withdraw(&mut self) {
        if self.state == ApprovalState::Open {
            self.state = ApprovalState::Withdrawn;
        }
    }
}
