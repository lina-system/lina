use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::delivery::Delivery;
use crate::error::Error;

/// Bot API drops unconfirmed updates after 24h; update ids can reset after silence, so a
/// high-water mark is unsafe.
const RECEIPT_LIFE: Duration = Duration::from_secs(24 * 60 * 60);

/// The updates one bot took, by update id.
pub(crate) struct Receipts {
    path: PathBuf,
    taken: BTreeMap<i64, Receipt>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Receipt {
    /// Nothing is left to do. A bare time, as every bridge wrote it before lina#1598.
    Settled(u64),
    Held(Held),
}

/// An update whose reply is not finished, or whose reply has a part with an unknown result.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Held {
    taken: u64,
    /// The agent the message was for when it came, whatever the bot is set to after a restart.
    pub(crate) agent: String,
    /// Known once the core answered. Its words leave the file when the last part was tried.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reply: Option<Delivery>,
    /// The owner asked to stop the answer. The core's history shows a stopped turn like one a crash interrupted.
    #[serde(default)]
    stopped: bool,
}

/// The record of one update while its reply is made.
pub(crate) struct Record<'a> {
    pub(crate) receipts: &'a Mutex<Receipts>,
    pub(crate) id: i64,
    pub(crate) held: &'a Held,
}

impl Record<'_> {
    pub(crate) fn save(&self, reply: &Delivery) -> Result<(), Error> {
        lock(self.receipts).hold(self.id, self.held, reply)
    }

    pub(crate) fn is_stopped(&self) -> bool {
        lock(self.receipts).is_stopped(self.id)
    }
}

pub(crate) fn lock<T>(shared: &Mutex<T>) -> MutexGuard<'_, T> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Receipt {
    /// By hand, because serde's untagged reading takes no number under `arbitrary_precision`.
    fn read(value: Value) -> serde_json::Result<Self> {
        match value.as_u64() {
            Some(taken) => Ok(Self::Settled(taken)),
            None => serde_json::from_value(value).map(Self::Held),
        }
    }

    fn taken(&self) -> u64 {
        match self {
            Self::Settled(taken) | Self::Held(Held { taken, .. }) => *taken,
        }
    }
}

impl Receipts {
    pub(crate) fn load(path: &Path) -> Result<Self, Error> {
        let read = |bytes: Vec<u8>| {
            serde_json::from_slice::<BTreeMap<i64, Value>>(&bytes)?
                .into_iter()
                .map(|(id, value)| Ok((id, Receipt::read(value)?)))
                .collect::<serde_json::Result<_>>()
        };
        let taken = match fs::read(path) {
            Ok(bytes) => read(bytes).unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path: path.to_owned(),
            taken,
        })
    }

    /// The update as it stands: written down before work starts, held as a stopped bridge left it, or None once settled.
    pub(crate) fn take(&mut self, update_id: i64, agent: &str) -> Result<Option<Held>, Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.taken
            .retain(|_, r| now.saturating_sub(r.taken()) < RECEIPT_LIFE.as_secs());
        match self.taken.get(&update_id) {
            Some(Receipt::Settled(_)) => Ok(None),
            Some(Receipt::Held(held)) => Ok(Some(held.clone())),
            None => {
                let held = Held {
                    taken: now,
                    agent: agent.to_owned(),
                    reply: None,
                    stopped: false,
                };
                self.write(update_id, Receipt::Held(held.clone()))?;
                Ok(Some(held))
            }
        }
    }

    /// Written down before the core is asked, so a bridge that restarts in between knows it too.
    pub(crate) fn stopping(&mut self, updates: impl Iterator<Item = i64>) -> Result<(), Error> {
        for id in updates {
            if let Some(Receipt::Held(held)) = self.taken.get_mut(&id) {
                held.stopped = true;
            }
        }
        self.store()
    }

    fn is_stopped(&self, update_id: i64) -> bool {
        matches!(self.taken.get(&update_id), Some(Receipt::Held(held)) if held.stopped)
    }

    fn hold(&mut self, update_id: i64, held: &Held, reply: &Delivery) -> Result<(), Error> {
        let held = Held {
            reply: Some(reply.clone()),
            stopped: self.is_stopped(update_id),
            ..held.clone()
        };
        self.write(update_id, Receipt::Held(held))
    }

    /// Only an unknown result stays on record beside the time.
    pub(crate) fn settle(
        &mut self,
        update_id: i64,
        held: Held,
        reply: &Delivery,
    ) -> Result<(), Error> {
        let receipt = if reply.is_uncertain() {
            Receipt::Held(Held {
                reply: Some(reply.finished()),
                ..held
            })
        } else {
            Receipt::Settled(held.taken)
        };
        self.write(update_id, receipt)
    }

    fn write(&mut self, update_id: i64, receipt: Receipt) -> Result<(), Error> {
        self.taken.insert(update_id, receipt);
        self.store()
    }

    fn store(&self) -> Result<(), Error> {
        replace(
            &self.path,
            &serde_json::to_vec(&self.taken).unwrap_or_default(),
        )?;
        Ok(())
    }
}

/// Puts `bytes` in place of the file in one step. A reply waits here in plain words, so no other account may read it.
pub(crate) fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut open = fs::OpenOptions::new();
    open.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
    let mut file = open.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}
