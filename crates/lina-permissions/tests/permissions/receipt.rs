// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use crate::common::*;
use lina_permissions::sdk::*;

/// Lina began the guide, and the connection dropped before any reply.
fn interrupted() -> (Outbox, ActKey) {
    let mut outbox = delegated();
    let key = ActKey::of(&guide());
    outbox.begin(&guide(), None, &Provider).unwrap();
    outbox.run_ended(&key, 1).unwrap();
    (outbox, key)
}

fn found(finding: Finding) -> ReceiverCheck {
    ReceiverCheck {
        attempt: 1,
        account: guide().account,
        finding,
    }
}

fn state(outbox: &Outbox, key: &ActKey) -> ReceiptState {
    outbox.receipt(key).unwrap().state()
}

#[test]
fn an_unknown_outcome_blocks_every_way_to_send_again() {
    let changes: &[Change] = &[
        ("the same act", |_| {}),
        ("a rewritten body", |a| a.body = ContentDigest([9; 32])),
        ("without the attachment", |a| a.attachments.clear()),
        ("one more recipient", |a| {
            a.recipients = recipients(&["team", "printer"])
        }),
        ("another agent after a handoff", |a| {
            a.agent = agent("nova");
            a.account = AccountId::new("nova@").unwrap();
        }),
        ("the owner's name", |a| {
            a.voice = Voice::Owner;
            a.account = AccountId::new("owner@").unwrap();
        }),
    ];
    for (what, change) in changes {
        let (mut outbox, key) = interrupted();
        outbox.check(&key, &found(Finding::Inconclusive)).unwrap();
        let mut act = guide();
        change(&mut act);
        let id = approve(&mut outbox, "card", &act);
        for approval in [None, Some(&id)] {
            assert_eq!(
                outbox.begin(&act, approval, &Provider),
                Err(Blocked::OutcomeUnknown),
                "{what}"
            );
        }
        assert_eq!(state(&outbox, &key), ReceiptState::Unknown, "{what}");
        assert_eq!(
            outbox.approval(&id).unwrap().state(),
            ApprovalState::Open,
            "{what}: a blocked act uses up no approval"
        );
    }
}

#[test]
fn an_attempt_that_still_runs_blocks_a_second_one() {
    let mut outbox = delegated();
    outbox.begin(&guide(), None, &Provider).unwrap();
    assert_eq!(
        outbox.begin(&guide(), None, &Provider),
        Err(Blocked::OutcomeUnknown)
    );
}

#[test]
fn other_work_goes_on_while_an_outcome_is_unknown() {
    let (mut outbox, _) = interrupted();
    let mut printer = guide();
    printer.recipients = recipients(&["printer"]);
    assert!(outbox.begin(&printer, None, &Provider).is_ok());
    let mut next = guide();
    next.task = TaskId::new("next").unwrap();
    assert!(outbox.begin(&next, None, &Provider).is_ok());
}

#[test]
fn a_receipt_at_the_receiver_finishes_the_act() {
    let (mut outbox, key) = interrupted();
    outbox.check(&key, &found(Finding::Accepted)).unwrap();
    assert_eq!(state(&outbox, &key), ReceiptState::Done);
    assert!(!outbox.receipt(&key).unwrap().confirmed_by_owner());
    assert_eq!(
        outbox.begin(&guide(), None, &Provider),
        Err(Blocked::AlreadyDone)
    );
    assert_eq!(
        outbox.check(&key, &found(Finding::NotAccepted)),
        Err(ReceiptError::WrongState(ReceiptState::Done))
    );
}

#[test]
fn an_altered_arrival_is_not_done_and_is_never_repeated() {
    let (mut outbox, key) = interrupted();
    outbox.check(&key, &found(Finding::Altered)).unwrap();
    assert_eq!(state(&outbox, &key), ReceiptState::Altered);
    let closed = Err(ReceiptError::WrongState(ReceiptState::Altered));
    for finding in [Finding::Accepted, Finding::NotAccepted] {
        assert_eq!(outbox.check(&key, &found(finding)), closed);
    }
    assert_eq!(outbox.confirm_done(&Asker::OwnerCard, &key, 1), closed);
    let mut rewritten = guide();
    rewritten.subject = "Another one".into();
    for act in [guide(), rewritten] {
        assert_eq!(
            outbox.begin(&act, None, &Provider),
            Err(Blocked::OutcomeUnknown)
        );
    }
}

