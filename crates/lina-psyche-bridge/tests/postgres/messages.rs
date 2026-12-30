// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Messenger messages: what one pass stores together and what a restart brings back.

use std::time::SystemTime;

use lina_api::backend::{Fault, FaultKind};
use lina_channels::sdk::*;
use lina_psyche_bridge::MessageStore;

use crate::support::{Cut, TestDb};

const SENT: i64 = 1_700_000_000_000_000;

fn source() -> SourceId {
    SourceId::new("discord/1").unwrap()
}

fn room(name: &str) -> RoomKey {
    RoomKey::new(source(), RoomId::new(name).unwrap())
}

pub fn message(room_name: &str, id: i64, edited: Option<i64>, body: &str) -> ChannelMessage {
    let draft = MessageDraft {
        room: room(room_name),
        room_name: Some(format!("the room {room_name}")),
        native_id: NativeId::new(id.to_string()).unwrap(),
        author: Author {
            id: AuthorId::new("7").unwrap(),
            name: (id % 2 == 0).then(|| "Kim".into()),
        },
        timestamp_us: SENT + id,
        edited_us: edited.map(|at| SENT + at),
        body: body.into(),
        attachments: vec![
            Attachment {
                name: "a.png".into(),
                kind: Some("image/png".into()),
                size: Some(u64::MAX),
            },
            Attachment {
                name: "b".into(),
                kind: None,
                size: None,
            },
        ],
    };
    ChannelMessage::new(draft, i64::MAX).unwrap()
}

fn batch(messages: Vec<ChannelMessage>, cursor: &str) -> PluginBatch {
    PluginBatch {
        source: source(),
        messages,
        status: PassStatus::Complete,
        cursor: Some(cursor.into()),
        has_more: None,
        rejected: 0,
        excluded: 0,
    }
}

fn now() -> SystemTime {
    SystemTime::now()
}

/// Everything a reader can see.
fn seen(store: &MessageStore) -> impl PartialEq + std::fmt::Debug + use<> {
    let all = SearchQuery {
        limit: 1000,
        ..SearchQuery::default()
    };
    let page = store.search(&all).unwrap();
    let texts: Vec<_> = page
        .messages
        .iter()
        .map(|m| m.message.body.clone())
        .collect();
    (
        page,
        texts,
        store.list_rooms().unwrap(),
        store.cursor(&source()).unwrap(),
        store.incomplete().unwrap(),
        store.exclusions().unwrap(),
    )
}

fn bodies(store: &MessageStore) -> Vec<String> {
    let page = store.search(&SearchQuery::default()).unwrap();
    let mut bodies: Vec<_> = page
        .messages
        .iter()
        .map(|m| m.message.body.clone())
        .collect();
    bodies.sort();
    bodies
}

fn kind(result: Result<IngestReport, Fault>) -> FaultKind {
    result.unwrap_err().kind
}

#[test]
fn a_restart_brings_back_messages_edits_cursors_and_exclusions() {
    let test = TestDb::new();
    let mut store = MessageStore::open(test.open()).unwrap();
    let first = vec![
        message("a", 1, None, "one"),
        message("a", 2, None, "two"),
        message("b", 1, None, "other room"),
        message("c", 9, None, "left out later"),
    ];
    // A cursor may be any text.
    let report = store.store_batch(batch(first, "1\0\"c"), now()).unwrap();
    assert_eq!(report.stored, 4);
    let edits = vec![
        message("a", 1, Some(5), "one, edited"),
        message("a", 1, Some(3), "an older edit"),
        message("a", 2, None, "a repeat"),
    ];
    let mut late = batch(edits, "2");
    late.status = PassStatus::Partial(PassCode::RateLimited);
    let report = store.store_batch(late, now()).unwrap();
    assert_eq!((report.stored, report.revised, report.duplicate), (0, 1, 2));
    assert!(store.exclude(Exclusion::Room(room("c"))).unwrap());
    assert!(!store.exclude(Exclusion::Room(room("c"))).unwrap());
    assert!(store.exclude(Exclusion::Room(room("b"))).unwrap());
    assert!(store.include(&Exclusion::Room(room("b"))).unwrap());
    let other = SourceId::new("imessage/2").unwrap();
    assert!(store.exclude(Exclusion::Source(other)).unwrap());
    assert_eq!(bodies(&store), ["one, edited", "other room", "two"]);
    let before = seen(&store);
    drop(store);

    let mut store = MessageStore::open(test.open()).unwrap();
    assert_eq!(seen(&store), before);
    let policy = store.exclusions().unwrap();
    assert_eq!(policy.exclusions().count(), 2);
    let again = vec![message("a", 1, Some(5), "x"), message("c", 10, None, "x")];
    let report = store.ingest(again, now()).unwrap();
    assert_eq!((report.duplicate, report.excluded), (1, 1));
    assert!(store.include(&Exclusion::Room(room("c"))).unwrap());
    assert_eq!(bodies(&store).len(), 4);
}

