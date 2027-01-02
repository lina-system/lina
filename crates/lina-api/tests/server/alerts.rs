// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The queue of Telegram alerts on the ledger in memory.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::thread;

use lina_api::backend::*;

use crate::alert_histories::{Random, claim, receipt, run, write_reply};
use crate::common::*;

/// When the next write to the ledger fails.
#[derive(Clone, Copy, PartialEq)]
enum Fails {
    /// Nothing was written.
    Before,
    /// It was written, and the core dies before it knows.
    After,
}

#[derive(Clone, Default)]
struct Broken {
    inner: MemoryStore,
    next: Arc<Mutex<Option<Fails>>>,
}

impl Broken {
    fn through<T>(
        &mut self,
        call: impl FnOnce(&mut MemoryStore) -> Result<T, Fault>,
    ) -> Result<T, Fault> {
        let fails = self.next.lock().unwrap().take();
        if fails == Some(Fails::Before) {
            return Err(fault(FaultKind::Transient));
        }
        let done = call(&mut self.inner)?;
        match fails {
            Some(_) => Err(fault(FaultKind::OutcomeUnknown)),
            None => Ok(done),
        }
    }
}

impl StoreBackend for Broken {
    fn open(&mut self) -> Result<Vec<Logged>, Fault> {
        self.inner.open()
    }

    fn append(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<Appended, Fault> {
        self.through(|store| store.append(key, request, entry))
    }

    fn is_withdrawn(&mut self, request: Uuid) -> Result<bool, Fault> {
        self.inner.is_withdrawn(request)
    }

    fn withdraw(&mut self, request: Uuid) -> Result<(), Fault> {
        StoreBackend::withdraw(&mut self.inner, request)
    }

    fn alerts(&mut self) -> &mut dyn AlertLedger {
        self
    }

    fn sends(&mut self) -> &mut dyn SendLedger {
        self.inner.sends()
    }
}

impl AlertLedger for Broken {
    fn recover(&mut self, at: u64) -> Result<Vec<(AlertPart, AlertState)>, Fault> {
        self.inner.recover(at)
    }

    fn enqueue(
        &mut self,
        part: AlertPart,
        bot: i64,
        at: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<(), Fault> {
        self.through(|store| store.enqueue(part, bot, at, key, entry))
    }

    fn claim(&mut self, part: AlertPart, at: u64) -> Result<Option<u32>, Fault> {
        self.through(|store| store.claim(part, at))
    }

    fn settle(
        &mut self,
        part: AlertPart,
        attempt: u32,
        outcome: AlertOutcome,
        at: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<Option<AlertState>, Fault> {
        self.through(|store| store.settle(part, attempt, outcome, at, key, entry))
    }

    fn attempts(&mut self, part: AlertPart) -> Result<Option<(u32, AlertState)>, Fault> {
        self.inner.attempts(part)
    }
}

#[test]
fn nothing_that_may_have_arrived_goes_out_again_in_any_history() {
    for seed in 0..40 {
        let store = Broken::default();
        let start = |script: &Script| {
            let host = Host::open(store.clone(), script, config());
            eventually(|| host.get("/health/ready").status == 200);
            host
        };
        let trouble = |random: &mut Random| {
            *store.next.lock().unwrap() = Some([Fails::Before, Fails::After][random.below(2)]);
        };
        let calm = || *store.next.lock().unwrap() = None;
        run(seed, 200, store.clone(), start, trouble, calm, None);
    }
}

/// The versions before the ledger ignored it too, and sent the part twice.
#[test]
fn late_proof_of_an_attempt_from_before_the_ledger_ends_the_part() {
    let attempted = |last| AlertStep::Attempted { last };
    // With and without a new attempt since, which the ledger has.
    for claimed in [false, true] {
        let mut store = MemoryStore::default();
        store.open().unwrap();
        let steps = [
            attempted(false),
            AlertStep::Received,
            attempted(true),
            AlertStep::NotReceived,
        ];
        let alert = write_reply(&mut store, &"x".repeat(5000), &steps);
        let key = format!("{alert}:1");
        let host = Host::start(&store, &Script::default());
        if claimed {
            assert_eq!(claim(&host).unwrap().unwrap().1, 3);
            assert_eq!(
                receipt(
                    &host,
                    &key,
                    3,
                    AlertOutcome::NotReceived { retry_after_ms: 0 }
                ),
                200
            );
        }
        // That attempt was at the part before it.
        assert_eq!(receipt(&host, &key, 1, AlertOutcome::Received), 200);
        assert_eq!(receipt(&host, &key, 2, AlertOutcome::Received), 200);
        assert_eq!(claim(&host), Ok(None));
        drop(host);
        let host = Host::start(&store, &Script::default());
        assert_eq!(claim(&host), Ok(None));
    }
}

/// A text can be shorter than the one whose start went out, as one is whose secrets were masked then.
#[test]
fn a_part_that_the_text_no_longer_has_holds_nothing_up() {
    let mut store = MemoryStore::default();
    store.open().unwrap();
    let steps = [AlertStep::Attempted { last: false }, AlertStep::Received];
    write_reply(&mut store, "short", &steps);
    write_reply(&mut store, "next", &[]);
    let host = Host::start(&store, &Script::default());
    assert_eq!(claim(&host).unwrap().unwrap().2, "next");
    assert_eq!(claim(&host), Ok(None));
}

#[test]
fn claims_at_the_same_time_never_get_the_same_part() {
    let mut store = MemoryStore::default();
    store.open().unwrap();
    for _ in 0..40 {
        write_reply(&mut store, "hello", &[]);
    }
    let host = Host::start(&store, &Script::default());
    let claims = || std::iter::from_fn(|| claim(&host).unwrap()).map(|send| send.0);
    let keys = thread::scope(|scope| {
        let bridges: Vec<_> = (0..8).map(|_| scope.spawn(|| claims().collect())).collect();
        let keys = bridges.into_iter().map(|bridge| bridge.join().unwrap());
        keys.collect::<Vec<Vec<String>>>().concat()
    });
    assert_eq!(keys.len(), 40);
    assert_eq!(BTreeSet::from_iter(&keys).len(), 40);
}
