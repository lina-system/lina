// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The messenger routes. The store applies the exclusions to every read and every
//! batch, under one lock, so an exclusion holds for whatever comes after its answer.
//!
//! [`collect`] and [`ingest`] bring messages in and keep the exclusions. Psyche's messenger
//! contract replaces them (decision 0038). [`search`] is how LINA reads the messages, and it
//! stays. Neither side calls the other.

use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use lina_channels::sdk::{InvalidId, RoomKey};

use crate::backend::Channels;
use crate::engine::Refusal;
use crate::http::Request;
use crate::json::Json;

mod collect;
mod ingest;
mod search;
pub use collect::{Collected, Collector, Collectors};

const EXCLUSION_BODY: usize = 64 * 1024;

fn micros(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as i64)
}

pub(crate) struct Messengers(Mutex<Channels>);

fn invalid(message: impl Into<String>) -> Refusal {
    Refusal::new(400, "invalid_query", message)
}

/// The query names `name` with an id, or not at all.
fn id<T>(
    request: &Request,
    name: &str,
    new: fn(String) -> Result<T, InvalidId>,
) -> Result<Option<T>, Refusal> {
    let given = request.query(name).map(|text| new(text.to_owned()));
    given
        .transpose()
        .map_err(|error| invalid(format!("{name}: {error}")))
}

fn room(room: &RoomKey) -> [(&'static str, Json); 2] {
    [
        ("source", room.source.as_str().into()),
        ("room", room.room.as_str().into()),
    ]
}

fn count(number: u64) -> Json {
    Json::Int(number as i64)
}

impl Messengers {
    pub(crate) fn new(store: Channels) -> Self {
        Self(Mutex::new(store))
    }

    fn store(&self) -> MutexGuard<'_, Channels> {
        self.0.lock().expect("messengers")
    }

    /// `body` reads the body up to a limit. `None` when there is no such route.
    pub(crate) fn answer(
        &self,
        request: &Request,
        path: &[&str],
        body: impl FnOnce(usize) -> Result<Vec<u8>, Refusal>,
    ) -> Option<Result<Json, Refusal>> {
        let (method, answer): (_, &dyn Fn() -> _) = match path {
            ["rooms"] => ("GET", &|| self.rooms()),
            ["messages"] => ("GET", &|| self.search(request)),
            ["context"] => ("GET", &|| self.context(request)),
            ["exclusions"] => ("GET", &|| self.exclusions()),
            ["batches" | "exclude" | "allow"] => {
                return Some(request.expect("POST").and_then(|()| match path {
                    ["batches"] => self.batch(request, body),
                    _ => self.change(path == ["exclude"], &body(EXCLUSION_BODY)?),
                }));
            }
            _ => return None,
        };
        Some(request.expect(method).and_then(|()| answer()))
    }
}
