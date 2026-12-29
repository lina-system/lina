// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_goals::sdk::*;

fn goal(id: u64, steps: Vec<Step>) -> Goal {
    Goal::new(id, "jun", "lina", "print the guide", steps).unwrap()
}

fn text_step(id: u64, after: &[u64]) -> Step {
    let mut step = Step::new(id);
    step.after = after.to_vec();
    step.outputs.insert("text".into(), OutputType::Text);
    step
}

fn text(value: &str) -> Outputs {
    [("text".into(), TypedOutput::Text(value.into()))].into()
}

fn verified(reference: &str) -> Evidence {
    Evidence::Verified(reference.into())
}

fn finish(goal: &mut Goal, step: u64, outputs: Outputs) -> RunId {
    let run = goal.start(step).unwrap();
    goal.report(run, outputs).unwrap();
    run
}

fn complete(goal: &mut Goal) {
    let version = goal.plan_versions().len();
    goal.record_evidence(version, verified("file check"))
        .unwrap();
    goal.judge("lina", version, true).unwrap();
}

#[test]
fn many_waiting_goals_never_hold_up_another() {
    let mut goals = Goals::default();
    for id in 0..12 {
        let need = Access::Login(format!("site-{id}"));
        let mut step = Step::new(1);
        step.needs.push(need.clone());
        let mut waiting = goal(id, vec![step]);
        let run = waiting.start(1).unwrap();
        if id % 3 == 0 {
            waiting.outcome_unknown(run).unwrap();
        } else {
            waiting.lose_access(run, need).unwrap();
            assert_eq!(waiting.take_events().len(), 2);
        }
        if id % 3 == 1 {
            waiting.stop();
        }
        goals.open(waiting).unwrap();
    }
    goals.open(goal(20, vec![Step::new(1)])).unwrap();
    assert_eq!(goals.ready().collect::<Vec<_>>(), [(20, 1)]);
    let independent = goals.current(20).unwrap();
    finish(independent, 1, Outputs::new());
    complete(independent);
    assert_eq!(independent.status(), GoalStatus::Done);
    assert_eq!(goals.get(0).unwrap().status(), GoalStatus::Open);
}

#[test]
fn an_impossible_goal_ends_with_its_proof_and_last_usable_draft() {
    let mut g = goal(
        1,
        vec![
            text_step(1, &[]),
            text_step(2, &[1]),
            Step::new(3),
            text_step(4, &[]),
        ],
    );
    let draft = finish(&mut g, 4, text("cover"));
    let outline = finish(&mut g, 1, text("outline"));
    let layout = finish(&mut g, 2, text("layout"));
    // The newer layout rests on the outline, so neither is usable.
    g.value_proved_wrong(outline, "text", &verified("new date"))
        .unwrap();
    let running = g.start(3).unwrap();
    let mut end = |agent: &str, proof| {
        g.end_unattainable(agent, "cancelled", &proof, vec!["next year".into()])
    };
    assert_eq!(end("worker", verified("notice")), Err(Error::WrongAgent));
    for proof in [Evidence::Unreadable, Evidence::Missing, verified(" ")] {
        assert_eq!(end("lina", proof), Err(Error::Unproven));
    }
    end("lina", verified("notice")).unwrap();
    assert_eq!(
        g.ending(),
        Some(&Ending::Unattainable(Unattainable {
            reason: "cancelled".into(),
            proof: "notice".into(),
            alternatives: vec!["next year".into()],
            draft: Some(draft),
        }))
    );
    assert_ne!(g.status(), GoalStatus::Done);
    assert_eq!(
        g.run(draft).unwrap().state,
        RunState::Reported(text("cover"))
    );
    assert_eq!(
        g.run(layout).unwrap().state,
        RunState::Reported(text("layout"))
    );
    assert_eq!(g.report(running, Outputs::new()), Err(Error::NotRunning));
    g.stop();
    assert!(matches!(g.ending(), Some(Ending::Unattainable(_))));
}

#[test]
fn an_unknown_send_keeps_a_goal_from_ending_as_impossible() {
    let mut g = goal(1, vec![Step::new(1)]);
    let send = g.start(1).unwrap();
    g.outcome_unknown(send).unwrap();
    assert_eq!(
        g.end_unattainable("lina", "cancelled", &verified("notice"), vec![]),
        Err(Error::NotReady)
    );
    assert_eq!(g.status(), GoalStatus::Open);
}

#[test]
fn merging_duplicates_keeps_the_started_goal_and_both_histories() {
    let mut goals = Goals::default();
    let mut duplicate = goal(1, vec![Step::new(1)]);
    duplicate.revise(vec![Step::new(1), Step::new(2)]).unwrap();
    let mut started = goal(2, vec![Step::new(1)]);
    let done = finish(&mut started, 1, Outputs::new());
    started.judge("lina", 1, true).unwrap();
    goals.open(duplicate).unwrap();
    goals.open(started).unwrap();

    assert_eq!(goals.merge("other", 1, 2), Err(Error::WrongAgent));
    assert_eq!(goals.merge("lina", 1, 2), Ok(2));
    let folded = goals.get(1).unwrap();
    assert_eq!(folded.ending(), Some(&Ending::Merged { into: 2 }));
    assert_eq!(folded.plan_versions().len(), 2);
    assert!(goals.ready().next().is_none());

    // The judgment did not cover the added request, so it cannot finish the goal.
    let kept = goals.current(1).unwrap();
    assert_eq!((kept.id(), kept.absorbed()), (2, &[1][..]));
    kept.record_evidence(1, verified("file check")).unwrap();
    assert_eq!(kept.status(), GoalStatus::Open);
    kept.revise(vec![Step::new(1), Step::new(5)]).unwrap();
    assert_eq!(kept.state(1), StepState::Reported(done));
    assert_eq!(goals.ready().collect::<Vec<_>>(), [(2, 5)]);

    let mut other = goal(3, vec![Step::new(1)]);
    other.start(1).unwrap();
    goals.open(other).unwrap();
    assert_eq!(goals.merge("lina", 2, 3), Err(Error::BothStarted));
    assert_eq!(goals.get(3).unwrap().status(), GoalStatus::Open);
}

