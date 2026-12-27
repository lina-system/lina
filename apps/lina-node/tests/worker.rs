// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use SlotKind::*;
use lina_contract::{NodeId, RunId, node::*};
use lina_node::{ExitReason, WorkerNode};

fn job(run: &str, generation: u8) -> Claim {
    Claim {
        run: RunId::new(run).unwrap(),
        node: NodeId::new("worker").unwrap(),
        claim_hash: [generation; 32],
    }
}

fn slot(kind: SlotKind, memory: u64) -> ExecutionSlot {
    ExecutionSlot::new(kind, memory, 60).unwrap()
}

#[test]
fn admission_checks_the_local_slot_before_reserving_it() {
    let mut core = NodeRuns::default();
    let task = job("render", 1);
    let gpu = slot(Gpu, 1024);
    let mut node = WorkerNode::new(task.node.clone(), vec![slot(General, 4096), gpu]);
    let mut foreign = task.clone();
    foreign.node = NodeId::new("elsewhere").unwrap();
    for (claim, index, request) in [
        (foreign, 1, gpu),
        (task.clone(), 2, gpu),
        (task.clone(), 0, gpu),
        (task.clone(), 1, slot(Gpu, 1025)),
        (task.clone(), 1, ExecutionSlot::new(Gpu, 512, 61).unwrap()),
    ] {
        assert_eq!(
            node.claim(&mut core, claim, index, request),
            Err(ClaimError::Incompatible)
        );
    }
    node.claim(&mut core, task, 1, gpu).unwrap();
    assert_eq!(
        node.claim(&mut core, job("other", 2), 1, gpu),
        Err(ClaimError::Busy)
    );
    node.claim(&mut core, job("other", 2), 0, slot(General, 256))
        .unwrap();
}

#[test]
fn cancellation_discards_the_queue_and_only_frees_the_matching_slot_once() {
    let mut core = NodeRuns::default();
    let task = job("stop", 1);
    let offer = slot(General, 512);
    let mut node = WorkerNode::new(task.node.clone(), vec![offer]);
    node.claim(&mut core, task.clone(), 0, offer).unwrap();
    node.finish(&task, b"discard").unwrap();
    assert!(!node.confirm_exit(&mut core, &job("stop", 2), ExitReason::Cancelled));
    assert!(node.confirm_exit(&mut core, &task, ExitReason::Cancelled));
    node.claim(&mut core, job("next", 1), 0, offer).unwrap();
    assert!(!node.confirm_exit(&mut core, &task, ExitReason::Cancelled));
    assert_eq!(
        node.claim(&mut core, job("third", 1), 0, offer),
        Err(ClaimError::Busy)
    );
    assert_eq!(node.reconnect(&mut core), Ok(0));
    assert_eq!(core.late_report(&task), None);
    assert_eq!(
        node.finish(&task, b"too late"),
        Err(ReportError::StaleClaim)
    );
}

#[test]
fn a_lost_reply_replays_the_same_bytes_once_without_a_second_claim() {
    let mut core = NodeRuns::default();
    let task = job("build", 1);
    let offer = slot(General, 512);
    let mut node = WorkerNode::new(task.node.clone(), vec![offer]);
    node.claim(&mut core, task.clone(), 0, offer).unwrap();
    for _ in 0..2 {
        assert_eq!(node.finish(&task, b"done\0"), Ok(Receipt::Pending));
    }
    assert_eq!(
        node.finish(&task, b"changed"),
        Err(ReportError::ChangedBody)
    );
    // The core committed, but the node never received the reply.
    core.report(&task, b"done\0").unwrap();
    assert_eq!(node.reconnect(&mut core), Ok(1));
    assert_eq!(node.finish(&task, b"done\0"), Ok(Receipt::Recorded));
    assert_eq!(
        node.finish(&task, b"changed"),
        Err(ReportError::ChangedBody)
    );
    assert_eq!(node.reconnect(&mut core), Ok(0));
    assert_eq!(core.result(&task.run), Some(&b"done\0"[..]));
    assert_eq!(
        node.claim(&mut core, task, 0, offer),
        Err(ClaimError::AlreadyClaimed)
    );
}

