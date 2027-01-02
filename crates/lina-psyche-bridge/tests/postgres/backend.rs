// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The records of Psyche's shared backend, compared with Psyche's own store and used by its parts.

use std::sync::Arc;
use std::thread;

use lina_api::backend::{StoreBackend, Uuid};
use lina_psyche_bridge::{BackendStore, Database, JoinedStore, JournalStore};
use psyche_system::backend::Error;
use psyche_system::backend::channel::{Outbound, Place};
use psyche_system::backend::clock::{Clock, Misfire, Plan, When};
use psyche_system::backend::delivery::{Deliveries, Receipt, Sent, State};
use psyche_system::backend::store::{Change, FileStore, Row, RowError, Store};
use psyche_system::ledger_pg::PostgresSeat;
use psyche_system::types::{At, SourceRef};
use tokio::runtime::Runtime;
use tokio_postgres::{Client, NoTls};

use crate::common::eventually;
use crate::journal::{asked, key};
use crate::support::{Cut, Sql, TestDb};

pub const TABLE: &str = "product_lina_permissions.backend_records";

pub fn change(key: &str, expect: u64, body: Option<&str>) -> Change {
    Change {
        key: key.into(),
        expect,
        body: body.map(Into::into),
    }
}

fn row(version: u64, body: &str) -> Option<Row> {
    let body = body.into();
    Some(Row { version, body })
}

fn message(text: &str) -> Outbound {
    let place = Place {
        channel: "telegram".into(),
        room: "1".into(),
        topic: None,
    };
    Outbound::text(place, text)
}

fn receipt() -> Receipt {
    Receipt {
        message: "42".into(),
        at_ms: 3,
    }
}

