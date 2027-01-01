// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Which reports of the core the owner has read. The journal names each of them, so a replay needs
//! no order and no report that has gone since.

use super::{Core, Engine, Refusal, now};
use crate::backend::*;
use crate::json::Json;

pub(crate) fn unknown_notice() -> Refusal {
    Refusal::new(404, "unknown_notice", "no notice has this id")
}

impl Core {
    pub(super) fn apply_notices_read(&mut self, notices: Vec<Uuid>, at: u64) {
        self.notices_log += 1;
        if let Some(newest) = notices.first() {
            self.feed.push("goals", "notice", newest.to_string(), at);
        }
        self.read_notices.extend(notices);
    }

    fn read(&mut self, mut notices: Vec<Uuid>) -> Result<(), Refusal> {
        notices.retain(|notice| !self.read_notices.contains(notice));
        if notices.is_empty() {
            return Ok(());
        }
        let key = LogKey {
            request_id: Uuid::derived("notices", Uuid::NIL, 0),
            log_seq: self.notices_log,
        };
        let entry = Entry::NoticesRead { notices, at: now() };
        Ok(self.record(key, entry)?)
    }
}

impl Engine {
    pub(crate) fn read_notice(&self, notice: Uuid) -> Result<Json, Refusal> {
        self.act(|core| {
            let find = |core: &Core| {
                let report = core.reports().into_iter().find(|note| note.id == notice);
                report
                    .map(|note| core.notice(note))
                    .ok_or_else(unknown_notice)
            };
            find(core)?;
            core.read(vec![notice])?;
            find(core)
        })
    }

    /// The notice and every older one.
    pub(crate) fn read_notices(&self, through: Uuid) -> Result<Json, Refusal> {
        self.act(|core| {
            let notices: Vec<_> = core.reports().iter().map(|note| note.id).collect();
            let from = notices.iter().position(|notice| *notice == through);
            core.read(notices[from.ok_or_else(unknown_notice)?..].to_vec())?;
            Ok(Json::object([("unread", core.unread().into())]))
        })
    }
}
