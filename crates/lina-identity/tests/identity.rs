// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_identity::sdk::*;

fn person(id: &str) -> Holder {
    Holder::Person(PersonId::new(id).unwrap())
}

fn account(service: &str, name: &str) -> Account {
    Account::new(service, name).unwrap()
}

fn agent() -> Actor {
    Actor::Agent(AgentId::new("lina").unwrap())
}

fn proposal(account: &Account, holder: &Holder, signs: &[Sign]) -> Proposal {
    Proposal {
        account: account.clone(),
        holder: holder.clone(),
        signs: signs.iter().copied().collect(),
    }
}

#[test]
fn every_sign_together_still_links_nothing() {
    let (mail, mina) = (account("mail", "mina@example.com"), person("mina"));
    let mut roster = Roster::default();
    let signs = [
        Sign::SamePhoneNumber,
        Sign::SameMailAddress,
        Sign::SameName,
        Sign::SharedRoom,
    ];
    for sign in signs {
        roster.propose(proposal(&mail, &mina, &[sign])).unwrap();
    }

    assert_eq!(roster.holder_of(&mail), None);
    assert_eq!(
        roster.open_proposals().collect::<Vec<_>>(),
        [proposal(&mail, &mina, &signs)]
    );
}

#[test]
fn only_the_owner_answers_links_and_splits() {
    let (mail, mina) = (account("mail", "mina@example.com"), person("mina"));
    let mut roster = Roster::default();
    roster
        .propose(proposal(&mail, &mina, &[Sign::SameName]))
        .unwrap();
    for by in [agent(), Actor::External(mail.clone())] {
        for answer in [Answer::Same, Answer::Different, Answer::NotNow] {
            assert_eq!(
                roster.answer(&by, &mail, &mina, answer),
                Err(LinkError::NotOwner)
            );
        }
        assert_eq!(roster.link(&by, &mail, &mina), Err(LinkError::NotOwner));
    }
    assert_eq!(roster.holder_of(&mail), None);

    roster
        .answer(&Actor::Owner, &mail, &mina, Answer::Same)
        .unwrap();
    assert_eq!(roster.split(&agent(), &mail), Err(LinkError::NotOwner));
    assert_eq!(roster.holder_of(&mail), Some(&mina));
}

#[test]
fn a_confirmed_link_joins_accounts_and_a_split_parts_them() {
    let mina = person("mina");
    let (mail, chat) = (account("mail", "mina@example.com"), account("chat", "mina"));
    let mut roster = Roster::default();
    for a in [&mail, &chat] {
        roster
            .propose(proposal(a, &mina, &[Sign::SameName]))
            .unwrap();
        roster
            .answer(&Actor::Owner, a, &mina, Answer::Same)
            .unwrap();
    }
    assert_eq!(roster.accounts_of(&mina).count(), 2);

    roster.split(&Actor::Owner, &chat).unwrap();
    assert_eq!(roster.accounts_of(&mina).collect::<Vec<_>>(), [&mail]);
    assert_eq!(roster.holder_of(&chat), None);
}

#[test]
fn a_linked_account_does_not_move_to_someone_else() {
    let (mail, mina, jude) = (
        account("mail", "m@example.com"),
        person("mina"),
        person("jude"),
    );
    let mut roster = Roster::default();
    for holder in [&mina, &jude] {
        roster
            .propose(proposal(&mail, holder, &[Sign::SameName]))
            .unwrap();
    }
    roster
        .answer(&Actor::Owner, &mail, &mina, Answer::Same)
        .unwrap();

    assert_eq!(roster.open_proposals().count(), 0);
    assert_eq!(
        roster.link(&Actor::Owner, &mail, &jude),
        Err(LinkError::AlreadyLinked)
    );
    assert_eq!(roster.holder_of(&mail), Some(&mina));
}

