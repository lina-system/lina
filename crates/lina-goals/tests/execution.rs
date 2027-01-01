// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_goals::sdk::*;

fn goal(steps: Vec<Step>) -> Goal {
    Goal::new(10, "jun", "lina", "book within budget", steps).unwrap()
}

fn quote(id: u64) -> Step {
    let mut step = Step::new(id);
    step.kind = StepKind::Delegated("buyer".into());
    step.outputs
        .insert("within_budget".into(), OutputType::Bool);
    step
}

fn booking() -> Step {
    let mut step = Step::new(2);
    step.after.push(1);
    step.when = Some(Condition {
        step: 1,
        field: "within_budget".into(),
        equals: TypedOutput::Bool(true),
    });
    step
}

fn finish(g: &mut Goal, id: u64, fields: Outputs) -> RunId {
    let run = g.start(id).unwrap();
    g.report(run, fields).unwrap();
    run
}

fn price(value: bool) -> Outputs {
    [("within_budget".into(), TypedOutput::Bool(value))].into()
}

#[test]
fn false_condition_skips_the_whole_branch_but_not_independent_work() {
    let mut receipt = Step::new(3);
    receipt.after = vec![4, 2];
    let mut archive = Step::new(5);
    archive.after.push(3);
    let mut g = goal(vec![quote(1), booking(), Step::new(4), receipt, archive]);
    finish(&mut g, 1, price(false));
    assert_eq!(g.state(2), StepState::Skipped(Skip::Condition));
    assert_eq!(g.state(3), StepState::Skipped(Skip::Dependency(2)));
    assert_eq!(g.state(5), StepState::Skipped(Skip::Dependency(3)));
    assert!(g.start(3).is_err());
    assert!(g.judge("lina", 1, true).is_err());
    finish(&mut g, 4, Outputs::new());
    assert_eq!(g.status(), GoalStatus::Open);
    g.record_evidence(1, Evidence::Verified("inventory check".into()))
        .unwrap();
    g.judge("lina", 1, true).unwrap();
    assert_eq!(g.status(), GoalStatus::Done);
}

#[test]
fn delegated_outputs_are_checked_and_drive_conditions_directly() {
    for wrong in [
        Outputs::new(),
        [("within_budget".into(), TypedOutput::Text("yes".into()))].into(),
    ] {
        let mut g = goal(vec![quote(1), booking()]);
        let run = g.start(1).unwrap();
        assert_eq!(g.report(run, wrong), Err(Error::InvalidOutput));
        assert_eq!(g.state(1), StepState::InvalidOutput);
        assert!(g.start(2).is_err());
        g.retry(1, Retry::Requested).unwrap();
        finish(&mut g, 1, price(true));
        let book = finish(&mut g, 2, Outputs::new());
        assert_eq!(g.run(book).unwrap().inputs[&1], g.runs()[1].id);
        assert_eq!(g.status(), GoalStatus::Open);
    }
}

#[test]
fn replacing_a_result_rechecks_skips_and_preserves_each_versions_graph() {
    let mut g = goal(vec![quote(1), booking()]);
    finish(&mut g, 1, price(false));
    assert_eq!(g.state(2), StepState::Skipped(Skip::Condition));
    let mut changed = quote(3);
    changed.replaces = Some(1);
    g.revise(vec![changed, booking()]).unwrap();
    assert_eq!(g.plan_versions()[0].steps[0], quote(1));
    assert_eq!(g.plan_versions()[1].steps[0].replaces, Some(1));
    finish(&mut g, 3, price(true));
    let run = g.start(2).unwrap();
    assert_eq!(g.run(run).unwrap().version, 2);
    assert_eq!(g.run(run).unwrap().inputs[&1], g.runs()[1].id);
}