/// A connection as LINA's own ones, for a transaction of the test.
pub async fn app(test: &TestDb) -> Client {
    let (client, connection) = tokio_postgres::connect(&test.app_url(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

/// Every commit and every read has the same result as in Psyche's own store.
async fn compare(store: &dyn Store) {
    let folder = tempfile::tempdir().unwrap();
    let file = FileStore::open(folder.path()).unwrap();
    let commits = [
        vec![],
        vec![change("gone", 0, None)],
        vec![
            change("a/1", 0, Some("one")),
            change("a/2", 0, Some("two")),
            change("a", 0, Some("")),
            change("a0", 0, Some("after the slash")),
            change("A/1", 0, Some("large")),
        ],
        vec![
            change("a%b", 0, Some("percent")),
            change("a_b", 0, Some("line")),
            change("a\\b", 0, Some("stroke")),
            change("axb", 0, Some("neither")),
            change("가/나", 0, Some("한글 'x' \"y\" \n")),
            change("a/\u{ffff}", 0, Some("high")),
            change("a/\u{10000}", 0, Some("higher")),
            change("a/é", 0, Some("accent")),
            change("", 0, Some("no name")),
        ],
        // Create, change and remove at once.
        vec![
            change("a/1", 1, Some("uno")),
            change("a/2", 1, None),
            change("a/3", 0, Some("three")),
        ],
        // Each of these conflicts and must leave the rest alone.
        vec![change("a/1", 2, Some("lost")), change("a/3", 0, Some("x"))],
        vec![change("a/1", 1, Some("lost"))],
        vec![change("a/1", 2, None), change("a/2", 1, None)],
        vec![change("new", 0, Some("x")), change("new", 0, Some("y"))],
        vec![change("a/1", u64::MAX, Some("lost"))],
        // A removed row starts again at 1.
        vec![
            change("a/2", 0, Some("zwei")),
            change("a/1", 2, Some("eins")),
        ],
    ];
    for (step, changes) in commits.into_iter().enumerate() {
        let wanted = file.commit(changes.clone()).await;
        assert_eq!(store.commit(changes).await, wanted, "step {step}");
        for prefix in [
            "", "a", "a/", "a%", "a_", "a\\", "A", "가", "a/1", "%", "z", "a\0",
        ] {
            let wanted = file.scan(prefix).await.unwrap();
            let found = store.scan(prefix).await.unwrap();
            assert_eq!(found, wanted, "step {step}, prefix {prefix:?}");
            let wanted = file.get(prefix).await.unwrap();
            assert_eq!(store.get(prefix).await.unwrap(), wanted, "{prefix:?}");
        }
    }
    assert_eq!(store.get("a/1").await.unwrap(), row(3, "eins"));
    assert_eq!(store.get("a/2").await.unwrap(), row(1, "zwei"));
    // The one difference: PostgreSQL's text has no NUL. It is refused before anything is changed.
    let nul = vec![change("ok", 0, Some("x")), change("n", 0, Some("\0"))];
    assert!(matches!(store.commit(nul).await, Err(RowError::Invalid(_))));
    assert_eq!(store.get("ok").await.unwrap(), None);
}

#[test]
fn both_stores_answer_as_psyches_own() {
    let test = TestDb::new();
    let database = test.open();
    let store = BackendStore::open(database.clone()).unwrap();
    let runtime = Runtime::new().unwrap();
    runtime.block_on(async {
        // First inside a transaction, which leaves nothing behind.
        let mut client = app(&test).await;
        let tx = client.transaction().await.unwrap();
        let joined = JoinedStore::join(&database, &tx, None).await.unwrap();
        assert!(!joined.durable());
        compare(&joined).await;
        tx.rollback().await.unwrap();
        assert!(store.scan("").await.unwrap().is_empty());

        assert!(store.durable());
        compare(&store).await;
    });
}

#[test]
fn writers_at_the_same_time_lose_no_change() {
    const EACH: u64 = 15;
    let test = TestDb::new();
    let database = test.open();
    let count = |store: &dyn Store, runtime: &Runtime| {
        runtime.block_on(async {
            for _ in 0..EACH {
                loop {
                    let old = store.get("count").await.unwrap();
                    let (version, body) = old.map_or((0, 0), |row| {
                        (row.version, row.body.parse::<u64>().unwrap())
                    });
                    let next = change("count", version, Some(&(body + 1).to_string()));
                    match store.commit(vec![next]).await {
                        Ok(()) => break,
                        Err(error) => assert_eq!(error, RowError::Conflict),
                    }
                }
            }
        });
    };
    thread::scope(|scope| {
        for _ in 0..3 {
            let store = BackendStore::open(database.clone()).unwrap();
            scope.spawn(move || count(&store, &Runtime::new().unwrap()));
        }
    });
    let rows = test
        .owner()
        .rows(&format!("SELECT version, body FROM {TABLE}"));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, i64>(0), 3 * EACH.cast_signed());
    assert_eq!(rows[0].get::<_, String>(1), (3 * EACH).to_string());
}

/// Nothing in the table itself stops a second row with the same key.
#[test]
fn two_that_create_the_same_record_take_turns() {
    let test = TestDb::new();
    let database = test.open();
    let store = BackendStore::open(database.clone()).unwrap();
    let owner = test.owner();
    let waiting = || {
        let sql = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
                   AND database = (SELECT oid FROM pg_database WHERE datname = current_database())";
        owner.rows(sql)[0].get::<_, i64>(0) == 1
    };
    let runtime = Runtime::new().unwrap();
    let mut client = runtime.block_on(app(&test));
    for (key, commit, wanted) in [
        ("saved", true, Err(RowError::Conflict)),
        ("undone", false, Ok(())),
    ] {
        let tx = runtime.block_on(client.transaction()).unwrap();
        runtime.block_on(async {
            let joined = JoinedStore::join(&database, &tx, None).await.unwrap();
            let first = vec![change(key, 0, Some("first"))];
            joined.commit(first).await.unwrap();
        });
        thread::scope(|scope| {
            let second = scope.spawn(|| {
                let second = vec![change(key, 0, Some("second"))];
                Runtime::new().unwrap().block_on(store.commit(second))
            });
            eventually(|| waiting() || second.is_finished());
            assert!(!second.is_finished(), "it did not wait for the first");
            if commit {
                runtime.block_on(tx.commit()).unwrap();
            } else {
                runtime.block_on(tx.rollback()).unwrap();
            }
            assert_eq!(second.join().unwrap(), wanted);
        });
        let rows = owner.rows(&format!("SELECT body FROM {TABLE} WHERE key = '{key}'"));
        assert_eq!(rows.len(), 1);
        let body = if commit { "first" } else { "second" };
        assert_eq!(rows[0].get::<_, String>(0), body);
    }
}

/// PostgreSQL's locks do not hold back the transaction that has them.
#[test]
fn commits_in_the_same_transaction_take_turns() {
    let test = TestDb::new();
    let database = test.open();
    // It registers the source of the rows.
    let _store = BackendStore::open(database.clone()).unwrap();
    Runtime::new().unwrap().block_on(async {
        let mut client = app(&test).await;
        let tx = client.transaction().await.unwrap();
        let one = JoinedStore::join(&database, &tx, None).await.unwrap();
        let two = JoinedStore::join(&database, &tx, None).await.unwrap();
        for version in 0..3 {
            let next = |body| vec![change("a", version, Some(body))];
            let (first, second) = tokio::join!(one.commit(next("one")), two.commit(next("two")));
            // Either may be the first.
            let winner = if first.is_ok() { "one" } else { "two" };
            let mut results = [first, second];
            results.sort_by_key(Result::is_err);
            assert_eq!(results, [Ok(()), Err(RowError::Conflict)]);
            let found = one.scan("").await.unwrap();
            assert_eq!(found, [("a".into(), row(version + 1, winner).unwrap())]);
        }
    });
}

#[test]
fn a_joined_delivery_shares_the_fate_of_the_journal() {
    let test = TestDb::new();
    let database = test.open();
    let store = BackendStore::open(database.clone()).unwrap();
    let owner = test.owner();
    let runtime = Runtime::new().unwrap();
    let journal = "INSERT INTO product_lina_talk.journal (seat, source, global_seq, kind)
                   SELECT pg_catalog.current_setting('app.seat_id')::bigint, 'lina:ledger/v1', 0, 'x'";
    let mut client = runtime.block_on(app(&test));
    for commit in [false, true] {
        runtime.block_on(async {
            let tx = client.transaction().await.unwrap();
            let joined = JoinedStore::join(&database, &tx, None).await.unwrap();
            tx.execute(journal, &[]).await.unwrap();
            let deliveries = Deliveries::new(&joined);
            deliveries
                .enqueue("m1", &message("hi"), At(1))
                .await
                .unwrap();
            // Whoever sent now could forget it in a crash.
            assert_eq!(deliveries.claim("m1", At(2)).await, Err(Error::NotDurable));
            // Nobody else sees it yet.
            assert_eq!(Deliveries::new(&store).get("m1").await.unwrap(), None);
            if commit {
                tx.commit().await.unwrap();
            } else {
                tx.rollback().await.unwrap();
            }
        });
        let wanted = i64::from(commit);
        assert_eq!(owner.count("product_lina_talk.journal"), wanted);
        assert_eq!(owner.count(TABLE), 2 * wanted);
    }

    // It is sent between two transactions, and the result goes with the journal again.
    let sent = || Sent::Delivered(receipt());
    let attempt = runtime.block_on(Deliveries::new(&store).claim("m1", At(2)));
    assert_eq!(attempt.unwrap().message, message("hi"));
    for commit in [false, true] {
        runtime.block_on(async {
            let tx = client.transaction().await.unwrap();
            let joined = JoinedStore::join(&database, &tx, None).await.unwrap();
            tx.execute(journal, &[]).await.unwrap();
            let deliveries = Deliveries::new(&joined);
            let done = deliveries.settle("m1", 1, sent(), At(3)).await.unwrap();
            assert_eq!(done.state, State::Delivered(receipt()));
            if commit {
                tx.commit().await.unwrap();
            } else {
                // As a crash does it.
                drop(tx);
            }
            let saved = Deliveries::new(&store).get("m1").await.unwrap().unwrap();
            assert_eq!(saved.state == State::Dispatching, !commit);
        });
        assert_eq!(
            owner.count("product_lina_talk.journal"),
            1 + i64::from(commit)
        );
    }
}

#[test]
fn a_transaction_that_would_miss_other_commits_is_refused() {
    let test = TestDb::new();
    let database = test.open();
    Runtime::new().unwrap().block_on(async {
        let mut client = app(&test).await;
        let tx = client.build_transaction();
        let level = tokio_postgres::IsolationLevel::RepeatableRead;
        let tx = tx.isolation_level(level).start().await.unwrap();
        assert!(JoinedStore::join(&database, &tx, None).await.is_err());
    });
}

fn morning() -> Plan {
    let when = When::Cron {
        expression: "0 6 * * *".into(),
        zone: "Asia/Seoul".into(),
    };
    Plan::new(when, Misfire::CoalesceOne)
}

#[test]
fn deliveries_and_schedules_survive_a_cut_connection_and_a_restart() {
    // 06:00 in Seoul is 21:00 UTC of the day before.
    const SIX: At = At(21 * 3_600_000);
    let test = TestDb::new();
    let runtime = Runtime::new().unwrap();
    let fire = {
        let store = BackendStore::open(test.open()).unwrap();
        let fire = runtime.block_on(async {
            let (deliveries, clock) = (Deliveries::new(&store), Clock::new(&store));
            for id in ["sent", "lost", "waiting"] {
                deliveries.enqueue(id, &message(id), At(1)).await.unwrap();
            }
            let attempt = deliveries.claim("sent", At(2)).await.unwrap();
            let sent = Sent::Delivered(receipt());
            deliveries
                .settle("sent", attempt.number, sent, At(3))
                .await
                .unwrap();
            deliveries.claim("lost", At(2)).await.unwrap();
            clock.put("morning", morning(), At(0)).await.unwrap();
            clock.poll(SIX).await.unwrap().fires.remove(0)
        });
        // PostgreSQL ends every connection of LINA's role. The store finds a new one by itself.
        let ended = test.owner().rows(
            "SELECT pg_terminate_backend(pid, 5000) FROM pg_stat_activity
             WHERE usename = 'lina_app' AND datname = current_database()",
        );
        assert!(!ended.is_empty() && ended.iter().all(|row| row.get(0)));
        runtime.block_on(async {
            let deliveries = Deliveries::new(&store);
            // The first call may be the one that notices.
            if let Err(error) = deliveries.get("sent").await {
                assert!(matches!(error, Error::Unsure(_)), "{error:?}");
            }
            let sent = deliveries.get("sent").await.unwrap().unwrap();
            assert_eq!(sent.state, State::Delivered(receipt()));
            assert_eq!(
                deliveries.claim("lost", At(4)).await,
                Err(Error::InFlight),
                "nobody sends it a second time"
            );
        });
        fire
    };

    let store = BackendStore::open(test.open()).unwrap();
    runtime.block_on(async {
        let (deliveries, clock) = (Deliveries::new(&store), Clock::new(&store));
        let unknown = deliveries.recover(At(5)).await.unwrap();
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].id, "lost");
        assert_eq!(deliveries.claim("sent", At(6)).await, Err(Error::Finished));
        assert_eq!(
            deliveries.claim("lost", At(6)).await,
            Err(Error::CheckFirst)
        );
        assert_eq!(deliveries.claim("waiting", At(6)).await.unwrap().number, 1);
        let notices = deliveries.notices().await.unwrap();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].end, Ok(receipt()));

        clock.put("morning", morning(), SIX).await.unwrap();
        assert!(clock.poll(SIX).await.unwrap().fires.is_empty());
        let unfinished = clock.unfinished().await.unwrap();
        assert_eq!(unfinished.len(), 1);
        assert_eq!(unfinished[0].id, fire.id);
        clock.finish(&fire.id).await.unwrap();
        assert!(clock.unfinished().await.unwrap().is_empty());
    });
}

