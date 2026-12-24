use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use tokio_postgres::Client;

use super::{Event, ReadError, store_error};
use crate::channels::intake::ChannelMessage;

const PREFIX: &str = "cancelled occurrence: ";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Cancellation {
    pub series: String,
    pub start: String,
}

impl Cancellation {
    pub fn label(&self) -> String {
        format!("{PREFIX}{}", self.start)
    }
}

pub(super) struct Change {
    pub message: ChannelMessage,
    pub cancellation: Option<Cancellation>,
}

// A sync can return just the exception. Refresh the existing series in the same intake
// batch so opening its original reference also shows the cancelled start.
pub(super) async fn apply(
    owner: &Client,
    room: Option<i64>,
    calendar: &str,
    changes: Vec<Change>,
    cancellations: &mut BTreeMap<String, Cancellation>,
) -> Result<Vec<ChannelMessage>, ReadError> {
    let mut refresh = BTreeSet::new();
    let mut messages = Vec::with_capacity(changes.len());
    for Change {
        message,
        cancellation,
    } in changes
    {
        if let Some(old) = cancellations.remove(&message.id) {
            refresh.insert(old.series);
        }
        if let Some(exception) = cancellation {
            refresh.insert(exception.series.clone());
            cancellations.insert(message.id.clone(), exception);
        }
        messages.push(message);
    }
    for message in &messages {
        refresh.remove(&message.id);
    }
    if let Some(room) = room
        && !refresh.is_empty()
    {
        let keys: Vec<_> = refresh.into_iter().collect();
        let rows = owner
            .query(
                "SELECT key, ts, text FROM channels.messages WHERE room_id = $1 AND key = ANY($2)
             AND text NOT IN ('cancelled', 'unavailable')",
                &[&room, &keys],
            )
            .await
            .map_err(store_error)?;
        for row in rows {
            let ts = DateTime::from(row.get::<_, SystemTime>(1));
            messages.push(Event::row(calendar, row.get(0), ts, row.get(2)));
        }
    }
    let mut by_series = BTreeMap::<&str, BTreeSet<&str>>::new();
    for exception in cancellations.values() {
        by_series
            .entry(&exception.series)
            .or_default()
            .insert(&exception.start);
    }
    for message in &mut messages {
        // Only the generated block immediately after the time range belongs to the reader.
        let Some((range, mut body)) = message.text.split_once('\n') else {
            continue;
        };
        let starts = by_series.get(message.id.as_str());
        if starts.is_none() && !body.starts_with(PREFIX) {
            continue;
        }
        while let Some(previous) = body.strip_prefix(PREFIX) {
            body = previous.split_once('\n').map_or("", |(_, rest)| rest);
        }
        let mut text = format!("{range}\n");
        for start in starts.into_iter().flatten() {
            text.push_str(PREFIX);
            text.push_str(start);
            text.push('\n');
        }
        text.push_str(body);
        message.text = text;
    }
    Ok(messages)
}
