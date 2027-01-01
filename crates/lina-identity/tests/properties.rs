// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Random histories and names, the same for every run of a seed. Each history is checked against a
//! model that keeps flat lists and reads all of them for every question.

use std::collections::BTreeSet;

use lina_identity::sdk::*;

const CASES: u64 = 2_000;
const STEPS: u64 = 60;
const SIGNS: [Sign; 4] = [
    Sign::SamePhoneNumber,
    Sign::SameMailAddress,
    Sign::SameName,
    Sign::SharedRoom,
];

/// SplitMix64. A failing case names its seed.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut word = self.0;
        word = (word ^ (word >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        word = (word ^ (word >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((word ^ (word >> 31)) % limit as u64) as usize
    }

    fn pick<T: Clone>(&mut self, all: &[T]) -> T {
        all[self.below(all.len())].clone()
    }
}

/// Accounts that are easy to take for one another: case, composed and decomposed Hangul, and text
/// that reads the same when service and name are put together.
fn accounts() -> Vec<Account> {
    [
        ("mail", "mina@example.com"),
        ("mail", "Mina@example.com"),
        ("mail", "민아@example.com"),
        (
            "mail",
            "\u{1106}\u{1175}\u{11ab}\u{110b}\u{1161}@example.com",
        ),
        ("chat", "mina"),
        ("cha", "tmina"),
    ]
    .map(|(service, name)| Account::new(service, name).unwrap())
    .to_vec()
}

/// A person, a group and an agent may have the same id and stay different.
fn holders() -> Vec<Holder> {
    let person = |id: &str| Holder::Person(PersonId::new(id).unwrap());
    vec![
        Holder::Owner,
        person("mina"),
        person("Mina"),
        person("owner"),
        Holder::Group(GroupId::new("mina").unwrap()),
    ]
}

/// Mostly the owner. Otherwise an agent called "owner", or a message from an account, which may be
/// linked to the owner at that moment.
fn actor(random: &mut Random) -> Actor {
    match random.below(8) {
        0 => Actor::Agent(AgentId::new("owner").unwrap()),
        1 => Actor::External(random.pick(&accounts())),
        _ => Actor::Owner,
    }
}

#[derive(Default)]
struct FlatRoster {
    links: Vec<(Account, Holder)>,
    open: Vec<(Account, Holder, BTreeSet<Sign>)>,
    different: Vec<(Account, Holder)>,
}

impl FlatRoster {
    fn linked(&self, account: &Account) -> bool {
        self.links.iter().any(|(a, _)| a == account)
    }

    fn propose(&mut self, asked: &Proposal) -> Result<(), LinkError> {
        let Proposal {
            account,
            holder,
            signs,
        } = asked;
        if matches!(holder, Holder::Group(_)) {
            return Err(LinkError::Group);
        }
        if signs.is_empty() {
            return Err(LinkError::NoSign);
        }
        if self.linked(account) {
            return Err(LinkError::AlreadyLinked);
        }
        if self.different.contains(&(account.clone(), holder.clone())) {
            return Err(LinkError::SaidDifferent);
        }
        let mut open = self.open.iter_mut();
        match open.find(|(a, h, _)| (a, h) == (account, holder)) {
            Some((_, _, known)) => known.extend(signs),
            None => self
                .open
                .push((account.clone(), holder.clone(), signs.clone())),
        }
        Ok(())
    }

    fn answer(
        &mut self,
        by: &Actor,
        account: &Account,
        holder: &Holder,
        answer: Answer,
    ) -> Result<(), LinkError> {
        if *by != Actor::Owner {
            return Err(LinkError::NotOwner);
        }
        let asked = |(a, h, _): &(Account, Holder, _)| (a, h) == (account, holder);
        if !self.open.iter().any(asked) {
            return Err(LinkError::NotAsked);
        }
        self.open.retain(|open| !asked(open));
        match answer {
            Answer::Same => self.link(by, account, holder)?,
            Answer::Different => self.different.push((account.clone(), holder.clone())),
            Answer::NotNow => {}
        }
        Ok(())
    }

    fn link(&mut self, by: &Actor, account: &Account, holder: &Holder) -> Result<(), LinkError> {
        if *by != Actor::Owner {
            return Err(LinkError::NotOwner);
        }
        if matches!(holder, Holder::Group(_)) {
            return Err(LinkError::Group);
        }
        if self.linked(account) {
            return Err(LinkError::AlreadyLinked);
        }
        self.different.retain(|(a, h)| (a, h) != (account, holder));
        self.open.retain(|(a, _, _)| a != account);
        self.links.push((account.clone(), holder.clone()));
        Ok(())
    }

    fn split(&mut self, by: &Actor, account: &Account) -> Result<(), LinkError> {
        if *by != Actor::Owner {
            return Err(LinkError::NotOwner);
        }
        if !self.linked(account) {
            return Err(LinkError::NotLinked);
        }
        self.links.retain(|(a, _)| a != account);
        Ok(())
    }

    /// Everything a caller can read, after an error too, in the order of account and holder.
    fn check(&self, roster: &Roster, place: &str) {
        for account in accounts() {
            let link = self.links.iter().find(|(a, _)| *a == account);
            let holder = link.map(|(_, holder)| holder);
            assert_eq!(roster.holder_of(&account), holder, "{place}");
        }
        for holder in holders() {
            let links = self.links.iter().filter(|(_, h)| *h == holder);
            let mut expected: Vec<_> = links.map(|(account, _)| account).collect();
            expected.sort();
            let found: Vec<_> = roster.accounts_of(&holder).collect();
            assert_eq!(found, expected, "{place}");
        }
        let mut open = self.open.clone();
        open.sort();
        let found = roster.open_proposals();
        let found: Vec<_> = found.map(|p| (p.account, p.holder, p.signs)).collect();
        assert_eq!(found, open, "{place}");
    }
}

/// Only the owner's answer links, one account has one person, a question is asked once however
/// often it is proposed, and "different" is kept through a link to someone else and its split.
#[test]
fn a_roster_equals_a_flat_list_after_any_history() {
    let (accounts, holders) = (accounts(), holders());
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let (mut roster, mut model) = (Roster::default(), FlatRoster::default());
        for step in 0..STEPS {
            let (by, account) = (actor(random), random.pick(&accounts));
            let holder = random.pick(&holders);
            let (found, expected) = match random.below(8) {
                0..=3 => {
                    let signs = SIGNS.into_iter().filter(|_| random.below(2) == 0);
                    let asked = Proposal {
                        account,
                        holder,
                        signs: signs.collect(),
                    };
                    let expected = model.propose(&asked);
                    (roster.propose(asked), expected)
                }
                4 | 5 => {
                    let answer = random.pick(&[Answer::Same, Answer::Different, Answer::NotNow]);
                    // Mostly about an open question, or hardly any answer would meet one.
                    let (account, holder) = match model.open.len() {
                        open if open > 0 && random.below(4) > 0 => {
                            let (account, holder, _) = random.pick(&model.open);
                            (account, holder)
                        }
                        _ => (account, holder),
                    };
                    let expected = model.answer(&by, &account, &holder, answer);
                    (roster.answer(&by, &account, &holder, answer), expected)
                }
                6 => (
                    roster.link(&by, &account, &holder),
                    model.link(&by, &account, &holder),
                ),
                _ => (roster.split(&by, &account), model.split(&by, &account)),
            };
            let place = format!("seed {seed}, step {step}");
            assert_eq!(found, expected, "{place}");
            model.check(&roster, &place);
        }
    }
}

/// An agent keeps its id through any name and persona, a refused change leaves all of them as they
/// were, and no agent changes one, itself included, whatever it is called.
#[test]
fn agents_equal_a_flat_list_after_any_history() {
    let ids = ["lina", "Lina", "nova", "owner", "민아"].map(|id| AgentId::new(id).unwrap());
    let names = ["Lina", "  리나 \n", "", " \t\u{3000}", "Nova the 2nd", "👩‍🚀"];
    let personas = ["", "  calm\n", "차분하게"];
    for seed in 0..CASES {
        let random = &mut Random(seed);
        let mut agents = Agents::default();
        let mut model: Vec<(AgentId, String, String)> = Vec::new();
        for step in 0..STEPS {
            let (id, name, persona) = (
                random.pick(&ids),
                random.pick(&names),
                random.pick(&personas),
            );
            let by = match random.below(4) {
                0 => Actor::Agent(id.clone()),
                1 => Actor::External(random.pick(&accounts())),
                _ => Actor::Owner,
            };
            let known = model.iter_mut().find(|(known, ..)| *known == id);
            let refused = (by != Actor::Owner).then_some(AgentError::NotOwner);
            let blank = name.trim().is_empty().then_some(AgentError::NoName);
            let unknown = known.is_none().then_some(AgentError::Unknown);
            let (found, error) = match random.below(3) {
                0 => {
                    let taken = known.is_some().then_some(AgentError::Taken);
                    let error = refused.or(taken).or(blank);
                    if error.is_none() {
                        model.push((id.clone(), name.trim().into(), persona.into()));
                    }
                    (agents.add(&by, id, name, persona), error)
                }
                1 => {
                    let error = refused.or(blank).or(unknown);
                    if let (None, Some(agent)) = (error, known) {
                        agent.1 = name.trim().into();
                    }
                    (agents.rename(&by, &id, name), error)
                }
                _ => {
                    let error = refused.or(unknown);
                    if let (None, Some(agent)) = (error, known) {
                        agent.2 = persona.into();
                    }
                    (agents.set_persona(&by, &id, persona), error)
                }
            };
            let place = format!("seed {seed}, step {step}");
            assert_eq!(found.err(), error, "{place}");
            for id in &ids {
                let found = agents.get(id).map(|a| (a.id(), a.name(), a.persona()));
                let expected = model.iter().find(|(known, ..)| known == id);
                let expected = expected.map(|(id, name, persona)| (id, &name[..], &persona[..]));
                assert_eq!(found, expected, "{place}");
            }
        }
    }
}

/// However often evidence is concluded from and lowered, it never gets above its weakest source.
#[test]
fn no_chain_of_conclusions_raises_a_grade() {
    use EvidenceGrade::*;
    for seed in 0..CASES {
        let random = &mut Random(seed);
        // Each record with the weakest grade that its sources and lowerings have had.
        let mut records: Vec<(Evidence, EvidenceGrade)> = Vec::new();
        for step in 0..STEPS {
            let place = format!("seed {seed}, step {step}");
            match random.below(3) {
                0 => {
                    let source = actor(random);
                    let grade = match source {
                        Actor::Owner => Owner,
                        Actor::Agent(_) => Agent,
                        Actor::External(_) => External,
                    };
                    records.push((Evidence::from_source(&source), grade));
                }
                1 => {
                    let size = random.below(5).min(records.len());
                    let basis: Vec<_> = (0..size).map(|_| random.pick(&records)).collect();
                    let found = Evidence::concluded_from(basis.iter().map(|(record, _)| record));
                    match basis.iter().map(|(_, grade)| *grade).min() {
                        Some(grade) => records.push((found.unwrap(), grade)),
                        None => assert_eq!(found, Err(EvidenceError::NoBasis), "{place}"),
                    }
                }
                _ if records.is_empty() => {}
                _ => {
                    let at = random.below(records.len());
                    let (record, from) = &mut records[at];
                    let to = random.pick(&[External, Agent, Owner]);
                    let expected = if to > *from {
                        Err(EvidenceError::Raised { from: *from, to })
                    } else {
                        *from = to;
                        Ok(())
                    };
                    assert_eq!(record.lower(to), expected, "{place}");
                }
            }
            for (record, grade) in &records {
                assert_eq!(record.grade(), *grade, "{place}");
            }
        }
    }
}

/// Every character there is, before, inside and after a name. Only space around it and control
/// characters are refused, and an accepted name keeps every byte.
#[test]
fn a_name_keeps_every_character_it_may_have() {
    for c in '\0'..=char::MAX {
        // From the Unicode tables, not from `char`, which the code itself asks.
        let control = matches!(c, '\0'..='\x1f' | '\x7f'..='\u{9f}');
        let space = matches!(
            c,
            ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
        );
        for (text, accepted) in [
            (format!("{c}"), !control && !space),
            (format!("{c}민a"), !control && !space),
            (format!("민{c}a"), !control),
            (format!("민a{c}"), !control && !space),
        ] {
            let expected = accepted.then_some(text.as_str());
            let (person, group) = (PersonId::new(&text), GroupId::new(&text));
            let agent = AgentId::new(&text);
            assert_eq!(person.as_ref().ok().map(PersonId::as_str), expected);
            assert_eq!(group.as_ref().ok().map(GroupId::as_str), expected);
            assert_eq!(agent.as_ref().ok().map(AgentId::as_str), expected);
            let service = Account::new(&text, "mina");
            assert_eq!(service.as_ref().ok().map(Account::service), expected);
            let name = Account::new("mail", &text);
            assert_eq!(name.as_ref().ok().map(Account::name), expected);
        }
    }
    assert_eq!(AgentId::new(""), Err(InvalidId));
    assert_eq!(Account::new("", "mina"), Err(InvalidId));
    assert_eq!(Account::new("mail", ""), Err(InvalidId));
    let long = "민".repeat(1 << 20);
    assert_eq!(PersonId::new(&long).unwrap().to_string(), long);
}
