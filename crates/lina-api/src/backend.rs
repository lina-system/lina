// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app API needs from the runtime and from storage, and stores that live as long as the
//! process. The traits are in [`lina_contract::backend`], so Psyche's side can implement them
//! without this crate.

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use lina_channels::sdk as messenger;
pub use lina_contract::backend::*;

/// For a core that no machine works for. What a goal wants done by one waits.
pub struct NoWorkers;

impl WorkerBackend for NoWorkers {
    fn keep(&self, _: Vec<WorkOrder>) {}
    fn run(&self, _: &dyn WorkInbox) {}
    fn close(&self) {}
}

/// A journal that lives as long as the process. Clones share it, which lets a
/// test restart a core. It is not storage: an exit loses everything.
#[derive(Clone, Default)]
pub struct MemoryStore {
    journal: Arc<Mutex<Journal>>,
    writer: u64,
}

#[derive(Default)]
struct Journal {
    writer: u64,
    keys: HashSet<LogKey>,
    /// Each with the request it comes from.
    entries: Vec<(Uuid, Logged)>,
    withdrawn: HashSet<Uuid>,
    /// The attempts at each part of an alert, and its state.
    alerts: BTreeMap<AlertPart, (u32, AlertState)>,
}

impl MemoryStore {
    /// Forgets what came from the request, as Psyche's storage does when its source is withdrawn.
    /// A running core still has it in memory, unless [`Server::withdraw`](crate::Server::withdraw)
    /// is what asked.
    pub fn withdraw(&self, request: Uuid) {
        let mut journal = self.journal.lock().expect("journal");
        journal.withdrawn.insert(request);
        for (from, logged) in &mut journal.entries {
            if *from == request && logged.entry.has_content() {
                logged.entry = logged.entry.redacted();
                logged.withdrawn = true;
            }
        }
    }
}

impl StoreBackend for MemoryStore {
    fn is_withdrawn(&mut self, request: Uuid) -> Result<bool, Fault> {
        let journal = self.journal.lock().expect("journal");
        Ok(journal.withdrawn.contains(&request))
    }

    fn withdraw(&mut self, request: Uuid) -> Result<(), Fault> {
        Self::withdraw(self, request);
        Ok(())
    }

    fn open(&mut self) -> Result<Vec<Logged>, Fault> {
        let mut journal = self.journal.lock().expect("journal");
        journal.writer += 1;
        self.writer = journal.writer;
        Ok(journal.entries.iter().map(|(_, l)| l.clone()).collect())
    }

    fn append(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<Appended, Fault> {
        let mut journal = self.journal.lock().expect("journal");
        if journal.writer != self.writer {
            return Err(Fault::new(
                FaultKind::DependencyDown,
                "another core took over the journal",
            ));
        }
        if journal.keys.contains(&key) {
            return Ok(Appended::Exists);
        }
        let gone = journal.withdrawn.contains(&request);
        if gone && entry.starts_send() {
            return Err(Fault::new(FaultKind::Refused, "the request was withdrawn"));
        }
        let withdrawn = gone && entry.has_content();
        let entry = if withdrawn {
            entry.redacted()
        } else {
            entry.clone()
        };
        journal.keys.insert(key);
        let logged = Logged {
            key,
            entry,
            withdrawn,
        };
        journal.entries.push((request, logged));
        Ok(Appended::New)
    }

    fn alerts(&mut self) -> &mut dyn AlertLedger {
        self
    }
}

impl MemoryStore {
    fn append_new(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<(), Fault> {
        match self.append(key, request, entry)? {
            Appended::New => Ok(()),
            Appended::Exists => Err(taken_key()),
        }
    }
}

impl AlertLedger for MemoryStore {
    fn recover(&mut self, _: u64) -> Result<Vec<(AlertPart, AlertState)>, Fault> {
        let journal = self.journal.lock().expect("journal");
        let all = journal
            .alerts
            .iter()
            .map(|(part, (_, state))| (*part, *state));
        Ok(all.filter(|(_, state)| !state.ended()).collect())
    }

