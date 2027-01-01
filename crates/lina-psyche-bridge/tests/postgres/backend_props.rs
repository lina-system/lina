// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Random histories of the backend's records, compared with a plain map and Psyche's own store.
//!
//! The seeds are fixed, so a failure comes back on every run. Its message names the seed and the step.

use std::collections::BTreeMap;
use std::time::Duration;

use lina_api::backend::Uuid;
use lina_psyche_bridge::{BackendStore, JoinedStore};
use psyche_system::backend::store::{Change, FileStore, Row, RowError, Store};
use tokio::runtime::Runtime;
use tokio::time::timeout;

use crate::backend::{TABLE, app, change};
use crate::support::TestDb;

/// `SplitMix64`.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, end: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(end).unwrap()).unwrap()
    }

    fn pick<'a>(&mut self, from: &'a [String]) -> &'a str {
        &from[self.below(from.len())]
    }
}

/// Few enough that changes meet, and each one a trap for a pattern, an order or a quote.
fn keys() -> Vec<String> {
    let short = [
        "",
        "a",
        "a/",
        "a/1",
        "a0",
        "A/1",
        "%",
        "_",
        "\\",
        "a%",
        "a_b",
        "a\\b",
        "axb",
        "NULL",
        "{a,\"b\"}",
        "'; --",
        " a",
        "a\n",
        "é",
        "e\u{301}",
        "가",
        "가/나",
        "\u{1}",
        "\u{7f}",
        "\u{ffff}",
        "\u{10000}",
        "\u{10ffff}",
        "👩‍💻",
    ];
    let mut keys: Vec<String> = short.map(Into::into).into();
    // Longer than an index of PostgreSQL could take, and different only at the end.
    keys.extend(["1", "2"].map(|end| "긴".repeat(5_000) + end));
    keys
}

/// What the stores promise, in its simplest form.
#[derive(Clone, Debug, Default, PartialEq)]
struct Model(BTreeMap<String, Row>);

impl Model {
    fn commit(&mut self, changes: &[Change]) -> Result<(), RowError> {
        let mut next = self.0.clone();
        for (place, change) in changes.iter().enumerate() {
            let version = self.0.get(&change.key).map_or(0, |row| row.version);
            let again = changes[..place].iter().any(|other| other.key == change.key);
            if again || version != change.expect {
                return Err(RowError::Conflict);
            }
            match change.body.clone() {
                Some(body) => {
                    let version = version + 1;
                    next.insert(change.key.clone(), Row { version, body });
                }
                None => {
                    next.remove(&change.key);
                }
            }
        }
        self.0 = next;
        Ok(())
    }

    fn scan(&self, prefix: &str) -> Vec<(String, Row)> {
        let rows = self.0.iter().filter(|(key, _)| key.starts_with(prefix));
        rows.map(|(key, row)| (key.clone(), row.clone())).collect()
    }

    /// Mostly changes that fit, and now and then an old version, one that never was or a key twice.
    fn changes(&self, random: &mut Random, keys: &[String]) -> Vec<Change> {
        let mut changes = Vec::<Change>::new();
        for _ in 0..random.below(6) {
            let key = random.pick(keys);
            if changes.iter().any(|change| change.key == key) && random.below(8) > 0 {
                continue;
            }
            let version = self.0.get(key).map_or(0, |row| row.version);
            let expect = match random.below(24) {
                0 => version.saturating_sub(1),
                1 => version + 1,
                2 => [i64::MAX.cast_unsigned(), u64::MAX][random.below(2)],
                _ => version,
            };
            let body = match random.below(6) {
                0 | 1 => None,
                2 => Some("NULL".into()),
                3 => Some(random.pick(keys).to_owned()),
                _ => Some(random.next().to_string()),
            };
            let key = key.to_owned();
            changes.push(Change { key, expect, body });
        }
        changes
    }
}

async fn compare(store: &dyn Store, model: &Model, random: &mut Random, keys: &[String], at: &str) {
    assert_eq!(store.scan("").await.unwrap(), model.scan(""), "{at}");
    let text = random.pick(keys);
    let found = store.scan(text).await.unwrap();
    assert_eq!(found, model.scan(text), "{at}, prefix {text:?}");
    let found = store.get(text).await.unwrap();
    assert_eq!(found.as_ref(), model.0.get(text), "{at}, key {text:?}");
}

/// Commits in the order that explains what the stores did.
type Log = Vec<Vec<Change>>;

