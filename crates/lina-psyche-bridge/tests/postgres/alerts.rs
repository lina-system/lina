// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The alerts to the owner's Telegram chat in Psyche's delivery ledger. An alert may get lost in the
//! worst case, but never goes out twice.

use std::collections::BTreeSet;

use lina_api::backend::*;
use lina_api::json::Json;
use lina_psyche_bridge::JournalStore;

use crate::common::{Host, Script, TOKEN, eventually};
use crate::journal::{host, key};
use crate::support::{Cut, TestDb};

const RECORDS: &str = "product_lina_permissions.backend_records";
const JOURNAL: &str = "product_lina_talk.journal";
/// Only in the statement that changes records, not in one that reads them.
const CHANGE: &str = "WITH change AS MATERIALIZED";
const BOT: i64 = 7;

fn post(host: &Host, route: &str, body: &str) -> (u16, Json) {
    let answer = host.raw(&format!(
        "POST /api/lina/telegram/{route} HTTP/1.1\r\nX-Lina-Token: {TOKEN}\r\nX-Lina-Client: telegram\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    let (head, body) = answer.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    (status, Json::parse(body).unwrap())
}

/// The owner writes to the bot, and the agent has answered.
fn writes(host: &Host, id: u32, text: &str) {
    let before = host.answers().len();
    let body = format!(
        r#"{{"key":"telegram:{BOT}:message:{id}","kind":"message","text":"{text}","forwarded":false,"message":{{"text":"{text}"}}}}"#
    );
    assert_eq!(post(host, "inbound", &body).0, 200);
    eventually(|| host.answers().len() > before);
}

/// The key, the attempt and the text of the next send.
fn claim(host: &Host) -> Option<(String, i64, String)> {
    let (status, answer) = post(host, "outbox/claim", &format!(r#"{{"bot":{BOT}}}"#));
    assert_eq!(status, 200);
    let send = answer.get("send").unwrap();
    let Some(&Json::Int(attempt)) = send.get("attempt") else {
        return None;
    };
    let text = |name| send.text_at(&[name]).unwrap().to_owned();
    Some((text("key"), attempt, text("text")))
}

fn receipt(host: &Host, key: &str, attempt: i64, outcome: &str) -> u16 {
    let body = format!(
        r#"{{"bot":{BOT},"key":"{key}","attempt":{attempt},"outcome":"{outcome}","error_code":null}}"#
    );
    post(host, "outbox/receipt", &body).0
}

#[test]
fn an_alert_goes_out_once_across_restarts_and_repeated_receipts() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = host(JournalStore::new(test.open()), &script);
    writes(&first, 1, "salary");
    let (id, attempt, text) = claim(&first).unwrap();
    assert_eq!((attempt, text.as_str()), (1, "re: salary"));
    assert_eq!(claim(&first), None, "it is on its way");
    drop(first);

    // The bridge outlived the core and only now says what became of it.
    let second = host(JournalStore::new(test.open()), &script);
    assert_eq!(claim(&second), None, "a restart does not repeat it");
    assert_eq!(receipt(&second, &id, 2, "received"), 404);
    assert_eq!(receipt(&second, &id, 1, "not_received"), 200);
    let (again, attempt, _) = claim(&second).unwrap();
    assert_eq!((&again, attempt), (&id, 2));
    assert_eq!(receipt(&second, &id, 1, "not_received"), 200);
    assert_eq!(claim(&second), None, "a late receipt is not about this one");
    assert_eq!(receipt(&second, &id, 2, "outcome_unknown"), 200);
    drop(second);

    let third = host(JournalStore::new(test.open()), &script);
    assert_eq!(claim(&third), None);
    let owner = test.owner();
    let mut written = None;
    for _ in 0..3 {
        assert_eq!(receipt(&third, &id, 2, "received"), 200);
        let now = (owner.count(JOURNAL), owner.count(RECORDS));
        assert_eq!(*written.get_or_insert(now), now);
    }
    assert_eq!(receipt(&third, &id, 2, "not_received"), 200);
    assert_eq!(receipt(&third, &id, 3, "received"), 404);
    assert_eq!(claim(&third), None);
    // One delivery that has ended, which nobody still has to be told of.
    let rows = owner.rows(&format!("SELECT key, body FROM {RECORDS}"));
    assert_eq!(rows.len(), 1);
    let (row, body): (String, String) = (rows[0].get(0), rows[0].get(1));
    assert_eq!(row, format!("delivery/item/telegram/alert/{id}"));
    assert!(body.contains("confirmed"), "{body}");
}

#[test]
fn each_part_is_a_delivery_that_holds_no_text() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = host(JournalStore::new(test.open()), &script);
    let long = "salary".repeat(1000);
    writes(&first, 1, &format!("says {long}"));
    let (start, attempt, one) = claim(&first).unwrap();
    assert_eq!(claim(&first), None, "the start has not arrived yet");
    assert_eq!(receipt(&first, &start, attempt, "received"), 200);
    let (end, attempt, two) = claim(&first).unwrap();
    assert_ne!(start, end);
    assert_eq!(one + &two, long);
    // The end is tried again without the start.
    assert_eq!(receipt(&first, &end, attempt, "not_received"), 200);
    drop(first);
    let second = host(JournalStore::new(test.open()), &script);
    let (again, attempt, text) = claim(&second).unwrap();
    assert_eq!((&again, text), (&end, two));

    let owner = test.owner();
    let rows = owner.rows(&format!("SELECT key, body FROM {RECORDS} ORDER BY key"));
    let items: Vec<String> = rows.iter().map(|row| row.get(0)).collect();
    let item = |id: &str| format!("delivery/item/telegram/alert/{id}");
    assert!(items.contains(&item(&start)) && items.contains(&item(&end)));
    for row in &rows {
        assert!(!row.get::<_, String>(1).contains("salary"));
    }
    assert_eq!(receipt(&second, &end, attempt, "received"), 200);
    assert_eq!(claim(&second), None);
}

/// As the versions before the ledger wrote it.
#[test]
fn an_old_journal_replays_and_nothing_that_may_have_arrived_is_sent_again() {
    let (test, script) = (TestDb::new(), Script::default());
    let mut store = JournalStore::new(test.open());
    store.open().unwrap();
    let mut old = |text: &str, steps: &[AlertStep]| {
        let request = Uuid::random().unwrap();
        let alert = Uuid::derived("alert", request, 0);
        let asked = Entry::Asked {
            text: "hello".into(),
            corrects: None,
            at: 1,
            deadline: u64::MAX / 4,
            telegram: Some(BOT),
        };
        let outcome = Outcome::Reply(Reply::Text(text.into()));
        store.append(key(request, 0), request, &asked).unwrap();
        let ended = Entry::Ended { outcome, at: 2 };
        store
            .append(key(request, LogKey::END), request, &ended)
            .unwrap();
        for (seq, step) in (0..).zip(steps) {
            let entry = Entry::Alerted { step: *step, at: 3 };
            store.append(key(alert, seq), alert, &entry).unwrap();
        }
        alert
    };
    let attempted = |last| AlertStep::Attempted { last };
    old("arrived", &[attempted(true), AlertStep::Received]);
    old("never", &[attempted(true), AlertStep::Refused]);
    let again = [attempted(true), AlertStep::NotReceived, attempted(true)];
    let unknown = old("unknown", &again);
    let long = "x".repeat(5000);
    let half = old(&long, &[attempted(false), AlertStep::Received]);
    let due = old("due", &again[..2]);
    drop(store);

    let first = host(JournalStore::new(test.open()), &script);
    // Only what certainly did not go out is due, and only that is in the ledger.
    let (id, attempt, text) = claim(&first).unwrap();
    assert_eq!((id, attempt), (format!("{half}:1"), 2));
    assert_eq!(text, "x".repeat(5000 - 4096));
    let (id, attempt, text) = claim(&first).unwrap();
    assert_eq!((id, attempt), (format!("{due}:0"), 2));
    assert_eq!(text, "due");
    assert_eq!(claim(&first), None);
    let rows = "SELECT key FROM product_lina_permissions.backend_records";
    for row in test.owner().rows(rows) {
        assert!(!row.get::<_, String>(0).contains(&unknown.to_string()));
    }
    // A receipt of the old attempt at `due` is not one of the attempt that is under way.
    let due = format!("{due}:0");
    assert_eq!(receipt(&first, &due, 1, "not_received"), 200);
    assert_eq!(claim(&first), None);
    drop(first);

    let second = host(JournalStore::new(test.open()), &script);
    assert_eq!(claim(&second), None);
    let id = format!("{unknown}:0");
    assert_eq!(receipt(&second, &id, 3, "received"), 404);
    assert_eq!(receipt(&second, &id, 1, "not_received"), 200);
    assert_eq!(claim(&second), None);
    // The bridge can still say that the old one did not arrive. From here on the ledger has it.
    assert_eq!(receipt(&second, &id, 2, "not_received"), 200);
    let (again, attempt, _) = claim(&second).unwrap();
    assert_eq!((&again, attempt), (&id, 3));
    assert_eq!(receipt(&second, &id, 2, "not_received"), 200);
    assert_eq!(claim(&second), None);
    assert_eq!(receipt(&second, &id, 3, "received"), 200);
    drop(second);
    let third = host(JournalStore::new(test.open()), &script);
    assert_eq!(claim(&third), None);
}

fn part() -> AlertPart {
    AlertPart {
        alert: Uuid::random().unwrap(),
        part: 0,
    }
}

fn queued() -> Entry {
    let step = AlertStep::Queued { last: true };
    Entry::Alerted { step, at: 1 }
}

fn received() -> Entry {
    let step = AlertStep::Received;
    Entry::Alerted { step, at: 1 }
}

#[test]
fn a_delivery_and_its_journal_entry_are_saved_together_or_not_at_all() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut store = JournalStore::new(database);
    let owner = test.owner();
    let part = part();
    let counts = || (owner.count(JOURNAL), owner.count(RECORDS));
    store.open().unwrap();

    cutter.arm(JOURNAL, Cut::BeforeCommit);
    let lost = store.enqueue(part, BOT, 1, key(part.alert, 0), &queued());
    assert_eq!(lost.unwrap_err().kind, FaultKind::Transient);
    assert_eq!(counts(), (0, 0));
    store.open().unwrap();
    cutter.arm(JOURNAL, Cut::AfterCommit);
    let done = store.enqueue(part, BOT, 1, key(part.alert, 0), &queued());
    assert_eq!(done, Ok(()));
    assert_eq!(counts(), (1, 2));

    store.open().unwrap();
    assert_eq!(store.recover(2), Ok(vec![(part, AlertState::Due)]));
    assert_eq!(store.claim(part, 2), Ok(Some(1)));
    let settle = |store: &mut JournalStore, cut| {
        cutter.arm(JOURNAL, cut);
        let next = key(part.alert, 1);
        store.settle(part, 1, AlertOutcome::Received, 3, next, &received())
    };
    let lost = settle(&mut store, Cut::BeforeCommit);
    assert_eq!(lost.unwrap_err().kind, FaultKind::Transient);
    assert_eq!(counts(), (1, 2));
    store.open().unwrap();
    assert_eq!(store.recover(4), Ok(vec![(part, AlertState::Out)]));
    let done = settle(&mut store, Cut::AfterCommit);
    assert_eq!(done, Ok(Some(AlertState::Received)));
    assert_eq!(counts(), (2, 1));
}

#[test]
fn a_claim_without_an_answer_is_handed_out_once() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut store = JournalStore::new(database);
    store.open().unwrap();
    for cut in [Cut::BeforeCommit, Cut::AfterCommit] {
        let part = part();
        store
            .enqueue(part, BOT, 1, key(part.alert, 0), &queued())
            .unwrap();
        cutter.arm(CHANGE, cut);
        let mut result = store.claim(part, 2);
        assert!(!cutter.is_armed());
        if cut == Cut::BeforeCommit {
            assert_eq!(result.unwrap_err().kind, FaultKind::Transient);
            result = store.claim(part, 3);
        }
        assert_eq!(result, Ok(Some(1)));
        assert_eq!(store.attempts(part), Ok(Some(1)));
    }
}

