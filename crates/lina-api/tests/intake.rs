// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_api::LinaCoreService;
use lina_capture::sdk::*;
use lina_channels::sdk::{Holder, OriginalRef};
use lina_identity::sdk::{Account, EvidenceGrade};
use lina_talk::sdk::Thread;
use std::time::UNIX_EPOCH;

#[test]
fn a_messenger_turn_keeps_only_its_reference_and_external_grade() {
    let mut thread = Thread::new(2);
    let original = OriginalRef::new("chat", "msg", "1", UNIX_EPOCH, UNIX_EPOCH, Holder::Owner);
    let sender = Account::new("messenger", "sender").unwrap();
    let turn = LinaCoreService::channel_turn(&mut thread, &sender, &original, 20);
    assert_eq!(thread.turns()[0].id, turn.id);
    assert_eq!(turn.source.original(), &original);
    assert_eq!(turn.evidence.grade(), EvidenceGrade::External);
}

#[test]
fn only_forgetting_withdraws_support_even_after_the_raw_observation_expires() {
    let mut app = LinaCoreService::default();
    let make = |instance: &str| OriginalId {
        event: EventId {
            source: SourceId {
                holder: "owner".into(),
                instance: instance.into(),
            },
            native_event_id: "item".into(),
        },
        revision: "1".into(),
    };
    let screen = make("screen");
    let saved = make("saved");
    let capture = &mut app.capture;
    for (id, kind) in [
        (&screen, SourceKind::Periodic(Background::Screen)),
        (&saved, SourceKind::Submission(Import::Text)),
    ] {
        capture
            .register(id.event.source.clone(), kind, 0, true)
            .unwrap();
        assert_eq!(capture.receive(id, 1..1, 2), Ok(Intake::Kept));
    }
    let mut originals = vec![screen.clone(), saved.clone()];
    let mut evidence = vec![screen.event.clone(), saved.event.clone()];
    let mut decisions = evidence.clone();
    let month = 30 * 86400;
    assert!(capture.expire(1 + month).is_empty());
    for id in capture.expire(2 + month) {
        originals.retain(|kept| *kept != id);
    }
    assert_eq!(originals, std::slice::from_ref(&saved));
    assert_eq!(capture.raw_state(&screen), Some(RawState::Expired));
    assert!(capture.expire(100 * month).is_empty());
    assert_eq!(capture.raw_state(&saved), Some(RawState::Available));
    let edit = OriginalId {
        revision: "2".into(),
        ..screen.clone()
    };
    assert_eq!(capture.receive(&edit, 1..1, 100 * month), Ok(Intake::Kept));
    originals.push(edit.clone());
    for _ in 0..2 {
        app.forget(
            &lina_permissions::sdk::Asker::OwnerCard,
            &screen.event,
            |event, target| match target {
                WithdrawalTarget::OriginalsAndExtractions => {
                    originals.retain(|id| &id.event != event)
                }
                WithdrawalTarget::DerivedEvidence => evidence.retain(|id| id != event),
                WithdrawalTarget::DependentDecisions => decisions.retain(|id| id != event),
            },
        )
        .unwrap();
    }
    assert_eq!(evidence, std::slice::from_ref(&saved.event));
    assert_eq!(decisions, evidence);
    assert_eq!(originals, std::slice::from_ref(&saved));
    assert_eq!(app.capture.raw_state(&edit), None);
    assert_eq!(
        app.capture.receive(&edit, 1..1, 101 * month),
        Err(CaptureError::Forgotten)
    );
    assert_eq!(app.capture.raw_state(&saved), Some(RawState::Available));
}