#[test]
fn a_commit_without_an_answer_is_unsure_and_can_be_read_after_that() {
    let test = TestDb::new();
    let (database, cutter) = test.open_through_cutter();
    let store = BackendStore::open(database).unwrap();
    Runtime::new().unwrap().block_on(async {
        for (key, cut, saved) in [
            ("before", Cut::BeforeCommit, None),
            ("after", Cut::AfterCommit, row(1, "x")),
        ] {
            cutter.arm(TABLE, cut);
            let result = store.commit(vec![change(key, 0, Some("x"))]).await;
            assert!(matches!(result, Err(RowError::Unsure(_))), "{result:?}");
            assert!(!cutter.is_armed());
            assert_eq!(store.get(key).await.unwrap(), saved, "{key}");
        }
    });
}

/// Another installation in the same database.
fn another_seat(test: &TestDb) -> i64 {
    Runtime::new().unwrap().block_on(async {
        let config = test.url().parse().unwrap();
        let seat = PostgresSeat::open(config, "other").await.unwrap();
        let source = SourceRef {
            id: "theirs".into(),
            revision: 0,
        };
        seat.register_source(&source).await.unwrap();
        seat.product_seat_id()
    })
}

#[test]
fn records_of_another_seat_are_out_of_reach() {
    let test = TestDb::new();
    let store = BackendStore::open(test.open()).unwrap();
    let other = another_seat(&test);
    let owner = test.owner();
    let insert = format!(
        "INSERT INTO {TABLE} (seat, source, key, version, body)
         VALUES ($1, 'theirs', 'a', 1, 'theirs')"
    );
    assert_eq!(owner.try_execute(&insert, &[&other]).unwrap(), 1);

    Runtime::new().unwrap().block_on(async {
        assert_eq!(store.get("a").await.unwrap(), None);
        assert!(store.scan("").await.unwrap().is_empty());
        let conflict = Err(RowError::Conflict);
        assert_eq!(store.commit(vec![change("a", 1, None)]).await, conflict);
        // The same key is free here, and every kind of change leaves the other row alone.
        for step in [(0, Some("mine")), (1, Some("still mine")), (2, None)] {
            store
                .commit(vec![change("a", step.0, step.1)])
                .await
                .unwrap();
        }
    });
    let kept = owner.rows(&format!("SELECT version, body FROM {TABLE}"));
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].get::<_, i64>(0), 1);
    assert_eq!(kept[0].get::<_, String>(1), "theirs");

    // Not even by naming that seat.
    let app = Sql::connect(&test.app_url());
    app.run(&format!("SET app.seat_id = '{other}'"));
    assert_eq!(app.count(TABLE), 0);
    let refused = app.try_execute(&insert, &[&other]).unwrap_err();
    assert_eq!(refused.code().unwrap().code(), "42501");
}

