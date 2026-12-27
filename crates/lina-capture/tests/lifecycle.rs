// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_capture::sdk::{
    Background, CaptureError, EventId, Import, Intake, OriginalId, RawState, SourceId, SourceKind,
    SourceRegistry, WithdrawalTarget,
};

const MONTH: u64 = 30 * 86_400;

fn original(holder: &str, instance: &str) -> OriginalId {
    OriginalId {
        event: EventId {
            source: SourceId {
                holder: holder.into(),
                instance: instance.into(),
            },
            native_event_id: "42".into(),
        },
        revision: "1".into(),
    }
}

#[test]
fn readers_check_the_whole_observation_and_arrival_against_switch_history() {
    for kind in [
        SourceKind::Periodic(Background::Screen),
        SourceKind::Stream(Background::Speech),
    ] {
        let mut registry = SourceRegistry::default();
        let mut id = original("owner", "desk");
        let source = &id.event.source;
        registry.register(source.clone(), kind, 5, false).unwrap();
        registry.switch(source, 10, true).unwrap();
        registry.switch(source, 20, false).unwrap();
        assert_eq!(registry.receive(&id, 12..15, 23), Err(CaptureError::Off));
        registry.switch(source, 30, true).unwrap();
        assert_eq!(
            registry.switch(source, 21, true),
            Err(CaptureError::OutOfOrder)
        );
        assert_eq!(
            registry.register(source.clone(), kind, 31, true),
            Err(CaptureError::DuplicateSource)
        );
        let registered = registry.source(source).unwrap();
        assert_eq!(registered.kind, kind);
        assert_eq!(
            registered.switches(),
            &[(5, false), (10, true), (20, false), (30, true)]
        );
        for span in [2..2, 9..11, 20..20, 15..25, 15..31, 25..31] {
            assert_eq!(registry.receive(&id, span, 40), Err(CaptureError::Off));
        }
        assert_eq!(registry.receive(&id, 10..20, 40), Ok(Intake::Kept));
        id.revision = "2".into();
        assert_eq!(registry.receive(&id, 30..30, 40), Ok(Intake::Kept));
    }
}

#[test]
fn deliberate_imports_check_only_arrival_and_stay_until_forgotten() {
    for item in [Import::Text, Import::Link, Import::Photo, Import::File] {
        let kind = SourceKind::Submission(item);
        assert_eq!(kind.raw_retention_days(), None);
        let mut registry = SourceRegistry::default();
        let id = original("owner", "phone");
        let source = &id.event.source;
        registry.register(source.clone(), kind, 5, false).unwrap();
        assert_eq!(registry.receive(&id, 1..1, 8), Err(CaptureError::Off));
        registry.switch(source, 10, true).unwrap();
        assert_eq!(registry.receive(&id, 1..9, 10), Ok(Intake::Kept));
        assert!(registry.expire(u64::MAX).is_empty());
        assert_eq!(registry.raw_state(&id), Some(RawState::Available));
        assert_eq!(registry.forget(&id.event).unwrap().event, id.event);
        assert_eq!(registry.raw_state(&id), None);
        assert_eq!(
            registry.receive(&id, 1..9, 12),
            Err(CaptureError::Forgotten)
        );
    }
}

#[test]
fn expiry_removes_only_raw_material_thirty_days_after_first_receipt() {
    for item in [
        Background::Speech,
        Background::Screen,
        Background::TypedText,
        Background::ComputerSound,
        Background::ExternalSummary,
    ] {
        let kind = SourceKind::Periodic(item);
        assert_eq!(kind.raw_retention_days(), Some(30));
        let mut registry = SourceRegistry::default();
        let id = original("owner", "reader");
        registry
            .register(id.event.source.clone(), kind, 0, true)
            .unwrap();
        registry.receive(&id, 1..5, 100).unwrap();
        assert_eq!(registry.receive(&id, 1..5, 200), Ok(Intake::Repeated));
        assert!(registry.expire(99 + MONTH).is_empty());
        assert_eq!(registry.expire(100 + MONTH), std::slice::from_ref(&id));
        assert_eq!(registry.raw_state(&id), Some(RawState::Expired));
        assert!(registry.expire(u64::MAX).is_empty());
        assert_eq!(registry.hold(&id, "later"), Err(CaptureError::Expired));
        assert_eq!(
            registry.receive(&id, 1..5, 101 + MONTH),
            Err(CaptureError::Expired)
        );
        let plan = registry.forget(&id.event).unwrap();
        assert_eq!(plan.event, id.event);
        assert!(plan.targets.contains(&WithdrawalTarget::DerivedEvidence));
    }
}