#[test]
fn different_people_are_not_proposed_again_and_not_now_may_be() {
    let (mail, mina, jude) = (
        account("mail", "m@example.com"),
        person("mina"),
        person("jude"),
    );
    let mut roster = Roster::default();
    for holder in [&mina, &jude] {
        roster
            .propose(proposal(&mail, holder, &[Sign::SameName]))
            .unwrap();
    }
    roster
        .answer(&Actor::Owner, &mail, &mina, Answer::Different)
        .unwrap();
    roster
        .answer(&Actor::Owner, &mail, &jude, Answer::NotNow)
        .unwrap();

    assert_eq!(roster.open_proposals().count(), 0);
    assert_eq!(
        roster.propose(proposal(&mail, &mina, &[Sign::SamePhoneNumber])),
        Err(LinkError::SaidDifferent)
    );
    assert_eq!(
        roster.propose(proposal(&mail, &jude, &[Sign::SameName])),
        Ok(())
    );
}

#[test]
fn an_account_with_no_sign_or_a_group_gets_no_question() {
    let mail = account("mail", "m@example.com");
    let group = Holder::Group(GroupId::new("band").unwrap());
    let mut roster = Roster::default();
    assert_eq!(
        roster.propose(proposal(&mail, &person("mina"), &[])),
        Err(LinkError::NoSign)
    );
    assert_eq!(
        roster.propose(proposal(&mail, &group, &[Sign::SharedRoom])),
        Err(LinkError::Group)
    );
    assert_eq!(
        roster.link(&Actor::Owner, &mail, &group),
        Err(LinkError::Group)
    );
}

#[test]
fn a_grade_goes_down_and_never_up() {
    use EvidenceGrade::*;
    let outside = Actor::External(account("mail", "m@example.com"));
    for (source, start) in [(Actor::Owner, Owner), (agent(), Agent), (outside, External)] {
        for to in [External, Agent, Owner] {
            let mut evidence = Evidence::from_source(&source);
            let lowered = evidence.lower(to);
            if to <= start {
                assert_eq!((lowered, evidence.grade()), (Ok(()), to));
            } else {
                assert_eq!(lowered, Err(EvidenceError::Raised { from: start, to }));
                assert_eq!(evidence.grade(), start);
            }
        }
    }
}

#[test]
fn a_conclusion_is_as_strong_as_its_weakest_evidence() {
    let owner = Evidence::from_source(&Actor::Owner);
    let outside = Evidence::from_source(&Actor::External(account("mail", "m@example.com")));
    let mixed = Evidence::concluded_from([&owner, &outside, &owner]).unwrap();
    assert_eq!(mixed.grade(), EvidenceGrade::External);
    let repeated = Evidence::concluded_from([&outside; 5]).unwrap();
    assert_eq!(repeated.grade(), EvidenceGrade::External);
    assert_eq!(Evidence::concluded_from([]), Err(EvidenceError::NoBasis));
}

#[test]
fn a_message_from_the_owners_linked_account_stays_outside_evidence() {
    let mail = account("mail", "owner@example.com");
    let mut roster = Roster::default();
    roster.link(&Actor::Owner, &mail, &Holder::Owner).unwrap();
    assert_eq!(roster.holder_of(&mail), Some(&Holder::Owner));

    let message = Actor::External(mail.clone());
    assert_eq!(
        Evidence::from_source(&message).grade(),
        EvidenceGrade::External
    );
    assert_eq!(roster.split(&message, &mail), Err(LinkError::NotOwner));
}

#[test]
fn an_agent_keeps_its_identity_and_cannot_rewrite_itself() {
    let id = AgentId::new("lina").unwrap();
    let mut agents = Agents::default();
    agents
        .add(&Actor::Owner, id.clone(), "Lina", "calm")
        .unwrap();
    assert_eq!(
        agents.add(&Actor::Owner, id.clone(), "Other", ""),
        Err(AgentError::Taken)
    );
    assert_eq!(
        agents.set_persona(&agent(), &id, "bold"),
        Err(AgentError::NotOwner)
    );
    assert_eq!(
        agents.rename(&agent(), &id, "Nova"),
        Err(AgentError::NotOwner)
    );

    agents.rename(&Actor::Owner, &id, "Nova").unwrap();
    let found = agents.get(&id).unwrap();
    assert_eq!(
        (found.id(), found.name(), found.persona()),
        (&id, "Nova", "calm")
    );
}

#[test]
fn an_id_is_checked_when_it_is_made() {
    for text in ["", " ", " mina", "mina\n", "mi\0na"] {
        assert_eq!(PersonId::new(text), Err(InvalidId), "{text:?}");
    }
}