    fn enqueue(
        &mut self,
        part: AlertPart,
        _: i64,
        _: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<(), Fault> {
        self.append_new(key, part.alert, entry)?;
        let mut journal = self.journal.lock().expect("journal");
        journal.alerts.entry(part).or_insert((0, AlertState::Due));
        Ok(())
    }

    fn claim(&mut self, part: AlertPart, _: u64) -> Result<Option<u32>, Fault> {
        let mut journal = self.journal.lock().expect("journal");
        let due = journal.writer == self.writer;
        let row = journal.alerts.get_mut(&part).filter(|_| due);
        Ok(row.filter(|row| row.1 == AlertState::Due).map(|row| {
            *row = (row.0 + 1, AlertState::Out);
            row.0
        }))
    }

    fn settle(
        &mut self,
        part: AlertPart,
        attempt: u32,
        outcome: AlertOutcome,
        _: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<Option<AlertState>, Fault> {
        let row = self
            .journal
            .lock()
            .expect("journal")
            .alerts
            .get(&part)
            .copied();
        let Some((made, old)) = row.filter(|row| (1..=row.0).contains(&attempt)) else {
            return Ok(None);
        };
        let state = match outcome {
            AlertOutcome::Received => AlertState::Received,
            _ if (attempt, old) != (made, AlertState::Out) => old,
            AlertOutcome::NotReceived => AlertState::Due,
            AlertOutcome::Refused => AlertState::Refused,
            AlertOutcome::Unknown => AlertState::Out,
        };
        if state.ended() {
            self.append_new(key, part.alert, entry)?;
        }
        let mut journal = self.journal.lock().expect("journal");
        journal.alerts.insert(part, (made, state));
        Ok(Some(state))
    }

    fn attempts(&mut self, part: AlertPart) -> Result<Option<u32>, Fault> {
        let journal = self.journal.lock().expect("journal");
        Ok(journal.alerts.get(&part).map(|row| row.0))
    }
}

/// Messenger messages and cursors that live as long as the process, like [`MemoryStore`].
#[derive(Clone)]
pub struct MemoryChannels(Arc<Mutex<messenger::MemoryChannelStore>>);

impl Default for MemoryChannels {
    fn default() -> Self {
        let store = messenger::MemoryChannelStore::new(messenger::Holder::Owner);
        Self(Arc::new(Mutex::new(store)))
    }
}

impl MemoryChannels {
    fn with<T>(
        &self,
        act: impl FnOnce(&mut messenger::MemoryChannelStore) -> Result<T, Infallible>,
    ) -> Result<T, Fault> {
        let Ok(result) = act(&mut self.0.lock().expect("messenger store"));
        Ok(result)
    }
}

impl ChannelStore for MemoryChannels {
    type Error = Fault;

    fn exclusions(&self) -> Result<messenger::ChannelExclusionPolicy, Fault> {
        self.with(|store| store.exclusions())
    }

    fn exclude(&mut self, exclusion: messenger::Exclusion) -> Result<bool, Fault> {
        self.with(|store| store.exclude(exclusion))
    }

    fn include(&mut self, exclusion: &messenger::Exclusion) -> Result<bool, Fault> {
        self.with(|store| store.include(exclusion))
    }

    fn ingest(
        &mut self,
        messages: Vec<messenger::ChannelMessage>,
        received_at: SystemTime,
    ) -> Result<messenger::IngestReport, Fault> {
        self.with(|store| store.ingest(messages, received_at))
    }

    fn cursor(&self, source: &messenger::SourceId) -> Result<Option<String>, Fault> {
        self.with(|store| store.cursor(source))
    }

    fn store_batch(
        &mut self,
        batch: messenger::PluginBatch,
        received_at: SystemTime,
    ) -> Result<messenger::IngestReport, Fault> {
        self.with(|store| store.store_batch(batch, received_at))
    }

    fn incomplete(&self) -> Result<Vec<(messenger::SourceId, messenger::PassCode)>, Fault> {
        self.with(|store| store.incomplete())
    }

    fn list_rooms(&self) -> Result<Vec<messenger::RoomSummary>, Fault> {
        self.with(|store| store.list_rooms())
    }

    fn search(&self, query: &messenger::SearchQuery) -> Result<messenger::Page, Fault> {
        self.with(|store| store.search(query))
    }

    fn room_context(
        &self,
        uid: &messenger::MessageUid,
        before: usize,
        after: usize,
    ) -> Result<Option<messenger::RoomContext>, Fault> {
        self.with(|store| store.room_context(uid, before, after))
    }
}
