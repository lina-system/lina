// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::common::*;
use lina_permissions::sdk::*;

#[test]
fn an_agent_sends_again_and_again_within_its_scope() {
    let mut outbox = delegated();
    for (task, to) in [
        ("week-1", "team"),
        ("week-2", "team"),
        ("week-3", "printer"),
    ] {
        let mut act = guide();
        act.task = TaskId::new(task).unwrap();
        act.recipients = recipients(&[to]);
        let attempt = outbox.begin(&act, None, &Provider).unwrap();
        assert_eq!(attempt.authority, Authority::Delegation(delegation_id()));
        assert_eq!(attempt.account.as_str(), "lina@");
        outbox
            .report(&ActKey::of(&act), attempt.number, Report::Done)
            .unwrap();
    }
}

#[test]
fn the_owners_name_is_asked_every_time() {
    let mut outbox = delegated();
    for card in ["card-1", "card-2"] {
        let mut mail = owner_mail();
        mail.task = TaskId::new(card).unwrap();
        assert_eq!(
            outbox.begin(&mail, None, &Provider),
            Err(Blocked::NeedsApproval)
        );
        let id = approve(&mut outbox, card, &mail);
        assert!(outbox.begin(&mail, Some(&id), &Provider).is_ok());
    }

    // The owner's account named in the scope itself does not help.
    let own = Scope {
        account: owner_mail().account,
        ..scope()
    };
    let mut outbox = Outbox::default();
    outbox
        .delegate(&Asker::OwnerCard, delegation_id(), own)
        .unwrap();
    assert_eq!(
        outbox.begin(&owner_mail(), None, &Provider),
        Err(Blocked::NeedsApproval)
    );
}

#[test]
fn anything_outside_the_scope_asks() {
    let changes: &[Change] = &[
        ("project", |a| {
            a.material.as_mut().unwrap().project = project("tour")
        }),
        ("class", |a| {
            a.material.as_mut().unwrap().class = MaterialClass::new("quote").unwrap()
        }),
        ("draft", |a| a.material.as_mut().unwrap().is_final = false),
        ("no material", |a| a.material = None),
        ("one recipient too many", |a| {
            a.recipients = recipients(&["team", "rival"])
        }),
        ("publishing", |a| a.kind = ActKind::Publish),
        ("spending", |a| a.kind = ActKind::Spend),
        ("irreversible", |a| a.kind = ActKind::Irreversible),
        ("another agent after a handoff", |a| {
            a.agent = agent("nova");
            a.account = AccountId::new("nova@").unwrap();
        }),
    ];
    for (what, change) in changes {
        let mut outbox = delegated();
        let mut act = guide();
        change(&mut act);
        assert_eq!(
            outbox.begin(&act, None, &Provider),
            Err(Blocked::NeedsApproval),
            "{what}"
        );
        assert!(outbox.receipt(&ActKey::of(&act)).is_none(), "{what}");
    }
}

#[test]
fn a_sender_that_only_names_itself_is_refused() {
    // Unknown to every provider, the owner's, and another agent's.
    for account in ["fake@", "owner@", "nova@"] {
        let mut act = guide();
        act.account = AccountId::new(account).unwrap();
        let mut outbox = Outbox::default();
        let claimed = Scope {
            account: act.account.clone(),
            ..scope()
        };
        outbox
            .delegate(&Asker::OwnerCard, delegation_id(), claimed)
            .unwrap();
        let id = approve(&mut outbox, "card", &act);
        for approval in [None, Some(&id)] {
            assert_eq!(
                outbox.begin(&act, approval, &Provider),
                Err(Blocked::SenderNotVerified),
                "{account}"
            );
        }
        assert_eq!(outbox.approval(&id).unwrap().state(), ApprovalState::Open);
    }
}

#[test]
fn the_sender_is_verified_again_at_each_send() {
    struct Nobody;
    impl Accounts for Nobody {
        fn controller(&self, _: &AccountId) -> Option<Controller> {
            None
        }
    }
    let mut outbox = delegated();
    outbox.begin(&guide(), None, &Provider).unwrap();
    let mut next = guide();
    next.task = TaskId::new("next").unwrap();
    assert_eq!(
        outbox.begin(&next, None, &Nobody),
        Err(Blocked::SenderNotVerified)
    );
}

#[test]
fn a_withdrawal_stops_the_next_send() {
    let mut outbox = delegated();
    for by in [Asker::Agent(agent("lina")), Asker::Outside] {
        assert_eq!(
            outbox.withdraw_delegation(&by, &delegation_id()),
            Err(GrantError::NotOwner)
        );
        assert_eq!(
            outbox.delegate(&by, DelegationId::new("mine").unwrap(), scope()),
            Err(GrantError::NotOwner)
        );
    }
    outbox
        .withdraw_delegation(&Asker::OwnerCard, &delegation_id())
        .unwrap();
    assert_eq!(
        outbox.begin(&guide(), None, &Provider),
        Err(Blocked::NeedsApproval)
    );
    assert_eq!(
        outbox.delegate(&Asker::OwnerCard, delegation_id(), scope()),
        Err(GrantError::Taken)
    );
}

#[test]
fn the_end_of_the_project_ends_its_delegations_only() {
    let mut outbox = delegated();
    let tour = DelegationId::new("tour").unwrap();
    let tour_scope = Scope {
        project: project("tour"),
        ..scope()
    };
    outbox
        .delegate(&Asker::OwnerCard, tour.clone(), tour_scope)
        .unwrap();

    outbox.end_project(&project("fair"));
    assert_eq!(
        outbox.begin(&guide(), None, &Provider),
        Err(Blocked::NeedsApproval)
    );
    assert_eq!(
        outbox.delegate(
            &Asker::OwnerCard,
            DelegationId::new("late").unwrap(),
            scope()
        ),
        Err(GrantError::ProjectEnded)
    );
    let mut act = guide();
    act.material.as_mut().unwrap().project = project("tour");
    let attempt = outbox.begin(&act, None, &Provider).unwrap();
    assert_eq!(attempt.authority, Authority::Delegation(tour));
}