#[test]
fn only_the_last_record_release_allows_expiry() {
    let mut registry = SourceRegistry::default();
    let id = original("owner", "mic");
    registry
        .register(
            id.event.source.clone(),
            SourceKind::Stream(Background::Speech),
            0,
            true,
        )
        .unwrap();
    registry.receive(&id, 1..2, 2).unwrap();
    for record in ["a", "b", "a"] {
        registry.hold(&id, record).unwrap();
    }
    registry.release(&id, "a").unwrap();
    assert!(registry.expire(MONTH + 2).is_empty());
    registry.release(&id, "b").unwrap();
    assert_eq!(registry.expire(MONTH + 2), [id]);
}

#[test]
fn forgetting_overrides_holds_and_blocks_all_revisions_of_just_one_event() {
    let mut registry = SourceRegistry::default();
    let mut id = original("owner", "desk");
    let other_holder = original("group", "desk");
    let other_source = original("owner", "phone");
    for item in [&id, &other_holder, &other_source] {
        registry
            .register(
                item.event.source.clone(),
                SourceKind::Stream(Background::Screen),
                0,
                true,
            )
            .unwrap();
        registry.receive(item, 1..2, 2).unwrap();
    }
    registry.hold(&id, "record").unwrap();
    id.revision = "2".into();
    registry.receive(&id, 2..3, 3).unwrap();
    let plan = registry.forget(&id.event).unwrap();
    assert_eq!(plan.event, id.event);
    assert_eq!(
        plan.targets,
        [
            WithdrawalTarget::OriginalsAndExtractions,
            WithdrawalTarget::DerivedEvidence,
            WithdrawalTarget::DependentDecisions
        ]
    );
    for revision in ["1", "2", "late"] {
        id.revision = revision.into();
        assert_eq!(registry.raw_state(&id), None);
        assert_eq!(registry.receive(&id, 1..2, 5), Err(CaptureError::Forgotten));
    }
    for item in [&other_holder, &other_source] {
        assert_eq!(registry.raw_state(item), Some(RawState::Available));
    }
    id.event.native_event_id = "43".into();
    assert_eq!(registry.receive(&id, 2..3, 6), Ok(Intake::Kept));
}

#[test]
fn a_marker_can_precede_the_first_upload_and_is_idempotent() {
    let mut registry = SourceRegistry::default();
    let id = original("owner", "reader");
    let source = &id.event.source;
    assert_eq!(
        registry.receive(&id, 0..1, 2),
        Err(CaptureError::UnknownSource)
    );
    let kind = SourceKind::Periodic(Background::ExternalSummary);
    registry.register(source.clone(), kind, 1, true).unwrap();
    assert_eq!(
        registry.receive(&id, 1..3, 2),
        Err(CaptureError::InvalidObservation)
    );
    let plan = registry.forget(&id.event).unwrap();
    assert_eq!(registry.forget(&id.event).unwrap(), plan);
    assert_eq!(registry.receive(&id, 1..3, 4), Err(CaptureError::Forgotten));
    assert_eq!(registry.raw_state(&id), None);
}

#[test]
fn points_and_spans_use_the_last_switch_in_each_second() {
    for kind in [
        SourceKind::Periodic(Background::Screen),
        SourceKind::Stream(Background::Speech),
    ] {
        let mut registry = SourceRegistry::default();
        let mut id = original("owner", "desk");
        let source = &id.event.source;
        registry.register(source.clone(), kind, 0, true).unwrap();
        for (at, enabled) in [(5, false), (5, true), (8, true), (8, false), (9, true)] {
            registry.switch(source, at, enabled).unwrap();
        }
        assert_eq!(registry.receive(&id, 5..5, 10), Ok(Intake::Kept));
        id.revision = "span".into();
        assert_eq!(registry.receive(&id, 3..8, 10), Ok(Intake::Kept));
        id.revision = "off".into();
        assert_eq!(registry.receive(&id, 8..8, 10), Err(CaptureError::Off));
        assert_eq!(registry.receive(&id, 3..10, 10), Err(CaptureError::Off));
        assert_eq!(registry.source(source).unwrap().switches().len(), 6);
    }
}