#[test]
fn invalid_edit_is_atomic_and_removed_runs_cannot_deliver_late_results() {
    let mut g = goal(vec![Step::new(1), Step::new(2), Step::new(3)]);
    let running = g.start(1).unwrap();
    let queued = match g.state(2) {
        StepState::Queued(id) => id,
        other => panic!("{other:?}"),
    };
    assert_eq!(g.revise(vec![quote(1)]), Err(Error::InvalidPlan));
    assert_eq!(g.plan_versions().len(), 1);
    g.revise(vec![Step::new(3)]).unwrap();
    for run in [running, queued] {
        assert_eq!(
            g.run(run).unwrap().state,
            RunState::Cancelled {
                started: run == running
            }
        );
        assert_eq!(g.report(run, Outputs::new()), Err(Error::NotRunning));
    }
    assert!(g.retry(1, Retry::Requested).is_err());
    assert_eq!(g.revise(vec![Step::new(1)]), Err(Error::InvalidPlan));
    let retained = g.start(3).unwrap();
    assert_eq!(g.run(retained).unwrap().version, 1);
}

#[test]
fn lost_access_prompts_once_while_other_work_runs_and_resumes_only_held_steps() {
    for need in [
        Access::Login("mail".into()),
        Access::Permission("repo".into()),
        Access::Program("node-a/pdf".into()),
    ] {
        let mut a = Step::new(1);
        a.needs.push(need.clone());
        let mut b = Step::new(2);
        b.needs.push(need.clone());
        let mut g = goal(vec![a, b, Step::new(3), Step::new(4)]);
        let failed = g.start(1).unwrap();
        let other = g.start(3).unwrap();
        g.lose_access(failed, need.clone()).unwrap();
        assert_eq!(g.state(2), StepState::Held(need.clone()));
        assert!(g.start(2).is_err());
        assert!(g.lose_access(failed, need.clone()).is_err());
        let prompt = AccessPrompt {
            owner: "jun".into(),
            access: need.clone(),
            incident: failed,
        };
        assert_eq!(
            g.take_events(),
            vec![
                Event::Request(prompt.clone()),
                Event::Notify(prompt.clone())
            ]
        );
        g.report(other, Outputs::new()).unwrap();
        finish(&mut g, 4, Outputs::new());
        g.resolve(&prompt).unwrap();
        assert!(g.take_events().is_empty());
        assert!(g.start(3).is_err());
        finish(&mut g, 2, Outputs::new());
        let again = g.start(1).unwrap();
        assert_ne!(again, failed);
        g.lose_access(again, need).unwrap();
        assert!(g.resolve(&prompt).is_err());
        assert_eq!(g.take_events().len(), 2);
    }
}

#[test]
fn handoff_requires_the_recipient_to_accept_current_terms() {
    let mut g = goal(vec![Step::new(1)]);
    let offer = g.offer("lina", "alex").unwrap();
    assert_eq!(g.agent(), "lina");
    assert!(g.accept("someone", &offer).is_err());
    g.revise(vec![Step::new(1), Step::new(2)]).unwrap();
    assert!(g.accept("alex", &offer).is_err());
    assert_eq!(g.agent(), "lina");
    let current = g.offer("lina", "alex").unwrap();
    assert_eq!(current.expected, "book within budget");
    g.accept("alex", &current).unwrap();
    assert_eq!(g.agent(), "alex");
    assert!(g.offer("lina", "bob").is_err());
}

#[test]
fn worker_success_needs_readable_evidence_and_current_agent_judgment_on_the_same_plan() {
    let mut g = goal(vec![Step::new(1)]);
    finish(&mut g, 1, Outputs::new());
    g.record_evidence(1, Evidence::Unreadable).unwrap();
    g.judge("lina", 1, true).unwrap();
    assert_eq!(g.status(), GoalStatus::Open);
    g.revise(vec![Step::new(1), Step::new(2)]).unwrap();
    finish(&mut g, 2, Outputs::new());
    assert!(
        g.record_evidence(1, Evidence::Verified("old".into()))
            .is_err()
    );
    g.record_evidence(2, Evidence::Verified("receipt".into()))
        .unwrap();
    assert_eq!(g.status(), GoalStatus::Open);
    assert!(g.judge("worker", 2, true).is_err());
    g.judge("lina", 2, false).unwrap();
    assert_eq!(g.status(), GoalStatus::Open);
    g.judge("lina", 2, true).unwrap();
    assert_eq!(g.status(), GoalStatus::Done);
    assert_eq!(g.evidence().len(), 2);
    assert_eq!(g.judgments().len(), 3);
}

