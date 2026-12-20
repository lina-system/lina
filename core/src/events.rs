//! Talk change events (`ChangeMessage` in contracts/openapi/platform.yaml) and WebSocket stream.

use std::collections::HashSet;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use serde::Serialize;
use tokio::sync::watch;
use tokio::time::{self, Instant};

use crate::permissions::PairingId;
use crate::store::{self, AgentId, EventRow, Store, StoreError, Transaction};

/// Appends wait for each other until commit, so `seq` order is commit order and a reader never skips a row.
pub(crate) const LOCK: &str = "SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))";
const APPEND: &str = "INSERT INTO public.events (source, kind, id) VALUES ('talk', 'message', $1)";
/// An idle socket gets an empty batch this often, so idle limits on the way do not close it.
const IDLE: Duration = Duration::from_secs(3);
/// The contract sends a batch at most this often, so changes close together go in one batch.
const GAP: Duration = Duration::from_millis(300);
/// A client further behind than this many events reloads a snapshot (`resync`) instead of replaying them all
/// (ARCHITECTURE.md, concurrency and failure recovery).
const BACKLOG: i64 = 500;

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

pub(crate) struct Revocation {
    pairing: PairingId,
    watch: watch::Receiver<HashSet<PairingId>>,
}

impl Revocation {
    pub(crate) fn new(pairing: PairingId, watch: watch::Receiver<HashSet<PairingId>>) -> Self {
        Self { pairing, watch }
    }

    pub(crate) fn is_revoked(&self) -> bool {
        self.watch.borrow().contains(&self.pairing)
    }

    pub(crate) async fn wait(&mut self) {
        if self
            .watch
            .wait_for(|set| set.contains(&self.pairing))
            .await
            .is_err()
        {
            std::future::pending::<()>().await;
        }
    }
}

pub(crate) async fn wait_revoked(revoked: &mut Option<Revocation>) {
    match revoked {
        Some(rev) => rev.wait().await,
        None => std::future::pending().await,
    }
}

pub async fn append(tx: &Transaction<'_>, agent: &AgentId) -> Result<(), StoreError> {
    tx.execute(LOCK, &[]).await?;
    tx.execute(APPEND, &[&agent.as_str()]).await?;
    Ok(())
}

pub async fn stream(
    mut socket: WebSocket,
    store: &Store,
    since: Option<String>,
    mut revoked: Option<Revocation>,
) {
    if revoked.as_ref().is_some_and(Revocation::is_revoked) {
        close_revoked(&mut socket).await;
        return;
    }
    // Subscribe before the first read so changes between that read and the wait still wake this socket.
    let mut wake = store.subscribe();
    let Some(mut cursor) = first(&mut socket, store, since, revoked.as_ref()).await else {
        return;
    };
    let mut sent = Instant::now();
    loop {
        tokio::select! {
            biased;
            () = wait_revoked(&mut revoked) => {
                close_revoked(&mut socket).await;
                return;
            }
            _ = wake.changed() => {}
            () = time::sleep_until(sent + IDLE) => {}
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => continue,
            },
        }
        // Hold after select so client messages cannot cancel a taken wake.
        tokio::select! {
            biased;
            () = wait_revoked(&mut revoked) => {
                close_revoked(&mut socket).await;
                return;
            }
            () = time::sleep_until(sent + GAP) => {}
        }
        let Some(after) = send_after(&mut socket, store, cursor, revoked.as_ref()).await else {
            return;
        };
        cursor = after;
        sent = Instant::now();
    }
}

async fn first(
    socket: &mut WebSocket,
    store: &Store,
    since: Option<String>,
    revoked: Option<&Revocation>,
) -> Option<i64> {
    let last = ok(store.last_event().await)?;
    let msg = match since.map(|s| s.parse::<i64>()) {
        Some(Ok(s)) if (0..=last).contains(&s) && last - s <= BACKLOG => {
            return send_after(socket, store, s, revoked).await;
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
    send(socket, &msg, revoked).await?;
    Some(last)
}

async fn send_after(
    socket: &mut WebSocket,
    store: &Store,
    cursor: i64,
    revoked: Option<&Revocation>,
) -> Option<i64> {
    let events = ok(store.events_after(cursor).await)?;
    let cursor = events.last().map_or(cursor, |e| e.seq);
    send(
        socket,
        &ChangeMessage::Batch {
            cursor: cursor.to_string(),
            events: &events,
        },
        revoked,
    )
    .await?;
    Some(cursor)
}

fn ok<T>(result: Result<T, StoreError>) -> Option<T> {
    result.map_err(|e| store::report(&e)).ok()
}

async fn close_revoked(socket: &mut WebSocket) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code: close_code::POLICY,
            reason: "pairing removed".into(),
        })))
        .await;
}

async fn send(
    socket: &mut WebSocket,
    message: &ChangeMessage<'_>,
    revoked: Option<&Revocation>,
) -> Option<()> {
    if revoked.is_some_and(Revocation::is_revoked) {
        close_revoked(socket).await;
        return None;
    }
    let text = serde_json::to_string(message).expect("a change message serializes");
    socket.send(Message::text(text)).await.ok()
}
