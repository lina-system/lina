//! The events socket of `ChangeMessage` in docs/api/board-client.yaml: the talk change appended when a turn ends, and
//! the loop that sends a socket the changes after its cursor, which is the last `seq` it was sent.

use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use serde::Serialize;
use tokio::time::{self, Instant};

use crate::store::{AgentId, EventRow, Store, StoreError, Transaction};
use crate::turn;

/// Appends wait for each other until commit, so `seq` order is commit order and a reader never skips a row.
pub(crate) const LOCK: &str = "SELECT pg_advisory_xact_lock(hashtextextended('memory.events', 0))";

const APPEND: &str = "INSERT INTO memory.events (source, kind, id) VALUES ('talk', 'message', $1)";

/// An idle socket gets an empty batch this often, so idle limits on the way do not close it.
const IDLE: Duration = Duration::from_secs(3);
/// The contract sends a batch at most this often, so changes close together go in one batch.
const GAP: Duration = Duration::from_millis(300);

#[derive(Serialize)]
#[serde(untagged)]
enum ChangeMessage<'a> {
    Batch {
        cursor: String,
        events: &'a [EventRow],
    },
    Resync {
        cursor: String,
        resync: bool,
    },
}

/// Records that the agent's app conversation changed; call it in the transaction that ends a turn.
pub async fn append(transaction: &Transaction<'_>, agent: &AgentId) -> Result<(), StoreError> {
    transaction.execute(LOCK, &[]).await?;
    transaction.execute(APPEND, &[&agent.as_str()]).await?;
    Ok(())
}

/// Serves one socket until the client leaves, a send fails or the store fails; the client then reconnects with its
/// cursor.
pub async fn stream(mut socket: WebSocket, store: &Store, since: Option<String>) {
    // Before the first read, so a change appended between that read and the wait still wakes this socket.
    let mut wake = store.subscribe();
    let Some(mut cursor) = first(&mut socket, store, since).await else {
        return;
    };
    let mut sent = Instant::now();
    loop {
        tokio::select! {
            _ = wake.changed() => {}
            () = time::sleep_until(sent + IDLE) => {}
            message = socket.recv() => match message {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => continue,
            },
        }
        // After the select, so a client message cannot cancel the hold of a wake already taken.
        time::sleep_until(sent + GAP).await;
        let Some(after) = send_after(&mut socket, store, cursor).await else {
            return;
        };
        cursor = after;
        sent = Instant::now();
    }
}

/// Sends the first message and returns the cursor: with no `since` an empty batch at the last `seq`, with a `since`
/// the store can read the changes after it, and with any other `since` one resync at the last `seq`.
async fn first(socket: &mut WebSocket, store: &Store, since: Option<String>) -> Option<i64> {
    let last = read(store.last_event().await)?;
    let message = match since.map(|since| since.parse::<i64>()) {
        Some(Ok(since)) if (0..=last).contains(&since) => {
            return send_after(socket, store, since).await;
        }
        None => ChangeMessage::Batch {
            cursor: last.to_string(),
            events: &[],
        },
        Some(_) => ChangeMessage::Resync {
            cursor: last.to_string(),
            resync: true,
        },
    };
    send(socket, &message).await?;
    Some(last)
}

/// Sends the changes after `cursor` as one batch, empty when there are none, and returns the new cursor.
async fn send_after(socket: &mut WebSocket, store: &Store, cursor: i64) -> Option<i64> {
    let events = read(store.events_after(cursor).await)?;
    let cursor = events.last().map_or(cursor, |event| event.seq);
    let message = ChangeMessage::Batch {
        cursor: cursor.to_string(),
        events: &events,
    };
    send(socket, &message).await?;
    Some(cursor)
}

/// A store error goes to stderr and ends the socket.
fn read<T>(result: Result<T, StoreError>) -> Option<T> {
    result.map_err(|error| turn::report(&error)).ok()
}

async fn send(socket: &mut WebSocket, message: &ChangeMessage<'_>) -> Option<()> {
    let text = serde_json::to_string(message).expect("a change message serializes");
    socket.send(Message::text(text)).await.ok()
}