#[test]
fn uncertain_send_blocks_replay_and_dependent_runs_until_checked() {
    let mut child = Step::new(2);
    child.after.push(1);
    let mut g = goal(vec![Step::new(1), child]);
    let send = g.start(1).unwrap();
    g.outcome_unknown(send).unwrap();
    assert!(g.retry(1, Retry::Automatic).is_err());
    assert!(g.start(2).is_err());
    g.settle(send, None).unwrap();
    assert!(g.start(2).is_err());
    finish(&mut g, 1, Outputs::new());
    assert!(g.start(2).is_ok());
}

#[test]
fn concurrent_failures_share_one_incident_and_resolution() {
    let login = Access::Login("drive".into());
    let mut upload = Step::new(1);
    upload.needs.push(login.clone());
    let mut download = Step::new(2);
    download.needs.push(login.clone());
    let mut g = goal(vec![upload, download]);
    let first = g.start(1).unwrap();
    let second = g.start(2).unwrap();
    g.lose_access(first, login.clone()).unwrap();
    g.lose_access(second, login).unwrap();
    let events = g.take_events();
    let [Event::Request(request), Event::Notify(notification)] = events.as_slice() else {
        panic!("expected one incident")
    };
    assert_eq!(request, notification);
    g.resolve(request).unwrap();
    finish(&mut g, 1, Outputs::new());
    finish(&mut g, 2, Outputs::new());
}

#[test]
fn changing_kind_after_dispatch_requires_review_even_if_the_old_attempt_was_cancelled() {
    let mut g = goal(vec![Step::new(1)]);
    g.start(1).unwrap();
    let mut changed = quote(2);
    changed.replaces = Some(1);
    g.revise(vec![changed, Step::new(3)]).unwrap();
    assert_eq!(g.state(2), StepState::KindChanged);
    assert!(g.retry(1, Retry::Requested).is_err());
    finish(&mut g, 3, Outputs::new());
}

#[test]
fn input_proof_uses_the_pinned_file_and_requested_retry_uses_the_correction() {
    let mut file = Step::new(1);
    file.outputs.insert("hash".into(), OutputType::FileHash);
    let mut print = Step::new(2);
    print.after.push(1);
    print.outputs.insert("printed".into(), OutputType::FileHash);
    print.uses.push(Input {
        step: 1,
        field: "hash".into(),
        repeat_as: "printed".into(),
    });
    let mut g = goal(vec![file.clone(), print.clone()]);
    let hash = |field: &str, byte| [(field.into(), TypedOutput::FileHash([byte; 32]))].into();
    let original = finish(&mut g, 1, hash("hash", 1));
    let bad = g.start(2).unwrap();
    assert_eq!(g.report(bad, hash("printed", 2)), Err(Error::InvalidOutput));
    g.retry(2, Retry::Automatic).unwrap();
    let retry = g.start(2).unwrap();
    assert_eq!(g.run(retry).unwrap().inputs[&1], original);
    file.id = 3;
    file.replaces = Some(1);
    g.revise(vec![file, print]).unwrap();
    assert_eq!(g.report(retry, hash("printed", 1)), Err(Error::NotRunning));
    let corrected = finish(&mut g, 3, hash("hash", 2));
    assert_eq!(g.state(2), StepState::NeedsReview);
    g.retry(2, Retry::Requested).unwrap();
    let revised = finish(&mut g, 2, hash("printed", 2));
    assert_eq!(g.run(revised).unwrap().inputs[&1], corrected);
    assert_eq!(g.run(retry).unwrap().inputs[&1], original);
}

#[test]
fn an_unstarted_branch_gets_fresh_inputs_after_a_correction() {
    let mut g = goal(vec![quote(1), booking()]);
    finish(&mut g, 1, price(true));
    let mut changed = quote(3);
    changed.replaces = Some(1);
    g.revise(vec![changed, booking()]).unwrap();
    let updated = finish(&mut g, 3, price(true));
    let run = g.start(2).unwrap();
    assert_eq!(g.run(run).unwrap().inputs[&1], updated);
}

