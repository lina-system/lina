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
fn the_draft_is_the_last_one_reported_not_the_last_one_queued() {
    let mut g = goal(1, vec![text_step(1, &[]), text_step(2, &[])]);
    finish(&mut g, 2, text("earlier"));
    let last = finish(&mut g, 1, text("later"));
    g.end_unattainable("lina", "cancelled", &verified("notice"), vec![])
        .unwrap();
    let Some(Ending::Unattainable(end)) = g.ending() else {
        panic!("{:?}", g.ending())
    };
    assert_eq!(end.draft, Some(last));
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
    // A later refusal is recorded without reopening the goal.
    g.approve("jun", 2, false).unwrap();
    assert_eq!(g.status(), GoalStatus::Done);
    assert!(!g.record(2).approval.unwrap().accepted);

    let first = g.record(1);
    assert_eq!(first.delivery.unwrap().recipient, "venue");
    assert_eq!(first.verification, Some(&verified("first file")));
    assert!(first.review.is_none() && first.approval.unwrap().accepted);
}

/// Everything a person can already have seen of a goal.
fn seen(goal: &Goal) -> String {
    let steps = &goal.plan_versions().last().unwrap().steps;
    let states: Vec<_> = steps.iter().map(|step| goal.state(step.id)).collect();
    format!(
        "{:?} {:?} {:?} {:?} {:?} {:?} {:?}",
        goal.ending(),
        goal.plan_versions(),
        goal.runs(),
        states,
        goal.record(1),
        goal.progress(),
        goal.judgments(),
    )
}

#[test]
fn a_wrong_value_gets_a_corrected_copy_and_never_reopens_the_finished_goal() {
    let need = Access::Login("shop".into());
    let mut source = text_step(1, &[]);
    source.needs.push(need.clone());
    let mut g = goal(
        1,
        vec![source.clone(), text_step(2, &[1]), text_step(3, &[])],
    );
    let price = finish(&mut g, 1, text("10"));
    finish(&mut g, 2, text("costs 10"));
    finish(&mut g, 3, text("map"));
    complete(&mut g);
    g.record_delivery(1, "venue", verified("receipt")).unwrap();
    let before = seen(&g);
    let mut goals = Goals::default();
    goals.open(g).unwrap();
    let mut unrelated = goal(2, vec![Step::new(1)]);
    finish(&mut unrelated, 1, Outputs::new());
    complete(&mut unrelated);
    let unrelated_before = seen(&unrelated);
    goals.open(unrelated).unwrap();

    assert_eq!(goals.correct("lina", 1, 5), Err(Error::NotReady));
    let original = goals.current(1).unwrap();
    for (field, proof, error) in [
        ("text", Evidence::Missing, Error::Unproven),
        ("text", Evidence::Unreadable, Error::Unproven),
        ("other", verified("price list"), Error::NotReady),
    ] {
        assert_eq!(
            original.value_proved_wrong(price, field, &proof),
            Err(error)
        );
    }
    original
        .value_proved_wrong(price, "text", &verified("price list"))
        .unwrap();
    assert!(
        original
            .value_proved_wrong(price, "text", &verified("again"))
            .is_err()
    );
    assert_eq!(original.revise(vec![source.clone()]), Err(Error::Closed));
    let marked: Vec<_> = goals.needs_recheck(1).collect();
    assert_eq!(marked.len(), 1);
    assert_eq!((marked[0].version, marked[0].run), (1, price));
    assert_eq!(marked[0].proof, "price list");
    assert_eq!(marked[0].affected, [1, 2]);
    assert!(goals.needs_recheck(2).next().is_none());

    assert_eq!(goals.correct("worker", 1, 5), Err(Error::WrongAgent));
    assert_eq!(goals.correct("lina", 1, 2), Err(Error::DuplicateGoal));
    goals.correct("lina", 1, 5).unwrap();
    assert_eq!(goals.correct("lina", 1, 6), Err(Error::NotReady));

    // Only the affected steps run again, on request and with the access already held.
    let copy = goals.current(5).unwrap();
    assert_eq!(
        (copy.corrects(), copy.status()),
        (Some(1), GoalStatus::Open)
    );
    assert!(matches!(copy.state(3), StepState::Reported(_)));
    assert_eq!(copy.judge("lina", 2, true), Err(Error::NotReviewable));
    assert_eq!(copy.retry(1, Retry::Automatic), Err(Error::NotReady));
    let mut wider = Step::new(9);
    wider.needs.push(Access::Login("bank".into()));
    let mut steps = vec![source, text_step(2, &[1]), text_step(3, &[]), wider];
    assert_eq!(copy.revise(steps.clone()), Err(Error::WrongAccess));
    steps[3].needs = vec![need];
    copy.revise(steps).unwrap();
    finish(copy, 9, Outputs::new());
    copy.retry(1, Retry::Requested).unwrap();
    finish(copy, 1, text("12"));
    assert_eq!(copy.state(2), StepState::NeedsReview);
    copy.retry(2, Retry::Requested).unwrap();
    finish(copy, 2, text("costs 12"));
    assert_eq!(copy.status(), GoalStatus::Open);
    assert_eq!(goals.needs_recheck(1).count(), 1);
    complete(goals.current(5).unwrap());
    assert_eq!(goals.get(5).unwrap().status(), GoalStatus::Done);

    for id in [1, 5] {
        assert!(goals.needs_recheck(id).next().is_none());
        assert_eq!(goals.correct("lina", id, 7), Err(Error::NotReady));
    }
    let original = goals.get(1).unwrap();
    assert_eq!(original.status(), GoalStatus::Done);
    assert_eq!(original.wrong_values()[0].copy, Some(5));
    assert_eq!(seen(original), before);
    assert_eq!(seen(goals.get(2).unwrap()), unrelated_before);
}

#[test]
fn a_wrong_value_in_an_open_goal_needs_a_new_revision() {
    let mut g = goal(1, vec![text_step(1, &[])]);
    let price = finish(&mut g, 1, text("10"));
    g.record_evidence(1, verified("file check")).unwrap();
    g.value_proved_wrong(price, "text", &verified("price list"))
        .unwrap();
    assert_eq!(g.judge("lina", 1, true), Err(Error::NotReviewable));
    g.retry(1, Retry::Requested).unwrap();
    finish(&mut g, 1, text("12"));
    g.judge("lina", 2, true).unwrap();
    assert_eq!(g.status(), GoalStatus::Open);
    g.record_evidence(2, verified("file check")).unwrap();
    assert_eq!(g.status(), GoalStatus::Done);
    let mut goals = Goals::default();
    goals.open(g).unwrap();
    assert!(goals.needs_recheck(1).next().is_none());
}