#[test]
fn a_late_result_survives_reassignment_without_displacing_the_new_result() {
    let mut core = NodeRuns::default();
    let old = job("build", 1);
    let new = job("build", 2);
    let offer = slot(General, 512);
    let mut node = WorkerNode::new(old.node.clone(), vec![offer, offer]);
    node.claim(&mut core, old.clone(), 0, offer).unwrap();
    assert!(core.lose(&old));
    node.claim(&mut core, new.clone(), 1, offer).unwrap();
    node.finish(&new, b"current").unwrap();
    node.finish(&old, b"late").unwrap();
    assert_eq!(node.reconnect(&mut core), Ok(1));
    assert_eq!(core.result(&new.run), Some(&b"current"[..]));
    assert_eq!(core.late_report(&old), Some(&b"late"[..]));
    assert_eq!(node.finish(&old, b"late"), Err(ReportError::StaleClaim));
    assert_eq!(node.reconnect(&mut core), Ok(0));
    assert_eq!(
        node.claim(&mut core, job("next", 1), 0, offer),
        Err(ClaimError::Busy)
    );
    assert!(node.confirm_exit(&mut core, &old, ExitReason::Lost));
    node.claim(&mut core, job("next", 1), 0, offer).unwrap();
}

#[test]
fn exit_before_reconnect_preserves_the_lost_workers_queued_result() {
    let mut core = NodeRuns::default();
    let old = job("render", 1);
    let new = job("render", 2);
    let offer = slot(Gpu, 512);
    let mut node = WorkerNode::new(old.node.clone(), vec![offer]);
    node.claim(&mut core, old.clone(), 0, offer).unwrap();
    node.finish(&old, b"offline").unwrap();
    assert!(!node.confirm_exit(&mut core, &old, ExitReason::Lost));
    assert!(core.lose(&old));
    assert!(node.confirm_exit(&mut core, &old, ExitReason::Lost));
    node.claim(&mut core, new.clone(), 0, offer).unwrap();
    assert_eq!(node.reconnect(&mut core), Ok(0));
    assert_eq!(core.late_report(&old), Some(&b"offline"[..]));
    assert_eq!(core.result(&new.run), None);
    assert!(!node.confirm_exit(&mut core, &old, ExitReason::Lost));
    assert_eq!(
        node.claim(&mut core, job("other", 1), 0, offer),
        Err(ClaimError::Busy)
    );
    node.finish(&new, b"current").unwrap();
    assert_eq!(node.reconnect(&mut core), Ok(1));
    assert_eq!(core.result(&new.run), Some(&b"current"[..]));
}

#[test]
fn a_conflict_is_not_retried_and_does_not_block_other_reports() {
    let mut core = NodeRuns::default();
    let bad = job("a", 1);
    let good = job("b", 1);
    let offer = slot(General, 512);
    let mut node = WorkerNode::new(bad.node.clone(), vec![offer, offer]);
    node.claim(&mut core, bad.clone(), 0, offer).unwrap();
    node.claim(&mut core, good.clone(), 1, offer).unwrap();
    core.report(&bad, b"original").unwrap();
    node.finish(&bad, b"conflict").unwrap();
    node.finish(&good, b"accepted").unwrap();
    assert_eq!(node.reconnect(&mut core), Err(ReportError::ChangedBody));
    assert_eq!(core.result(&bad.run), Some(&b"original"[..]));
    assert_eq!(core.result(&good.run), Some(&b"accepted"[..]));
    assert_eq!(node.reconnect(&mut core), Ok(0));
    assert_eq!(
        node.finish(&bad, b"conflict"),
        Err(ReportError::ChangedBody)
    );
}