/// Nothing of it belongs in the journal, so the journal must not suffer from it.
#[test]
fn a_receipt_that_ends_nothing_survives_a_lost_answer() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut store = JournalStore::new(database);
    store.open().unwrap();
    for (outcome, state) in [
        (AlertOutcome::Unknown, AlertState::Out),
        (AlertOutcome::NotReceived, AlertState::Due),
    ] {
        for cut in [Cut::BeforeCommit, Cut::AfterCommit] {
            let part = part();
            store
                .enqueue(part, BOT, 1, key(part.alert, 0), &queued())
                .unwrap();
            assert_eq!(store.claim(part, 2), Ok(Some(1)));
            cutter.arm(CHANGE, cut);
            let next = key(part.alert, 1);
            let done = store.settle(part, 1, outcome, 3, next, &received());
            assert!(!cutter.is_armed());
            assert_eq!(done, Ok(Some(state)));
            // The bridge repeats a receipt until it is taken.
            let again = store.settle(part, 1, outcome, 4, next, &received());
            assert_eq!(again, Ok(Some(state)));
        }
    }
}

#[test]
fn a_core_that_was_replaced_hands_out_nothing() {
    let test = TestDb::new();
    let mut first = JournalStore::new(test.open());
    first.open().unwrap();
    let part = part();
    first
        .enqueue(part, BOT, 1, key(part.alert, 0), &queued())
        .unwrap();
    test.end_writers();
    let mut second = JournalStore::new(test.open());
    second.open().unwrap();
    assert_eq!(second.recover(2), Ok(vec![(part, AlertState::Due)]));
    // The first still has its connection for attempts, and does not know of the second.
    let stale = first.claim(part, 3).unwrap_err();
    assert_eq!(stale.kind, FaultKind::DependencyDown);
    assert_eq!(second.claim(part, 4), Ok(Some(1)));
    let stale = first.settle(
        part,
        1,
        AlertOutcome::NotReceived,
        5,
        key(part.alert, 1),
        &received(),
    );
    assert_eq!(stale.unwrap_err().kind, FaultKind::DependencyDown);
}

