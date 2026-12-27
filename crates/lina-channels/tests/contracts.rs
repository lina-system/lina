// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0

use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use lina_channels::sdk::{
    ChannelGap, ChannelPass, GapKind, Holder, ItemCount, OriginalIdentity, OriginalRef, Silence,
    SourceOwner,
};

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn original(instance: &str, event: &str, revision: &str, holder: Holder) -> OriginalRef {
    OriginalRef::new(instance, event, revision, at(10), at(20), holder)
}

#[test]
fn original_refs_are_always_channels_owned_and_handoff_by_reference() {
    // An owner's own messenger message is still a channels original.
    let owner_message = original("messages/owner", "native-1", "v1", Holder::Owner);
    assert_eq!(OriginalRef::SOURCE_OWNER, SourceOwner::Channels);
    assert_eq!(owner_message.source_owner(), SourceOwner::Channels);

    let handoff = owner_message.handoff();
    assert_eq!(handoff.original(), &owner_message);
    assert_eq!(handoff.original().source_owner(), SourceOwner::Channels);
    assert_eq!(handoff.into_original(), owner_message);
}

#[test]
fn identity_excludes_times_and_keeps_the_first_received_time_on_retry() {
    let kept = original("messages/owner", "native-1", "v1", Holder::Owner);

    let retry = OriginalRef::new(
        "messages/owner",
        "native-1",
        "v1",
        at(11),
        at(99),
        Holder::Owner,
    );

    assert_eq!(kept.identity(), retry.identity());
    let merged = OriginalRef::keep_first(&kept, retry);
    assert_eq!(merged, kept);
    assert_eq!(merged.received_at, at(20));
    assert_eq!(merged.observed_at, at(10));
}

#[test]
fn identity_separates_events_revisions_instances_and_holders() {
    let base = original("messages/owner", "native-1", "v1", Holder::Owner);
    let base_identity: OriginalIdentity<'_> = base.identity();

    let revision = original("messages/owner", "native-1", "v2", Holder::Owner);
    assert_ne!(base_identity, revision.identity());

    let person = original(
        "messages/owner",
        "native-1",
        "v1",
        Holder::Person("p1".into()),
    );
    assert_ne!(base_identity, person.identity());
    assert_ne!(
        person.identity(),
        original(
            "messages/owner",
            "native-1",
            "v1",
            Holder::Person("p2".into())
        )
        .identity()
    );
    assert_ne!(
        person.identity(),
        original(
            "messages/owner",
            "native-1",
            "v1",
            Holder::Group("g1".into())
        )
        .identity()
    );

    let other_event = original("messages/owner", "native-2", "v1", Holder::Owner);
    assert_ne!(base_identity, other_event.identity());

    let other_instance = original("messages/other", "native-1", "v1", Holder::Owner);
    assert_ne!(base_identity, other_instance.identity());

    // A revision or holder is never merged into the kept original.
    let merged = OriginalRef::keep_first(&base, revision.clone());
    assert_eq!(merged, revision);
}

#[test]
fn channel_pass_retains_latest_good_and_failed_across_out_of_order_reports() {
    let mut pass = ChannelPass::new("messages", "mac-1");

    assert!(pass.record_good(at(30), ItemCount::Count(5)));
    assert!(!pass.record_good(at(10), ItemCount::Count(1)));

    assert!(pass.record_failed(at(40), "sign_in_refused"));
    assert!(!pass.record_failed(at(15), "grant_refused"));

    // A later good pass does not erase the latest failure.
    assert!(pass.record_good(at(50), ItemCount::Count(0)));
    assert_eq!(
        pass.latest_failed().map(|p| (p.at, p.code.as_str())),
        Some((at(40), "sign_in_refused"))
    );
    assert_eq!(
        pass.latest_good().map(|p| (p.at, p.items)),
        Some((at(50), ItemCount::Count(0)))
    );

    // A repeated timestamp is not a newer report.
    assert!(!pass.record_good(at(20), ItemCount::Count(3)));
    assert!(!pass.record_good(at(50), ItemCount::Count(9)));
    assert!(!pass.record_failed(at(40), "signed_out"));
    assert_eq!(
        pass.latest_good().map(|p| p.items),
        Some(ItemCount::Count(0))
    );
    assert_eq!(
        pass.latest_failed().map(|p| p.code.as_str()),
        Some("sign_in_refused")
    );
}

#[test]
fn good_pass_distinguishes_zero_items_from_unknown() {
    let mut pass = ChannelPass::new("mail", "mac-1");
    assert!(pass.latest_good().is_none());

    assert!(pass.record_good(at(10), ItemCount::Count(0)));
    let empty = pass.latest_good().expect("recorded good pass");
    assert_eq!(empty.items, ItemCount::Count(0));
    assert_ne!(ItemCount::Count(0), ItemCount::Unknown);

    assert!(pass.record_good(at(20), ItemCount::Unknown));
    assert_eq!(
        pass.latest_good().map(|p| p.items),
        Some(ItemCount::Unknown)
    );
}

#[test]
fn an_initial_mail_gap_keeps_the_count_without_inventing_a_start_time() {
    let mut pass = ChannelPass::new("mail", "core");
    let count = NonZeroU64::new(2).unwrap();
    assert!(pass.record_gap(ChannelGap::unavailable(None, at(100), count)));
    let gap = pass.latest_gap().unwrap();
    assert_eq!(gap.kind, GapKind::Unavailable { count });
    assert_eq!(gap.after, None);
    assert_eq!(pass.silence_at(at(50)), Silence::NotKnown);
}

#[test]
fn only_a_recorded_interval_establishes_a_gap_at_a_given_time() {
    let mut pass = ChannelPass::new("calendar", "core");
    pass.record_good(at(30), ItemCount::Count(0));
    pass.record_failed(at(40), "grant_refused");
    assert_eq!(pass.silence_at(at(15)), Silence::NotKnown);
    let gap = ChannelGap::unknown_history(at(10), at(20));
    assert!(pass.record_gap(gap.clone()));
    assert_eq!(pass.latest_gap().unwrap().kind, GapKind::UnknownHistory);
    assert!(!pass.record_gap(ChannelGap::unknown_history(at(5), at(10))));
    assert!(!pass.record_gap(ChannelGap::unknown_history(at(50), at(45))));
    assert_eq!(pass.silence_at(at(9)), Silence::NotKnown);
    assert_eq!(pass.silence_at(at(15)), Silence::Gap(&gap));
    assert_eq!(pass.silence_at(at(20)), Silence::NotKnown);
    assert_eq!(pass.silence_at(at(40)), Silence::NotKnown);
}
