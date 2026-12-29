// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The record of an outward act and its attempts (#165, decision 0015). An act whose outcome is
//! unknown is checked at the receiver. It is never repeated to find out.

use std::collections::BTreeSet;
use std::fmt;

use crate::act::{ActKind, Attachment, ContentDigest, OutwardAct};
use crate::grant::Asker;
use crate::id::{AccountId, AgentId, ApprovalId, DelegationId, RecipientId, TargetId, TaskId};

/// Tells one act from another. It leaves out the agent, so an act keeps its record after a handoff.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActKey {
    task: TaskId,
    kind: ActKind,
    account: AccountId,
    target: TargetId,
    recipients: BTreeSet<RecipientId>,
    subject: String,
    body: ContentDigest,
    attachments: Vec<Attachment>,
}

impl ActKey {
    pub fn of(act: &OutwardAct) -> Self {
        Self {
            task: act.task.clone(),
            kind: act.kind,
            account: act.account.clone(),
            target: act.target.clone(),
            recipients: act.recipients.clone(),
            subject: act.subject.clone(),
            body: act.body,
            attachments: act.attachments.clone(),
        }
    }

    /// Whether both would reach someone in common for the same task. A run that takes over writes
    /// the text anew or uses another account, and the receiver would still get it twice.
    pub(crate) fn may_repeat(&self, other: &Self) -> bool {
        self.task == other.task
            && self.kind == other.kind
            && self.target == other.target
            && (self.recipients == other.recipients
                || !self.recipients.is_disjoint(&other.recipients))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptState {
    /// Written before the act starts.
    Started,
    Done,
    /// Confirmed that it did not happen.
    Failed,
    Unknown,
    /// The receiver has it, but not as it was approved. It is not done and never repeated.
    Altered,
}

/// What allowed an attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Authority {
    Approval(ApprovalId),
    Delegation(DelegationId),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    /// Counts from 1 within one act.
    pub number: u32,
    pub agent: AgentId,
    pub account: AccountId,
    pub authority: Authority,
}

/// What the run that made the attempt says of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    Done,
    /// It did not go out, and the run knows it. A lost reply is not this.
    NotDone,
    Unclear,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finding {
    /// The receiver has it, exactly as it was approved.
    Accepted,
    /// The receiver has this attempt with another recipient, subject, body or file.
    Altered,
    /// A complete check shows that the receiver does not have it. An empty or late list does not.
    NotAccepted,
    Inconclusive,
}

/// A read of the receiver's own record, which changes nothing there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiverCheck {
    pub attempt: u32,
    /// The account the record was read under.
    pub account: AccountId,
    pub finding: Finding,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiptError {
    /// No act with this key has started.
    NoAct,
    /// It is about an earlier attempt, or one that never was.
    OtherAttempt,
    OtherAccount,
    /// The state of the act does not take this.
    WrongState(ReceiptState),
    NotOwner,
}

impl fmt::Display for ReceiptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ReceiptError::NoAct => f.write_str("no such act has started"),
            ReceiptError::OtherAttempt => f.write_str("this is not about the latest attempt"),
            ReceiptError::OtherAccount => {
                f.write_str("this was read under another account than the act used")
            }
            ReceiptError::WrongState(state) => {
                write!(f, "an act that is {state:?} does not take this")
            }
            ReceiptError::NotOwner => f.write_str("only the owner confirms an outcome by hand"),
        }
    }
}

impl std::error::Error for ReceiptError {}

/// One act: its latest attempt, the ones before it and what became of them.
#[derive(Clone, Debug)]
pub struct ActionReceipt {
    latest: Attempt,
    earlier: Vec<Attempt>,
    state: ReceiptState,
    confirmed_by_owner: bool,
}

impl ActionReceipt {
    pub(crate) fn start(act: &OutwardAct, authority: Authority) -> Self {
        Self {
            latest: attempt(1, act, authority),
            earlier: Vec::new(),
            state: ReceiptState::Started,
            confirmed_by_owner: false,
        }
    }

    /// The outbox calls this only for an act that is confirmed not to have happened.
    pub(crate) fn start_again(&mut self, act: &OutwardAct, authority: Authority) {
        let next = attempt(self.latest.number + 1, act, authority);
        self.earlier.push(std::mem::replace(&mut self.latest, next));
        self.state = ReceiptState::Started;
    }

    pub fn state(&self) -> ReceiptState {
        self.state
    }

    pub fn latest(&self) -> &Attempt {
        &self.latest
    }

    /// The attempts before the latest, oldest first. Each is confirmed not to have happened.
    pub fn earlier(&self) -> &[Attempt] {
        &self.earlier
    }

    /// Whether the owner's word and not the receiver's record settled it.
    pub fn confirmed_by_owner(&self) -> bool {
        self.confirmed_by_owner
    }

    pub(crate) fn is_unsettled(&self) -> bool {
        matches!(
            self.state,
            ReceiptState::Started | ReceiptState::Unknown | ReceiptState::Altered
        )
    }

    pub(crate) fn report(&mut self, number: u32, report: Report) -> Result<(), ReceiptError> {
        self.is_latest(number)?;
        if self.state != ReceiptState::Started {
            return Err(ReceiptError::WrongState(self.state));
        }
        self.state = match report {
            Report::Done => ReceiptState::Done,
            Report::NotDone => ReceiptState::Failed,
            Report::Unclear => ReceiptState::Unknown,
        };
        Ok(())
    }

    /// The run ended. An act it left without a report may have happened.
    pub(crate) fn run_ended(&mut self, number: u32) -> Result<(), ReceiptError> {
        self.is_latest(number)?;
        if self.state == ReceiptState::Started {
            self.state = ReceiptState::Unknown;
        }
        Ok(())
    }

    pub(crate) fn check(&mut self, check: &ReceiverCheck) -> Result<(), ReceiptError> {
        self.is_latest(check.attempt)?;
        if check.account != self.latest.account {
            return Err(ReceiptError::OtherAccount);
        }
        self.state = match (self.state, check.finding) {
            // While the run may still be sending, "not there" can be a moment too early.
            (state @ (ReceiptState::Started | ReceiptState::Done | ReceiptState::Altered), _) => {
                return Err(ReceiptError::WrongState(state));
            }
            (_, Finding::Altered) => ReceiptState::Altered,
            // A receipt that turns up late stops the next attempt.
            (_, Finding::Accepted) => ReceiptState::Done,
            (ReceiptState::Unknown, Finding::NotAccepted) => ReceiptState::Failed,
            (state, _) => state,
        };
        Ok(())
    }

    pub(crate) fn confirm_done(&mut self, by: &Asker, number: u32) -> Result<(), ReceiptError> {
        if *by != Asker::OwnerCard {
            return Err(ReceiptError::NotOwner);
        }
        self.is_latest(number)?;
        if self.state != ReceiptState::Unknown {
            return Err(ReceiptError::WrongState(self.state));
        }
        self.state = ReceiptState::Done;
        self.confirmed_by_owner = true;
        Ok(())
    }

    fn is_latest(&self, number: u32) -> Result<(), ReceiptError> {
        if number != self.latest.number {
            return Err(ReceiptError::OtherAttempt);
        }
        Ok(())
    }
}

fn attempt(number: u32, act: &OutwardAct, authority: Authority) -> Attempt {
    Attempt {
        number,
        agent: act.agent.clone(),
        account: act.account.clone(),
        authority,
    }
}