#[test]
fn confirming_a_send_without_the_required_fields_never_authorizes_a_second_send() {
    let mut g = goal(vec![quote(1), booking()]);
    let run = g.start(1).unwrap();
    g.outcome_unknown(run).unwrap();
    assert_eq!(
        g.settle(run, Some(Outputs::new())),
        Err(Error::InvalidOutput)
    );
    assert_eq!(g.state(1), StepState::Unknown);
    assert!(g.retry(1, Retry::Automatic).is_err());
    g.settle(run, Some(price(true))).unwrap();
    finish(&mut g, 2, Outputs::new());
}

#[test]
fn a_queued_automatic_retry_cannot_silently_switch_input_versions() {
    let mut g = goal(vec![quote(1), booking()]);
    finish(&mut g, 1, price(true));
    let failed = g.start(2).unwrap();
    assert_eq!(g.report(failed, price(false)), Err(Error::InvalidOutput));
    g.retry(2, Retry::Automatic).unwrap();
    let mut replacement = quote(3);
    replacement.replaces = Some(1);
    g.revise(vec![replacement, booking()]).unwrap();
    let updated = finish(&mut g, 3, price(true));
    assert_eq!(g.state(2), StepState::NeedsReview);
    assert!(g.start(2).is_err());
    g.retry(2, Retry::Requested).unwrap();
    let run = finish(&mut g, 2, Outputs::new());
    assert_eq!(g.run(run).unwrap().inputs[&1], updated);
}

#[test]
fn dropping_the_last_failed_step_releases_its_hold_and_withdraws_the_request() {
    let login = Access::Login("mail".into());
    let mut steps = vec![Step::new(1), Step::new(2), Step::new(3)];
    for s in &mut steps {
        s.needs.push(login.clone());
    }
    let mut g = goal(steps.clone());
    let first = g.start(1).unwrap();
    let second = g.start(2).unwrap();
    g.lose_access(second, login.clone()).unwrap();
    g.lose_access(first, login.clone()).unwrap();
    g.revise(vec![steps[0].clone(), steps[2].clone()]).unwrap();
    assert_eq!(g.state(3), StepState::Held(login));
    g.revise(vec![steps[2].clone()]).unwrap();
    finish(&mut g, 3, Outputs::new());
    assert!(g.take_events().is_empty());
}

#[test]
fn stopping_a_goal_withdraws_undelivered_access_requests() {
    let need = Access::Program("office".into());
    let mut step = Step::new(1);
    step.needs.push(need.clone());
    let mut g = goal(vec![step]);
    let id = g.start(1).unwrap();
    g.lose_access(id, need).unwrap();
    g.stop();
    assert!(g.take_events().is_empty());
}

#[test]
fn dropping_a_prerequisite_holds_its_existing_dependants_and_leaves_other_work_live() {
    let mut g = goal(vec![quote(1), booking(), Step::new(3)]);
    let source = g.start(1).unwrap();
    g.revise(vec![booking(), Step::new(3)]).unwrap();
    assert_eq!(
        g.run(source).unwrap().state,
        RunState::Cancelled { started: true }
    );
    assert_eq!(g.state(2), StepState::Waiting(1));
    assert!(g.start(2).is_err());
    finish(&mut g, 3, Outputs::new());
    assert!(Goal::new(20, "jun", "lina", "missing dependency", vec![booking()]).is_err());
}

#[test]
fn a_goal_that_completes_without_the_failed_step_withdraws_its_access_request() {
    let login = Access::Login("shop".into());
    let mut buy = booking();
    buy.needs.push(login.clone());
    let mut g = goal(vec![quote(1), buy.clone()]);
    finish(&mut g, 1, price(true));
    let run = g.start(2).unwrap();
    g.lose_access(run, login).unwrap();
    // The corrected quote is over the budget, so nobody has to sign in any more.
    let mut corrected = quote(3);
    corrected.replaces = Some(1);
    g.revise(vec![corrected, buy]).unwrap();
    finish(&mut g, 3, price(false));
    assert_eq!(g.state(2), StepState::Skipped(Skip::Condition));
    g.record_evidence(2, Evidence::Verified("quote".into()))
        .unwrap();
    g.judge("lina", 2, true).unwrap();
    assert_eq!(g.ending(), Some(&Ending::Completed));
    assert!(g.take_events().is_empty());
}
