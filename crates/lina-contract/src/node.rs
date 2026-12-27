// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Core-side transitions for authenticated node messages. The caller supplies the
//! verified claim digest, live slot offer and size-checked private report bytes.

use crate::{NodeId, RunId};
use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotKind {
    General,
    Gpu,
    Sandbox,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionSlot {
    pub kind: SlotKind,
    pub memory_mib: NonZeroU64,
    pub timeout_secs: NonZeroU64,
}

impl ExecutionSlot {
    pub fn new(kind: SlotKind, memory_mib: u64, timeout_secs: u64) -> Option<Self> {
        Some(Self {
            kind,
            memory_mib: NonZeroU64::new(memory_mib)?,
            timeout_secs: NonZeroU64::new(timeout_secs)?,
        })
    }

    pub fn accommodates(self, request: Self) -> bool {
        self.kind == request.kind
            && self.memory_mib >= request.memory_mib
            && self.timeout_secs >= request.timeout_secs
    }
}

/// The same three fields identify an assignment in a worker exit receipt.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Claim {
    pub run: RunId,
    pub node: NodeId,
    pub claim_hash: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaimError {
    AlreadyClaimed,
    Incompatible,
    Busy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportError {
    StaleClaim,
    ChangedBody,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receipt {
    Pending,
    Recorded,
}

// Keep raw bodies out of Debug. Only Recorded can supply a run's result.
enum State {
    Running,
    Pending(Box<[u8]>),
    Recorded(Box<[u8]>),
    Revoked {
        awaiting_exit: bool,
        late: Option<Box<[u8]>>,
    },
}

struct Attempt {
    slot: u32,
    state: State,
}

#[derive(Default)]
pub struct NodeRuns {
    occupied: BTreeSet<(NodeId, u32)>,
    // Cancelled and completed runs stay assigned, preventing an accidental restart.
    owners: BTreeMap<RunId, Claim>,
    attempts: BTreeMap<Claim, Attempt>,
}

impl NodeRuns {
    /// Only a successful claim authorizes starting a worker.
    pub fn claim(
        &mut self,
        claim: Claim,
        slot: u32,
        offer: ExecutionSlot,
        request: ExecutionSlot,
    ) -> Result<(), ClaimError> {
        if self.owners.contains_key(&claim.run) || self.attempts.contains_key(&claim) {
            return Err(ClaimError::AlreadyClaimed);
        }
        if !offer.accommodates(request) {
            return Err(ClaimError::Incompatible);
        }
        if !self.occupied.insert((claim.node.clone(), slot)) {
            return Err(ClaimError::Busy);
        }
        self.owners.insert(claim.run.clone(), claim.clone());
        self.attempts.insert(
            claim,
            Attempt {
                slot,
                state: State::Running,
            },
        );
        Ok(())
    }

    /// Explicit stop discards any pending submission. The slot stays reserved until exit.
    pub fn cancel(&mut self, claim: &Claim) -> bool {
        let Some(attempt) = self.attempts.get_mut(claim) else {
            return false;
        };
        if !matches!(attempt.state, State::Running | State::Pending(_)) {
            return false;
        }
        attempt.state = State::Revoked {
            awaiting_exit: true,
            late: None,
        };
        true
    }

    /// Recovery after the hold expires may reassign work with a fresh claim.
    /// A registered report must instead resume delivery.
    pub fn lose(&mut self, claim: &Claim) -> bool {
        if !matches!(
            self.attempts.get(claim).map(|a| &a.state),
            Some(State::Running)
        ) {
            return false;
        }
        self.cancel(claim);
        self.owners.remove(&claim.run);
        true
    }

    pub fn exited(&mut self, claim: &Claim) -> bool {
        let Some(Attempt {
            slot,
            state: State::Revoked { awaiting_exit, .. },
        }) = self.attempts.get_mut(claim)
        else {
            return false;
        };
        if !*awaiting_exit {
            return false;
        }
        *awaiting_exit = false;
        self.occupied.remove(&(claim.node.clone(), *slot))
    }

    /// Registering a body reserves it for an exact replay. It does not free capacity.
    pub fn register(&mut self, claim: &Claim, body: &[u8]) -> Result<Receipt, ReportError> {
        self.submit(claim, body, Receipt::Pending)
    }

    pub fn report(&mut self, claim: &Claim, body: &[u8]) -> Result<Receipt, ReportError> {
        self.submit(claim, body, Receipt::Recorded)
    }

    fn submit(
        &mut self,
        claim: &Claim,
        body: &[u8],
        receipt: Receipt,
    ) -> Result<Receipt, ReportError> {
        let attempt = self
            .attempts
            .get_mut(claim)
            .ok_or(ReportError::StaleClaim)?;
        match &mut attempt.state {
            State::Revoked { late, .. } => {
                late.get_or_insert_with(|| body.into());
                return Err(ReportError::StaleClaim);
            }
            State::Pending(saved) | State::Recorded(saved) if saved.as_ref() != body => {
                return Err(ReportError::ChangedBody);
            }
            State::Recorded(_) => return Ok(Receipt::Recorded),
            State::Pending(_) if receipt == Receipt::Pending => return Ok(Receipt::Pending),
            State::Pending(_) | State::Running => {}
        }
        attempt.state = match receipt {
            Receipt::Pending => State::Pending(body.into()),
            Receipt::Recorded => {
                self.occupied.remove(&(claim.node.clone(), attempt.slot));
                State::Recorded(body.into())
            }
        };
        Ok(receipt)
    }

    /// Resume delivery with the original bytes after a lost response.
    pub fn pending_report(&self, claim: &Claim) -> Option<&[u8]> {
        match &self.attempts.get(claim)?.state {
            State::Pending(body) => Some(body),
            _ => None,
        }
    }

    pub fn result(&self, run: &RunId) -> Option<&[u8]> {
        match &self.attempts.get(self.owners.get(run)?)?.state {
            State::Recorded(body) => Some(body),
            _ => None,
        }
    }

    /// First submission under a revoked claim, for comparison only.
    pub fn late_report(&self, claim: &Claim) -> Option<&[u8]> {
        match &self.attempts.get(claim)?.state {
            State::Revoked { late, .. } => late.as_deref(),
            _ => None,
        }
    }
}
