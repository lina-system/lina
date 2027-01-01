// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The settings and their history, as `contracts/openapi/platform.yaml` describes them.

use crate::digest::{hex, sha256};
use crate::engine::{Core, now};
use crate::json::Json;
use crate::settings::{spending, warnings};

fn named(rev: usize) -> Json {
    format!("r{rev}").into()
}

fn time(at: u64) -> Json {
    Json::Float(at as f64 / 1000.0)
}

/// The version of the contract's view and the time of the answer come first.
fn stamped<const N: usize>(fields: [(&str, Json); N]) -> Json {
    let view = Json::object([("version", Json::Int(1)), ("at", time(now()))]);
    let add = |view: Json, (name, value)| view.with(name, value);
    fields.into_iter().fold(view, add)
}

impl Core {
    /// Names the newest version. The web app reads the number from it. What the version holds is
    /// part of it, because a core that forgot everything counts from 0 again.
    pub(crate) fn settings_tag(&self) -> String {
        let (rev, agent) = (self.settings.len(), &self.config.agent);
        let held = format!("{agent}\n{}", self.document(rev));
        let hash = hex(&sha256(held.as_bytes()));
        format!("\"r{rev}-{}\"", &hash[..16])
    }

    pub(crate) fn settings_view(&self) -> Json {
        let rev = self.settings.len();
        let document = self.document(rev);
        stamped([
            ("revision", self.revision(rev)),
            ("spending", spending(&document)),
            ("warnings", warnings(&document).into()),
            ("settings", document),
            // Only the owner has the token of this core.
            ("writable", true.into()),
            ("lina_agent", self.config.agent.as_str().into()),
            ("errors", vec![].into()),
        ])
    }

    fn by(&self, rev: usize) -> Json {
        let Some(revision) = rev.checked_sub(1).and_then(|at| self.settings.get(at)) else {
            return Json::Null;
        };
        let kind = if revision.rolled_back {
            "rollback"
        } else {
            "app"
        };
        Json::object([
            ("kind", kind.into()),
            ("principal", self.config.owner.as_str().into()),
            ("device", revision.device.as_str().into()),
        ])
    }

    fn revision(&self, rev: usize) -> Json {
        let base = rev.checked_sub(1);
        let at = base.and_then(|at| self.settings.get(at));
        Json::object([
            ("id", named(rev)),
            ("at", at.map(|revision| time(revision.at)).into()),
            ("by", self.by(rev)),
            ("base", base.map(named).into()),
        ])
    }

    pub(crate) fn settings_written(&self, changes: Vec<Json>) -> Json {
        Json::object([
            ("ok", true.into()),
            ("revision", self.revision(self.settings.len())),
            ("changes", changes.into()),
        ])
    }

    /// The newest `limit` versions.
    pub(crate) fn settings_history(&self, limit: usize) -> Json {
        let lines = self.settings.iter().enumerate().rev().take(limit);
        let lines: Vec<_> = lines
            .map(|(before, revision)| {
                let line = Json::object([
                    ("rev", named(before + 1)),
                    ("at", time(revision.at)),
                    ("by", self.by(before + 1)),
                    ("base", named(before)),
                    ("changes", revision.changes.clone().into()),
                ]);
                if revision.rolled_back {
                    line.with("rollback_of", named(before))
                } else {
                    line
                }
            })
            .collect();
        stamped([("revisions", lines.into())])
    }

    pub(crate) fn settings_revision(&self, rev: usize) -> Option<Json> {
        (rev <= self.settings.len()).then(|| {
            stamped([
                ("revision", self.revision(rev)),
                ("settings", self.document(rev)),
            ])
        })
    }
}
