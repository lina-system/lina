// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What holds for a goal, a to-do and a routine after any sequence of acts.

mod support;

use lina_goals::sdk::*;
use support::{Act, Case, Random, outputs, seen};

const CASES: u64 = 1500;
const ACTS: u64 = 80;

fn is_live(run: &Run) -> bool {
    matches!(
        run.state,
        RunState::Queued | RunState::Running | RunState::Unknown
    )
}

/// Whether the step may have acted, so that only the owner or its failure allows another run.
fn may_have_acted(run: &Run) -> bool {
    matches!(
        run.state,
        RunState::Running
            | RunState::Reported(_)
            | RunState::InvalidOutput
            | RunState::Unknown
            | RunState::Cancelled { started: true }
    )
}

/// The step that stands for `id` in the current plan, found the slow way through its history.
fn stands_for(goal: &Goal, id: StepId) -> Option<StepId> {
    let replaced = |plan: &PlanVersion, id| {
        let new = plan.steps.iter().find(|step| step.replaces == Some(id));
        new.map(|step| step.id)
    };
    let mut now = id;
    for plan in goal.plan_versions() {
        now = replaced(plan, now).unwrap_or(now);
    }
    goal.plan()
        .steps
        .iter()
        .any(|step| step.id == now)
        .then_some(now)
}

fn check_states(goal: &Goal, context: &str) {
    for step in &goal.plan().steps {
        let live: Vec<_> = goal
            .runs()
            .iter()
            .filter(|run| run.step == step.id && is_live(run))
            .collect();
        assert!(live.len() <= 1, "{live:?} {context}");
        let state = goal.state(step.id);
        let source = |id| stands_for(goal, id).map(|id| goal.state(id));
        match &state {
            StepState::Queued(id) | StepState::Running(id) | StepState::Reported(id) => {
                let run = goal.run(*id).unwrap();
                let fits = match state {
                    StepState::Queued(_) => run.state == RunState::Queued,
                    StepState::Running(_) => run.state == RunState::Running,
                    _ => matches!(run.state, RunState::Reported(_)),
                };
                assert!(fits && run.step == step.id, "{state:?} {run:?} {context}");
                for id in &step.after {
                    assert_eq!(
                        source(*id),
                        Some(StepState::Reported(run.inputs[id])),
                        "{context}"
                    );
                }
                if let Some(when) = &step.when {
                    let used = &goal.run(run.inputs[&when.step]).unwrap().state;
                    let RunState::Reported(values) = used else {
                        panic!("{used:?}")
                    };
                    assert_eq!(values[&when.field], when.equals, "{context}");
                }
            }
            StepState::Waiting(id) => assert!(
                step.after.contains(id)
                    && !matches!(
                        source(*id),
                        Some(StepState::Reported(_) | StepState::Skipped(_))
                    ),
                "{context}"
            ),
            StepState::Skipped(Skip::Dependency(id)) => {
                assert!(
                    matches!(source(*id), Some(StepState::Skipped(_))),
                    "{context}"
                );
            }
            StepState::Skipped(Skip::Condition) => assert!(step.when.is_some(), "{context}"),
            StepState::Held(access) => assert!(step.needs.contains(access), "{context}"),
            StepState::Removed => panic!("{} is in the plan", step.id),
            _ => {}
        }
    }
    if goal.status() != GoalStatus::Open {
        let moving = |run: &&Run| matches!(run.state, RunState::Queued | RunState::Running);
        assert_eq!(
            goal.runs().iter().find(moving).map(|run| run.id),
            None,
            "{context}"
        );
    }
}

/// History only grows, and a run that ended stays as it was.
fn check_history(before: &[Run], goal: &Goal, context: &str) {
    assert!(goal.runs().len() >= before.len(), "{context}");
    for (old, new) in before.iter().zip(goal.runs()) {
        assert_eq!(
            (old.id, old.step, old.version, &old.inputs),
            (new.id, new.step, new.version, &new.inputs),
            "{context}"
        );
        assert!(
            is_live(old) || old.state == new.state,
            "{old:?} {new:?} {context}"
        );
        if old.state == RunState::Unknown {
            assert!(
                !matches!(new.state, RunState::Cancelled { .. }),
                "{context}"
            );
        }
    }
}

