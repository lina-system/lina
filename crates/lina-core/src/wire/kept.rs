//! A session whose lines the core keeps. The engine holds nothing the core does not: every `line` and `rewrite` is
//! stored, in order, before any later report reaches the caller, so a caller that sees `settled` finds the rows of
//! its turn. An engine killed at any moment loses nothing it handed over. A line not stored a second after a stop is
//! not kept, nor anything after it, so the stop ends the session whatever the store does; a line whose commit was
//! already sent may still be kept. A session nothing reopens ([`start_fresh`]) keeps the message rows its lines say
//! and not the lines.

use std::io;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::frame::Open;
use super::lines::{self, Conversation, Fit, Rows};
use super::pump::{self, Handle, Launch, Report};
use super::session::{End, Event};
use crate::store::{Store, StoreError, report};

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the engine did not start: {0}")]
    Launch(#[from] io::Error),
}

/// Starts the engine for `session`, sending it the lines the store holds. A `rewrite` that does not fit the stored
/// lines ends the session with `size`, and a line that cannot be stored with `store`; the engine is killed as at
/// every end, and the events that came after are dropped. The message rows the lines say belong to `rows`, the turn
/// the caller runs in the session, when it runs one.
pub async fn start(
    store: &Store,
    session: Conversation,
    rows: Option<Rows>,
    open: Open,
    launch: Launch,
) -> Result<(Handle, mpsc::UnboundedReceiver<Report>), StartError> {
    let held = store
        .scoped(&session.agent, async |transaction| {
            lines::read(transaction, &session).await
        })
        .await?;
    let (handle, inner) = pump::start(open, held, launch)?;
    Ok(relay(store, session, rows, Keeps::Lines, handle, inner))
}

/// Starts the engine for a session nothing will reopen: it is sent no stored line, none of its lines is stored, and
/// the message rows they say still are, as [`start`] writes them.
pub fn start_fresh(
    store: &Store,
    session: Conversation,
    rows: Rows,
    open: Open,
    launch: Launch,
) -> Result<(Handle, mpsc::UnboundedReceiver<Report>), StartError> {
    let (handle, inner) = pump::start(open, Vec::new(), launch)?;
    Ok(relay(
        store,
        session,
        Some(rows),
        Keeps::Rows,
        handle,
        inner,
    ))
}

/// What the core stores of a session's lines.
#[derive(Clone, Copy)]
enum Keeps {
    /// The lines, which a reopened session is sent, and the message rows they say.
    Lines,
    /// The message rows alone.
    Rows,
}

/// Hands on what the session reports, each line's keeping done first.
fn relay(
    store: &Store,
    session: Conversation,
    rows: Option<Rows>,
    keeps: Keeps,
    handle: Handle,
    mut inner: mpsc::UnboundedReceiver<Report>,
) -> (Handle, mpsc::UnboundedReceiver<Report>) {
    let (outer, reports) = mpsc::unbounded_channel();
    let store = store.clone();
    let order = handle.ender();
    let mut stopped = handle.stopped();
    let mut cut_at = None;
    tokio::spawn(async move {
        let mut failed = None;
        while let Some(heard) = inner.recv().await {
            let heard = match heard {
                Report::End(end) => Report::End(failed.take().unwrap_or(end)),
                _ if failed.is_some() => continue,
                Report::Event(event) => match tokio::select! {
                    kept = keep(&store, &session, rows, keeps, &event) => kept,
                    // Dropping the write cancels it with its connection; what the session said after it goes too, so
                    // the kept lines stay a beginning of the session, as when the engine is killed.
                    () = cut(&mut stopped, &mut cut_at) => {
                        eprintln!("lina-core: a line the store held past a stop is not kept");
                        failed = Some(End::Store);
                        order.end(End::Store);
                        continue;
                    }
                } {
                    Ok(Fit::Applied) => Report::Event(event),
                    Ok(Fit::Size) => {
                        failed = Some(End::Size);
                        order.end(End::Size);
                        continue;
                    }
                    Err(error) => {
                        report(&error);
                        failed = Some(End::Store);
                        order.end(End::Store);
                        continue;
                    }
                },
            };
            // The lines still to come are the session's: with no one reading, the session ends and they are stored.
            if outer.send(heard).is_err() {
                order.end(End::Closed);
            }
        }
    });
    (handle, reports)
}

/// How long a line may wait for the store after the caller's stop.
const STOPPED_KEEP: Duration = Duration::from_secs(1);

/// Resolves [`STOPPED_KEEP`] after the caller's stop, the same moment for every line, so a stop ends the session
/// whatever the store does.
async fn cut(stopped: &mut watch::Receiver<bool>, at: &mut Option<Instant>) {
    if stopped.wait_for(|stopped| *stopped).await.is_err() {
        std::future::pending::<()>().await;
    }
    let at = *at.get_or_insert_with(|| Instant::now() + STOPPED_KEEP);
    tokio::time::sleep_until(at).await;
}

async fn keep(
    store: &Store,
    session: &Conversation,
    rows: Option<Rows>,
    keeps: Keeps,
    event: &Event,
) -> Result<Fit, StoreError> {
    if !matches!(event, Event::Line(_) | Event::Rewrite { .. }) {
        return Ok(Fit::Applied);
    }
    store
        .scoped(&session.agent, async |transaction| {
            match (keeps, event) {
                (Keeps::Lines, Event::Line(line)) => {
                    lines::append(transaction, session, rows, line).await?;
                }
                (Keeps::Lines, Event::Rewrite { from, lines, size }) => {
                    return lines::rewrite(transaction, session, rows, *from, lines, *size).await;
                }
                (Keeps::Rows, Event::Line(line)) => {
                    lines::derived(transaction, session, rows, std::slice::from_ref(line)).await?;
                }
                // With no stored line there is nothing to fit: the rewrite's lines say their rows and no more.
                (Keeps::Rows, Event::Rewrite { lines, .. }) => {
                    lines::derived(transaction, session, rows, lines).await?;
                }
                _ => {}
            }
            Ok(Fit::Applied)
        })
        .await
}
