// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The versions of the settings. Each is one entry of the journal with the whole document, and a
//! change that changes nothing makes none.

use super::{Core, Engine, Refusal, now};
use crate::backend::*;
use crate::json::Json;
use crate::settings::{Fault as Broken, changes, check, patched};

/// The document that one change left.
pub(crate) struct Revision {
    pub(crate) document: Json,
    pub(crate) device: String,
    /// It brought back the version before the last one.
    pub(crate) rolled_back: bool,
    pub(crate) changes: Vec<Json>,
    pub(crate) at: u64,
}

pub(crate) enum Edit {
    Patch(Json),
    RollBack,
}

/// Why a change was not taken.
pub(crate) enum Refused {
    /// The change is for another version than this one.
    Stale(String),
    Other(Refusal),
}

impl From<Refusal> for Refused {
    fn from(refusal: Refusal) -> Self {
        Self::Other(refusal)
    }
}

fn invalid(faults: &[Broken]) -> Refusal {
    let more = match faults.len() {
        0 | 1 => String::new(),
        count => format!(" (+{} more)", count - 1),
    };
    let (path, why) = faults.first().cloned().unwrap_or_default();
    Refusal::new(422, "invalid_settings", format!("{path}: {why}{more}"))
}

impl Core {
    /// Version `rev`. The first is 1, because version 0 is the empty document before any change.
    pub(crate) fn document(&self, rev: usize) -> Json {
        let revision = rev.checked_sub(1).and_then(|at| self.settings.get(at));
        revision.map_or_else(|| Json::object([]), |it| it.document.clone())
    }

    pub(super) fn apply_settings(
        &mut self,
        document: &str,
        device: String,
        rolled_back: bool,
        at: u64,
    ) -> Result<(), &'static str> {
        let document = Json::parse(document).ok_or("the settings cannot be read")?;
        let changes = changes(&self.document(self.settings.len()), &document);
        self.settings.push(Revision {
            document,
            device,
            rolled_back,
            changes,
            at,
        });
        let kind = if rolled_back {
            "rolled_back"
        } else {
            "revised"
        };
        let id = format!("r{}", self.settings.len());
        self.feed.push("settings", kind, id, at);
        Ok(())
    }

    /// Returns the changes that the new version made.
    fn edit_settings(
        &mut self,
        held: &str,
        edit: &Edit,
        device: &str,
    ) -> Result<Vec<Json>, Refused> {
        let etag = self.settings_tag();
        if held != etag {
            return Err(Refused::Stale(etag));
        }
        let newest = self.settings.len();
        let document = match edit {
            Edit::Patch(patch) => patched(&self.document(newest), patch),
            Edit::RollBack if newest == 0 => {
                let why = "there is no change to take back yet";
                return Err(Refusal::new(422, "invalid_settings", why).into());
            }
            Edit::RollBack => self.document(newest - 1).to_string(),
        };
        // As a restart reads it, so that both judge the same values.
        let read = Json::parse(&document);
        let read =
            read.ok_or_else(|| Refusal::new(400, "invalid_patch", "it is nested too deep"))?;
        let faults = check(&read);
        if !faults.is_empty() {
            return Err(invalid(&faults).into());
        }
        if changes(&self.document(newest), &read).is_empty() {
            return Ok(vec![]);
        }
        let key = LogKey {
            request_id: Uuid::derived("settings", Uuid::NIL, 0),
            log_seq: newest as u64,
        };
        let entry = Entry::Settings {
            document,
            device: device.to_owned(),
            rolled_back: matches!(edit, Edit::RollBack),
            at: now(),
        };
        self.record(key, entry).map_err(Refusal::from)?;
        Ok(self.settings[newest].changes.clone())
    }
}

impl Engine {
    /// Changes the version that the client read, which `held` names. Returns the new tag and what
    /// the contract calls a `WriteResult`.
    pub(crate) fn edit_settings(
        &self,
        held: &str,
        edit: &Edit,
        device: &str,
    ) -> Result<(String, Json), Refused> {
        let mut core = self.core();
        core.ready()?;
        let changes = core.edit_settings(held, edit, device);
        let result = changes.map(|changes| (core.settings_tag(), core.settings_written(changes)));
        drop(core);
        self.notify();
        result
    }
}