/// A commit that the caller gives up at any moment. Then all of it happened or nothing did.
async fn give_up(
    store: &dyn Store,
    model: &mut Model,
    log: &mut Log,
    random: &mut Random,
    at: &str,
) {
    let changes = model.changes(random, &keys());
    let mut done = model.clone();
    let wanted = done.commit(&changes);
    let wait = Duration::from_micros(random.next() % 3_000);
    let result = timeout(wait, store.commit(changes.clone())).await;
    if let Ok(result) = &result {
        assert_eq!(*result, wanted, "{at}");
    }
    let found = store.scan("").await.unwrap();
    if result.is_ok() || found == done.scan("") {
        *model = done;
        log.push(changes);
    }
    assert_eq!(found, model.scan(""), "{at}, a part of a commit was saved");
}

/// The order in which the commits, one after another, have these results and leave these rows.
fn order(
    model: &Model,
    left: &[(Vec<Change>, Result<(), RowError>)],
    found: &[(String, Row)],
) -> Option<Log> {
    if left.is_empty() {
        return (model.scan("") == found).then(Log::new);
    }
    (0..left.len()).find_map(|next| {
        let mut model = model.clone();
        let mut left = left.to_vec();
        let (changes, result) = left.remove(next);
        if model.commit(&changes) != result {
            return None;
        }
        let mut log = order(&model, &left, found)?;
        log.insert(0, changes);
        Some(log)
    })
}

fn history(seed: u64, steps: usize) {
    let test = TestDb::new();
    let database = test.open();
    let store = BackendStore::open(database.clone()).unwrap();
    let other = BackendStore::open(database.clone()).unwrap();
    let folder = tempfile::tempdir().unwrap();
    let file = FileStore::open(folder.path()).unwrap();
    let keys = keys();
    let mut random = Random(seed);
    let mut model = Model::default();
    Runtime::new().unwrap().block_on(async {
        let mut client = app(&test).await;
        for step in 0..steps {
            let at = &format!("seed {seed}, step {step}");
            let random = &mut random;
            let mut replay = model.clone();
            let mut log = Log::new();
            match random.below(10) {
                0..4 => {
                    let changes = model.changes(random, &keys);
                    let wanted = model.commit(&changes);
                    assert_eq!(store.commit(changes.clone()).await, wanted, "{at}");
                    log.push(changes);
                }
                4..6 => {
                    // Several commits in one transaction, which is then kept or taken back.
                    let tx = client.transaction().await.unwrap();
                    let joined = JoinedStore::join(&database, &tx, None).await.unwrap();
                    let mut inside = model.clone();
                    for _ in 0..=random.below(4) {
                        if random.below(4) == 0 {
                            give_up(&joined, &mut inside, &mut log, random, at).await;
                        } else {
                            let changes = inside.changes(random, &keys);
                            let wanted = inside.commit(&changes);
                            assert_eq!(joined.commit(changes.clone()).await, wanted, "{at}");
                            log.push(changes);
                        }
                        compare(&joined, &inside, random, &keys, at).await;
                        let outside = store.scan("").await.unwrap();
                        assert_eq!(outside, model.scan(""), "{at}, seen before its commit");
                    }
                    if random.below(2) == 0 {
                        tx.commit().await.unwrap();
                        model = inside;
                    } else {
                        tx.rollback().await.unwrap();
                        log.clear();
                    }
                }
                6 => {
                    // Two commits at once in one transaction.
                    let tx = client.transaction().await.unwrap();
                    let one = JoinedStore::join(&database, &tx, None).await.unwrap();
                    let two = JoinedStore::join(&database, &tx, None).await.unwrap();
                    let (a, b) = (model.changes(random, &keys), model.changes(random, &keys));
                    let results = tokio::join!(one.commit(a.clone()), two.commit(b.clone()));
                    let found = one.scan("").await.unwrap();
                    let done = [(a, results.0), (b, results.1)];
                    log = order(&model, &done, &found)
                        .unwrap_or_else(|| panic!("{at}: no order explains {done:?}"));
                    tx.commit().await.unwrap();
                    model = Model(found.into_iter().collect());
                }
                7 => {
                    // Three at once on connections of their own.
                    let [a, b, c] = [(); 3].map(|()| model.changes(random, &keys));
                    let joined = async {
                        let tx = client.transaction().await.unwrap();
                        let joined = JoinedStore::join(&database, &tx, None).await.unwrap();
                        let result = joined.commit(c.clone()).await;
                        tx.commit().await.unwrap();
                        result
                    };
                    let results =
                        tokio::join!(store.commit(a.clone()), other.commit(b.clone()), joined);
                    let found = store.scan("").await.unwrap();
                    let done = [(a, results.0), (b, results.1), (c, results.2)];
                    log = order(&model, &done, &found)
                        .unwrap_or_else(|| panic!("{at}: no order explains {done:?}"));
                    model = Model(found.into_iter().collect());
                }
                8 => {
                    give_up(&store, &mut model, &mut log, random, at).await;
                }
                _ => {
                    // A failure in the middle takes back what the transaction did before it, and
                    // a NUL is refused before anything is changed.
                    let mut nul = model.changes(random, &keys);
                    nul.push(change("a\0", 0, Some("x")));
                    let refused = store.commit(nul).await;
                    assert!(matches!(refused, Err(RowError::Invalid(_))), "{at}");
                    let tx = client.transaction().await.unwrap();
                    let unknown = Some(Uuid::random().unwrap());
                    let joined = JoinedStore::join(&database, &tx, None).await.unwrap();
                    let mut inside = model.clone();
                    let changes = inside.changes(random, &keys);
                    let wanted = inside.commit(&changes);
                    assert_eq!(joined.commit(changes).await, wanted, "{at}");
                    let joined = JoinedStore::join(&database, &tx, unknown).await.unwrap();
                    let rows = inside.0.iter().take(3);
                    let mut changes: Vec<_> = rows
                        .map(|(key, row)| change(key, row.version, None))
                        .collect();
                    changes.push(change("without a source", 0, Some("x")));
                    let refused = joined.commit(changes).await;
                    assert!(matches!(refused, Err(RowError::Invalid(_))), "{at}");
                    tx.commit().await.unwrap();
                }
            }
            // The map itself is held to Psyche's own store.
            for changes in log {
                let wanted = replay.commit(&changes);
                assert_eq!(file.commit(changes).await, wanted, "{at}");
            }
            compare(&file, &model, random, &keys, at).await;
            compare(&store, &model, random, &keys, at).await;
            compare(&other, &model, random, &keys, at).await;
        }
    });
}

