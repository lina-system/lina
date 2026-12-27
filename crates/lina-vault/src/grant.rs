// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The approval of a sign-in on a person's behalf.

use crate::id::{AgentId, CredentialId, TaskId};
use crate::site::Site;

/// One credential, for one agent, in one task, at one site. A subagent or the next task has none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInScope {
    pub credential: CredentialId,
    pub agent: AgentId,
    pub task: TaskId,
    pub site: Site,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantState {
    Active,
    Withdrawn,
    TaskEnded,
    /// The credential itself was retired.
    CredentialRetired,
}

#[derive(Clone, Debug)]
pub struct SignInGrant {
    scope: SignInScope,
    state: GrantState,
}

impl SignInGrant {
    pub(crate) fn new(scope: SignInScope) -> Self {
        Self {
            scope,
            state: GrantState::Active,
        }
    }

    pub fn scope(&self) -> &SignInScope {
        &self.scope
    }

    pub fn state(&self) -> GrantState {
        self.state
    }

    /// Ends the grant for good and says whether it was active until now.
    pub(crate) fn end(&mut self, state: GrantState) -> bool {
        let was_active = self.state == GrantState::Active;
        if was_active {
            self.state = state;
        }
        was_active
    }
}
