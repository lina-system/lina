// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The one way out: every outward act starts in [`Outbox::begin`], which checks the record of
//! earlier attempts, the sender and the owner's permission at that moment.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::approval::{ApprovalState, SingleUseApproval};
use crate::delegation::{Delegation, DelegationState, Scope};
use crate::grant::{Asker, GrantError, owner_only};
use crate::id::{ApprovalId, DelegationId, ProjectId};
use crate::receipt::{
    ActKey, ActionReceipt, Attempt, Authority, ReceiptError, ReceiptState, ReceiverCheck, Report,
};
use lina_contract::outward::{Accounts, ActKind, Controller, OutwardAct, Voice};

/// Why an act does not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// This act happened. Its receipt is the result.
    AlreadyDone,
    /// An attempt is running, nobody has confirmed how it ended, or it arrived altered. Neither an approval nor a
    /// delegation changes that.
    OutcomeUnknown,
    /// The provider does not confirm that the account belongs to the sender the act names.
    SenderNotVerified,
    NoRecipient,
    /// No delegation covers the act, so the owner is asked on a card.
    NeedsApproval,
    /// There is no approval with this id.
    NoSuchApproval,
    /// The approval was used or withdrawn, or the act is not the one the owner approved.
    ApprovalClosed(ApprovalState),
}

impl fmt::Display for Blocked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Blocked::AlreadyDone => f.write_str("this act was done already"),
            Blocked::OutcomeUnknown => {
                f.write_str("an earlier attempt may have gone out; check the receiver first")
            }
            Blocked::SenderNotVerified => {
                f.write_str("the account is not confirmed to belong to this sender")
            }
            Blocked::NoRecipient => f.write_str("a send needs a recipient"),
            Blocked::NeedsApproval => f.write_str("the owner has to approve this act"),
            Blocked::NoSuchApproval => f.write_str("there is no such approval"),
            Blocked::ApprovalClosed(state) => {
                write!(
                    f,
                    "the approval is {state:?}; the owner has to approve again"
                )
            }
        }
    }
}

impl std::error::Error for Blocked {}

#[derive(Clone, Debug, Default)]
pub struct Outbox {
    approvals: BTreeMap<ApprovalId, SingleUseApproval>,
    delegations: BTreeMap<DelegationId, Delegation>,
    ended: BTreeSet<ProjectId>,
    receipts: BTreeMap<ActKey, ActionReceipt>,
}

impl Outbox {
    pub fn approve(
        &mut self,
        by: &Asker,
        id: ApprovalId,
        act: OutwardAct,
    ) -> Result<(), GrantError> {
        owner_only(by)?;
        if self.approvals.contains_key(&id) {
            return Err(GrantError::Taken);
        }
        self.approvals.insert(id, SingleUseApproval::new(act));
        Ok(())
    }

    pub fn withdraw_approval(&mut self, by: &Asker, id: &ApprovalId) -> Result<(), GrantError> {
        owner_only(by)?;
        self.approvals
            .get_mut(id)
            .ok_or(GrantError::Unknown)?
            .withdraw();
        Ok(())
    }

    pub fn delegate(
        &mut self,
        by: &Asker,
        id: DelegationId,
        scope: Scope,
    ) -> Result<(), GrantError> {
        owner_only(by)?;
        if self.delegations.contains_key(&id) {
            return Err(GrantError::Taken);
        }
        if self.ended.contains(&scope.project) {
            return Err(GrantError::ProjectEnded);
        }
        self.delegations.insert(id, Delegation::new(scope));
        Ok(())
    }

    pub fn withdraw_delegation(&mut self, by: &Asker, id: &DelegationId) -> Result<(), GrantError> {
        owner_only(by)?;
        self.delegations
            .get_mut(id)
            .ok_or(GrantError::Unknown)?
            .end(DelegationState::Withdrawn);
        Ok(())
    }

