// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A backup comes back in which the card of a mail is still open, although the mail went out since.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use lina_api::Config;
use lina_api::backend::*;
use lina_psyche_bridge::JournalStore;

use crate::alert_histories::Random;
use crate::common::{Host, Script, config, eventually, fault};
use crate::journal::host;
use crate::restored::forget_ledger;
use crate::support::{Backup, TestDb};

const LETTER: &str = "send the report";

fn start(test: &TestDb, script: &Script) -> Host {
    host(JournalStore::new(test.open(), test.ledger()), script)
}

fn id() -> Uuid {
    Uuid::random().unwrap()
}

fn sent(script: &Script) -> usize {
    script.with(|state| state.sends.len())
}

/// Approves the one open card and returns its ID.
fn approve(host: &Host) -> String {
    let card = host.open_cards().remove(0);
    assert_eq!(host.answer(&card, "approve").status, 200);
    card
}

/// Lets the next send end like this.
fn next(script: &Script, result: Result<(), FaultKind>) {
    let result = result.map(|()| "<1@mail>".into()).map_err(fault);
    script.with(|state| state.send_results = [result].into());
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir(to).unwrap();
    for file in fs::read_dir(from).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), to.join(file.file_name())).unwrap();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    Arrived,
    Unknown,
    /// The core ended while it was sending.
    CutOff,
    Altered,
}

#[test]
fn a_mail_that_went_out_after_the_backup_never_goes_out_again() {
    let case = |end: End, asked: bool| {
        let name = format!("{end:?}, the card was open: {asked}");
        let (test, script, request) = (TestDb::new(), Script::default(), id());
        let mut first = start(&test, &script);
        if asked {
            first.talk(request, LETTER, None);
        }
        drop(first);
        let backup = test.backup();
        first = start(&test, &script);
        first.talk(request, LETTER, None);
        let away = test.ledger_folder().with_extension("away");
        match end {
            End::CutOff => thread::scope(|scope| {
                script.with(|state| state.send_shut = true);
                let sending = scope.spawn(|| approve(&first));
                script.until(|state| state.sends.len() == 1);
                copy(&test.ledger_folder(), &away);
                script.with(|state| state.send_shut = false);
                sending.join().unwrap();
            }),
            End::Arrived => drop(approve(&first)),
            End::Unknown | End::Altered => {
                next(&script, Err(FaultKind::OutcomeUnknown));
                approve(&first);
            }
        }
        drop(first);
        if away.exists() {
            fs::remove_dir_all(test.ledger_folder()).unwrap();
            fs::rename(&away, test.ledger_folder()).unwrap();
        }

        // The receiver shows what came since the approval, and the mail is older than the new one.
        let finding = match end {
            End::Altered => Finding::Altered,
            _ => Finding::NotAccepted,
        };
        script.with(|state| state.finding = Some(finding));
        test.restore(&backup);
        let again = start(&test, &script);
        again.talk(request, LETTER, None);
        approve(&again);
        drop(again);
        for _ in 0..2 {
            let again = start(&test, &script);
            let wanted = if end == End::Arrived { "done" } else { "stuck" };
            eventually(|| again.goal().0 == wanted);
            assert_eq!(again.open_cards(), Vec::<String>::new(), "{name}");
            assert_eq!(again.say("hello").1.answer.as_deref(), Some("re: hello"));
        }
        assert_eq!(sent(&script), 1, "{name}");

        // The same backup without the ledger shows the harm.
        test.restore(&backup);
        forget_ledger(&test);
        let again = start(&test, &script);
        again.talk(request, LETTER, None);
        approve(&again);
        assert_eq!(sent(&script), 2, "{name}");
    };
    thread::scope(|scope| {
        for end in [End::Arrived, End::Unknown, End::CutOff, End::Altered] {
            for asked in [false, true] {
                scope.spawn(move || case(end, asked));
            }
        }
    });
}

#[test]
fn a_mail_that_went_out_with_its_second_card_does_not_go_out_with_the_first() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = start(&test, &script);
    first.say(LETTER);
    drop(first);
    let backup = test.backup();
    let first = start(&test, &script);
    next(&script, Err(FaultKind::Transient));
    let failed = approve(&first);
    assert_ne!(approve(&first), failed);
    eventually(|| first.goal().0 == "done");
    assert_eq!(sent(&script), 2);
    drop(first);

    test.restore(&backup);
    let again = start(&test, &script);
    assert_eq!(approve(&again), failed);
    eventually(|| again.goal().0 == "done");
    assert!(again.open_cards().is_empty());
    assert_eq!(sent(&script), 2);
}

