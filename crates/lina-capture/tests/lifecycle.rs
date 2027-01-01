// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use lina_capture::sdk::{
    Background, CaptureError, EventId, Import, Intake, OriginalId, SourceId, SourceKind,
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
        let mut registry = SourceRegistry::default();
        let id = original("owner", "phone");
        let source = &id.event.source;
        registry.register(source.clone(), kind, 5, false).unwrap();
        assert_eq!(registry.receive(&id, 1..1, 8), Err(CaptureError::Off));
        registry.switch(source, 10, true).unwrap();
        assert_eq!(registry.receive(&id, 1..9, 10), Ok(Intake::Kept));
        assert!(registry.is_kept(&id));
        assert_eq!(registry.forget(&id.event).unwrap().event, id.event);
        assert!(!registry.is_kept(&id));
        assert_eq!(
            registry.receive(&id, 1..9, 12),
            Err(CaptureError::Forgotten)
        );
    }
}

#[test]
fn originals_of_every_source_stay_until_forgotten_however_old_they_are() {
    let readers = [
        Background::Speech,
        Background::Screen,
        Background::TypedText,
        Background::ComputerSound,
        Background::ExternalSummary,
    ]
    .into_iter()
    .flat_map(|item| [SourceKind::Periodic(item), SourceKind::Stream(item)]);
    let imports = [Import::Text, Import::Link, Import::Photo, Import::File]
        .into_iter()
        .map(SourceKind::Submission);
    for kind in readers.chain(imports) {
        let mut registry = SourceRegistry::default();
        let old = original("owner", "reader");
        let source = &old.event.source;
        registry.register(source.clone(), kind, 0, true).unwrap();
        assert_eq!(registry.receive(&old, 1..5, 100), Ok(Intake::Kept));

        // Later arrivals, switches and retries are the only events that carry time.
        let mut new = old.clone();
        new.event.native_event_id = "43".into();
        let later = 100 + 1_200 * MONTH;
        assert_eq!(
            registry.receive(&new, later..later, later),
            Ok(Intake::Kept)
        );
        registry.switch(source, later, false).unwrap();
        assert_eq!(registry.receive(&old, 1..5, u64::MAX), Ok(Intake::Repeated));
        assert!(registry.is_kept(&old));

        assert_eq!(registry.forget(&old.event).unwrap().event, old.event);
        assert!(!registry.is_kept(&old));
        assert!(registry.is_kept(&new));
        assert_eq!(
            registry.receive(&old, 1..5, u64::MAX),
            Err(CaptureError::Forgotten)
        );
    }
}

#[test]
fn forgetting_blocks_all_revisions_of_just_one_event() {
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
        assert!(!registry.is_kept(&id));
        assert_eq!(registry.receive(&id, 1..2, 5), Err(CaptureError::Forgotten));
    }
    for item in [&other_holder, &other_source] {
        assert!(registry.is_kept(item));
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
    assert!(!registry.is_kept(&id));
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
