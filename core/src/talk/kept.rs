//! A session whose lines the core keeps: every `line` and `rewrite` is persisted in order before later reports
//! reach the caller. A line stalled past [`STOPPED_KEEP`] after a stop is dropped with anything after it so a stalled
//! store never holds up a stop. After [`Handle::stop_to_sent`] it passes no more pieces and cuts each answer's line to
//! what it passed of that answer before [`Event::Stopped`] before the line is kept. [`start_fresh`] keeps derived
//! message rows only.

use std::collections::HashMap;
use std::io;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use super::lines::{self, Conversation, Fit, Rows};
use crate::store::{Store, StoreError, report};
use crate::wire::frame::Open;
use crate::wire::pump::{self, Handle, Launch, Report, Stop};
use crate::wire::session::{End, Event};

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the engine did not start: {0}")]
    Launch(#[from] io::Error),
}

pub async fn start(
    store: &Store,
    session: Conversation,
    rows: Option<Rows>,
    open: Open,
    launch: Launch,
) -> Result<(Handle, mpsc::UnboundedReceiver<Report>), StartError> {
    let held = store
        .scoped(&session.agent, async |tx| lines::read(tx, &session).await)
        .await?;
    let (handle, inner) = pump::start(open, held, launch)?;
    Ok(relay(store, session, rows, false, handle, inner))
}

pub fn start_fresh(
    store: &Store,
    session: Conversation,
    rows: Rows,
    open: Open,
    launch: Launch,
    lines: Vec<String>,
) -> Result<(Handle, mpsc::UnboundedReceiver<Report>), StartError> {
    let (handle, inner) = pump::start(open, lines, launch)?;
    Ok(relay(store, session, Some(rows), true, handle, inner))
}

fn relay(
    store: &Store,
    session: Conversation,
    rows: Option<Rows>,
    fresh: bool,
    handle: Handle,
    mut inner: mpsc::UnboundedReceiver<Report>,
) -> (Handle, mpsc::UnboundedReceiver<Report>) {
    let (outer, reports) = mpsc::unbounded_channel();
    let (store, order) = (store.clone(), handle.ender());
    let (mut stopped, mut stop) = (handle.stopped(), handle.stopped());
    tokio::spawn(async move {
        let (mut failed, mut after) = (None, Stop::Running);
        // The text of each answer passed on before the stop, by its id, until its line comes (lina#735).
        let mut sent: HashMap<String, String> = HashMap::new();
        loop {
            let heard = tokio::select! {
                biased;
                Ok(()) = stop.changed(), if after == Stop::Running => {
                    after = *stop.borrow_and_update();
                    if after == Stop::ToSent && outer.send(Report::Event(Event::Stopped)).is_err() {
                        order.end(End::Closed);
                    }
                    continue;
                }
                heard = inner.recv() => match heard { Some(heard) => heard, None => break },
            };
            let heard = match heard {
                Report::End(end) => Report::End(failed.take().unwrap_or(end)),
                _ if failed.is_some() => continue,
                Report::Event(event) => {
                    let event = match (after, event) {
                        (Stop::Running, Event::Piece { answer, text }) => {
                            sent.entry(answer.clone())
                                .or_default()
                                .push_str(&text.replace('\0', ""));
                            Event::Piece { answer, text }
                        }
                        (Stop::Running, Event::Line(line)) => {
                            if let Some(id) = serde_json::from_str(&line)
                                .ok()
                                .as_ref()
                                .and_then(lines::answer)
                            {
                                sent.remove(&id);
                            }
                            Event::Line(line)
                        }
                        // A stream that stopped sends nothing more, and the line of an answer is kept as it was sent,
                        // so no store, however slow, holds text the person was not shown.
                        (Stop::ToSent, Event::Piece { .. }) => continue,
                        (Stop::ToSent, Event::Line(line)) => {
                            Event::Line(lines::cut_to_sent(&line, &sent).unwrap_or(line))
                        }
                        (_, event) => event,
                    };
                    // The stream flushed its pending text at the stop, before it knew about calls.
                    let rows = rows.map(|mut rows| {
                        if after == Stop::ToSent {
                            rows.cut = rows.cut.stopped();
                        }
                        rows
                    });
                    let kept = tokio::select! {
                        kept = keep(&store, &session, rows, fresh, &event) => kept,
                        // Dropping the write cancels it with its connection; drop trailing events so kept lines stay a prefix.
                        () = cut(&mut stopped) => {
                            eprintln!("lina-core: a line the store held past a stop is not kept");
                            Err(End::Store)
                        }
                    };
                    match kept {
                        Ok(Fit::Applied) => Report::Event(event),
                        other => {
                            let end = if matches!(other, Ok(Fit::Size)) {
                                End::Size
                            } else {
                                other.unwrap_err()
                            };
                            failed = Some(end.clone());
                            order.end(end);
                            continue;
                        }
                    }
                }
            };
            if outer.send(heard).is_err() {
                order.end(End::Closed);
            }
        }
    });
    (handle, reports)
}

pub(crate) const STOPPED_KEEP: Duration = Duration::from_secs(1);

/// Resolves [`STOPPED_KEEP`] after stop, or after this line's write starts if later (lina#477).
async fn cut(stopped: &mut watch::Receiver<Stop>) {
    if stopped
        .wait_for(|stop| *stop != Stop::Running)
        .await
        .is_err()
    {
        std::future::pending::<()>().await;
    }
    tokio::time::sleep(STOPPED_KEEP).await;
}

async fn keep(
    store: &Store,
    session: &Conversation,
    rows: Option<Rows>,
    fresh: bool,
    event: &Event,
) -> Result<Fit, End> {
    if !matches!(event, Event::Line(_) | Event::Rewrite { .. }) {
        return Ok(Fit::Applied);
    }
    store
        .scoped(&session.agent, async |tx| {
            match (fresh, event) {
                (false, Event::Line(line)) => lines::append(tx, session, rows, line).await?,
                (false, Event::Rewrite { from, lines, size }) => {
                    return lines::rewrite(tx, session, rows, *from, lines, *size).await;
                }
                (true, Event::Line(line)) => {
                    lines::derived(tx, session, rows, std::slice::from_ref(line)).await?
                }
                (true, Event::Rewrite { lines, .. }) => {
                    lines::derived(tx, session, rows, lines).await?
                }
                _ => {}
            }
            Ok(Fit::Applied)
        })
        .await
        .map_err(|error| {
            report(&error);
            End::Store
        })
}
