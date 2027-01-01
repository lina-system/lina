// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What an agent may send from its own account without a card each time (#2325).

use std::collections::BTreeSet;

use crate::id::{AccountId, AgentId, MaterialClass, ProjectId, RecipientId};
use lina_contract::outward::{ActKind, OutwardAct, Voice};

/// Fixed when the owner grants it. For another scope the owner grants another delegation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scope {
    pub agent: AgentId,
    pub account: AccountId,
    pub project: ProjectId,
    pub recipients: BTreeSet<RecipientId>,
    pub class: MaterialClass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelegationState {
    Active,
    Withdrawn,
    ProjectEnded,
}

#[derive(Clone, Debug)]
pub struct Delegation {
    scope: Scope,
    state: DelegationState,
}

impl Delegation {
    pub(crate) fn new(scope: Scope) -> Self {
        Self {
            scope,
            state: DelegationState::Active,
        }
    }

    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    pub fn state(&self) -> DelegationState {
        self.state
    }

    pub(crate) fn end(&mut self, state: DelegationState) {
        if self.state == DelegationState::Active {
            self.state = state;
        }
    }

    pub(crate) fn covers(&self, act: &OutwardAct) -> bool {
        let Some(material) = &act.material else {
            return false;
        };
        self.state == DelegationState::Active
            && act.kind == ActKind::Send
            && act.voice == Voice::Agent
            && act.agent == self.scope.agent
            && act.account == self.scope.account
            && material.is_final
            && material.project == self.scope.project
            && material.class == self.scope.class
            && !act.recipients.is_empty()
            && act.recipients.is_subset(&self.scope.recipients)
    }
}