    /// Ends every delegation of the project for good. It only takes permission away, so the core
    /// calls it when the project's record closes and needs no card.
    pub fn end_project(&mut self, project: &ProjectId) {
        self.ended.insert(project.clone());
        for delegation in self.delegations.values_mut() {
            if delegation.scope().project == *project {
                delegation.end(DelegationState::ProjectEnded);
            }
        }
    }

    /// Records an attempt and allows it once. The caller acts only on `Ok`.
    ///
    /// With `approval` that approval is used up. Without one, only a delegation can allow the act.
    pub fn begin(
        &mut self,
        act: &OutwardAct,
        approval: Option<&ApprovalId>,
        accounts: &dyn Accounts,
    ) -> Result<Attempt, Blocked> {
        let key = ActKey::of(act);
        let state = self.receipts.get(&key).map(ActionReceipt::state);
        if state == Some(ReceiptState::Done) {
            return Err(Blocked::AlreadyDone);
        }
        if self
            .receipts
            .iter()
            .any(|(other, receipt)| receipt.is_unsettled() && key.may_repeat(other))
        {
            return Err(Blocked::OutcomeUnknown);
        }
        if act.kind == ActKind::Send && act.recipients.is_empty() {
            return Err(Blocked::NoRecipient);
        }
        let sender = match act.voice {
            Voice::Owner => Controller::Owner,
            Voice::Agent => Controller::Agent(act.agent.clone()),
        };
        if accounts.controller(&act.account) != Some(sender) {
            return Err(Blocked::SenderNotVerified);
        }

        let authority = match approval {
            Some(id) => {
                self.approvals
                    .get_mut(id)
                    .ok_or(Blocked::NoSuchApproval)?
                    .spend(act)
                    .map_err(Blocked::ApprovalClosed)?;
                Authority::Approval(id.clone())
            }
            None => self
                .delegations
                .iter()
                .find(|(_, delegation)| delegation.covers(act))
                .map(|(id, _)| Authority::Delegation(id.clone()))
                .ok_or(Blocked::NeedsApproval)?,
        };
        let receipt = self
            .receipts
            .entry(key)
            .and_modify(|receipt| receipt.start_again(act, authority.clone()))
            .or_insert_with(|| ActionReceipt::start(act, authority));
        Ok(receipt.latest().clone())
    }

    /// Takes the report of the run that made the attempt.
    pub fn report(
        &mut self,
        key: &ActKey,
        attempt: u32,
        report: Report,
    ) -> Result<(), ReceiptError> {
        self.receipt_mut(key)?.report(attempt, report)
    }

    /// Call it when a run ends or is lost, for each act it began.
    pub fn run_ended(&mut self, key: &ActKey, attempt: u32) -> Result<(), ReceiptError> {
        self.receipt_mut(key)?.run_ended(attempt)
    }

    /// Settles an unknown outcome from the receiver's record, or leaves it unknown.
    pub fn check(&mut self, key: &ActKey, check: &ReceiverCheck) -> Result<(), ReceiptError> {
        self.receipt_mut(key)?.check(check)
    }

    /// The owner says that an act with an unknown outcome was done.
    pub fn confirm_done(
        &mut self,
        by: &Asker,
        key: &ActKey,
        attempt: u32,
    ) -> Result<(), ReceiptError> {
        self.receipt_mut(key)?.confirm_done(by, attempt)
    }

    pub fn receipt(&self, key: &ActKey) -> Option<&ActionReceipt> {
        self.receipts.get(key)
    }

    pub fn approval(&self, id: &ApprovalId) -> Option<&SingleUseApproval> {
        self.approvals.get(id)
    }

    pub fn delegation(&self, id: &DelegationId) -> Option<&Delegation> {
        self.delegations.get(id)
    }

    fn receipt_mut(&mut self, key: &ActKey) -> Result<&mut ActionReceipt, ReceiptError> {
        self.receipts.get_mut(key).ok_or(ReceiptError::NoAct)
    }
}