#[test]
fn a_done_goal_never_counts_fewer_verified_than_planned() {
    let mut booking = text_step(2, &[1]);
    booking.when = Some(Condition {
        step: 1,
        field: "text".into(),
        equals: TypedOutput::Text("book".into()),
    });
    let mut g = goal(1, vec![text_step(1, &[]), booking, Step::new(3)]);
    let count = |g: &Goal| {
        let p = g.progress();
        (p.reported, p.verified, p.planned)
    };
    assert_eq!(count(&g), (0, 0, 3));
    finish(&mut g, 1, text("skip"));
    finish(&mut g, 3, Outputs::new());
    g.record_evidence(1, Evidence::Unreadable).unwrap();
    g.judge("lina", 1, true).unwrap();
    assert_eq!((g.status(), count(&g)), (GoalStatus::Open, (2, 0, 2)));
    g.record_evidence(1, verified("file check")).unwrap();
    assert_eq!((g.status(), count(&g)), (GoalStatus::Done, (2, 2, 2)));
}

#[test]
fn each_revision_keeps_its_own_delivery_verification_review_and_approval() {
    let mut g = goal(1, vec![text_step(1, &[])]);
    finish(&mut g, 1, text("first"));
    g.record_evidence(1, verified("first file")).unwrap();
    g.approve("jun", 1, true).unwrap();
    let mut second = text_step(2, &[]);
    second.replaces = Some(1);
    g.revise(vec![second]).unwrap();
    finish(&mut g, 2, text("second"));

    g.record_delivery(1, "venue", verified("late receipt"))
        .unwrap();
    assert!(g.record_delivery(3, "venue", verified("none")).is_err());
    assert_eq!(g.judge("lina", 1, true), Err(Error::NotReviewable));
    assert_eq!(g.approve("jun", 1, true), Err(Error::NotReviewable));
    assert_eq!(g.approve("lina", 2, true), Err(Error::WrongAgent));
    let next = g.record(2);
    assert!(next.delivery.is_none() && next.verification.is_none());
    assert!(next.review.is_none() && next.approval.is_none());

    // Verification of the first revision does not carry over to this judgment.
    g.judge("lina", 2, true).unwrap();
    assert_eq!(g.status(), GoalStatus::Open);
    g.approve("jun", 2, false).unwrap();
    g.record_evidence(2, verified("second file")).unwrap();
    assert_eq!(g.status(), GoalStatus::Open);
    g.approve("jun", 2, true).unwrap();
    assert_eq!(g.status(), GoalStatus::Done);
    g.approve("jun", 2, false).unwrap();
    assert_eq!(g.status(), GoalStatus::Open);

    let first = g.record(1);
    assert_eq!(first.delivery.unwrap().recipient, "venue");
    assert_eq!(first.verification, Some(&verified("first file")));
    assert!(first.review.is_none() && first.approval.unwrap().accepted);
}

#[test]
fn a_wrong_value_sends_a_done_goal_back_for_a_new_check() {
    let mut g = goal(1, vec![text_step(1, &[]), text_step(2, &[1]), Step::new(3)]);
    let price = finish(&mut g, 1, text("10"));
    let guide = finish(&mut g, 2, text("costs 10"));
    let unrelated = finish(&mut g, 3, Outputs::new());
    complete(&mut g);
    for proof in [Evidence::Missing, Evidence::Unreadable] {
        assert_eq!(
            g.value_proved_wrong(price, "text", &proof),
            Err(Error::Unproven)
        );
    }
    assert!(
        g.value_proved_wrong(price, "other", &verified("list"))
            .is_err()
    );
    assert_eq!(g.status(), GoalStatus::Done);

    g.value_proved_wrong(price, "text", &verified("price list"))
        .unwrap();
    assert_eq!(g.status(), GoalStatus::Open);
    let found = g.recheck().unwrap();
    assert_eq!((found.version, found.run), (1, price));
    assert_eq!(
        (found.proof.as_str(), &found.affected[..]),
        ("price list", &[1, 2][..])
    );
    assert_eq!(g.progress().verified, 0);
    assert_eq!(g.state(3), StepState::Reported(unrelated));
    assert_eq!(g.judge("lina", 2, true), Err(Error::NotReviewable));

    // Nothing repeats without a request, and the old output stays beside the new one.
    assert_eq!(g.state(1), StepState::NeedsReview);
    assert_eq!(g.retry(1, Retry::Automatic), Err(Error::NotReady));
    g.retry(1, Retry::Requested).unwrap();
    finish(&mut g, 1, text("12"));
    assert_eq!(g.state(2), StepState::NeedsReview);
    g.retry(2, Retry::Requested).unwrap();
    finish(&mut g, 2, text("costs 12"));
    assert_eq!(
        g.run(guide).unwrap().state,
        RunState::Reported(text("costs 10"))
    );
    assert_eq!(g.status(), GoalStatus::Open);
    complete(&mut g);
    assert_eq!(g.status(), GoalStatus::Done);
    assert!(g.recheck().is_none());
    assert_eq!(g.wrong_values().len(), 1);
    assert_eq!(
        g.value_proved_wrong(price, "text", &verified("again")),
        Err(Error::NotReady)
    );
}