#[test]
fn random_histories_end_as_in_the_reference() {
    std::thread::scope(|scope| {
        for seed in 1..=4 {
            scope.spawn(move || history(seed, 150));
        }
    });
}

/// A batch reads the table a fixed number of times, however many changes it has. Its plan once read
/// it again for each row that was removed.
#[test]
fn the_work_of_a_batch_does_not_grow_with_rows_times_changes() {
    const ROWS: i64 = 2_000;
    let test = TestDb::new();
    let database = test.open();
    // It registers the source of the rows.
    let _store = BackendStore::open(database.clone()).unwrap();
    // As long as a small delivery. With tiny rows the plan was a good one.
    let long = "x".repeat(200);
    let batch = |name: &str, count: i64, expect, body| -> Vec<_> {
        let changes = 0..count;
        changes
            .map(|n| change(&format!("{name}/{n}"), expect, body))
            .collect()
    };
    let owner = test.owner();
    let runtime = Runtime::new().unwrap();
    let mut client = runtime.block_on(app(&test));
    // PostgreSQL first knows nothing about the table, and then its size.
    for analyzed in [false, true] {
        if analyzed {
            owner.run(&format!("ANALYZE {TABLE}"));
        }
        runtime.block_on(async {
            let tx = client.transaction().await.unwrap();
            let joined = JoinedStore::join(&database, &tx, None).await.unwrap();
            if !analyzed {
                let rows = batch("kept", ROWS, 0, Some(long.as_str()));
                joined.commit(rows).await.unwrap();
            }
            let read = async || {
                let sql = "SELECT pg_stat_get_xact_tuples_returned($1::text::regclass)";
                tx.query_one(sql, &[&TABLE]).await.unwrap().get::<_, i64>(0)
            };
            for (expect, body) in [(0, Some("new")), (1, Some("changed")), (2, None)] {
                let before = read().await;
                let changes = batch("batch", 100, expect, body);
                joined.commit(changes).await.unwrap();
                let rows = read().await - before;
                assert!(
                    (ROWS..4 * ROWS).contains(&rows),
                    "{rows} rows read for {body:?}, analyzed: {analyzed}"
                );
            }
            tx.commit().await.unwrap();
        });
    }
}
