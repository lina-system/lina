mod event;
mod exceptions;

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use reqwest::{StatusCode, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

use super::{REQUEST_TIMEOUT, ReadError, left_out};
use crate::memory::keep::channels::ChannelMessage;
use crate::permissions::secrets::Secret;
use event::Event;
use exceptions::{Cancellation, Change};

pub const DEFAULT_API: &str = "https://www.googleapis.com";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CalendarState {
    calendar: Option<[u8; 32]>,
    completed: Option<Checkpoint>,
    drain: Option<Drain>,
    last_gap: Option<Gap>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cancellations: BTreeMap<String, Cancellation>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Checkpoint {
    sync: String,
    started: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Drain {
    started: i64,
    // A 410 on the last call leaves a snapshot pending before its first page.
    page: Option<String>,
    // An expired sync token requires a fresh snapshot. Only its final page proves which rows vanished.
    missing: Option<BTreeSet<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Gap {
    pub after: i64,
    pub before: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Coverage {
    pub through: Option<i64>,
    pub in_progress_since: Option<i64>,
    pub last_gap: Option<Gap>,
}

impl CalendarState {
    /// Conservative bounds on change history, in Unix seconds. A page read alone proves no new interval.
    pub fn coverage(&self, calendar: &str) -> Option<Coverage> {
        (self.calendar? == calendar_key(calendar)).then(|| Coverage {
            through: self.completed.as_ref().map(|c| c.started),
            in_progress_since: self.drain.as_ref().map(|d| d.started),
            last_gap: self.last_gap.clone(),
        })
    }
}

fn calendar_key(calendar: &str) -> [u8; 32] {
    Sha256::digest(calendar.as_bytes()).into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Events {
    kind: String,
    time_zone: String,
    items: Vec<Event>,
    next_page_token: Option<String>,
    next_sync_token: Option<String>,
}

enum Next {
    Page(String),
    Complete(String),
}

struct Page {
    changes: Vec<Change>,
    next: Next,
}

struct Reader<'a> {
    calendar: &'a str,
    token: &'a Secret,
    url: Url,
    client: reqwest::Client,
}

impl<'a> Reader<'a> {
    fn new(base: &str, token: &'a Secret, calendar: &'a str) -> Result<Self, ReadError> {
        let invalid = || ReadError::Failed {
            code: "config_error",
            detail: "expected a specific calendar ID".to_owned(),
        };
        if !crate::settings::is_calendar_id(calendar) {
            return Err(invalid());
        }
        let mut url = Url::parse(base).map_err(|_| invalid())?;
        url.path_segments_mut()
            .map_err(|_| invalid())?
            .pop_if_empty()
            .extend(["calendar", "v3", "calendars", calendar, "events"]);
        let client = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(ReadError::transport)?;
        Ok(Self {
            calendar,
            token,
            url,
            client,
        })
    }

    async fn list(
        &self,
        limit: usize,
        sync: Option<&str>,
        page: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Option<Page>, ReadError> {
        let mut url = self.url.clone();
        url.query_pairs_mut()
            .append_pair("maxResults", &limit.to_string())
            .append_pair("showDeleted", "true");
        if let Some(sync) = sync {
            url.query_pairs_mut().append_pair("syncToken", sync);
        }
        if let Some(page) = page {
            url.query_pairs_mut().append_pair("pageToken", page);
        }
        let response = self
            .client
            .get(url)
            .bearer_auth(self.token.open())
            .send()
            .await
            .map_err(ReadError::transport)?;
        if response.status() == StatusCode::GONE && (sync.is_some() || page.is_some()) {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(ReadError::from_status(response.status()));
        }
        let events: Events = response
            .json()
            .await
            .map_err(|_| ReadError::decode("invalid event list"))?;
        if events.kind != "calendar#events" {
            return Err(ReadError::decode("expected event list"));
        }
        let zone = events
            .time_zone
            .parse::<Tz>()
            .map_err(|_| ReadError::decode("invalid calendar zone"))?;
        let next = match (events.next_page_token, events.next_sync_token) {
            (Some(p), None) if !p.trim().is_empty() && Some(p.as_str()) != page => Next::Page(p),
            (None, Some(s)) if !s.trim().is_empty() => Next::Complete(s),
            _ => return Err(ReadError::decode("invalid calendar continuation")),
        };
        let changes = events
            .items
            .into_iter()
            .map(|e| e.message(self.calendar, zone, now))
            .collect::<Result<_, _>>()?;
        Ok(Some(Page { changes, next }))
    }
}

pub async fn probe(
    base: &str,
    token: &Secret,
    calendar: &str,
    now: DateTime<Utc>,
) -> Result<(), ReadError> {
    Reader::new(base, token, calendar)?
        .list(1, None, None, now)
        .await?;
    Ok(())
}

fn store_error(_: tokio_postgres::Error) -> ReadError {
    ReadError::Failed {
        code: "store_error",
        detail: "calendar room lookup failed".to_owned(),
    }
}

fn excluded() -> ReadError {
    ReadError::Failed {
        code: "left_out",
        detail: "calendar excluded".to_owned(),
    }
}

async fn existing(owner: &Client, room: Option<i64>) -> Result<BTreeSet<String>, ReadError> {
    let rows = owner
        .query(
            "SELECT key FROM memory.channel_messages WHERE room_id = $1 AND text NOT IN ('cancelled', 'unavailable')",
            &[&room],
        )
        .await
        .map_err(store_error)?;
    Ok(rows.into_iter().map(|row| row.get(0)).collect())
}

pub async fn read_pass(
    base: &str,
    token: &Secret,
    calendar: &str,
    owner: &Client,
    state: &mut CalendarState,
    max_calls: usize,
    now: DateTime<Utc>,
) -> Result<Vec<ChannelMessage>, ReadError> {
    let reader = Reader::new(base, token, calendar)?;
    let room = owner
        .query_opt(
            "SELECT r.room_id, r.left_out FROM memory.channel_rooms r
        JOIN memory.channel_accounts a USING (account_id)
        WHERE a.channel = 'calendar' AND a.key = $1 AND r.key = $1",
            &[&calendar],
        )
        .await
        .map_err(store_error)?;
    if room.as_ref().is_some_and(|r| r.get::<_, bool>(1)) {
        return Err(excluded());
    }
    let room = room.map(|r| r.get(0));
    let key = calendar_key(calendar);
    let previous = (state.calendar == Some(key)).then_some(&*state);
    let completed = previous.and_then(|s| s.completed.as_ref());
    let drain = previous.and_then(|s| s.drain.as_ref());
    let mut started = drain
        .filter(|d| d.page.is_some())
        .map_or(now.timestamp(), |d| d.started);
    let mut missing = match drain {
        Some(d) => d.missing.clone(),
        None if completed.is_none() => Some(existing(owner, room).await?),
        None => None,
    };
    let mut page = drain.and_then(|d| d.page.clone());
    let mut changes = Vec::new();
    let mut checkpoint = None;
    let mut gap = previous.and_then(|s| s.last_gap.clone());
    for _ in 0..max_calls {
        // The owner may have left it out while the page before was read.
        if left_out(owner, "calendar", None, calendar).await? {
            return Err(excluded());
        }
        let sync = completed
            .filter(|_| missing.is_none())
            .map(|c| c.sync.as_str());
        let Some(batch) = reader.list(100, sync, page.as_deref(), now).await? else {
            changes.clear();
            page = None;
            missing = Some(existing(owner, room).await?);
            started = now.timestamp();
            continue;
        };
        if let Some(ids) = &mut missing {
            for change in &batch.changes {
                ids.remove(&change.message.id);
            }
        }
        changes.extend(batch.changes);
        match batch.next {
            Next::Page(p) => page = Some(p),
            Next::Complete(sync) => {
                if let Some(ids) = missing.take() {
                    if let Some(c) = completed {
                        gap = Some(Gap {
                            after: c.started,
                            before: started,
                        });
                    }
                    for id in ids {
                        changes.push(Event::missing_from_snapshot(calendar, id));
                    }
                }
                checkpoint = Some(Checkpoint { sync, started });
                break;
            }
        }
    }
    if max_calls == 0 {
        return Err(ReadError::Failed {
            code: "read_incomplete",
            detail: "no event page read".to_owned(),
        });
    }
    let drain = checkpoint.is_none().then_some(Drain {
        started,
        page,
        missing,
    });
    let mut cancellations = previous
        .map(|s| s.cancellations.clone())
        .unwrap_or_default();
    let messages = exceptions::apply(owner, room, calendar, changes, &mut cancellations).await?;
    *state = CalendarState {
        calendar: Some(key),
        completed: checkpoint.or_else(|| completed.cloned()),
        drain,
        last_gap: gap,
        cancellations,
    };
    Ok(messages)
}
