// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A roster after long use, in memory and without a store:
//! `cargo bench --manifest-path crates/Cargo.toml --locked -p lina-identity`
//!
//! Every person has one linked account and three more, each with an open question about its person
//! and about a namesake. Each pass runs 100 times, and the time is for all 100. Only "fill" and "list
//! questions" cover the whole roster once. Results are checked, so no time is for skipped work.

use std::collections::BTreeSet;
use std::hint::black_box;
use std::time::{Duration, Instant};

use lina_identity::sdk::*;

const ROUNDS: usize = 15;
const TIMES: usize = 100;
const SERVICES: [&str; 3] = ["mail", "slack", "telegram"];
const PASSES: [&str; 10] = [
    "fill",
    "answer same",
    "answer different",
    "answer not now",
    "link unasked",
    "list questions",
    "holder of",
    "accounts of",
    "split",
    "conclude from 1,000",
];

fn person(n: usize) -> Holder {
    Holder::Person(PersonId::new(format!("person-{n:06}")).unwrap())
}

fn account(service: &str, n: usize) -> Account {
    Account::new(service, &format!("person-{n:06}@example.com")).unwrap()
}

fn main() {
    println!("people  pass                    median  (min to max of {ROUNDS} rounds)");
    for people in [400, 2_000, 10_000] {
        let persons: Vec<_> = (0..people).map(person).collect();
        let accounts = SERVICES.map(|s| (0..people).map(|n| account(s, n)).collect::<Vec<_>>());
        let new: Vec<_> = (0..TIMES).map(|n| account("signal", n)).collect();
        // Spread over the roster, and no two alike.
        let picked: Vec<_> = (0..TIMES).map(|n| n * people / TIMES).collect();
        let mut times: [Vec<Duration>; PASSES.len()] = Default::default();
        for _ in 0..ROUNDS {
            let mut pass = 0;
            let mut time = |begin: Instant| {
                times[pass].push(begin.elapsed());
                pass += 1;
            };
            let mut roster = Roster::default();
            let begin = Instant::now();
            for (n, holder) in persons.iter().enumerate() {
                let phone = account("phone", n);
                roster.link(&Actor::Owner, &phone, holder).unwrap();
            }
            for of_service in &accounts {
                for (n, account) in of_service.iter().enumerate() {
                    for holder in [&persons[n], &persons[(n + 1) % people]] {
                        let proposal = Proposal {
                            account: account.clone(),
                            holder: holder.clone(),
                            signs: BTreeSet::from([Sign::SameName]),
                        };
                        roster.propose(proposal).unwrap();
                    }
                }
            }
            time(begin);

            for (of_service, answer) in
                accounts
                    .iter()
                    .zip([Answer::Same, Answer::Different, Answer::NotNow])
            {
                let begin = Instant::now();
                for &n in &picked {
                    roster
                        .answer(&Actor::Owner, &of_service[n], &persons[n], answer)
                        .unwrap();
                }
                time(begin);
            }

            let begin = Instant::now();
            for (account, &n) in new.iter().zip(&picked) {
                roster.link(&Actor::Owner, account, &persons[n]).unwrap();
            }
            time(begin);

            let begin = Instant::now();
            let open = roster.open_proposals().map(black_box).count();
            time(begin);
            // An answer "same" closes both questions about the account, the others close one.
            assert_eq!(open, people * 6 - TIMES * 4);

            let begin = Instant::now();
            for &n in &picked {
                let holder = roster.holder_of(&accounts[0][n]);
                assert_eq!(black_box(holder), Some(&persons[n]));
            }
            time(begin);

            let begin = Instant::now();
            for &n in &picked {
                assert_eq!(roster.accounts_of(&persons[n]).map(black_box).count(), 3);
            }
            time(begin);

            let begin = Instant::now();
            for &n in &picked {
                roster.split(&Actor::Owner, &accounts[0][n]).unwrap();
            }
            time(begin);
            assert_eq!(roster.holder_of(&accounts[0][0]), None);

            let basis = vec![Evidence::from_source(&Actor::Owner); 1_000];
            let begin = Instant::now();
            for _ in 0..TIMES {
                let conclusion = Evidence::concluded_from(black_box(&basis)).unwrap();
                assert_eq!(black_box(conclusion).grade(), EvidenceGrade::Owner);
            }
            time(begin);
        }
        for (pass, times) in PASSES.iter().zip(&mut times) {
            times.sort();
            let (min, median, max) = (times[0], times[ROUNDS / 2], times[ROUNDS - 1]);
            println!("{people:>6}  {pass:<20} {median:>9.2?}  ({min:.2?} to {max:.2?})");
        }
    }
}
