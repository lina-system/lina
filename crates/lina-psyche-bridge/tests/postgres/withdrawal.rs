// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What a withdrawal takes out of the database and what stays.

use std::thread;

use lina_api::backend::*;
use lina_psyche_bridge::{Database, JournalStore};

use crate::common::{RECEIPTS, Script, eventually, fault, withdraw_after_receipt};
use crate::journal::{asked, host, key};
use crate::support::{Cut, Sql, TestDb};

/// Every row of LINA's tables and of the hub for its workers that has the text, whatever its column.
pub fn rows_with(owner: &Sql, text: &str) -> Vec<String> {
    let tables = owner.rows(
        "SELECT schemaname || '.' || tablename FROM pg_tables
         WHERE schemaname LIKE 'product\\_lina\\_%' OR schemaname = 'psyche_fleet'",
    );
    assert!(tables.len() > 10);
    let mut found = vec![];
    for table in tables {
        let table: String = table.get(0);
        let rows = owner.rows(&format!(
            "SELECT t::text FROM {table} t WHERE t::text LIKE '%{text}%'"
        ));
        found.extend(
            rows.iter()
                .map(|row| format!("{table}: {}", row.get::<_, String>(0))),
        );
    }
    found
}

#[test]
fn a_withdrawn_mail_leaves_the_ledger_and_is_not_sent_again() {
    let (test, script) = (TestDb::new(), Script::default());
    let owner = test.owner();
    let database = test.open();
    let store = || JournalStore::new(database.clone(), test.ledger());
    let first = host(store(), &script);
    script.with(|state| {
        state.files = vec![MailFile {
            name: "salary.txt".into(),
            mime: "text/plain".into(),
            bytes: (*b"salary").into(),
        }];
        state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into();
    });
    let (request, _) = first.say("mail about the salary\nthe salary is 3");
    let card = first.open_cards().remove(0);
    first.answer(&card, "approve");
    eventually(|| script.with(|state| state.sends.len()) == 1);
    first.say("hello");
    drop(first);
    // The request and the mail. PostgreSQL shows the bytes of the file in another form.
    assert_eq!(rows_with(&owner, "salary").len(), 2);
    assert_eq!(owner.count("product_lina_permissions.mail_files"), 1);
    let events = || -> Vec<String> {
        let rows =
            owner.rows("SELECT event FROM product_lina_permissions.dispatches ORDER BY log_seq");
        rows.iter().map(|row| row.get(0)).collect()
    };
    assert_eq!(events()[..2], ["approved", "unknown"]);
    let entries = owner.count("product_lina_talk.journal");

    database.withdraw_request(request).unwrap();
    assert_eq!(rows_with(&owner, "salary"), Vec::<String>::new());
    assert_eq!(owner.count("product_lina_permissions.mail_files"), 0);
    assert_eq!(events()[..2], ["approved", "unknown"]);
    assert_eq!(owner.count("product_lina_talk.journal"), entries);

    script.with(|state| {
        state.finding = Some(Finding::NotAccepted);
        state.finds = 0;
    });
    for _ in 0..2 {
        let host = host(store(), &script);
        assert_eq!(host.state(WITHDRAWN), "complete");
        assert!(host.answers().contains(&"re: hello".into()));
        // The outcome is still unknown, and only the owner can tell.
        assert_eq!(host.open_cards().len(), 1);
        let about = |text: &String| text.contains("a message that you approved went out");
        assert_eq!(host.answers().iter().filter(|text| about(text)).count(), 1);
    }
    assert_eq!(events(), ["approved", "unknown", "asked"]);
    script.with(|state| assert_eq!((state.sends.len(), state.finds), (1, 0)));
}

fn dispatch() -> Entry {
    Entry::Decided {
        send: Some(Dispatch {
            act: [1; 32],
            receiver: [2; 32],
            attempt: 1,
        }),
        at: 1,
    }
}