#[test]
fn a_pass_is_stored_with_its_cursor_or_not_at_all() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut store = MessageStore::open(database).unwrap();
    let old = batch(vec![message("a", 1, None, "one")], "1");
    store.store_batch(old, now()).unwrap();
    let before = seen(&store);
    let next = || {
        let messages = vec![
            message("a", 1, Some(2), "one, edited"),
            message("a", 2, None, "two"),
        ];
        batch(messages, "2")
    };

    // The cursor is written after the messages and cannot be stored.
    let owner = test.owner();
    owner.run("REVOKE UPDATE ON product_lina_channels.passes FROM lina_app");
    assert_eq!(kind(store.store_batch(next(), now())), FaultKind::Transient);
    assert_eq!(seen(&store), before);
    owner.run("GRANT UPDATE ON product_lina_channels.passes TO lina_app");
    assert_eq!(owner.count("product_lina_channels.originals"), 1);

    // The commit does not arrive, or its answer does not. Either way the pass is stored once.
    for (cut, place) in [(Cut::BeforeCommit, 2), (Cut::AfterCommit, 3)] {
        let messages = vec![
            message("a", 1, Some(place), "one, edited"),
            message("a", place, None, "new"),
        ];
        cutter.arm("product_lina_channels.passes", cut);
        let cursor = place.to_string();
        let report = store.store_batch(batch(messages, &cursor), now()).unwrap();
        assert!(!cutter.is_armed());
        assert_eq!((report.stored, report.revised, report.duplicate), (1, 1, 0));
        assert_eq!(store.cursor(&source()).unwrap(), Some(cursor));
    }
    assert_eq!(bodies(&store), ["new", "new", "one, edited"]);
    let after = seen(&store);
    drop(store);
    assert_eq!(seen(&MessageStore::open(test.open()).unwrap()), after);
    assert_eq!(owner.count("product_lina_channels.originals"), 3);
    assert_eq!(owner.count("product_lina_channels.details"), 3);
    assert_eq!(owner.count("product_lina_channels.passes"), 1);
}

#[test]
fn a_withdrawn_message_does_not_come_back_and_does_not_stop_the_others() {
    let test = TestDb::new();
    let database = test.open();
    let mut store = MessageStore::open(database.clone()).unwrap();
    let old = vec![message("a", 1, None, "one"), message("a", 2, None, "two")];
    store.store_batch(batch(old, "1"), now()).unwrap();
    store.withdraw(&message("a", 1, None, "").uid()).unwrap();
    assert_eq!(bodies(&store), ["two"]);
    store.withdraw(&message("a", 3, None, "").uid()).unwrap();

    let next = vec![
        message("a", 1, None, "one"),
        message("a", 1, Some(4), "one, edited"),
        message("a", 3, None, "never seen"),
        message("a", 4, None, "four"),
    ];
    let report = store.store_batch(batch(next, "2"), now()).unwrap();
    assert_eq!((report.stored, report.revised, report.excluded), (1, 0, 3));
    assert_eq!(bodies(&store), ["four", "two"]);
    let after = seen(&store);
    drop(store);
    let store = MessageStore::open(database).unwrap();
    assert_eq!(seen(&store), after);
    assert_eq!(store.cursor(&source()).unwrap().as_deref(), Some("2"));
    let owner = test.owner();
    assert_eq!(owner.count("product_lina_channels.originals"), 2);
    assert_eq!(owner.count("product_lina_channels.details"), 2);
}