#[test]
fn a_retry_after_a_complete_check_needs_permission_again() {
    let (mut outbox, key) = interrupted();
    outbox.check(&key, &found(Finding::NotAccepted)).unwrap();
    assert_eq!(state(&outbox, &key), ReceiptState::Failed);
    let mut withdrawn = outbox.clone();
    withdrawn
        .withdraw_delegation(&Asker::OwnerCard, &delegation_id())
        .unwrap();
    assert_eq!(
        withdrawn.begin(&guide(), None, &Provider),
        Err(Blocked::NeedsApproval)
    );

    assert_eq!(outbox.begin(&guide(), None, &Provider).unwrap().number, 2);
    // What is said of the first attempt settles nothing about the second.
    outbox.run_ended(&key, 2).unwrap();
    assert_eq!(
        outbox.report(&key, 1, Report::Done),
        Err(ReceiptError::OtherAttempt)
    );
    assert_eq!(
        outbox.check(&key, &found(Finding::NotAccepted)),
        Err(ReceiptError::OtherAttempt)
    );
    assert_eq!(state(&outbox, &key), ReceiptState::Unknown);
}

#[test]
fn a_late_receipt_stops_the_retry() {
    let (mut outbox, key) = interrupted();
    outbox.check(&key, &found(Finding::NotAccepted)).unwrap();
    outbox.check(&key, &found(Finding::Accepted)).unwrap();
    assert_eq!(
        outbox.begin(&guide(), None, &Provider),
        Err(Blocked::AlreadyDone)
    );
}

#[test]
fn a_check_counts_only_for_its_account_and_after_the_run() {
    let (mut outbox, key) = interrupted();
    let elsewhere = ReceiverCheck {
        account: AccountId::new("nova@").unwrap(),
        ..found(Finding::Accepted)
    };
    assert_eq!(
        outbox.check(&key, &elsewhere),
        Err(ReceiptError::OtherAccount)
    );
    assert_eq!(state(&outbox, &key), ReceiptState::Unknown);

    // The run may be about to send, so "not there" proves nothing yet.
    let mut running = delegated();
    running.begin(&guide(), None, &Provider).unwrap();
    assert_eq!(
        running.check(&key, &found(Finding::NotAccepted)),
        Err(ReceiptError::WrongState(ReceiptState::Started))
    );
}

#[test]
fn a_report_counts_once_and_an_unclear_one_leaves_it_unknown() {
    for (report, after) in [
        (Report::Done, ReceiptState::Done),
        (Report::NotDone, ReceiptState::Failed),
        (Report::Unclear, ReceiptState::Unknown),
    ] {
        let mut outbox = delegated();
        let key = ActKey::of(&guide());
        outbox.begin(&guide(), None, &Provider).unwrap();
        outbox.report(&key, 1, report).unwrap();
        outbox.run_ended(&key, 1).unwrap();
        assert_eq!(state(&outbox, &key), after);
        assert_eq!(
            outbox.report(&key, 1, Report::NotDone),
            Err(ReceiptError::WrongState(after))
        );
    }
}

#[test]
fn only_the_owner_settles_an_outcome_by_hand() {
    let (mut outbox, key) = interrupted();
    for by in [Asker::Agent(agent("lina")), Asker::Outside] {
        assert_eq!(
            outbox.confirm_done(&by, &key, 1),
            Err(ReceiptError::NotOwner)
        );
    }
    outbox.confirm_done(&Asker::OwnerCard, &key, 1).unwrap();
    assert_eq!(state(&outbox, &key), ReceiptState::Done);
    assert!(outbox.receipt(&key).unwrap().confirmed_by_owner());
}
