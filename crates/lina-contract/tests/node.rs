// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use SlotKind::*;
use lina_contract::{NodeId, RunId, node::*};

fn claim(run: &str, node: &str, generation: u8) -> Claim {
    Claim {
        run: RunId::new(run).unwrap(),
        node: NodeId::new(node).unwrap(),
        claim_hash: [generation; 32],
    }
}

fn gpu() -> ExecutionSlot {
    ExecutionSlot::new(Gpu, 4096, 60).unwrap()
}

#[test]
fn a_bad_fit_never_reserves_the_slot() {
    let mut runs = NodeRuns::default();
    let job = claim("build", "a", 1);
    assert!(ExecutionSlot::new(General, 0, 5).is_none());
    assert!(ExecutionSlot::new(Sandbox, 1, 0).is_none());
    for request in [
        ExecutionSlot::new(Sandbox, 1, 5).unwrap(),
        ExecutionSlot::new(General, 1, 5).unwrap(),
        ExecutionSlot::new(Gpu, 4097, 5).unwrap(),
        ExecutionSlot::new(Gpu, 1, 61).unwrap(),
    ] {
        assert_eq!(
            runs.claim(job.clone(), 0, gpu(), request),
            Err(ClaimError::Incompatible)
        );
    }
    runs.claim(job, 0, gpu(), gpu()).unwrap();
}

#[test]
fn lost_reply_retries_the_same_bytes_without_starting_another_worker() {
    let mut runs = NodeRuns::default();
    let job = claim("build", "a", 1);
    let other = claim("test", "a", 2);
    runs.claim(job.clone(), 0, gpu(), gpu()).unwrap();
    for _ in 0..2 {
        assert_eq!(runs.register(&job, b"done"), Ok(Receipt::Pending));
        assert_eq!(
            runs.claim(other.clone(), 0, gpu(), gpu()),
            Err(ClaimError::Busy)
        );
        assert!(!runs.lose(&job));
        assert_eq!(runs.result(&job.run), None);
    }
    assert_eq!(runs.report(&job, b"changed"), Err(ReportError::ChangedBody));
    assert_eq!(runs.report(&job, b"done"), Ok(Receipt::Recorded));
    runs.claim(other.clone(), 0, gpu(), gpu()).unwrap();
    assert_eq!(runs.register(&job, b"done"), Ok(Receipt::Recorded));
    assert_eq!(runs.report(&job, b"done"), Ok(Receipt::Recorded));
    assert_eq!(runs.report(&job, b"changed"), Err(ReportError::ChangedBody));
    assert_eq!(
        runs.claim(job.clone(), 1, gpu(), gpu()),
        Err(ClaimError::AlreadyClaimed)
    );
    assert_eq!(runs.result(&job.run), Some(b"done".as_slice()));
    assert!(runs.cancel(&other));
}

#[test]
fn only_the_revoked_workers_exit_can_return_its_slot() {
    let mut runs = NodeRuns::default();
    let job = claim("build", "a", 1);
    let next = claim("test", "a", 2);
    runs.claim(job.clone(), 0, gpu(), gpu()).unwrap();
    runs.register(&job, b"pending").unwrap();
    assert!(!runs.exited(&job));
    assert!(runs.cancel(&job));
    assert!(!runs.exited(&claim("build", "a", 2)));
    assert!(!runs.exited(&claim("build", "b", 1)));
    assert!(!runs.exited(&claim("test", "a", 1)));
    assert_eq!(
        runs.claim(next.clone(), 0, gpu(), gpu()),
        Err(ClaimError::Busy)
    );
    assert!(runs.exited(&job));
    runs.claim(next, 0, gpu(), gpu()).unwrap();
    assert!(!runs.exited(&job));
    assert_eq!(runs.report(&job, b"pending"), Err(ReportError::StaleClaim));
    assert_eq!(runs.result(&job.run), None);
    assert_eq!(
        runs.claim(claim("build", "a", 3), 1, gpu(), gpu()),
        Err(ClaimError::AlreadyClaimed)
    );
    assert_eq!(
        runs.claim(claim("third", "a", 3), 0, gpu(), gpu()),
        Err(ClaimError::Busy)
    );
}

#[test]
fn old_results_survive_for_comparison_only_after_reassignment() {
    let mut runs = NodeRuns::default();
    let old = claim("build", "a", 1);
    let new = claim("build", "b", 2);
    runs.claim(old.clone(), 0, gpu(), gpu()).unwrap();
    assert_eq!(
        runs.claim(new.clone(), 0, gpu(), gpu()),
        Err(ClaimError::AlreadyClaimed)
    );
    assert!(runs.lose(&old));
    assert_eq!(
        runs.claim(old.clone(), 1, gpu(), gpu()),
        Err(ClaimError::AlreadyClaimed)
    );
    runs.claim(new.clone(), 0, gpu(), gpu()).unwrap();
    assert_eq!(runs.register(&old, b"old"), Err(ReportError::StaleClaim));
    assert_eq!(runs.result(&new.run), None);
    assert_eq!(runs.report(&new, b"new"), Ok(Receipt::Recorded));
    assert_eq!(runs.report(&old, b"old"), Err(ReportError::StaleClaim));
    assert_eq!(
        runs.report(&claim("build", "a", 2), b"x"),
        Err(ReportError::StaleClaim)
    );
    assert_eq!(runs.late_report(&old), Some(b"old".as_slice()));
    assert_eq!(runs.result(&new.run), Some(b"new".as_slice()));
}

#[test]
fn reconnect_can_resume_the_pending_body_without_trusting_an_old_generation() {
    let mut runs = NodeRuns::default();
    let old = claim("build", "a", 1);
    let new = claim("build", "a", 2);
    runs.claim(old.clone(), 0, gpu(), gpu()).unwrap();
    assert!(runs.lose(&old));
    assert!(runs.exited(&old));
    runs.claim(new.clone(), 0, gpu(), gpu()).unwrap();
    runs.register(&new, b"new").unwrap();
    assert_eq!(runs.pending_report(&new), Some(b"new".as_slice()));
    assert_eq!(runs.pending_report(&old), None);
    assert!(!runs.exited(&old));
    assert!(!runs.cancel(&old));
    assert_eq!(runs.report(&old, b"late"), Err(ReportError::StaleClaim));
    assert_eq!(runs.late_report(&old), Some(b"late".as_slice()));
    assert_eq!(runs.report(&new, b"new"), Ok(Receipt::Recorded));
    assert_eq!(runs.pending_report(&new), None);
    assert_eq!(runs.result(&new.run), Some(b"new".as_slice()));
}
