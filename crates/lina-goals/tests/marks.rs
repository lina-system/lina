// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the owner decides about a goal by hand, and their own to-dos.

use lina_goals::sdk::*;

fn reported() -> Goal {
    let mut goal = Goal::new(1, "jun", "lina", "print the guide", vec![Step::new(1)]).unwrap();
    let run = goal.start(1).unwrap();
    goal.report(run, Outputs::new()).unwrap();
    goal
}

#[test]
fn a_mark_needs_a_reported_plan_and_can_be_undone_for_ten_minutes() {
    let mut early = Goal::new(1, "jun", "lina", "print the guide", vec![Step::new(1)]).unwrap();
    assert_eq!(early.mark_done(0), Err(Error::NotReady));
    early.start(1).unwrap();
    assert_eq!(early.mark_done(0), Err(Error::NotReady));

    let mut goal = reported();
    goal.record_evidence(1, Evidence::Missing).unwrap();
    assert_eq!(goal.undo_done(0), Err(Error::NotReady));
    goal.mark_done(5).unwrap();
    assert_eq!(goal.status(), GoalStatus::Done);
    assert_eq!(goal.progress().verified, 0);
    assert_eq!(goal.mark_done(6), Err(Error::Closed));
    assert_eq!(goal.undo_done(5 + UNDO_LIMIT), Err(Error::Expired));
    goal.undo_done(4 + UNDO_LIMIT).unwrap();
    assert_eq!(goal.status(), GoalStatus::Open);
    // It can still complete by its checks.
    goal.record_evidence(1, Evidence::Verified("file check".into()))
        .unwrap();
    goal.judge("lina", 1, true).unwrap();
    assert_eq!(goal.ending(), Some(&Ending::Completed));
    assert_eq!(goal.undo_done(6), Err(Error::NotReady));
}

#[test]
fn a_to_do_follows_its_tracker_only_when_the_state_there_moves() {
    let content = |revision, closed| TodoContent {
        text: "fix it".into(),
        revision: Some(revision),
        closed: Some(closed),
        ..TodoContent::default()
    };
    let mut todo = Todo::new(content(1, true));
    assert_eq!(todo.end(), Some(&TodoEnd::Tracker));
    assert_eq!(todo.reopen(), Err(Error::NotReady));
    todo.revise(content(2, false));
    assert_eq!(todo.end(), None);
    todo.answer("done".into()).unwrap();
    assert_eq!(todo.answer("again".into()), Err(Error::Closed));
    todo.revise(content(3, true));
    todo.revise(content(4, false));
    assert_eq!(todo.end(), Some(&TodoEnd::Owner("done".into())));
    todo.reopen().unwrap();
    todo.revise(content(5, false));
    assert_eq!(todo.end(), None);
    assert!(!todo.is_revised_by(&content(5, true)));
    assert!(!todo.is_revised_by(&TodoContent::default()));
}
