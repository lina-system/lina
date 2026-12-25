//! Talk change events (`ChangeMessage` in contracts/openapi/platform.yaml) and WebSocket stream.

use std::collections::HashSet;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, close_code};
use serde::Serialize;
use tokio::sync::watch;
use tokio::time::{self, Instant};

use crate::permissions::{self, PairingId};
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
/// How often an open socket looks again at the rights of its device: no event says that a device was renamed or signed in
/// to another account, or that a failed lookup works again.
const RIGHTS: Duration = Duration::from_secs(15);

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

/// Appends the event of a person's message that was just stored, in a transaction of its own. Nothing waits for it: the
/// append can wait for LOCK or fail, and neither may hold up or fail the message's turn, whose end appends another.
/// One at a time, so that those that wait for LOCK never use up the store's connections.
pub(crate) fn announce(store: &Store, agent: &AgentId) {
    let (store, agent) = (store.clone(), agent.clone());
    tokio::spawn(async move {
        let _alone = store.announcing.lock().await;
        if let Err(error) = store
            .scoped(&agent, async |tx| append(tx, &agent).await)
            .await
        {
            store::report(&error);
        }
    });
}

/// `rights` is what the device's reads depend on, or None while that cannot be found out.
pub async fn stream<R: Future<Output = Option<String>> + Send>(
    mut socket: WebSocket,
    store: &Store,
    boot: &str,
    since: Option<String>,
    mut revoked: Option<Revocation>,
    rights: impl Fn() -> R,
) {
    if revoked.as_ref().is_some_and(Revocation::is_revoked) {
        close_revoked(&mut socket).await;
        return;
    }
    // Subscribe before the first read so changes between that read and the wait still wake this socket.
    let mut wake = store.subscribe();
    let mut reader = reader_of(boot, rights().await.as_deref().unwrap_or("-unknown"));
    let Some(mut cursor) = first(&mut socket, store, &reader, since, revoked.as_ref()).await else {
        return;
    };
    let mut sent = Instant::now();
    let mut looked = sent;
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
        if looked.elapsed() >= RIGHTS {
            let now = tokio::select! {
                biased;
                () = wait_revoked(&mut revoked) => {
                    close_revoked(&mut socket).await;
                    return;
                }
                now = rights() => now,
            };
            looked = Instant::now();
            // A failed look says nothing about the device, so what it was told stands until one works.
            if let Some(now) = now.map(|rights| reader_of(boot, &rights))
                && now != reader
            {
                let since = Some(format_cursor(&reader, cursor));
                reader = now;
                let Some(last) = first(&mut socket, store, &reader, since, revoked.as_ref()).await
                else {
                    return;
                };
                cursor = last;
                sent = Instant::now();
                continue;
            }
        }
        let Some(after) = send_after(&mut socket, store, &reader, cursor, revoked.as_ref()).await
        else {
            return;
        };
        cursor = after;
        sent = Instant::now();
    }
}

/// The first part of a cursor. What a device reads depends on its rights (the answers a card accepts), so a cursor taken
/// under other rights is unknown here and its client reloads.
fn reader_of(boot: &str, rights: &str) -> String {
    format!("{boot}{rights}")
}

fn format_cursor(boot: &str, seq: i64) -> String {
    format!("{boot}.{seq}")
}

fn parse_cursor(since: &str, boot: &str) -> Option<i64> {
    let (given, seq) = since.split_once('.')?;
    if given != boot || !seq.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    seq.parse().ok()
}

async fn first(
    socket: &mut WebSocket,
    store: &Store,
    boot: &str,
    since: Option<String>,
    revoked: Option<&Revocation>,
) -> Option<i64> {
    let last = ok(store.last_event().await)?;
    let msg = match since.as_deref() {
        Some(since) => match parse_cursor(since, boot) {
            Some(s) if (0..=last).contains(&s) && last - s <= BACKLOG => {
                return send_after(socket, store, boot, s, revoked).await;
            }
            _ => ChangeMessage::Resync {
                cursor: format_cursor(boot, last),
                resync: true,
            },
        },
        None => ChangeMessage::Batch {
            cursor: format_cursor(boot, last),
            events: &[],
        },
    };
    if revoked.is_some() && !still_active(store, revoked).await? {
        close_revoked(socket).await;
        return None;
    }
    send(socket, &msg, revoked).await?;
    Some(last)
}

async fn send_after(
    socket: &mut WebSocket,
    store: &Store,
    boot: &str,
    cursor: i64,
    revoked: Option<&Revocation>,
) -> Option<i64> {
    let mut events = ok(store.events_after(cursor).await)?;
    if !events.is_empty() && revoked.is_some() && !still_active(store, revoked).await? {
        close_revoked(socket).await;
        return None;
    }
    let cursor = events.last().map_or(cursor, |e| e.seq);
    // An order that changed no setting (`settings::keep_order`) is nothing for a client to read again.
    events.retain(|e| (e.source.as_str(), e.kind.as_str()) != ("settings", "ordered"));
    send(
        socket,
        &ChangeMessage::Batch {
            cursor: format_cursor(boot, cursor),
            events: &events,
        },
        revoked,
    )
    .await?;
    Some(cursor)
}

async fn still_active(store: &Store, revoked: Option<&Revocation>) -> Option<bool> {
    let Some(rev) = revoked else {
        return Some(true);
    };
    if rev.is_revoked() {
        return Some(false);
    }
    // Use shared_quiet so checking revocation never wakes this stream again.
    ok(store
        .shared_quiet(async |tx| permissions::pairing_still_active(tx, rev.pairing).await)
        .await)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cursor_accepts_only_current_boot_and_decimal_seq() {
        assert_eq!(parse_cursor("boot1.0", "boot1"), Some(0));
        assert_eq!(parse_cursor("boot1.42", "boot1"), Some(42));
        for rejected in [
            "boot2.42",
            "42",
            "0",
            "abc",
            "boot1.",
            "boot1.+1",
            "boot1.-1",
            "boot1.1.2",
            "boot1.99999999999999999999999999",
            ".42",
        ] {
            assert_eq!(parse_cursor(rejected, "boot1"), None, "{rejected}");
        }
    }
}
