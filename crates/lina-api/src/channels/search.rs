// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What LINA reads from the messengers: the rooms, a search and the messages around one, for
//! the app, the commands and the agent.

use lina_channels::sdk::*;

use super::{Messengers, count, id, invalid, room};
use crate::backend::{Channels, Fault, Found};
use crate::engine::Refusal;
use crate::http::Request;
use crate::json::Json;

const SEARCH: usize = 100;
const AROUND: usize = 50;

fn number(request: &Request, name: &str, default: usize, most: usize) -> Result<usize, Refusal> {
    match request.query(name) {
        None => Ok(default),
        Some(text) => text
            .parse()
            .ok()
            .filter(|number| *number <= most)
            .ok_or_else(|| invalid(format!("{name} is a number up to {most}"))),
    }
}

fn time(request: &Request, name: &str) -> Result<Option<i64>, Refusal> {
    let given = request.query(name).map(str::parse);
    given
        .transpose()
        .map_err(|_| invalid(format!("{name} is a number of microseconds")))
}

fn message(stored: &StoredMessage) -> Json {
    let message = &stored.message;
    let attachments: Vec<_> = message
        .attachments
        .iter()
        .map(|file| {
            Json::object([
                ("name", file.name.as_str().into()),
                ("kind", file.kind.clone().into()),
                (
                    "size",
                    file.size.and_then(|size| i64::try_from(size).ok()).into(),
                ),
            ])
        })
        .collect();
    let [source, place] = room(&message.room);
    Json::object([
        ("id", message.uid().to_string().into()),
        source,
        place,
        ("room_name", message.room_name.clone().into()),
        (
            "author",
            Json::object([
                ("id", message.author.id.as_str().into()),
                ("name", message.author.name.clone().into()),
            ]),
        ),
        ("timestamp_us", message.timestamp_us.into()),
        ("edited_us", message.edited_us.into()),
        ("text", message.body.as_str().into()),
        ("attachments", attachments.into()),
    ])
}

fn messages(stored: &[StoredMessage]) -> Json {
    stored.iter().map(message).collect::<Vec<_>>().into()
}

/// Without it, a collector that stopped would look like a room where nobody writes.
fn incomplete(store: &Channels) -> Result<Json, Refusal> {
    let sources = store.incomplete()?.into_iter().map(|(source, code)| {
        Json::object([
            ("source", source.as_str().into()),
            ("code", code.as_str().into()),
        ])
    });
    Ok(sources.collect::<Vec<_>>().into())
}

impl Messengers {
    /// For the runtime, under the same exclusions as every other read.
    pub(crate) fn find(&self, query: SearchQuery) -> Result<Found, Fault> {
        let store = self.store();
        let page = store.search(&SearchQuery {
            limit: query.limit.min(SEARCH),
            ..query
        })?;
        let incomplete = store.incomplete()?.into_iter();
        Ok(Found {
            messages: page.messages.into_iter().map(|m| m.message).collect(),
            more: page.more,
            incomplete: incomplete.map(|(source, _)| source).collect(),
        })
    }

    pub(super) fn rooms(&self) -> Result<Json, Refusal> {
        let store = self.store();
        let rooms: Vec<_> = store
            .list_rooms()?
            .into_iter()
            .map(|summary| {
                let [source, place] = room(&summary.key);
                Json::object([
                    source,
                    place,
                    ("name", summary.name.into()),
                    ("messages", count(summary.messages)),
                    ("latest_us", summary.latest_us.into()),
                ])
            })
            .collect();
        Ok(Json::object([
            ("rooms", rooms.into()),
            ("incomplete", incomplete(&store)?),
        ]))
    }

    pub(super) fn search(&self, request: &Request) -> Result<Json, Refusal> {
        let source = id(request, "source", SourceId::new)?;
        let room = match (id(request, "room", RoomId::new)?, &source) {
            (None, _) => None,
            (Some(room), Some(source)) => Some(RoomKey::new(source.clone(), room)),
            (Some(_), None) => return Err(invalid("a room needs its source")),
        };
        let query = SearchQuery {
            text: request.query("text").unwrap_or_default().to_owned(),
            source,
            room,
            author: request.query("author").map(str::to_owned),
            since_us: time(request, "since_us")?,
            until_us: time(request, "until_us")?,
            limit: number(request, "limit", SearchQuery::default().limit, SEARCH)?,
        };
        let store = self.store();
        let page = store.search(&query)?;
        Ok(Json::object([
            ("messages", messages(&page.messages)),
            ("more", page.more.into()),
            ("incomplete", incomplete(&store)?),
        ]))
    }

    pub(super) fn context(&self, request: &Request) -> Result<Json, Refusal> {
        let uid = request.query("message").unwrap_or_default();
        let uid = uid
            .parse::<MessageUid>()
            .map_err(|_| invalid("message is the id of a message"))?;
        let before = number(request, "before", 5, AROUND)?;
        let after = number(request, "after", 5, AROUND)?;
        let context = self.store().room_context(&uid, before, after)?;
        // An excluded message is not told apart from one that was never there.
        let context =
            context.ok_or_else(|| Refusal::new(404, "unknown_message", "no such message"))?;
        Ok(Json::object([
            ("before", messages(&context.before)),
            ("message", message(&context.message)),
            ("after", messages(&context.after)),
        ]))
    }
}