/// A step that may have acted does not run again, unless someone asked for it. A retry that was
/// never started counts for nothing.
fn check_repeats(before: usize, goal: &Goal, act: Act, context: &str) {
    for new in &goal.runs()[before..] {
        let mut earlier = goal.runs()[..before].iter().rev();
        let unused = RunState::Cancelled { started: false };
        let last = earlier.find(|run| run.step == new.step && run.state != unused);
        let repeated = last.is_some_and(may_have_acted);
        assert!(
            !repeated || matches!(act, Act::Retry(_)),
            "{new:?} {context}"
        );
    }
}

fn check_completion(goal: &Goal, context: &str) {
    if goal.ending() != Some(&Ending::Completed) {
        return;
    }
    let record = goal.record(goal.plan_version());
    assert!(
        record.verification.unwrap().reference().is_some(),
        "{context}"
    );
    assert!(record.review.unwrap().accepted, "{context}");
    let Progress {
        reported,
        verified,
        planned,
    } = goal.progress();
    assert!(reported == verified && reported == planned, "{context}");
}

/// A goal that ended asks nobody for anything. Returns the requests of one that goes on.
fn take_requests(goal: &mut Goal, context: &str) -> Vec<AccessPrompt> {
    let events = goal.take_events();
    assert!(goal.ending().is_none() || events.is_empty(), "{context}");
    assert!(goal.take_events().is_empty(), "{context}");
    let request = |event| match event {
        Event::Request(request) => Some(request),
        Event::Notify(_) => None,
    };
    events.into_iter().filter_map(request).collect()
}

#[test]
fn any_sequence_of_acts_keeps_the_rules_of_a_goal() {
    let (mut completed, mut requested, mut skipped) = (0, 0, 0);
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let mut case = Case::new(random, 1);
        for _ in 0..random.below(ACTS) {
            let before = (seen(&case.goal), case.goal.runs().to_vec());
            let ended = case.goal.ending().cloned();
            let Some((act, result)) = case.act(random) else {
                continue;
            };
            let after = seen(&case.goal);
            let context = format!("seed {seed}: {act:?} {result:?}\n{}\n{after}", before.0);
            check_states(&case.goal, &context);
            check_history(&before.1, &case.goal, &context);
            check_repeats(before.1.len(), &case.goal, act, &context);
            if ended.is_none() {
                check_completion(&case.goal, &context);
            } else {
                // No act on an ended goal opens it or changes how it ended.
                assert_eq!(case.goal.ending(), ended.as_ref(), "{context}");
            }
            // A refusal changes nothing. A report with wrong fields is recorded as such.
            let recorded = (act, &result) == (Act::Report, &Err(Error::InvalidOutput));
            assert!(result.is_ok() || recorded || before.0 == after, "{context}");
            // A handoff names the request as it stands, and a refused correction is none.
            let agent = case.goal.agent().to_owned();
            if let Ok(offer) = case.goal.offer(&agent, "bob") {
                assert_eq!(offer.expected, case.request, "{context}");
            }
            // The host does not ask for the requests after every act.
            if random.chance(4) {
                case.requests
                    .extend(take_requests(&mut case.goal, &context));
            }
        }
        case.work_off(random);
        case.accept();
        let context = format!("seed {seed}: worked off\n{}", seen(&case.goal));
        check_states(&case.goal, &context);
        check_completion(&case.goal, &context);
        case.requests
            .extend(take_requests(&mut case.goal, &context));
        let is_skipped = |step: &Step| matches!(case.goal.state(step.id), StepState::Skipped(_));
        skipped += u64::from(case.goal.plan().steps.iter().any(is_skipped));
        completed += u64::from(case.goal.ending() == Some(&Ending::Completed));
        requested += u64::from(!case.requests.is_empty());
    }
    // The cases reach what they are about.
    let reached = [completed, requested, skipped];
    assert!(
        reached.iter().all(|&count| count > CASES / 10),
        "{reached:?}"
    );
}

/// A goal whose every step has reported or been skipped, or `None` when a case does not get there.
fn finished(random: &mut Random) -> Option<Case> {
    let mut case = Case::new(random, 1);
    for _ in 0..random.below(20) {
        case.act(random);
    }
    case.work_off(random);
    (case.goal.can_be_marked_done()).then_some(case)
}

