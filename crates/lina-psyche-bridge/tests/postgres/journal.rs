// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The journal: what comes back after a restart, who may write, and what a lost answer means.

use std::thread;
use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;
use lina_psyche_bridge::JournalStore;

use crate::common::{Host, Script, config, eventually, fault, message_id};
use crate::support::{Cut, TestDb};

pub fn key(request_id: Uuid, log_seq: u64) -> LogKey {
    LogKey {
        request_id,
        log_seq,
    }
}

pub fn asked(text: &str) -> Entry {
    Entry::Asked {
        text: text.into(),
        corrects: None,
        arrival: Arrival::Replaced,
        at: 1,
        deadline: 2,
        telegram: None,
    }
}

pub fn host(store: JournalStore, script: &Script) -> Host {
    let host = Host::open(store, script, config());
    eventually(|| host.get("/health/ready").status == 200);
    host
}

fn id() -> Uuid {
    Uuid::random().unwrap()
}

#[test]
fn entries_come_back_in_the_order_they_were_written_with_everything_in_them() {
    let test = TestDb::new();
    let (first, second, card) = (id(), id(), id());
    let mail = MailDraft {
        send: SendDraft {
            step: 1,
            account: AccountId::new("owner@").unwrap(),
            target: TargetId::new("mail").unwrap(),
            recipient: RecipientId::new("team").unwrap(),
            body: "the body\0".into(),
        },
        subject: "a subject".into(),
        attachments: vec![
            MailFile {
                name: "a.bin".into(),
                mime: "application/octet-stream".into(),
                bytes: (*b"\0\xff").into(),
            },
            MailFile {
                name: "b.txt".into(),
                mime: "text/plain".into(),
                bytes: (*b"").into(),
            },
        ],
    };
    let reply = Reply::Mail {
        text: "I need your approval.".into(),
        revises: None,
        steps: vec![Step::new(1), Step::new(2)],
        sends: vec![mail.clone(), mail],
        jobs: vec![],
    };
    let send = Some(Dispatch {
        act: [1; 32],
        receiver: [2; 32],
        attempt: 1,
    });
    let sent = SendResult::Accepted("receipt".into());
    // The two requests take turns, and the later key of one comes before the earlier of the other.
    let entries = [
        (key(second, 0), second, asked("second\0")),
        (key(first, 0), first, asked("first")),
        (key(first, 2), first, Entry::Delta("later".into())),
        (key(second, 1), second, Entry::Delta("piece".into())),
        (
            key(first, LogKey::END),
            first,
            Entry::Ended {
                outcome: Outcome::Reply(reply),
                at: i64::MAX as u64,
            },
        ),
        (key(card, 0), first, Entry::Decided { send, at: 5 }),
        (
            key(card, 1),
            first,
            Entry::Sent {
                result: sent,
                at: 6,
            },
        ),
        (key(card, 2), first, Entry::OutcomeAsked { at: 7 }),
        (key(second, 5), second, Entry::Dropped { at: 8 }),
        (
            key(second, 6),
            second,
            Entry::Turn {
                step: TurnStep::Edited {
                    edit: "e1".into(),
                    text: "new words\0".into(),
                },
                at: 9,
            },
        ),
    ];
    let mut store = JournalStore::new(test.open(), test.ledger());
    assert_eq!(store.open().unwrap(), []);
    for (key, request, entry) in &entries {
        assert_eq!(store.append(*key, *request, entry), Ok(Appended::New));
    }
    drop(store);

    let mut store = JournalStore::new(test.open(), test.ledger());
    let wanted: Vec<_> = entries
        .into_iter()
        .map(|(key, _, entry)| Logged {
            key,
            entry,
            withdrawn: false,
        })
        .collect();
    assert_eq!(store.open().unwrap(), wanted);
}

#[test]
fn a_core_finds_its_conversation_goals_and_sends_after_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = host(JournalStore::new(test.open(), test.ledger()), &script);
    first.say("replay");
    first.say("send the report");
    first.answer(&first.open_cards()[0], "approve");
    eventually(|| first.goal().0 != "running");
    script.with(|state| state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into());
    first.say("send the salary");
    first.answer(&first.open_cards()[0], "approve");
    first.say("send the rent");
    first.say("both the plan");
    let (history, goal, cards) = (first.history(), first.goal(), first.open_cards());
    let goals = first.client.items("kind=goal").unwrap().body;
    assert_eq!(cards.len(), 1);
    drop(first);

    for _ in 0..2 {
        let again = host(JournalStore::new(test.open(), test.ledger()), &script);
        assert_eq!(again.history(), history);
        assert_eq!(
            (again.goal(), again.open_cards()),
            (goal.clone(), cards.clone())
        );
        let same = again.client.items("kind=goal").unwrap().body;
        assert_eq!(same.to_string(), goals.to_string());
        // Nothing that was approved goes out a second time.
        script.with(|state| assert_eq!(state.sends.len(), 2));
    }
}

