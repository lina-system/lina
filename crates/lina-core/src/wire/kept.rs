//! A session whose lines the core keeps. The engine holds nothing the core does not: every `line` and `rewrite` is
//! stored, in order, before any later report reaches the caller, so a caller that sees `settled` finds the rows of
//! its turn. An engine killed at any moment loses nothing it handed over.

use std::io;

use tokio::sync::mpsc;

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
    let (handle, mut inner) = pump::start(open, held, launch)?;
    let (outer, reports) = mpsc::unbounded_channel();
    let store = store.clone();
    let order = handle.ender();
    tokio::spawn(async move {
        let mut failed = None;
        while let Some(heard) = inner.recv().await {
            let heard = match heard {
                Report::End(end) => Report::End(failed.take().unwrap_or(end)),
                _ if failed.is_some() => continue,
                Report::Event(event) => match keep(&store, &session, rows, &event).await {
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
    Ok((handle, reports))
}

async fn keep(
    store: &Store,
    session: &Conversation,
    rows: Option<Rows>,
    event: &Event,
) -> Result<Fit, StoreError> {
    match event {
        Event::Line(line) => {
            store
                .scoped(&session.agent, async |transaction| {
                    lines::append(transaction, session, rows, line).await?;
                    Ok(Fit::Applied)
                })
                .await
        }
        Event::Rewrite { from, lines, size } => {
            store
                .scoped(&session.agent, async |transaction| {
                    lines::rewrite(transaction, session, rows, *from, lines, *size).await
                })
                .await
        }
        _ => Ok(Fit::Applied),
    }
}