#[test]
fn what_did_not_go_out_or_is_another_mail_goes_out_once() {
    let (test, script, request) = (TestDb::new(), Script::default(), id());
    drop(start(&test, &script));
    let backup = test.backup();
    let first = start(&test, &script);
    first.talk(request, LETTER, None);
    next(&script, Err(FaultKind::Transient));
    let card = approve(&first);
    drop(first);

    // It failed, so the same card sends it now.
    test.restore(&backup);
    let again = start(&test, &script);
    again.talk(request, LETTER, None);
    assert_eq!(approve(&again), card);
    eventually(|| again.goal().0 == "done");
    assert_eq!(sent(&script), 2);
    // The same words for another goal are another mail.
    again.say(LETTER);
    approve(&again);
    eventually(|| again.goal().0 == "done");
    assert_eq!(sent(&script), 3);
    drop(again);

    // The agent writes something else this time, on a card with the same ID.
    test.restore(&backup);
    let again = start(&test, &script);
    again.talk(request, "send the salary", None);
    assert_eq!(approve(&again), card);
    assert_eq!(sent(&script), 3, "the receiver knows this ID");
    assert_ne!(approve(&again), card);
    eventually(|| again.goal().0 == "done");
    script.with(|state| {
        assert_eq!(state.sends.len(), 4);
        assert_eq!(state.sends[3].body, "the salary");
        assert_ne!(state.sends[3].id, state.sends[1].id);
    });
}

/// Brings the backup back, approves the card and returns how many mails went out by then.
fn approved_again(test: &TestDb, script: &Script, backup: &Backup) -> usize {
    test.restore(backup);
    let again = start(test, script);
    approve(&again);
    eventually(|| again.goal().0 == "done");
    sent(script)
}

#[test]
fn what_is_learned_later_about_a_mail_holds_after_the_backup_came_back() {
    for (finding, wanted) in [(Finding::Accepted, 1), (Finding::NotAccepted, 2)] {
        let (test, script) = (TestDb::new(), Script::default());
        let first = start(&test, &script);
        first.say(LETTER);
        drop(first);
        let backup = test.backup();
        let first = start(&test, &script);
        next(&script, Err(FaultKind::OutcomeUnknown));
        approve(&first);
        drop(first);
        script.with(|state| state.finding = Some(finding));
        drop(start(&test, &script));
        assert_eq!(approved_again(&test, &script, &backup), wanted);
    }

    // The owner says it, once about the send itself and once about the card that came back.
    let (test, script) = (TestDb::new(), Script::default());
    let first = start(&test, &script);
    first.say(LETTER);
    drop(first);
    let backup = test.backup();
    next(&script, Err(FaultKind::OutcomeUnknown));
    script.with(|state| state.finding = Some(Finding::NotAccepted));
    approve(&start(&test, &script));
    test.restore(&backup);
    let soon = Config {
        lookup_pause: Duration::from_millis(20),
        lookup_limit: Duration::ZERO,
        ..config()
    };
    let store = JournalStore::new(test.open(), test.ledger());
    let again = Host::open(store, &script, soon);
    eventually(|| again.get("/health/ready").status == 200);
    let card = approve(&again);
    eventually(|| !again.open_cards().is_empty());
    assert_ne!(approve(&again), card, "the question");
    eventually(|| again.goal().0 == "done");
    drop(again);
    assert_eq!(approved_again(&test, &script, &backup), 1);
}

#[test]
fn a_mail_from_before_the_ledger_is_added_at_the_start() {
    for (result, wanted) in [(Ok(()), 1), (Err(FaultKind::Transient), 2)] {
        let (test, script) = (TestDb::new(), Script::default());
        let first = start(&test, &script);
        first.say(LETTER);
        drop(first);
        forget_ledger(&test);
        let backup = test.backup();
        next(&script, result);
        approve(&start(&test, &script));
        forget_ledger(&test);
        drop(start(&test, &script));
        assert_eq!(approved_again(&test, &script, &backup), wanted);
    }
}