#[test]
fn a_commit_whose_answer_was_lost_counts_once() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut store = JournalStore::new(database, test.ledger());
    store.open().unwrap();
    let request = id();
    let first = key(request, 0);
    store.append(first, request, &asked("one")).unwrap();

    let second = key(request, 1);
    let piece = Entry::Delta("two".into());
    cutter.arm("product_lina_talk.journal", Cut::AfterCommit);
    assert_eq!(store.append(second, request, &piece), Ok(Appended::New));
    assert!(!cutter.is_armed());

    // The connection was lost, so nothing more is written before the journal was read again.
    let third = key(request, 2);
    let refused = store.append(third, request, &piece).unwrap_err();
    assert_eq!(refused.kind, FaultKind::DependencyDown);
    assert_eq!(store.open().unwrap().len(), 2);
    assert_eq!(store.append(second, request, &piece), Ok(Appended::Exists));
    assert_eq!(
        store.append(first, request, &asked("other")),
        Ok(Appended::Exists)
    );
    assert_eq!(store.append(third, request, &piece), Ok(Appended::New));
    let owner = test.owner();
    assert_eq!(owner.count("product_lina_talk.journal"), 3);
    assert_eq!(owner.count("product_lina_talk.contents"), 3);
    drop(store);
    let entries = JournalStore::new(test.open(), test.ledger())
        .open()
        .unwrap();
    assert_eq!(entries[0].entry, asked("one"));
}

#[test]
fn a_commit_that_never_arrived_wrote_nothing() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut store = JournalStore::new(database, test.ledger());
    store.open().unwrap();
    let request = id();
    cutter.arm("product_lina_talk.journal", Cut::BeforeCommit);
    let lost = store.append(key(request, 0), request, &asked("one"));
    assert_eq!(lost.unwrap_err().kind, FaultKind::Transient);
    assert!(!cutter.is_armed());
    assert_eq!(store.open().unwrap(), []);
    let again = store.append(key(request, 0), request, &asked("one"));
    assert_eq!(again, Ok(Appended::New));
}

#[test]
fn only_one_writer_at_a_time() {
    let test = TestDb::new();
    let request = id();
    let mut first = JournalStore::new(test.open(), test.ledger());
    first.open().unwrap();
    first
        .append(key(request, 0), request, &asked("one"))
        .unwrap();

    let mut second = JournalStore::new(test.open(), test.ledger());
    let refused = second.open().unwrap_err();
    assert_eq!(refused.kind, FaultKind::DependencyDown);
    assert!(refused.message.contains("another LINA"), "{refused}");
    let entry = Entry::Delta("two".into());
    let refused = second.append(key(request, 1), request, &entry);
    assert_eq!(refused.unwrap_err().kind, FaultKind::DependencyDown);

    // The first one loses its lock, and the second takes over before the first notices.
    test.end_writers();
    assert_eq!(second.open().unwrap().len(), 1);
    second.append(key(request, 1), request, &entry).unwrap();
    for _ in 0..2 {
        let stale = first.append(key(request, 2), request, &entry);
        stale.unwrap_err();
    }
    assert!(first.open().is_err());
    drop(second);

    let stale = first.append(key(request, 2), request, &entry);
    assert_eq!(stale.unwrap_err().kind, FaultKind::DependencyDown);
    assert_eq!(first.open().unwrap().len(), 2);
    first.append(key(request, 2), request, &entry).unwrap();
    let places = test
        .owner()
        .rows("SELECT global_seq FROM product_lina_talk.journal ORDER BY 1");
    let places: Vec<i64> = places.iter().map(|row| row.get(0)).collect();
    assert_eq!(places, [1, 2, 3]);
}

#[test]
fn a_number_that_does_not_fit_is_refused_and_stores_nothing() {
    let test = TestDb::new();
    let mut store = JournalStore::new(test.open(), test.ledger());
    store.open().unwrap();
    let request = id();
    let most = i64::MAX as u64;
    let piece = || Entry::Delta("x".into());
    let dropped = |at| Entry::Dropped { at };
    for (log_seq, entry) in [
        (most, piece()),
        (most + 1, piece()),
        (u64::MAX - 1, piece()),
        (0, dropped(most + 1)),
        (0, dropped(u64::MAX)),
        (0, Entry::OutcomeAsked { at: u64::MAX }),
    ] {
        let refused = store.append(key(request, log_seq), request, &entry);
        assert_eq!(refused.unwrap_err().kind, FaultKind::Refused, "{entry:?}");
    }
    assert_eq!(test.owner().count("product_lina_talk.journal"), 0);

    let kept = [
        (key(request, most - 1), piece()),
        (key(request, LogKey::END), dropped(most)),
        (key(id(), 0), Entry::OutcomeAsked { at: most }),
    ];
    for (key, entry) in &kept {
        store.append(*key, request, entry).unwrap();
    }
    let read = store.open().unwrap().into_iter();
    let read: Vec<_> = read.map(|logged| (logged.key, logged.entry)).collect();
    assert_eq!(read, kept);
}

