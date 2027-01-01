// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A vault after long use, in memory and without a password manager or a browser:
//! `cargo bench --manifest-path crates/Cargo.toml --locked -p lina-vault`
//!
//! Every person has 100 credentials, and ended grants stay in the vault. Each pass runs 100 times
//! on one person, and the time is for all 100. Results are checked, so no time is for skipped work.

use std::hint::black_box;
use std::time::{Duration, Instant, SystemTime};

use lina_vault::sdk::*;

const ROUNDS: usize = 15;
const TIMES: usize = 100;
const CREDENTIALS: usize = 100;
const AT: SystemTime = SystemTime::UNIX_EPOCH;
const PASSES: [&str; 7] = [
    "fill",
    "sign in",
    "list credentials",
    "list grants",
    "withdraw",
    "end task",
    "retire",
];

struct Manager;

impl Source for Manager {
    fn read(&self, _: &PersonId, _: &CredentialId) -> Result<SignInValues, SourceUnavailable> {
        Ok(SignInValues {
            account: Secret::new("account".into()),
            password: Secret::new("password".into()),
            one_time_code: None,
        })
    }
}

struct Page(Site, usize);

impl SignInForm for Page {
    fn site(&self) -> Option<Site> {
        Some(self.0.clone())
    }

    fn fill(&mut self, values: &SignInValues) -> Result<(), FillFailed> {
        self.1 += black_box(values.password.expose()).len() / 8;
        Ok(())
    }
}

fn credential(n: usize) -> CredentialId {
    CredentialId::new(format!("credential-{n:06}")).unwrap()
}

fn grant(n: usize) -> GrantId {
    GrantId::new(format!("grant-{n:06}")).unwrap()
}

fn task(person: usize, n: usize) -> TaskId {
    TaskId::new(format!("goal-{person:03}-{n:06}")).unwrap()
}

fn vault(people: &[PersonId], grants: usize, site: &Site, agent: &AgentId) -> Vault {
    let mut vault = Vault::default();
    for (p, person) in people.iter().enumerate() {
        let by = Asker::Person(person.clone());
        for n in 0..CREDENTIALS {
            vault.add(AT, &by, credential(n), site.clone()).unwrap();
        }
        for n in 0..grants {
            let scope = SignInScope {
                credential: credential(n % CREDENTIALS),
                agent: agent.clone(),
                task: task(p, n),
                site: site.clone(),
            };
            vault.grant(AT, &by, grant(n), scope).unwrap();
        }
    }
    vault
}

fn main() {
    let site = Site::new("https://login.shop.example").unwrap();
    let agent = AgentId::new("lina").unwrap();
    println!("people  grants each  pass              median  (min to max of {ROUNDS} rounds)");
    for (people, grants) in [(1, 200), (5, 2_000), (50, 2_000)] {
        let names: Vec<_> = (0..people)
            .map(|n| PersonId::new(format!("person-{n:03}")).unwrap())
            .collect();
        let middle = people / 2;
        let person = &names[middle];
        let by = Asker::Person(person.clone());
        let mut times: [Vec<Duration>; PASSES.len()] = Default::default();
        for _ in 0..ROUNDS {
            let mut pass = 0;
            let mut time = |begin: Instant| {
                times[pass].push(begin.elapsed());
                pass += 1;
            };
            let begin = Instant::now();
            let mut vault = vault(&names, grants, &site, &agent);
            time(begin);

            let mut page = Page(site.clone(), 0);
            let begin = Instant::now();
            for n in 0..TIMES {
                let attempt = SignInAttempt {
                    holder: person.clone(),
                    grant: grant(n),
                    agent: agent.clone(),
                    task: task(middle, n),
                };
                vault.sign_in(AT, &attempt, &Manager, &mut page).unwrap();
            }
            time(begin);
            assert_eq!(page.1, TIMES);

            let begin = Instant::now();
            let listed: usize = (0..TIMES)
                .map(|_| vault.credentials_of(person).map(black_box).count())
                .sum();
            time(begin);
            assert_eq!(listed, TIMES * CREDENTIALS);

            let begin = Instant::now();
            let listed: usize = (0..TIMES)
                .map(|_| vault.grants_of(person).map(black_box).count())
                .sum();
            time(begin);
            assert_eq!(listed, TIMES * grants);

            let begin = Instant::now();
            for n in 0..TIMES {
                vault.withdraw(AT, &by, &grant(n)).unwrap();
            }
            time(begin);

            let begin = Instant::now();
            for n in TIMES..2 * TIMES {
                vault.end_task(AT, &task(middle, n));
            }
            time(begin);

            let begin = Instant::now();
            for n in 0..CREDENTIALS {
                vault.retire(AT, &by, &credential(n)).unwrap();
            }
            time(begin);

            let ended = |state| {
                let all = vault.grants_of(person);
                all.filter(|(_, grant)| grant.state() == state).count()
            };
            assert_eq!(ended(GrantState::Withdrawn), TIMES);
            assert_eq!(ended(GrantState::TaskEnded), TIMES);
            assert_eq!(ended(GrantState::CredentialRetired), grants - 2 * TIMES);
            // Added, granted, read, filled, ended and retired.
            let records = CREDENTIALS + grants + 2 * TIMES + grants + CREDENTIALS;
            assert_eq!(vault.audit_of(person).len(), records);
        }
        for (pass, times) in PASSES.iter().zip(&mut times) {
            times.sort();
            let (min, median, max) = (times[0], times[ROUNDS / 2], times[ROUNDS - 1]);
            println!(
                "{people:>6}  {grants:>11}  {pass:<16} {median:>9.2?}  ({min:.2?} to {max:.2?})"
            );
        }
    }
}
