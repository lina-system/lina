// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::common::*;
use lina_permissions::sdk::*;

#[test]
fn any_change_voids_the_approval_and_asks_again() {
    let changes: &[Change] = &[
        ("kind", |a| a.kind = ActKind::Publish),
        ("task", |a| a.task = TaskId::new("other").unwrap()),
        ("target", |a| a.target = TargetId::new("chat").unwrap()),
        ("body", |a| a.body = ContentDigest([9; 32])),
        ("subject", |a| a.subject = "Another one".into()),
        ("attachment type", |a| {
            a.attachments[0].mime = "text/html".into()
        }),
        ("another recipient", |a| {
            a.recipients = recipients(&["rival"])
        }),
        ("one more recipient", |a| {
            a.recipients = recipients(&["team", "rival"])
        }),
        ("attachment content", |a| {
            a.attachments[0].digest = ContentDigest([9; 32])
        }),
        ("attachment name", |a| {
            a.attachments[0].name = "b.pdf".into()
        }),
        ("attachment removed", |a| a.attachments.clear()),
        ("agent after a handoff", |a| a.agent = agent("nova")),
    ];
    for (what, change) in changes {
        let mut outbox = Outbox::default();
        let id = approve(&mut outbox, "card", &owner_mail());
        let mut changed = owner_mail();
        change(&mut changed);

        let void = Err(Blocked::ApprovalClosed(ApprovalState::Void));
        assert_eq!(outbox.begin(&changed, Some(&id), &Provider), void, "{what}");
        assert_eq!(
            outbox.begin(&owner_mail(), Some(&id), &Provider),
            void,
            "{what}: the old approval stays closed"
        );
        assert!(outbox.receipt(&ActKey::of(&changed)).is_none(), "{what}");

        let again = approve(&mut outbox, "card-2", &changed);
        assert!(
            outbox.begin(&changed, Some(&again), &Provider).is_ok(),
            "{what}"
        );
    }
}

#[test]
fn an_approval_starts_one_attempt_even_when_that_one_failed() {
    let (mail, key) = (owner_mail(), ActKey::of(&owner_mail()));
    let mut outbox = Outbox::default();
    let id = approve(&mut outbox, "card", &mail);
    let first = outbox.begin(&mail, Some(&id), &Provider).unwrap();
    assert_eq!(first.authority, Authority::Approval(id.clone()));
    outbox.report(&key, 1, Report::NotDone).unwrap();

    assert_eq!(
        outbox.begin(&mail, Some(&id), &Provider),
        Err(Blocked::ApprovalClosed(ApprovalState::Used))
    );
    let again = approve(&mut outbox, "card-2", &mail);
    let second = outbox.begin(&mail, Some(&again), &Provider).unwrap();
    assert_eq!(second.number, 2);
    assert_eq!(outbox.receipt(&key).unwrap().earlier(), [first]);
}

#[test]
fn only_the_owners_card_approves_and_withdraws() {
    let mut outbox = Outbox::default();
    let id = approve(&mut outbox, "card", &owner_mail());
    for by in [Asker::Agent(agent("lina")), Asker::Outside] {
        let other = ApprovalId::new("other").unwrap();
        assert_eq!(
            outbox.approve(&by, other, owner_mail()),
            Err(GrantError::NotOwner)
        );
        assert_eq!(
            outbox.withdraw_approval(&by, &id),
            Err(GrantError::NotOwner)
        );
    }

    outbox.withdraw_approval(&Asker::OwnerCard, &id).unwrap();
    assert_eq!(
        outbox.begin(&owner_mail(), Some(&id), &Provider),
        Err(Blocked::ApprovalClosed(ApprovalState::Withdrawn))
    );
    assert_eq!(
        outbox.approve(&Asker::OwnerCard, id, owner_mail()),
        Err(GrantError::Taken),
        "a closed approval does not come back under its id"
    );
}

#[test]
fn a_send_without_a_recipient_does_not_start() {
    let mut mail = owner_mail();
    mail.recipients.clear();
    let mut outbox = Outbox::default();
    let id = approve(&mut outbox, "card", &mail);
    assert_eq!(
        outbox.begin(&mail, Some(&id), &Provider),
        Err(Blocked::NoRecipient)
    );
}
