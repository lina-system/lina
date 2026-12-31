// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Takes a batch that a collector pushes, and keeps what the owner excludes.

use std::time::SystemTime;

use lina_channels::sdk::*;

use super::{Messengers, count, id, invalid, micros, room};
use crate::engine::Refusal;
use crate::http::Request;
use crate::json::Json;

impl Messengers {
    pub(super) fn batch(
        &self,
        request: &Request,
        body: impl FnOnce(usize) -> Result<Vec<u8>, Refusal>,
    ) -> Result<Json, Refusal> {
        let source = id(request, "source", SourceId::new)?;
        let source = source.ok_or_else(|| invalid("source is required"))?;
        let format = request.query("format").unwrap_or("plugin");
        if !["plugin", "discord", "imessage"].contains(&format) {
            return Err(invalid("format is plugin, discord or imessage"));
        }
        let body = body(MAX_BATCH_BYTES)?;
        let received = SystemTime::now();
        let now = micros(received);
        // Reading a large batch takes a while, so it does not hold the lock.
        // The store asks the policy again, which can have changed meanwhile.
        let policy = self.store().exclusions()?;
        let mut batch = match format {
            "discord" => read_discord_jsonl(&*body, &source, &policy, now),
            "imessage" => read_imessage_jsonl(&*body, &source, &policy, now),
            _ => read_plugin_batch(&*body, &source, &policy, now),
        };
        let (status, code) = match batch.status {
            PassStatus::Complete => ("complete", None),
            PassStatus::Partial(code) => ("partial", Some(code)),
            PassStatus::Failed(code) => ("failed", Some(code)),
        };
        // Whoever pushes a batch did not start from the stored cursor, so taking this one
        // could make a collector skip messages. The answer gives it back to the sender.
        let (cursor, excluded, rejected) = (batch.cursor.take(), batch.excluded, batch.rejected);
        let report = self.store().store_batch(batch, received)?;
        Ok(Json::object([
            ("source", source.as_str().into()),
            ("status", status.into()),
            ("code", code.map(PassCode::as_str).into()),
            ("cursor", cursor.into()),
            ("stored", count(report.stored)),
            ("revised", count(report.revised)),
            ("duplicate", count(report.duplicate)),
            ("excluded", count(excluded + report.excluded)),
            ("rejected", count(rejected)),
        ]))
    }

    pub(super) fn exclusions(&self) -> Result<Json, Refusal> {
        let policy = self.store().exclusions()?;
        let exclusions: Vec<_> = policy
            .exclusions()
            .map(|exclusion| match exclusion {
                Exclusion::Source(source) => {
                    Json::object([("source", source.as_str().into()), ("room", Json::Null)])
                }
                Exclusion::Room(key) => Json::object(room(&key)),
            })
            .collect();
        Ok(Json::object([("exclusions", exclusions.into())]))
    }

    pub(super) fn change(&self, exclude: bool, body: &[u8]) -> Result<Json, Refusal> {
        let bad = |message: &str| Refusal::new(400, "invalid_exclusion", message);
        let body = std::str::from_utf8(body).ok().and_then(Json::parse);
        let Some(Json::Object(fields)) = &body else {
            return Err(bad("a JSON object is required"));
        };
        // A misspelt room would exclude, or allow, the whole source.
        let (mut source, mut place) = (None, None);
        for (name, value) in fields {
            match (name.as_str(), value) {
                ("source", Json::Text(text)) => source = SourceId::new(text.as_str()).ok(),
                ("room", Json::Text(text)) => {
                    let room = RoomId::new(text.as_str());
                    place = Some(room.map_err(|error| bad(&error.to_string()))?);
                }
                ("room", Json::Null) => {}
                _ => return Err(bad("only a source and a room are taken")),
            }
        }
        let source = source.ok_or_else(|| bad("source is required"))?;
        let exclusion = match place {
            Some(room) => Exclusion::Room(RoomKey::new(source, room)),
            None => Exclusion::Source(source),
        };
        let mut store = self.store();
        let changed = if exclude {
            store.exclude(exclusion.clone())?
        } else {
            store.include(&exclusion)?
        };
        let policy = store.exclusions()?;
        let excluded = !match &exclusion {
            Exclusion::Source(source) => policy.allows_source(source),
            Exclusion::Room(room) => policy.allows(room),
        };
        Ok(Json::object([
            ("changed", changed.into()),
            ("excluded", excluded.into()),
        ]))
    }
}