#[test]
fn a_running_store_notices_a_withdrawal() {
    let test = TestDb::new();
    let database = test.open();
    let mut store = JournalStore::new(database.clone(), test.ledger());
    store.open().unwrap();
    let (request, card) = (Uuid::random().unwrap(), Uuid::random().unwrap());
    store
        .append(key(request, 0), request, &asked("salary"))
        .unwrap();
    database.withdraw_request(request).unwrap();

    let refused = store.append(key(card, 0), request, &dispatch());
    assert_eq!(refused.unwrap_err().kind, FaultKind::Refused);
    let late = Entry::Delta("salary".into());
    assert_eq!(
        store.append(key(request, 1), request, &late),
        Ok(Appended::New)
    );
    let rejected = Entry::Decided { send: None, at: 1 };
    assert_eq!(
        store.append(key(card, 0), request, &rejected),
        Ok(Appended::New)
    );
    assert_eq!(rows_with(&test.owner(), "salary"), Vec::<String>::new());
    let read = |store: &mut JournalStore| -> Vec<_> {
        let entries = store.open().unwrap().into_iter();
        entries
            .map(|logged| (logged.entry, logged.withdrawn))
            .collect()
    };
    let wanted = [
        (asked("salary").redacted(), true),
        (late.redacted(), true),
        (rejected, false),
    ];
    assert_eq!(read(&mut store), wanted);
    drop(store);
    // The same after a restart, when the store has not asked for the source yet.
    let mut store = JournalStore::new(test.open(), test.ledger());
    assert_eq!(read(&mut store), wanted);
    let refused = store.append(key(card, 1), request, &dispatch());
    assert_eq!(refused.unwrap_err().kind, FaultKind::Refused);
}

#[test]
fn a_source_without_its_entry_does_no_harm() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let mut store = JournalStore::new(database.clone(), test.ledger());
    store.open().unwrap();
    let sources = || {
        let owner = test.owner();
        owner.count("psyche_seat.sources WHERE id LIKE 'lina:request/%'")
    };
    // The source is known, but the entry was not written.
    let request = Uuid::random().unwrap();
    cutter.arm("product_lina_talk.contents", Cut::BeforeCommit);
    store
        .append(key(request, 0), request, &asked("salary"))
        .unwrap_err();
    assert_eq!(sources(), 1);
    assert_eq!(store.open().unwrap(), []);
    assert_eq!(
        store.append(key(request, 0), request, &asked("salary")),
        Ok(Appended::New)
    );
    assert_eq!(sources(), 1);

    // Withdrawn before anything was written.
    let gone = Uuid::random().unwrap();
    database.withdraw_request(gone).unwrap();
    assert_eq!(
        store.append(key(gone, 0), gone, &asked("wages")),
        Ok(Appended::New)
    );
    assert_eq!(rows_with(&test.owner(), "wages"), Vec::<String>::new());
    let entries = store.open().unwrap();
    assert_eq!((entries[0].withdrawn, entries[1].withdrawn), (false, true));
}

#[test]
fn a_withdrawal_during_the_writing_leaves_no_text_and_loses_no_entry() {
    let test = TestDb::new();
    let database = test.open();
    let mut store = JournalStore::new(database.clone(), test.ledger());
    store.open().unwrap();
    let requests: Vec<_> = (0..20).map(|_| Uuid::random().unwrap()).collect();
    let withdraw = |database: &Database, requests: &[Uuid]| {
        for request in requests {
            database.withdraw_request(*request).unwrap();
        }
    };
    let mut approved = 0;
    thread::scope(|scope| {
        scope.spawn(|| withdraw(&database, &requests));
        for request in &requests {
            for place in 0..5 {
                let entry = Entry::Delta(format!("salary {place}"));
                store
                    .append(key(*request, place), *request, &entry)
                    .unwrap();
            }
            let card = Uuid::random().unwrap();
            match store.append(key(card, 0), *request, &dispatch()) {
                Ok(_) => approved += 1,
                Err(fault) => assert_eq!(fault.kind, FaultKind::Refused),
            }
        }
    });
    let owner = test.owner();
    assert_eq!(rows_with(&owner, "salary"), Vec::<String>::new());
    assert_eq!(owner.count("product_lina_talk.contents"), 0);
    let sent = owner.count("product_lina_permissions.dispatches");
    assert_eq!(sent, approved);
    let entries = store.open().unwrap();
    let texts = entries.iter().filter(|logged| logged.withdrawn).count();
    assert_eq!(texts, 100);
    assert_eq!(entries.len() as i64, 100 + approved);
}

