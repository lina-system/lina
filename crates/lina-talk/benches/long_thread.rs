// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The passes that `lina-api` makes over the conversation, in memory and without a journal or a
//! network: `cargo bench --manifest-path crates/Cargo.toml --locked -p lina-talk`
//!
//! - replay: a start of the core builds the conversation again from its journal.
//! - history: a page of the conversation looks up where each reply belongs.
//! - context: a new reply gets every earlier request.
//! - correct: the newest message is corrected ten times.
//!
//! Every pass is checked to have covered each request once, so no time is for skipped work.

use std::hint::black_box;
use std::time::{Duration, Instant};

use lina_talk::sdk::*;

const ROUNDS: usize = 15;

fn replay(turns: usize, together: usize) -> Thread {
    let mut thread = Thread::new(1);
    let mut opener = None;
    for turn in 0..turns {
        let id = thread.queue("Move the meeting with the printer to Friday", u64::MAX);
        match opener.filter(|_| turn % together != 0) {
            // `lina-api` looks for what had joined a message before that one joins another.
            Some(into) => assert!(thread.members(id).count() == 1 && thread.join(id, into)),
            None => opener = Some(id),
        }
        if turn % together == together - 1 || turn == turns - 1 {
            let opener = opener.expect("the first turn opens");
            assert!(thread.begin(opener, 10) && thread.answer(opener, 9, "It is on Friday"));
            black_box(thread.members(opener).count());
        }
    }
    thread
}

fn history(thread: &Thread) -> usize {
    let is_last = |turn: &&Turn| {
        let last = thread.members(thread.opener(turn.id)).last();
        last.is_some_and(|last| last.id == turn.id)
    };
    thread.turns().iter().filter(is_last).count()
}

fn context(thread: &Thread) -> usize {
    let opens = |turn: &&Turn| thread.opener(turn.id) == turn.id;
    let openers = thread.turns().iter().filter(opens);
    let lines = |turn: &Turn| black_box(thread.request(turn.id)).lines().count();
    openers.map(lines).sum()
}

fn correct(thread: &mut Thread) -> usize {
    for _ in 0..10 {
        let last = thread.turns().last().expect("a turn").id;
        thread.correct(last, "On Monday", 10).expect("the last");
    }
    thread
        .members(thread.turns()[thread.turns().len() - 1].id)
        .count()
}

fn main() {
    println!("turns  per reply  pass       median  (min to max of {ROUNDS} rounds)");
    // The last row is one reply for everything, the worst case for an index by reply.
    let sizes = [(100, 3), (1_000, 3), (10_000, 3), (1_000, 1_000)];
    for (turns, together) in sizes {
        let mut times: [Vec<Duration>; 4] = Default::default();
        for _ in 0..ROUNDS {
            let mut time = |pass: usize, begin: Instant| times[pass].push(begin.elapsed());
            let begin = Instant::now();
            let mut thread = replay(turns, together);
            time(0, begin);
            let begin = Instant::now();
            let replies = history(&thread);
            time(1, begin);
            let begin = Instant::now();
            let requests = context(&thread);
            time(2, begin);
            let begin = Instant::now();
            let corrected = correct(&mut thread);
            time(3, begin);
            assert_eq!((replies, requests), (turns.div_ceil(together), turns));
            let newest = (turns - 1) % together + 1;
            assert_eq!(corrected, newest);
        }
        for (pass, times) in ["replay", "history", "context", "correct"]
            .iter()
            .zip(&mut times)
        {
            times.sort();
            let (min, median, max) = (times[0], times[ROUNDS / 2], times[ROUNDS - 1]);
            println!(
                "{turns:>5}  {together:>9}  {pass:<7} {median:>9.2?}  ({min:.2?} to {max:.2?})"
            );
        }
    }
}
