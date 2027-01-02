// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! A backup of the database and the data folder comes back. It is older than what went out since, and
//! only the ledger of sends beside them knows that.

use std::cell::RefCell;
use std::fs;
use std::time::{Duration, Instant};

use lina_api::backend::*;
use lina_api::json::Json;
use lina_psyche_bridge::JournalStore;

use crate::alert_histories::{self, BOT, Random, post, receipt, run, write_reply};
use crate::alerts::{CHANGE, JOURNAL, writes};
use crate::common::{Host, Script, eventually};
use crate::journal::{host, key};
use crate::support::{Backup, Cut, TestDb};

const NOT_RECEIVED: AlertOutcome = AlertOutcome::NotReceived { retry_after_ms: 0 };
const MARK: &str = "product_lina_permissions.backend_records WHERE key = 'lina/ledger'";

fn store(test: &TestDb) -> JournalStore {
    JournalStore::new(test.open(), test.ledger())
}

fn start(test: &TestDb) -> Host {
    host(store(test), &Script::default())
}

fn claim(host: &Host) -> Option<(String, i64, String)> {
    alert_histories::claim(host).unwrap()
}

/// A reply that the owner has to be told of, and its one part.
fn reply(test: &TestDb, text: &str) -> AlertPart {
    let mut store = store(test);
    store.open().unwrap();
    let alert = write_reply(&mut store, text, &[]);
    AlertPart { alert, part: 0 }
}

fn queue(test: &TestDb, part: AlertPart) {
    let mut store = store(test);
    store.open().unwrap();
    let step = AlertStep::Queued { last: true };
    let entry = Entry::Alerted { step, at: 1 };
    store
        .enqueue(part, BOT, 1, key(part.alert, 0), &entry)
        .unwrap();
}

fn log(test: &TestDb) -> String {
    fs::read_to_string(test.ledger_folder().join("recovery.log")).unwrap()
}

/// How often the alert goes out again after the backup came back, over two starts.
fn sent_again(test: &TestDb, backup: &Backup) -> usize {
    test.restore(backup);
    (0..2).filter(|_| claim(&start(test)).is_some()).count()
}

/// As if LINA had no such ledger.
pub fn forget_ledger(test: &TestDb) {
    fs::remove_dir_all(test.ledger_folder()).unwrap();
    let _ = fs::remove_file(test.mark());
    test.owner().run(&format!("DELETE FROM {MARK}"));
}

#[test]
fn what_went_out_after_the_backup_never_goes_out_again() {
    let case = |queued: bool, outcome: AlertOutcome| {
        let test = TestDb::new();
        let part = reply(&test, "salary");
        if queued {
            queue(&test, part);
        }
        let backup = test.backup();
        let first = start(&test);
        let (id, attempt, _) = claim(&first).unwrap();
        assert_eq!(receipt(&first, &id, attempt, outcome), 200);
        drop(first);
        let name = format!("queued: {queued}, {outcome:?}");
        assert_eq!(sent_again(&test, &backup), 0, "{name}");

        // The journal and the records have the end now too.
        let mut store = store(&test);
        store.open().unwrap();
        let wanted = match outcome {
            AlertOutcome::Received => AlertState::Received,
            AlertOutcome::Refused => AlertState::Refused,
            _ => AlertState::Out,
        };
        assert_eq!(store.attempts(part), Ok(Some((1, wanted))), "{name}");
        let ended = if wanted.ended() {
            vec![]
        } else {
            vec![(part, wanted)]
        };
        assert_eq!(store.recover(now()), Ok(ended), "{name}");
        drop(store);

        // The same backup without the ledger shows the harm.
        test.restore(&backup);
        forget_ledger(&test);
        assert!(claim(&start(&test)).is_some(), "{name}");
    };
    std::thread::scope(|scope| {
        for queued in [false, true] {
            for outcome in [
                AlertOutcome::Received,
                AlertOutcome::Refused,
                AlertOutcome::Unknown,
            ] {
                scope.spawn(move || case(queued, outcome));
            }
        }
    });
}

fn now() -> u64 {
    let since = std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap();
    u64::try_from(since.as_millis()).unwrap()
}

#[test]
fn what_did_not_arrive_goes_out_after_the_backup_came_back() {
    let test = TestDb::new();
    reply(&test, "salary");
    let backup = test.backup();
    let first = start(&test);
    let (id, attempt, _) = claim(&first).unwrap();
    assert_eq!(receipt(&first, &id, attempt, NOT_RECEIVED), 200);
    drop(first);
    test.restore(&backup);
    let again = start(&test);
    assert_eq!(claim(&again), Some((id.clone(), 2, "salary".into())));
    assert_eq!(receipt(&again, &id, 2, AlertOutcome::Received), 200);
    assert_eq!(claim(&again), None);
}