#[test]
fn a_reply_leaves_no_name_of_an_agent_or_a_tool_behind() {
    let test = TestDb::new();
    let database = test.open();
    let mut store = JournalStore::new(database.clone(), test.ledger());
    store.open().unwrap();
    let request = Uuid::random().unwrap();
    let mut step = Step::new(1);
    step.kind = StepKind::Delegated("salary@office".into());
    let reply = Reply::Goal {
        text: "salary".into(),
        revises: None,
        steps: vec![step, Step::new(2)],
        sends: vec![],
        jobs: vec![JobDraft {
            step: 2,
            tool: "salary tool".into(),
            brief: "salary".into(),
        }],
    };
    let outcome = Outcome::Reply(reply);
    let end = Entry::Ended { outcome, at: 1 };
    store
        .append(key(request, LogKey::END), request, &end)
        .unwrap();
    database.withdraw_request(request).unwrap();
    assert_eq!(rows_with(&test.owner(), "salary"), Vec::<String>::new());
    assert_eq!(store.open().unwrap()[0].entry, end.redacted());
}

#[test]
fn a_blank_receipt_still_proves_nothing_once_its_request_is_withdrawn() {
    for case in RECEIPTS {
        let (test, script) = (TestDb::new(), Script::default());
        let database = test.open();
        let start = || host(JournalStore::new(database.clone(), test.ledger()), &script);
        withdraw_after_receipt(case, &script, start, |request| {
            database.withdraw_request(request).unwrap()
        });
        assert_eq!(rows_with(&test.owner(), "1@mail"), Vec::<String>::new());
    }
}

#[test]
fn a_receipt_reads_back_as_it_was_or_as_the_withdrawal_left_it() {
    let test = TestDb::new();
    let database = test.open();
    let mut store = JournalStore::new(database.clone(), test.ledger());
    store.open().unwrap();
    let (early, late) = (Uuid::random().unwrap(), Uuid::random().unwrap());
    // The last one is a receipt like any other, although it looks withdrawn.
    let receipts = ["", " \n", "<1@mail>", WITHDRAWN];
    let sent = |receipt: &str| Entry::Sent {
        result: SendResult::Accepted(receipt.into()),
        at: 1,
    };
    let append = |store: &mut JournalStore, request| {
        for receipt in receipts {
            let card = Uuid::random().unwrap();
            let appended = store.append(key(card, 0), request, &sent(receipt));
            assert_eq!(appended, Ok(Appended::New));
        }
    };
    let read = |store: &mut JournalStore| -> Vec<_> {
        let entries = store.open().unwrap().into_iter();
        entries
            .map(|logged| (logged.entry, logged.withdrawn))
            .collect()
    };
    append(&mut store, early);
    assert_eq!(read(&mut store), receipts.map(|text| (sent(text), false)));

    database.withdraw_request(early).unwrap();
    database.withdraw_request(late).unwrap();
    append(&mut store, late);
    let left = [
        (sent(""), false),
        (sent(" \n"), false),
        (sent(WITHDRAWN), true),
        (sent(WITHDRAWN), false),
    ];
    assert_eq!(read(&mut store), [left.clone(), left].concat());
}