#[test]
fn a_store_that_lost_its_lock_shows_and_changes_nothing_until_it_has_read_again() {
    let test = TestDb::new();
    let mut first = MessageStore::open(test.open()).unwrap();
    let one = vec![message("a", 1, None, "one"), message("b", 1, None, "other")];
    first.store_batch(batch(one, "1"), now()).unwrap();
    let refused = MessageStore::open(test.open()).err().unwrap();
    assert!(refused.message.contains("another LINA"), "{refused}");
    // Where the first one starts to collect.
    assert_eq!(first.cursor(&source()).unwrap().as_deref(), Some("1"));

    test.end_writers();
    let mut second = MessageStore::open(test.open()).unwrap();
    let edited = vec![message("a", 1, Some(2), "edited")];
    second.store_batch(batch(edited, "3"), now()).unwrap();
    second.exclude(Exclusion::Room(room("b"))).unwrap();
    let late = || batch(vec![message("a", 2, None, "two")], "2");
    assert!(first.store_batch(late(), now()).is_err());
    assert!(first.search(&SearchQuery::default()).is_err());
    assert!(first.exclusions().is_err());
    drop(second);

    // A read is enough to go on, but what was collected before belongs to an old cursor.
    assert_eq!(bodies(&first), ["edited"]);
    assert_eq!(kind(first.store_batch(late(), now())), FaultKind::Transient);
    // Without a cursor it can take nothing back.
    let mut pushed = late();
    pushed.cursor = None;
    assert_eq!(first.store_batch(pushed, now()).unwrap().stored, 1);
    assert_eq!(first.cursor(&source()).unwrap().as_deref(), Some("3"));
    let next = batch(vec![message("a", 4, None, "four")], "4");
    first.store_batch(next, now()).unwrap();
    assert_eq!(bodies(&first), ["edited", "four", "two"]);
}

#[test]
fn a_store_that_lost_its_lock_withdraws_nothing_behind_the_other() {
    let test = TestDb::new();
    let mut first = MessageStore::open(test.open()).unwrap();
    let one = message("a", 1, None, "one");
    first.ingest(vec![one.clone()], now()).unwrap();
    test.end_writers();
    let second = MessageStore::open(test.open()).unwrap();
    assert!(first.withdraw(&one.uid()).is_err());
    assert_eq!(bodies(&second), ["one"]);
    assert_eq!(test.owner().count("product_lina_channels.originals"), 1);
    drop(second);
    first.withdraw(&one.uid()).unwrap();
    assert_eq!(bodies(&first), Vec::<String>::new());
}

#[test]
fn a_message_that_is_withdrawn_before_a_second_try_counts_once() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut first = MessageStore::open(database).unwrap();
    let one = message("a", 1, None, "one");
    cutter.hold_news(true);
    cutter.arm("product_lina_channels.originals", Cut::BeforeCommit);
    let uid = one.uid();
    let report = std::thread::scope(|scope| {
        let write = scope.spawn(move || first.ingest(vec![one], now()));
        crate::common::eventually(|| !cutter.is_armed());
        let mut second = MessageStore::open(test.open()).unwrap();
        second.withdraw(&uid).unwrap();
        drop(second);
        cutter.hold_news(false);
        write.join().unwrap().unwrap()
    });
    assert_eq!((report.stored, report.excluded), (0, 1));
}