#[test]
fn a_long_alert_goes_on_with_the_part_that_has_not_arrived() {
    for queued in [false, true] {
        let test = TestDb::new();
        let text = format!("{}{}", "a".repeat(4096), "b".repeat(10));
        let part = reply(&test, &text);
        let backup = (!queued).then(|| test.backup());
        let first = start(&test);
        let (id, attempt, _) = claim(&first).unwrap();
        drop(first);
        // Taken while the first part was on its way.
        let backup = backup.unwrap_or_else(|| test.backup());
        let first = start(&test);
        assert_eq!(receipt(&first, &id, attempt, AlertOutcome::Received), 200);
        drop(first);

        test.restore(&backup);
        let again = start(&test);
        let second = format!("{}:1", part.alert);
        assert_eq!(claim(&again), Some((second.clone(), 1, "b".repeat(10))));
        assert_eq!(receipt(&again, &second, 1, AlertOutcome::Received), 200);
        assert_eq!(claim(&again), None);
        drop(again);
        assert_eq!(claim(&start(&test)), None);
    }
}

#[test]
fn the_time_that_telegram_asked_for_holds_after_the_backup_came_back() {
    let test = TestDb::new();
    reply(&test, "salary");
    let backup = test.backup();
    let first = start(&test);
    let (id, _, _) = claim(&first).unwrap();
    let wait = Duration::from_secs(4);
    let body = format!(
        r#"{{"bot":{BOT},"key":"{id}","attempt":1,"outcome":"not_received","error_code":429,"retry_after":{}}}"#,
        wait.as_secs()
    );
    let told = Instant::now();
    assert_eq!(post(&first, "outbox/receipt", &body).0, 200);
    assert_eq!(claim(&first), None);
    drop(first);
    test.restore(&backup);
    let again = start(&test);
    let early = claim(&again);
    assert!(told.elapsed() < wait, "the restart took too long to tell");
    assert_eq!(early, None);
    eventually(|| match claim(&again) {
        Some(send) => {
            assert!(told.elapsed() >= wait);
            assert_eq!(send, (id.clone(), 2, "salary".into()));
            true
        }
        None => false,
    });
}

/// The core ended during the attempt, and the bridge says afterwards what became of it.
#[test]
fn an_end_that_came_after_a_restart_holds_after_the_backup_came_back() {
    const WAIT: u64 = 60_000;
    for outcome in [
        AlertOutcome::Refused,
        AlertOutcome::NotReceived {
            retry_after_ms: WAIT,
        },
    ] {
        let test = TestDb::new();
        let part = reply(&test, "salary");
        queue(&test, part);
        let backup = test.backup();
        let mut first = store(&test);
        first.open().unwrap();
        first.recover(10).unwrap();
        assert_eq!(first.claim(part, 10), Ok(Some(1)));
        first.open().unwrap();
        assert_eq!(first.recover(20), Ok(vec![(part, AlertState::Out)]));
        let step = AlertStep::Refused;
        let entry = Entry::Alerted { step, at: 30 };
        let told = first.settle(part, 1, outcome, 30, key(part.alert, 1), &entry);
        let wanted = match outcome {
            AlertOutcome::Refused => AlertState::Refused,
            _ => AlertState::Due,
        };
        assert_eq!(told, Ok(Some(wanted)));
        drop(first);

        test.restore(&backup);
        let mut again = store(&test);
        again.open().unwrap();
        assert_eq!(again.recover(40), Ok(vec![(part, wanted)]));
        assert_eq!(again.claim(part, 30 + WAIT - 1), Ok(None));
        let due = (wanted == AlertState::Due).then_some(2);
        assert_eq!(again.claim(part, 30 + WAIT), Ok(due));
    }
}

#[test]
fn a_clock_that_was_set_back_holds_no_alert_up() {
    let test = TestDb::new();
    let part = reply(&test, "salary");
    queue(&test, part);
    let mut store = store(&test);
    store.open().unwrap();
    store.recover(10).unwrap();
    assert_eq!(store.claim(part, 1_000_000), Ok(Some(1)));
    let wait = AlertOutcome::NotReceived {
        retry_after_ms: 500,
    };
    let step = AlertStep::Refused;
    let entry = Entry::Alerted { step, at: 1 };
    let told = store.settle(part, 1, wait, 1_000_000, key(part.alert, 1), &entry);
    assert_eq!(told, Ok(Some(AlertState::Due)));
    assert_eq!(store.claim(part, 1_000_499), Ok(None));
    assert_eq!(store.claim(part, 20), Ok(Some(2)));
}

