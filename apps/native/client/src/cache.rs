// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What was shown last, kept on this device so the next start draws at once.
//!
//! It is a copy for display and never a record: it holds nothing the core does not have, and no unsent message.
//! Whatever is wrong with it, it is deleted and read again from the core.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use lina_native_state::Snapshot;
use serde::{Deserialize, Serialize};

use crate::ServerUrl;

/// Goes up with every change to how a [`Snapshot`] is written.
const FORMAT: u32 = 1;

/// The display cache of one core, in one file.
///
/// Every write carries the generation its data was taken in. A change from the core ends the generation, so a write that
/// was under way then cannot bring old data back.
#[derive(Debug)]
pub struct Cache {
    path: PathBuf,
    server: String,
    /// Held while the file is touched, so a write is wholly before or wholly after the end of a generation.
    generation: Mutex<Generation>,
}

/// The time between two changes from the core. Take it before the data it is to stamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Generation(u64);

/// What became of a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stored {
    /// The file holds it.
    Written,
    /// Its generation had ended, and the file is as it was.
    Stale,
}

#[derive(Serialize, Deserialize)]
struct Kept<S> {
    format: u32,
    server: String,
    snapshot: S,
}

impl Cache {
    /// The cache of `server` at `path`. Nothing is read or written yet.
    pub fn new(path: impl Into<PathBuf>, server: &ServerUrl) -> Self {
        Self {
            path: path.into(),
            server: server.as_str().to_owned(),
            generation: Mutex::new(Generation(0)),
        }
    }

    /// The generation to stamp a write with.
    pub fn generation(&self) -> Generation {
        *self.held()
    }

    /// What was kept. A file that cannot be read, has another format or belongs to another core is deleted. So is what a
    /// crash in the middle of a write left, also beside a file that is good.
    ///
    /// # Errors
    /// When such a file cannot be deleted.
    pub fn load(&self) -> io::Result<Option<Snapshot>> {
        let _held = self.held();
        let cut_short = remove(&self.beside());
        let kept = match fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice::<Kept<Snapshot>>(&bytes).ok(),
            Err(_) => None,
        };
        match kept {
            Some(kept) if kept.format == FORMAT && kept.server == self.server => {
                cut_short.map(|()| Some(kept.snapshot))
            }
            Some(_) | None => self.delete().map(|()| None),
        }
    }

    /// Keeps `snapshot` in place of what was kept, if `taken_in` is still the current generation.
    ///
    /// # Errors
    /// When the file cannot be written.
    pub fn store(&self, taken_in: Generation, snapshot: &Snapshot) -> io::Result<Stored> {
        let current = self.held();
        if *current != taken_in {
            return Ok(Stored::Stale);
        }
        let bytes = serde_json::to_vec(&Kept {
            format: FORMAT,
            server: self.server.clone(),
            snapshot,
        })?;
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder)?;
        }
        // Written beside it first: a crash leaves the old file or the new one, never half of one.
        let beside = self.beside();
        private_file().open(&beside)?.write_all(&bytes)?;
        fs::rename(&beside, &self.path)?;
        Ok(Stored::Written)
    }

    /// Ends the generation and deletes what was kept.
    ///
    /// # Errors
    /// When the file cannot be deleted. The generation has ended all the same.
    pub fn invalidate(&self) -> io::Result<()> {
        let mut current = self.held();
        current.0 = current.0.wrapping_add(1);
        self.delete()
    }

    fn beside(&self) -> PathBuf {
        self.path.with_extension("new")
    }

    /// A crash can leave the file beside it too.
    fn delete(&self) -> io::Result<()> {
        remove(&self.path).and(remove(&self.beside()))
    }

    fn held(&self) -> MutexGuard<'_, Generation> {
        self.generation.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Deletes the file at `path`, if there is one.
fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        Ok(()) | Err(_) => Ok(()),
    }
}

/// Conversations are private, so other users of the machine cannot read the file.
fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}