#[test]
fn a_withdrawn_request_takes_its_deliveries_with_it() {
    let test = TestDb::new();
    let database: Arc<Database> = test.open();
    let store = BackendStore::open(database.clone()).unwrap();
    let mut journal = JournalStore::new(database.clone(), test.ledger());
    journal.open().unwrap();
    let request = Uuid::random().unwrap();
    journal
        .append(key(request, 0), request, &asked("salary"))
        .unwrap();
    let runtime = Runtime::new().unwrap();
    let mut client = runtime.block_on(app(&test));
    let mut enqueue = |id: &str, request| {
        runtime.block_on(async {
            let tx = client.transaction().await.unwrap();
            let joined = JoinedStore::join(&database, &tx, request).await.unwrap();
            let done = Deliveries::new(&joined)
                .enqueue(id, &message("salary"), At(1))
                .await;
            if done.is_ok() {
                tx.commit().await.unwrap();
            }
            done.map(drop)
        })
    };
    enqueue("reply", Some(request)).unwrap();
    enqueue("notice", None).unwrap();
    // A change by the store of its own leaves the row with the request.
    runtime
        .block_on(Deliveries::new(&store).claim("reply", At(2)))
        .unwrap();

    database.withdraw_request(request).unwrap();
    let left = runtime.block_on(store.scan("delivery/")).unwrap();
    let left: Vec<_> = left.iter().map(|(key, _)| key.as_str()).collect();
    assert_eq!(left, ["delivery/item/notice", "delivery/open/notice"]);
    // Nothing comes back under it.
    let late = enqueue("late", Some(request));
    assert!(matches!(late, Err(Error::Invalid(_))), "{late:?}");
    assert_eq!(runtime.block_on(store.scan("delivery/")).unwrap().len(), 2);
}