#[test]
fn a_done_mark_can_be_taken_back_for_exactly_ten_minutes_and_leaves_no_trace() {
    let mut undone = 0;
    for seed in 0..CASES {
        // The twin lives the same life without the mark.
        let random = &mut Random(seed);
        let (Some(mut marked), Some(mut twin)) = (finished(random), finished(&mut Random(seed)))
        else {
            continue;
        };
        let goal = &mut marked.goal;
        let at = match random.below(4) {
            0 => random.below(2),
            1 => u64::MAX - random.below(2 * UNDO_LIMIT),
            _ => random.below(1 << 50),
        };
        goal.mark_done(at).unwrap();
        let done = seen(goal);
        assert_eq!(goal.mark_done(at), Err(Error::Closed), "seed {seed}");
        for late in [UNDO_LIMIT, UNDO_LIMIT + 1, 601_000, u64::MAX] {
            if let Some(late) = at.checked_add(late) {
                assert_eq!(goal.undo_done(late), Err(Error::Expired), "seed {seed}");
            }
        }
        assert_eq!(seen(goal), done, "seed {seed}");
        // A clock that went back is still in time.
        let (last, before) = (at.saturating_add(UNDO_LIMIT - 1), at.saturating_sub(1));
        let time = [at, last, before][random.below(3) as usize];
        assert_eq!(goal.can_undo_done(time), Ok(()), "seed {seed}");
        goal.undo_done(time).unwrap();
        assert_eq!(goal.undo_done(time), Err(Error::NotReady), "seed {seed}");
        assert_eq!(seen(goal), seen(&twin.goal), "seed {seed}");

        // The mark withdrew any request for access. Without one, both go on alike.
        if !twin.goal.take_events().is_empty() {
            continue;
        }
        let mut same = Random(random.0);
        for _ in 0..20 {
            assert_eq!(marked.act(random), twin.act(&mut same), "seed {seed}");
            assert_eq!(seen(&marked.goal), seen(&twin.goal), "seed {seed}");
        }
        undone += 1;
    }
    assert!(undone > CASES / 10, "{undone}");
}

fn was_dispatched(run: &Run) -> bool {
    let unused = RunState::Cancelled { started: false };
    run.state != RunState::Queued && run.state != unused
}

/// What holds for every goal of the book at any time.
fn check_book(goals: &mut Goals, ids: u64, context: &str) {
    for id in 0..ids {
        let goal = goals.get(id).unwrap();
        check_states(goal, context);
        let ready = goals.ready().filter(|(of, _)| *of == id).count();
        assert!(ready == 0 || goal.status() == GoalStatus::Open, "{context}");
        for &folded in goal.absorbed() {
            let ending = goals.get(folded).unwrap().ending();
            assert_eq!(ending, Some(&Ending::Merged { into: id }), "{context}");
        }
        // Every merge leads to a goal that carries the work.
        let current = goals.current(id).unwrap();
        let merged = matches!(current.ending(), Some(Ending::Merged { .. }));
        assert!(!merged, "{context}");
    }
}