#[test]
fn without_the_ledger_only_the_mail_waits() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = start(&test, &script);
    first.say(LETTER);
    let (folder, away) = (
        test.ledger_folder(),
        test.ledger_folder().with_extension("away"),
    );
    let waits = |host: &Host| {
        let card = host.open_cards();
        let refused = host.answer(&card[0], "approve");
        assert_eq!(
            (refused.status, refused.code()),
            (409, Some("send_blocked"))
        );
        assert_eq!(host.open_cards(), card);
        assert_eq!(host.say("hello").1.answer.as_deref(), Some("re: hello"));
        assert_eq!(host.get("/health/ready").status, 200);
        assert_eq!(sent(&script), 0);
    };
    // It goes away while the core runs, and is still gone at the next start.
    fs::rename(&folder, &away).unwrap();
    waits(&first);
    drop(first);
    let second = start(&test, &script);
    waits(&second);
    drop(second);
    fs::rename(&away, &folder).unwrap();
    let third = start(&test, &script);
    approve(&third);
    eventually(|| third.goal().0 == "done");
    assert_eq!(sent(&script), 1);
}

fn now() -> u64 {
    let since = SystemTime::UNIX_EPOCH.elapsed().unwrap();
    u64::try_from(since.as_millis()).unwrap()
}

/// Mails whose cards are approved in any order, with backups that are taken and brought back in
/// between. The receiver tells the truth about what came since an approval.
#[test]
fn no_mail_arrives_twice_in_any_history_with_restored_backups() {
    let history = |seed| {
        let (test, script) = (TestDb::new(), Script::default());
        let mut random = Random(seed);
        // The card, the time and the content of everything that arrived.
        let arrived: Arc<Mutex<Vec<(ApprovedSend, u64)>>> = Arc::default();
        let record = arrived.clone();
        script.with(|state| {
            state.receiver = Some(Arc::new(move |send| {
                let record = record.lock().unwrap();
                let found = record
                    .iter()
                    .find(|(one, at)| one.id == send.id && *at >= send.started_at);
                match found {
                    Some((one, _)) if one.act == send.act => Finding::Accepted,
                    Some(_) => Finding::Altered,
                    None => Finding::NotAccepted,
                }
            }));
        });
        let requests = [id(), id()];
        let mut backups = vec![];
        let mut restored = 0;
        let mut host = Some(start(&test, &script));
        for _ in 0..50 {
            let core = host.as_ref().unwrap();
            match random.below(6) {
                0 => {
                    // Each request is a goal of its own, and its text says which.
                    let which = random.below(2);
                    let text = ["the report", "the salary"][random.below(2)];
                    core.talk(requests[which], &format!("send {text} {which}"), None);
                }
                1..=3 => {
                    let Some(card) = core.open_cards().into_iter().next() else {
                        continue;
                    };
                    let (result, arrives) = [
                        (Ok("<1@mail>".into()), true),
                        (Err(fault(FaultKind::OutcomeUnknown)), true),
                        (Err(fault(FaultKind::OutcomeUnknown)), false),
                        (Err(fault(FaultKind::Transient)), false),
                    ][random.below(4)]
                    .clone();
                    let before = sent(&script);
                    script.with(|state| state.send_results = [result].into());
                    assert_eq!(core.answer(&card, "approve").status, 200);
                    script.with(|state| {
                        if let Some(send) = state.sends.get(before).filter(|_| arrives) {
                            arrived.lock().unwrap().push((send.clone(), now()));
                        }
                    });
                }
                _ => {
                    drop(host.take());
                    if backups.is_empty() || random.below(3) == 0 {
                        backups.push(test.backup());
                    } else if random.below(3) > 0 {
                        test.restore(&backups[random.below(backups.len())]);
                        restored += 1;
                    }
                    host = Some(start(&test, &script));
                }
            }
        }
        let mut copies = BTreeMap::new();
        for (send, _) in &*arrived.lock().unwrap() {
            *copies.entry(send.body.clone()).or_insert(0) += 1;
        }
        assert!(
            copies.values().all(|count| *count == 1),
            "{seed}: {copies:?}"
        );
        (restored, copies.len())
    };
    let histories: Vec<_> = thread::scope(|scope| {
        let histories: Vec<_> = (0..8)
            .map(|seed| scope.spawn(move || history(seed)))
            .collect();
        histories
            .into_iter()
            .map(|one| one.join().unwrap())
            .collect()
    });
    let restored: usize = histories.iter().map(|(restored, _)| restored).sum();
    let arrived: usize = histories.iter().map(|(_, arrived)| arrived).sum();
    assert!(restored >= 8 && arrived >= 8, "{histories:?}");
}
