// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_goals::sdk::*;

#[test]
fn pause_and_remove_cancel_queued_runs_and_only_open_linked_goals() {
    for stop in [RoutineState::Paused, RoutineState::Removed] {
        let mut book = Routines::default();
        let id = book.register("lina", 900).unwrap();
        let other = book.register("lina", 900).unwrap();
        let mut manual = Goal::new(10, "jun", "lina", "user request", vec![Step::new(1)]).unwrap();
        let routine = book.get_mut(id).unwrap();
        let fire = routine.queue(0).unwrap();
        routine.start(fire, 0).unwrap();
        let closed = routine
            .open_goal(fire, 11, "jun", "verified", vec![Step::new(1)])
            .unwrap();
        let run = closed.start(1).unwrap();
        closed.report(run, Outputs::new()).unwrap();
        closed
            .record_evidence(1, Evidence::Verified("receipt".into()))
            .unwrap();
        closed.judge("lina", 1, true).unwrap();
        let open = routine
            .open_goal(fire, 12, "jun", "check", vec![Step::new(1)])
            .unwrap();
        let running = open.start(1).unwrap();
        let waiting = routine.queue(900).unwrap();
        routine.stop(stop).unwrap();
        assert_eq!(routine.state(), stop);
        assert_eq!(routine.history()[waiting].state, FireState::Cancelled);
        assert!(routine.start(waiting, 901).is_err());
        assert!(routine.queue(1800).is_err());
        assert_eq!(routine.goal(11).unwrap().status(), GoalStatus::Done);
        let linked = routine.goal(12).unwrap();
        assert_eq!(linked.status(), GoalStatus::Stopped);
        assert_eq!(
            linked.run(running).unwrap().state,
            RunState::Cancelled { started: true }
        );
        assert!(manual.start(1).is_ok());
        if stop == RoutineState::Paused {
            routine.resume(1800).unwrap();
            assert!(routine.start(waiting, 1800).is_err());
            assert_eq!(routine.goal(12).unwrap().status(), GoalStatus::Stopped);
            assert!(routine.due(1500, 1800).is_err());
            assert!(
                routine
                    .open_goal(fire, 13, "jun", "late", vec![Step::new(1)])
                    .is_err()
            );
            assert!(routine.queue(1800).is_ok());
        } else {
            assert!(routine.resume(1800).is_err());
        }
        assert!(book.get_mut(other).unwrap().queue(900).is_ok());
    }
}

#[test]
fn manual_and_scheduled_turns_share_spacing_from_actual_start() {
    let mut book = Routines::default();
    assert_eq!(book.register("a", 899), Err(RoutineError::TooFrequent));
    let id = book.register("a", 900).unwrap();
    let routine = book.get_mut(id).unwrap();
    let scheduled = routine.due(10, 800).unwrap();
    assert_eq!(routine.queue(800), Ok(scheduled));
    routine.start(scheduled, 800).unwrap();
    assert_eq!(routine.queue(1699), Ok(scheduled));
    assert_eq!(routine.history().len(), 1);
    let manual = routine.queue(1700).unwrap();
    assert_ne!(manual, scheduled);
    assert!(routine.start(manual, 1699).is_err());
    routine.start(manual, 1700).unwrap();
    assert_eq!(routine.due(910, 1800), Ok(manual));
}

#[test]
fn paused_counts_toward_the_agent_limit_and_removal_frees_one_slot() {
    let mut book = Routines::default();
    let first = book.register("a", 900).unwrap();
    book.get_mut(first)
        .unwrap()
        .stop(RoutineState::Paused)
        .unwrap();
    for _ in 1..20 {
        book.register("a", 900).unwrap();
    }
    assert_eq!(book.register("a", 900), Err(RoutineError::Limit));
    assert!(book.register("b", 900).is_ok());
    book.get_mut(first)
        .unwrap()
        .stop(RoutineState::Removed)
        .unwrap();
    assert!(book.register("a", 900).is_ok());
}

#[test]
fn a_slot_after_a_pause_gets_a_fire_of_its_own() {
    let mut book = Routines::default();
    let id = book.register("a", 3600).unwrap();
    let routine = book.get_mut(id).unwrap();
    let cancelled = routine.due(3600, 3600).unwrap();
    routine.stop(RoutineState::Paused).unwrap();
    routine.resume(4000).unwrap();
    // The same slot was before the pause and stays cancelled.
    assert_eq!(routine.due(3600, 4000), Err(RoutineError::InvalidRun));
    let fire = routine.due(4200, 4200).unwrap();
    assert_ne!(fire, cancelled);
    assert_eq!(routine.due(4200, 4300), Ok(fire));
    routine.start(fire, 4300).unwrap();
}
