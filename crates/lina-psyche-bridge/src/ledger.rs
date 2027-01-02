// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The ledger of what was sent, in files that no backup of LINA's data brings back.
//!
//! The data folder and the database are restored together and are then older than what went out. This
//! ledger has to stay as it is, so it lies beside them. Both hold its ID. A start that finds the ID
//! and not the ledger must not begin an empty one, because that one would allow every send again. It
//! then stops the sends, and nothing else.

use std::fs::{self, DirBuilder, File};
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use lina_contract::backend::{Fault, FaultKind};
use psyche_system::backend::store::{Change, Row, RowError, Store};
use psyche_system::ledger_pg::LedgerAttempts;
use psyche_system::mnemosyne::recovery::Ledger;
use psyche_system::outlets::BoxFuture;
use psyche_system::outlets::commit::Unsure;
use psyche_system::outlets::delivery::{Attempts, Stage, Standing};

/// The names of LINA's alerts and of its approved sends in the ledger. They are part of every key
/// there, so they never change.
const ALERTS: &str = "lina";
const SENDS: &str = "lina/sends";
/// The record with the ID in the database, and the file with it in the data folder.
const RECORD: &str = "lina/ledger";
const FILE: &str = "ledger.id";

/// Where the ledger is, and whether it can be used. Clones share the answer.
#[derive(Clone)]
pub struct SendLedger {
    folder: PathBuf,
    data: PathBuf,
    /// The owner accepts a new ledger, although the data knows another one.
    replace: Arc<AtomicBool>,
    stopped: Arc<Mutex<Option<String>>>,
}

impl SendLedger {
    /// `folder` must lie outside of `data` and of the database.
    pub fn new(folder: PathBuf, data: PathBuf) -> Self {
        Self {
            folder,
            data,
            replace: Arc::default(),
            stopped: Arc::default(),
        }
    }

    /// Accepts at the next opening whatever ledger the folder has, and begins one if it has none.
    /// What went out after the restored backup can then go out a second time.
    pub fn replace(self) -> Self {
        self.replace.store(true, Ordering::Relaxed);
        self
    }

    /// Why nothing is sent since the journal was opened last.
    pub fn stopped(&self) -> Option<String> {
        self.stopped.lock().expect("the ledger").clone()
    }

    /// The attempts at the alerts and at the approved sends. Only a fault of the database is returned.
    /// A ledger that cannot be used stops the sends.
    pub(crate) async fn open(&self, records: &dyn Store) -> Result<[Arc<dyn Attempts>; 2], Fault> {
        let record = records.get(RECORD).await.map_err(unsaved)?;
        let replace = self.replace.load(Ordering::Relaxed);
        let opened = match self.find(record.as_ref(), replace) {
            Ok(ledger) => {
                let id = ledger.id().to_string();
                if record.as_ref().is_none_or(|record| record.body != id) {
                    let change = Change {
                        key: RECORD.into(),
                        expect: record.map_or(0, |record| record.version),
                        body: Some(id),
                    };
                    records.commit(vec![change]).await.map_err(unsaved)?;
                }
                self.replace.store(false, Ordering::Relaxed);
                Ok(ledger)
            }
            Err(reason) => Err(reason),
        };
        *self.stopped.lock().expect("the ledger") = opened.as_ref().err().cloned();
        Ok(match opened {
            Ok(ledger) => [
                Arc::new(LedgerAttempts::new(ledger.clone(), ALERTS)),
                Arc::new(LedgerAttempts::new(ledger, SENDS)),
            ],
            Err(reason) => [Arc::new(Stopped(reason.clone())), Arc::new(Stopped(reason))],
        })
    }

    /// The ledger that the data belongs to. The file with its ID is written by then.
    fn find(&self, record: Option<&Row>, replace: bool) -> Result<Ledger, String> {
        let file = self.data.join(FILE);
        let saved = match fs::read_to_string(&file) {
            Ok(id) => Some(id),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("The file {FILE} cannot be read: {error}.")),
        };
        let saved = saved.as_deref().map(str::trim);
        let known: Vec<_> = record
            .map(|record| record.body.as_str())
            .into_iter()
            .chain(saved)
            .filter(|_| !replace)
            .collect();
        let checkpoint = self.folder.join("checkpoint");
        let ledger = if known.is_empty() && !checkpoint.exists() {
            let create = || {
                let mut folder = DirBuilder::new();
                folder.recursive(true).mode(0o700).create(&self.folder)?;
                Ok(())
            };
            create().map_err(|error: io::Error| {
                format!("The folder of the ledger of sends cannot be created: {error}.")
            })?;
            // It takes an empty one, which a crash at this place can have left. It refuses any other.
            Ledger::create_tracked(&self.folder, &checkpoint)
                .map_err(|error| format!("The ledger of sends cannot be created: {error}."))?
        } else {
            Ledger::open_tracked(&self.folder, &checkpoint).map_err(|error| {
                format!("The ledger of sends is missing or damaged, so I cannot tell what went out already: {error}.")
            })?
        };
        let id = ledger.id().to_string();
        if known.iter().any(|known| *known != id) {
            return Err(
                "The ledger of sends belongs to other data, so I cannot tell what went out already."
                    .into(),
            );
        }
        if saved != Some(id.as_str()) {
            write(&file, &id)
                .map_err(|error| format!("The file {FILE} cannot be written: {error}."))?;
        }
        Ok(ledger)
    }
}

/// Whole or not at all, also after a crash.
fn write(file: &Path, text: &str) -> io::Result<()> {
    let folder = file.parent().expect("a file in the data folder");
    fs::create_dir_all(folder)?;
    let part = file.with_extension("part");
    let mut new = File::create(&part)?;
    new.write_all(text.as_bytes())?;
    new.sync_all()?;
    fs::rename(part, file)?;
    File::open(folder)?.sync_all()
}

fn unsaved(error: RowError) -> Fault {
    Fault::new(FaultKind::Transient, error.to_string())
}

/// Allows no attempt and takes no result.
struct Stopped(String);

impl Stopped {
    fn answer<T>(&self) -> Result<T, Unsure> {
        Err(Unsure(self.0.clone()))
    }
}

impl Attempts for Stopped {
    fn standing<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<Standing>, Unsure>> {
        Box::pin(async { self.answer() })
    }

    fn begin<'a>(&'a self, _: &'a str, _: u32) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async { self.answer() })
    }

    fn record<'a>(&'a self, _: &'a str, _: u32, _: Stage) -> BoxFuture<'a, Result<(), Unsure>> {
        Box::pin(async { self.answer() })
    }
}