/// The first core approves a send and loses its connection at that very commit. Before it learns
/// that, a second core takes over, answers the card and stops.
fn sends_after_a_takeover(cut: Cut, answer: &str) -> (usize, Vec<String>) {
    let (test, script) = (TestDb::new(), Script::default());
    let (database, cutter) = test.open_through_cutter();
    let first = host(JournalStore::new(database, test.ledger()), &script);
    first.say("send once");
    let card = first.open_cards().remove(0);
    script.with(|state| state.finding = Some(Finding::NotAccepted));
    cutter.hold_news(true);
    cutter.arm("product_lina_permissions.dispatches", cut);
    std::thread::scope(|scope| {
        let approval = scope.spawn(|| first.answer(&card, "approve"));
        eventually(|| !cutter.is_armed());
        let second = host(JournalStore::new(test.open(), test.ledger()), &script);
        let card = second.open_cards().remove(0);
        assert_eq!(second.answer(&card, answer).status, 200);
        drop(second);
        cutter.hold_news(false);
        assert_ne!(approval.join().unwrap().status, 200);
    });
    let rows = "SELECT event FROM product_lina_permissions.dispatches ORDER BY card_id, log_seq";
    let rows = test.owner().rows(rows);
    let mut events: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    events.sort();
    (script.with(|state| state.sends.len()), events)
}

#[test]
fn a_core_that_lost_its_connection_during_an_approval_sends_nothing() {
    let (sends, events) = sends_after_a_takeover(Cut::BeforeCommit, "reject");
    assert_eq!((sends, events), (0, vec!["rejected".into()]));
    for cut in [Cut::AfterCommit, Cut::AfterAnswer] {
        let (sends, events) = sends_after_a_takeover(cut, "approve");
        assert_eq!(sends, 1);
        let once = ["approved", "approved", "not_sent", "sent", "unknown"];
        assert_eq!(events, once);
    }
}

#[test]
fn a_lost_commit_is_not_taken_for_what_another_writer_put_there() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut first = JournalStore::new(database, test.ledger());
    first.open().unwrap();
    let request = id();
    cutter.hold_news(true);
    cutter.arm("product_lina_talk.journal", Cut::BeforeCommit);
    let result = std::thread::scope(|scope| {
        let write = scope.spawn(|| first.append(key(request, 0), request, &asked("mine")));
        eventually(|| !cutter.is_armed());
        let mut second = JournalStore::new(test.open(), test.ledger());
        second.open().unwrap();
        second
            .append(key(request, 0), request, &asked("theirs"))
            .unwrap();
        drop(second);
        cutter.hold_news(false);
        write.join().unwrap()
    });
    assert_eq!(result, Ok(Appended::Exists));
}

#[test]
fn a_waiting_message_and_its_edit_outlive_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let waiting = Config {
        quiet: Duration::from_secs(60),
        ..config()
    };
    let first = Host::open(
        JournalStore::new(test.open(), test.ledger()),
        &script,
        waiting,
    );
    eventually(|| first.get("/health/ready").status == 200);
    let (dinner, count) = (id(), id());
    thread::scope(|scope| {
        for (place, (id, text)) in [(dinner, "dinner"), (count, "for two")]
            .into_iter()
            .enumerate()
        {
            let client = first.client.clone();
            scope.spawn(move || client.talk("lina", &id.to_string(), text, None, |_, _| {}));
            eventually(|| first.history().len() == place + 1);
        }
        let edit = |act: &str, body: &str| {
            let path = format!(
                "/api/lina/agents/lina/talk/messages/{}/edit/{act}",
                message_id(count)
            );
            let body = lina_api::json::Json::parse(body).unwrap();
            let answer = first.client.call("POST", &path, Some(&body)).unwrap();
            assert_eq!(answer.status, 200, "{}", answer.body);
        };
        edit("hold", r#"{"edit_id":"e1"}"#);
        edit(
            "save",
            r#"{"edit_id":"e1","parts":[{"type":"text","text":"for three"}]}"#,
        );
        drop(first);
    });
    let next = host(JournalStore::new(test.open(), test.ledger()), &script);
    eventually(|| next.answers() == ["re: dinner\nfor three"]);
    script.with(|state| assert_eq!(state.runs.len(), 1));
}