#[test]
fn an_attempt_whose_claim_lost_its_answer_is_in_the_ledger_before_it_is_handed_out() {
    let test = TestDb::new();
    let part = reply(&test, "salary");
    queue(&test, part);
    let backup = test.backup();
    let (database, cutter) = test.open_through_cutter();
    let mut first = JournalStore::new(database.clone(), test.ledger());
    first.open().unwrap();
    cutter.arm(CHANGE, Cut::AfterCommit);
    assert_eq!(first.claim(part, 2), Ok(Some(1)));
    assert!(!cutter.is_armed());
    let log = log(&test);
    let last = log.lines().last().unwrap();
    assert!(last.ends_with("\t1\tdispatching"), "{last}");
    drop((first, database));
    assert_eq!(sent_again(&test, &backup), 0);
}

/// The notices that the app shows.
fn warnings(host: &Host) -> Vec<String> {
    let notices = host.get("/api/lina/notices").body;
    let Some(Json::List(notices)) = notices.get("notices") else {
        panic!("{notices}")
    };
    let sentence = |notice: &Json| notice.text_at(&["sentence"]).unwrap().to_owned();
    notices.iter().map(sentence).collect()
}

/// Nothing is sent, no ledger is begun, the owner is told, and the conversation goes on.
fn stays_stopped(test: &TestDb, name: &str) {
    let files = || {
        let folder = fs::read_dir(test.ledger_folder());
        folder.map_or(0, Iterator::count)
    };
    let before = (files(), fs::read_to_string(test.mark()).ok());
    for _ in 0..2 {
        let store = store(test);
        let ledger = test.ledger();
        let host = host(store, &Script::default());
        assert_eq!(claim(&host), None, "{name}");
        writes(
            &host,
            u32::try_from(now() % 1_000_000_000).unwrap(),
            "hello",
        );
        assert_eq!(claim(&host), None, "{name}");
        let warnings = warnings(&host);
        assert!(
            warnings[0].contains("nothing to Telegram"),
            "{name}: {warnings:?}"
        );
        assert_eq!(warnings.len(), 1, "{name}");
        drop((host, ledger));
        assert_eq!(files(), before.0, "{name}");
    }
    assert_eq!(fs::read_to_string(test.mark()).ok(), before.1, "{name}");
}

#[test]
fn a_ledger_that_is_gone_or_another_one_stops_only_the_sends() {
    let marks = |test: &TestDb| {
        let rows = test.owner().rows(&format!("SELECT body FROM {MARK}"));
        let saved: Option<String> = rows.first().map(|row| row.get(0));
        (saved, fs::read_to_string(test.mark()).ok())
    };
    let test = TestDb::new();
    reply(&test, "salary");

    // No mark and no ledger: the first start.
    let first = log(&test);
    let id = first.lines().next().unwrap().split('\t').nth(1).unwrap();
    let both = (Some(id.to_owned()), Some(id.to_owned()));
    assert_eq!(marks(&test), both);

    // A ledger without one of the marks, or without both, as a backup from before the ledger has it.
    fs::remove_file(test.mark()).unwrap();
    drop(start(&test));
    assert_eq!(marks(&test), both);
    test.owner().run(&format!("DELETE FROM {MARK}"));
    drop(start(&test));
    assert_eq!(marks(&test), both);
    fs::remove_file(test.mark()).unwrap();
    test.owner().run(&format!("DELETE FROM {MARK}"));
    let host = start(&test);
    assert!(claim(&host).is_some() && warnings(&host).is_empty());
    drop(host);
    assert_eq!(marks(&test), both);
    assert!(log(&test).starts_with(&first));
    reply(&test, "due");

    // A mark and no ledger.
    let (folder, away) = (
        test.ledger_folder(),
        test.ledger_folder().with_extension("away"),
    );
    fs::rename(&folder, &away).unwrap();
    stays_stopped(&test, "gone");
    fs::create_dir(&folder).unwrap();
    stays_stopped(&test, "empty");
    let mark = fs::read_to_string(test.mark()).unwrap();
    fs::remove_file(test.mark()).unwrap();
    stays_stopped(&test, "gone, and only the database knows it");
    fs::write(test.mark(), &mark).unwrap();

    // A damaged one.
    for name in ["recovery.log", "recovery.head", "checkpoint"] {
        fs::copy(away.join(name), folder.join(name)).unwrap();
    }
    let whole = fs::read_to_string(folder.join("recovery.log")).unwrap();
    fs::write(
        folder.join("recovery.log"),
        whole.replace("dispatching", "uncertain"),
    )
    .unwrap();
    stays_stopped(&test, "damaged");
    fs::remove_dir_all(&folder).unwrap();

    // The one of another installation.
    let other = TestDb::new();
    reply(&other, "other");
    fs::create_dir(&folder).unwrap();
    for name in ["recovery.log", "recovery.head", "checkpoint"] {
        fs::copy(other.ledger_folder().join(name), folder.join(name)).unwrap();
    }
    stays_stopped(&test, "another one");
    fs::remove_dir_all(&folder).unwrap();

    // Once it is back, what waited goes out, and the warning is gone.
    fs::rename(&away, &folder).unwrap();
    let host = start(&test);
    assert_eq!(claim(&host).unwrap().2, "due");
    assert!(warnings(&host).is_empty());
}

