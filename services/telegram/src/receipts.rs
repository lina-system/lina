use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::Error;

/// Bot API drops unconfirmed updates after 24h; update ids can reset after silence, so a
/// high-water mark is unsafe.
const RECEIPT_LIFE: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) struct Receipts {
    path: PathBuf,
    taken: BTreeMap<i64, u64>,
}

impl Receipts {
    pub(crate) fn load(path: &Path) -> Result<Self, Error> {
        let taken = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path: path.to_owned(),
            taken,
        })
    }

    /// Records the update before work starts so a crash loses a reply rather than doubling it.
    pub(crate) fn take(&mut self, update_id: i64) -> Result<bool, Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.taken
            .retain(|_, t| now.saturating_sub(*t) < RECEIPT_LIFE.as_secs());
        if self.taken.insert(update_id, now).is_some() {
            return Ok(false);
        }
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&self.taken).unwrap_or_default())?;
        fs::rename(&tmp, &self.path)?;
        Ok(true)
    }
}