#[test]
fn copies_and_merges_never_change_a_finished_goal_or_lose_one() {
    let (mut copied, mut merged, mut settled) = (0, 0, 0);
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let mut goals = Goals::default();
        let mut ids = 0;
        for _ in 0..3 {
            let mut case = Case::new(random, ids);
            if random.chance(2) {
                case.work_off(random);
                case.accept();
            } else {
                for _ in 0..random.below(12) {
                    case.act(random);
                }
            }
            goals.open(case.goal).unwrap();
            ids += 1;
        }
        for _ in 0..25 {
            let id = random.below(ids);
            let context = format!("seed {seed}: goal {id} of {ids}");
            let done: Vec<_> = (0..ids)
                .filter(|&id| goals.get(id).unwrap().status() != GoalStatus::Open)
                .collect();
            let look = |goals: &Goals| -> Vec<_> {
                let goal = |id: &u64| goals.get(*id).unwrap();
                // The marks of wrong values are the one thing that is added to a finished goal.
                let fixed = |goal: &Goal| {
                    format!(
                        "{:?} {:?} {:?}",
                        goal.ending(),
                        goal.runs(),
                        goal.progress()
                    )
                };
                done.iter().map(goal).map(fixed).collect()
            };
            let before = look(&goals);
            match random.below(4) {
                0 => {
                    let other = random.below(ids);
                    let pair = [id, other].map(|id| goals.get(id).unwrap());
                    let states = pair.map(Goal::status);
                    let started = pair.map(|goal| goal.runs().iter().any(was_dispatched));
                    let result = goals.merge("lina", id, other);
                    merged += u64::from(result.is_ok());
                    if states != [GoalStatus::Open; 2] || started == [true; 2] || id == other {
                        assert!(result.is_err(), "{context}");
                    }
                }
                1 => {
                    let wanted = goals.needs_recheck(id).count();
                    let result = goals.correct("lina", id, ids);
                    assert!(wanted > 0 || result.is_err(), "{context}");
                    if result.is_ok() {
                        let copy = goals.get(ids).unwrap();
                        let opened = (copy.corrects(), copy.status());
                        assert_eq!(opened, (Some(id), GoalStatus::Open), "{context}");
                        ids += 1;
                        copied += 1;
                        // One copy at a time.
                        let again = goals.correct("lina", id, ids);
                        assert_eq!(again, Err(Error::NotReady), "{context}");
                    }
                }
                2 => {
                    let goal = goals.current(id).unwrap();
                    let reported = |run: &&Run| matches!(run.state, RunState::Reported(_));
                    let runs: Vec<_> = goal.runs().iter().filter(reported).collect();
                    if let Some(run) = random.pick(&runs).map(|run| run.id) {
                        let proof = Evidence::Verified("price list".into());
                        let _ = goal.value_proved_wrong(run, "ok", &proof);
                    }
                }
                _ => {
                    // The owner asks for what is wrong to be done again, and the work is finished.
                    let goal = goals.current(id).unwrap();
                    let steps: Vec<_> = goal.plan().steps.iter().map(|step| step.id).collect();
                    for step in steps {
                        let _ = goal.retry(step, Retry::Requested);
                        if let Ok(run) = goal.start(step) {
                            let values = outputs(random, goal, run);
                            goal.report(run, values).unwrap();
                        }
                    }
                    let version = goal.plan_version();
                    let proof = Evidence::Verified("check".into());
                    let _ = goal.record_evidence(version, proof);
                    let _ = goal.judge("lina", version, true);
                    // A finished copy asks for nothing that was redone in it, nor does its original.
                    let finished = goal.ending() == Some(&Ending::Completed);
                    let redone = goal.wrong_values().iter().all(|wrong| {
                        let step = goal.run(wrong.run).unwrap().step;
                        goal.state(step) != StepState::Reported(wrong.run)
                    });
                    if let (true, true, Some(original)) = (finished, redone, goal.corrects()) {
                        let copy = goal.id();
                        assert_eq!(goals.needs_recheck(copy).count(), 0, "{context}");
                        let left = goals.needs_recheck(original);
                        let left = left.filter(|wrong| wrong.copy == Some(copy)).count();
                        assert_eq!(left, 0, "{context}");
                        settled += 1;
                    }
                }
            }
            assert_eq!(look(&goals), before, "{context}");
            check_book(&mut goals, ids, &context);
        }
    }
    let reached = [copied, merged, settled];
    assert!(reached.iter().all(|&n| n > CASES / 10), "{reached:?}");
}

