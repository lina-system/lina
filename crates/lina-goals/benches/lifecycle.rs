// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Takes whole goals from their plan to `Done`, in memory and without a journal or a network:
//! `cargo bench --manifest-path crates/Cargo.toml --locked -p lina-goals`
//!
//! Every goal is checked to have run each step once and to be done, so no time is for skipped work.

use std::time::{Duration, Instant};

use lina_goals::sdk::*;

const ROUNDS: usize = 15;

/// Each step waits for the one before and for the first. Every tenth is free to start at once.
fn plan(steps: u64) -> Vec<Step> {
    let step = |id| {
        let mut step = Step::new(id);
        if id % 10 != 1 {
            step.after = vec![id - 1, 1];
        }
        step
    };
    (1..=steps).map(step).collect()
}

fn work_off(steps: Vec<Step>) -> Goal {
    let count = steps.len() as u64;
    let mut goal = Goal::new(1, "jun", "lina", "print the guide", steps).expect("valid plan");
    for id in 1..=count {
        let run = goal.start(id).expect("queued step");
        goal.report(run, Outputs::new()).expect("running step");
    }
    let proof = Evidence::Verified("file check".into());
    goal.record_evidence(1, proof).expect("finished plan");
    goal.judge("lina", 1, true).expect("finished plan");
    goal
}

fn main() {
    println!("steps  goals  median per goal  (min to max of {ROUNDS} rounds)");
    for (steps, goals) in [(5, 2000), (20, 500), (100, 50), (1000, 1)] {
        let mut times: Vec<Duration> = (0..ROUNDS)
            .map(|_| {
                let plans: Vec<_> = (0..goals).map(|_| plan(steps)).collect();
                let begin = Instant::now();
                let done: Vec<_> = plans.into_iter().map(work_off).collect();
                let time = begin.elapsed();
                for goal in &done {
                    assert_eq!(goal.status(), GoalStatus::Done);
                    assert_eq!(goal.progress().verified as u64, steps);
                    assert_eq!(goal.runs().len() as u64, steps);
                }
                time / goals
            })
            .collect();
        times.sort();
        let (min, median, max) = (times[0], times[ROUNDS / 2], times[ROUNDS - 1]);
        println!("{steps:>5}  {goals:>5}  {median:>15.2?}  ({min:.2?} to {max:.2?})");
    }
}
