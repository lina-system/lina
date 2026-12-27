// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! In-process node. The caller shares one core ledger across nodes. An offline
//! worker can finish without access to that ledger, but cannot claim new work.

use lina_contract::{
    NodeId,
    node::{Claim, ClaimError, ExecutionSlot, NodeRuns, Receipt, ReportError},
};
use std::collections::BTreeMap;

enum Job {
    Running,
    Pending(Box<[u8]>),
    Recorded(Box<[u8]>),
    Conflict,
}

pub struct WorkerNode {
    id: NodeId,
    slots: Vec<ExecutionSlot>,
    jobs: BTreeMap<Claim, Job>,
}

impl WorkerNode {
    pub fn new(id: NodeId, slots: Vec<ExecutionSlot>) -> Self {
        Self {
            id,
            slots,
            jobs: BTreeMap::new(),
        }
    }

    /// Only a successful claim authorizes a worker. The node supplies the offer.
    pub fn claim(
        &mut self,
        core: &mut NodeRuns,
        claim: Claim,
        slot: u32,
        request: ExecutionSlot,
    ) -> Result<(), ClaimError> {
        let Some(&offer) = self.slots.get(slot as usize) else {
            return Err(ClaimError::Incompatible);
        };
        if claim.node != self.id {
            return Err(ClaimError::Incompatible);
        }
        core.claim(claim.clone(), slot, offer, request)?;
        self.jobs.insert(claim, Job::Running);
        Ok(())
    }

    /// Called with the stopped worker's exit receipt, never just a stop request.
    pub fn cancel_after_exit(&mut self, core: &mut NodeRuns, claim: &Claim) -> bool {
        if !self.jobs.contains_key(claim) {
            return false;
        }
        core.cancel(claim);
        if !core.exited(claim) {
            return false;
        }
        self.jobs.remove(claim);
        true
    }

    /// Queue the original bytes once, even when the core is unreachable.
    pub fn finish(&mut self, claim: &Claim, body: &[u8]) -> Result<Receipt, ReportError> {
        let job = self.jobs.get_mut(claim).ok_or(ReportError::StaleClaim)?;
        match job {
            Job::Conflict => return Err(ReportError::ChangedBody),
            Job::Running => *job = Job::Pending(body.into()),
            Job::Pending(saved) | Job::Recorded(saved) if saved.as_ref() != body => {
                return Err(ReportError::ChangedBody);
            }
            Job::Recorded(_) => return Ok(Receipt::Recorded),
            Job::Pending(_) => {}
        }
        Ok(Receipt::Pending)
    }

    /// Retry pending results and count acknowledgements. A revoked worker's
    /// report remains in the core for comparison only. Its exit frees its slot.
    pub fn reconnect(&mut self, core: &mut NodeRuns) -> Result<usize, ReportError> {
        let mut recorded = 0;
        let mut conflict = false;
        self.jobs.retain(|claim, job| {
            let Job::Pending(body) = job else { return true };
            match core.report(claim, body) {
                Ok(Receipt::Recorded) => {
                    *job = Job::Recorded(std::mem::take(body));
                    recorded += 1;
                }
                Ok(Receipt::Pending) => {}
                Err(ReportError::StaleClaim) => {
                    core.exited(claim);
                    return false;
                }
                Err(ReportError::ChangedBody) => {
                    *job = Job::Conflict;
                    conflict = true;
                }
            }
            true
        });
        if conflict {
            Err(ReportError::ChangedBody)
        } else {
            Ok(recorded)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lina_contract::{RunId, node::SlotKind};

    #[test]
    fn a_stop_request_holds_capacity_until_the_running_worker_exits() {
        let mut core = NodeRuns::default();
        let id = NodeId::new("worker").unwrap();
        let task = |name| Claim {
            node: id.clone(),
            run: RunId::new(name).unwrap(),
            claim_hash: [1; 32],
        };
        let slot = ExecutionSlot::new(SlotKind::Gpu, 1024, 60).unwrap();
        let mut node = WorkerNode::new(id.clone(), vec![slot]);
        node.claim(&mut core, task("first"), 0, slot).unwrap();
        assert!(core.cancel(&task("first")));
        assert_eq!(
            node.claim(&mut core, task("next"), 0, slot),
            Err(ClaimError::Busy)
        );
        assert!(node.cancel_after_exit(&mut core, &task("first")));
        node.claim(&mut core, task("next"), 0, slot).unwrap();
    }
}