/// The ledger of the demo and the tests of the core has to behave as the real one. Both get the same
/// calls, with restarts in between.
#[test]
fn both_ledgers_answer_alike() {
    const OUTCOMES: [AlertOutcome; 4] = [
        AlertOutcome::Received,
        AlertOutcome::NotReceived,
        AlertOutcome::Refused,
        AlertOutcome::Unknown,
    ];
    let test = TestDb::new();
    let mut real = JournalStore::new(test.open());
    let mut memory = MemoryStore::default();
    real.open().unwrap();
    memory.open().unwrap();
    let parts: Vec<_> = (0..12).map(|_| part()).collect();
    let mut entries = vec![0; parts.len()];
    // The attempts that this run was given and that have no result yet.
    let mut given = BTreeSet::new();
    let mut ends = 0;
    // A fixed sequence, so that a failure can be repeated.
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut random = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    for (index, part) in parts.iter().enumerate() {
        let key = key(part.alert, 0);
        real.enqueue(*part, BOT, 1, key, &queued()).unwrap();
        memory.enqueue(*part, BOT, 1, key, &queued()).unwrap();
        entries[index] = 1;
    }
    for step in 0..600_u64 {
        let index = random(parts.len());
        let (part, at) = (parts[index], step + 2);
        match random(20) {
            0 => {
                let sorted = |mut open: Vec<(AlertPart, AlertState)>| {
                    open.sort_by_key(|(part, _)| *part);
                    open
                };
                real.open().unwrap();
                memory.open().unwrap();
                let wanted = sorted(memory.recover(at).unwrap());
                assert_eq!(sorted(real.recover(at).unwrap()), wanted, "step {step}");
                given.clear();
            }
            1..=9 if !given.contains(&part) => {
                let wanted = memory.claim(part, at).unwrap();
                assert_eq!(real.claim(part, at).unwrap(), wanted, "step {step}");
                if wanted.is_some() {
                    given.insert(part);
                }
            }
            _ => {
                let made = memory.attempts(part).unwrap().unwrap();
                assert_eq!(real.attempts(part), Ok(Some(made)));
                // Mostly the latest one, sometimes an earlier one or none that was made.
                let attempt = (made + 1).saturating_sub([1, 1, 1, 2, 0][random(5)]);
                // Mostly not an end, or there would soon be nothing left.
                let outcome = OUTCOMES[[1, 1, 1, 1, 3, 3, 0, 2][random(8)]];
                let key = key(part.alert, entries[index]);
                let entry = received();
                let wanted = memory.settle(part, attempt, outcome, at, key, &entry);
                let found = real.settle(part, attempt, outcome, at, key, &entry);
                assert_eq!(found, wanted, "step {step}: {attempt} {outcome:?}");
                if let Ok(Some(state)) = wanted {
                    if state != AlertState::Out {
                        given.remove(&part);
                    }
                    if state.ended() {
                        entries[index] += 1;
                        ends += 1;
                    }
                }
            }
        }
    }
    assert!(ends > parts.len() / 2, "the sequence hardly ended anything");
    let read = real.open().unwrap();
    assert_eq!(read, memory.open().unwrap());
}