#[test]
fn a_to_do_follows_every_move_of_its_tracker_and_no_repeat() {
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let content = |random: &mut Random| TodoContent {
            revision: [
                None,
                Some(i64::MIN),
                Some(0),
                Some(1),
                Some(2),
                Some(i64::MAX),
            ][random.below(6) as usize],
            closed: [None, Some(false), Some(true)][random.below(3) as usize],
            text: random.below(9).to_string(),
            ..TodoContent::default()
        };
        let mut todo = Todo::new(content(random));
        for _ in 0..30 {
            let before = todo.clone();
            let ended_by_owner = matches!(before.end(), Some(TodoEnd::Owner(_)));
            match random.below(4) {
                0 => {
                    let answered = todo.answer("done".into());
                    assert_eq!(answered.is_ok(), before.end().is_none(), "seed {seed}");
                    if answered.is_ok() {
                        let mut reopened = todo.clone();
                        reopened.reopen().unwrap();
                        assert_eq!(reopened, before, "seed {seed}");
                    }
                }
                1 => {
                    assert_eq!(todo.reopen().is_ok(), ended_by_owner, "seed {seed}");
                    assert!(!todo.can_be_reopened(), "seed {seed}");
                }
                _ => {
                    let new = content(random);
                    if !todo.is_revised_by(&new) {
                        continue;
                    }
                    todo.revise(new.clone());
                    assert_eq!(todo.content(), &new, "seed {seed}");
                    assert!(!todo.is_revised_by(&new), "seed {seed}");
                    assert!(!todo.is_revised_by(before.content()), "seed {seed}");
                    let moved = new.closed != before.content().closed;
                    let end = match (before.end(), new.closed) {
                        (None, Some(true)) if moved => Some(TodoEnd::Tracker),
                        (Some(TodoEnd::Tracker), Some(false)) => None,
                        (end, _) => end.cloned(),
                    };
                    assert_eq!(todo.end(), end.as_ref(), "seed {seed}");
                }
            }
        }
    }
}

#[test]
fn a_routine_never_runs_too_often_and_never_names_a_cancelled_fire() {
    const SPACING: u64 = 15 * 60;
    let (mut resumed, mut started) = (0, 0);
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let mut book = Routines::default();
        let interval = SPACING + random.below(3) * 450;
        let id = book.register("lina", interval).unwrap();
        let routine = book.get_mut(id).unwrap();
        // Some lives end at the last second that can be counted.
        let mut now = [0, u64::MAX - 20_000][random.below(2) as usize];
        let (mut starts, mut live): (Vec<u64>, usize) = (vec![], 0);
        for _ in 0..60 {
            now = now.saturating_add(random.below(700));
            let before: Vec<_> = routine.history().iter().map(|f| f.state).collect();
            let active = routine.state() == RoutineState::Active;
            let fire = match random.below(8) {
                0 => {
                    let stop = [RoutineState::Paused, RoutineState::Removed]
                        [usize::from(random.chance(6))];
                    if routine.stop(stop).is_ok() {
                        live = before.len();
                        let waiting = |fire: &Fire| fire.state == FireState::Waiting;
                        assert!(!routine.history().iter().any(waiting), "seed {seed}");
                    }
                    None
                }
                1 | 2 => {
                    resumed += u64::from(routine.resume(now).is_ok());
                    None
                }
                3 | 4 => Some(routine.due(now - random.below(2).min(now), now)),
                5 => Some(routine.queue(now)),
                _ => {
                    let fire = random.below(before.len() as u64 + 1) as usize;
                    let goal = random.0;
                    if routine.start(fire, now).is_ok() {
                        assert_eq!(before[fire], FireState::Waiting, "seed {seed}");
                        starts.push(now);
                    }
                    let opened = routine.open_goal(fire, goal, "jun", "x", vec![Step::new(1)]);
                    let current = opened.is_ok();
                    assert!(!current || fire >= live, "seed {seed}");
                    None
                }
            };
            if let Some(Ok(fire)) = fire {
                let state = routine.history()[fire].state;
                assert_ne!(state, FireState::Cancelled, "seed {seed}");
            }
            assert!(active || !matches!(fire, Some(Ok(_))), "seed {seed}");
            let history = routine.history();
            let waiting = history.iter().filter(|f| f.state == FireState::Waiting);
            assert!(waiting.count() <= 1, "seed {seed}");
            for (old, new) in before.iter().zip(history) {
                assert!(
                    *old == FireState::Waiting || *old == new.state,
                    "seed {seed}"
                );
            }
        }
        let spaced = |pair: &[u64]| pair[1] - pair[0] >= SPACING;
        assert!(starts.windows(2).all(spaced), "seed {seed}: {starts:?}");
        started += starts.len() as u64;
    }
    assert!(resumed > CASES && started > CASES, "{resumed} {started}");
}
