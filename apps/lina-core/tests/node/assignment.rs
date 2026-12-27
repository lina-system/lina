// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_api::LinaCoreService;
use lina_contract::{NodeId, RunId, node::*};
use lina_goals::sdk::{Step, StepState};
use lina_identity::sdk::{Actor, AgentId, PersonId};
use lina_talk::sdk::Thread;

#[test]
fn cancellation_keeps_the_slot_until_exit_and_quarantines_the_late_report() {
    let mut app = LinaCoreService::default();
    let agent = AgentId::new("worker").unwrap();
    let owner = PersonId::new("owner").unwrap();
    app.agents
        .add(&Actor::Owner, agent.clone(), "Worker", "")
        .unwrap();
    let mut thread = Thread::new(1);
    let mut request = || {
        let turn = thread.start("compile", 30);
        app.open_goal(&mut thread, turn, 1, &owner, &agent, vec![Step::new(1)])
            .unwrap()
    };
    let mut first = request();
    let mut next = request();
    let mut nodes = NodeRuns::default();
    let slot = ExecutionSlot::new(SlotKind::Sandbox, 1024, 60).unwrap();
    let claim = |nodes: &mut NodeRuns, run: &str, generation| {
        let claim = Claim {
            run: RunId::new(run).unwrap(),
            node: NodeId::new("node").unwrap(),
            claim_hash: [generation; 32],
        };
        nodes.claim(claim.clone(), 0, slot, slot)?;
        Ok::<_, ClaimError>(claim)
    };
    let (_, job) = first.assign(1, |run| claim(&mut nodes, run, 1)).unwrap();
    first.goal.stop();
    assert!(nodes.cancel(&job));
    assert_eq!(first.goal.state(1), StepState::Stopped);
    assert!(matches!(
        next.assign(1, |run| claim(&mut nodes, run, 2)),
        Err(lina_api::AssignmentError::Claim(ClaimError::Busy))
    ));
    assert!(matches!(next.goal.state(1), StepState::Queued(_)));
    assert!(nodes.exited(&job));
    let (run, replacement) = next.assign(1, |run| claim(&mut nodes, run, 2)).unwrap();
    assert_eq!(nodes.report(&job, b"late"), Err(ReportError::StaleClaim));
    assert_eq!(nodes.late_report(&job), Some(b"late".as_slice()));
    assert_eq!(nodes.result(&job.run), None);
    assert_eq!(next.goal.state(1), StepState::Running(run));
    assert_eq!(nodes.report(&replacement, b"done"), Ok(Receipt::Recorded));
    next.goal.report(run, Default::default()).unwrap();
    assert_eq!(next.goal.state(1), StepState::Reported(run));
}