#[test]
fn the_owner_can_begin_a_new_ledger_when_the_old_one_is_lost() {
    let test = TestDb::new();
    reply(&test, "salary");
    fs::remove_dir_all(test.ledger_folder()).unwrap();
    stays_stopped(&test, "lost");
    let store = JournalStore::new(test.open(), test.ledger().replace());
    let host = host(store, &Script::default());
    assert!(claim(&host).is_some() && warnings(&host).is_empty());
    drop(host);
    assert!(
        warnings(&start(&test)).is_empty(),
        "the next start needs no word"
    );
}

#[test]
fn a_ledger_that_goes_away_while_the_core_runs_stops_only_the_sends() {
    let test = TestDb::new();
    let part = reply(&test, "salary");
    let host = start(&test);
    let (id, attempt, _) = claim(&host).unwrap();
    let (folder, away) = (
        test.ledger_folder(),
        test.ledger_folder().with_extension("away"),
    );
    fs::rename(&folder, &away).unwrap();
    // The bridge need not repeat what the records can take.
    assert_eq!(receipt(&host, &id, attempt, NOT_RECEIVED), 200);
    for _ in 0..3 {
        assert_eq!(alert_histories::claim(&host), Err(503));
        assert_eq!(host.get("/health/ready").status, 200);
    }
    writes(&host, 7, "hello");
    assert!(!folder.exists());
    fs::rename(&away, &folder).unwrap();
    assert_eq!(claim(&host), Some((id.clone(), 2, "salary".into())));
    assert_eq!(receipt(&host, &id, 2, AlertOutcome::Received), 200);
    assert_ne!(claim(&host).unwrap().0, format!("{}:0", part.alert));
}

/// The histories of [`alert_histories`] with backups that are taken and brought back in between, and
/// with commits whose answer is lost.
#[test]
fn nothing_goes_out_twice_in_any_history_with_restored_backups() {
    let history = |seed| {
        let test = TestDb::new();
        let first = JournalStore::new(test.open(), test.ledger());
        let (open, backups) = (RefCell::new(None), RefCell::new(vec![]));
        let start = |script: &Script| {
            let mut open = open.borrow_mut();
            let (database, _) = open.get_or_insert_with(|| test.open_through_cutter());
            host(JournalStore::new(database.clone(), test.ledger()), script)
        };
        let trouble = |random: &mut Random| {
            let cut = [Cut::BeforeCommit, Cut::AfterCommit][random.below(2)];
            if let Some((_, cutter)) = &*open.borrow() {
                cutter.arm([JOURNAL, CHANGE][random.below(2)], cut);
            }
        };
        let calm = || {
            if let Some((_, cutter)) = &*open.borrow() {
                cutter.disarm();
            }
        };
        let restored = RefCell::new(0);
        let down = |random: &mut Random| {
            let mut backups = backups.borrow_mut();
            *open.borrow_mut() = None;
            if backups.is_empty() || random.below(3) == 0 {
                backups.push(test.backup());
                return false;
            }
            test.restore(&backups[random.below(backups.len())]);
            *restored.borrow_mut() += 1;
            true
        };
        run(seed, 120, first, start, trouble, calm, Some(&down));
        *restored.borrow()
    };
    let restored: usize = std::thread::scope(|scope| {
        let histories: Vec<_> = (200..208)
            .map(|seed| scope.spawn(move || history(seed)))
            .collect();
        histories
            .into_iter()
            .map(|history| history.join().unwrap())
            .sum()
    });
    assert!(restored >= 8, "only {restored} backups came back");
}
