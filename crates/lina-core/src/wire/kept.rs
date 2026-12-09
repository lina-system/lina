//! A session whose lines the core keeps. The engine holds nothing the core does not: every `line` and `rewrite` is
//! stored, in order, before any later report reaches the caller, so a caller that sees `settled` finds the rows of
//! its turn. An engine killed at any moment loses nothing it handed over. A line not stored a second after a stop is
//! not kept, nor anything after it, so the stop ends the session whatever the store does; a line whose commit was
//! already sent may still be kept. A session nothing reopens ([`start_fresh`]) keeps the message rows its lines say
//! and not the lines.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::Duration;

use tokio::sync::{mpsc, watch};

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

type KeepFuture<'a> = Pin<Box<dyn Future<Output = Result<Fit, StoreError>> + Send + 'a>>;

/// Hands on what the session reports, each line's keeping done first.
fn relay(
    store: &Store,
    session: Conversation,
    rows: Option<Rows>,
    keeps: Keeps,
    handle: Handle,
    inner: mpsc::UnboundedReceiver<Report>,
) -> (Handle, mpsc::UnboundedReceiver<Report>) {
    let store = store.clone();
    let order = handle.ender();
    let stopped = handle.stopped();
    let reports = relay_reports(
        inner,
        stopped,
        STOPPED_KEEP,
        move |end| order.end(end),
        move |event| {
            let store = store.clone();
            let session = session.clone();
            Box::pin(async move { keep(&store, &session, rows, keeps, event).await })
        },
    );
    (handle, reports)
}

fn relay_reports<E, K>(
    mut inner: mpsc::UnboundedReceiver<Report>,
    mut stopped: watch::Receiver<bool>,
    stop_keep: Duration,
    end: E,
    mut keep_event: K,
) -> mpsc::UnboundedReceiver<Report>
where
    E: Fn(End) + Send + 'static,
    K: for<'a> FnMut(&'a Event) -> KeepFuture<'a> + Send + 'static,
{
    let (outer, reports) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut failed = None;
        while let Some(heard) = inner.recv().await {
            let heard = match heard {
                Report::End(end) => Report::End(failed.take().unwrap_or(end)),
                _ if failed.is_some() => continue,
                Report::Event(event)
                    if !matches!(event, Event::Line(_) | Event::Rewrite { .. }) =>
                {
                    Report::Event(event)
                }
                Report::Event(event) => match tokio::select! {
                    kept = keep_event(&event) => kept,
                    // Dropping the write cancels it with its connection; what the session said after it goes too, so
                    // the kept lines stay a beginning of the session, as when the engine is killed.
                    () = cut(&mut stopped, stop_keep) => {
                        eprintln!("lina-core: a line the store held past a stop is not kept");
                        failed = Some(End::Store);
                        end(End::Store);
                        continue;
                    }
                } {
                    Ok(Fit::Applied) => Report::Event(event),
                    Ok(Fit::Size) => {
                        failed = Some(End::Size);
                        end(End::Size);
                        continue;
                    }
                    Err(error) => {
                        report(&error);
                        failed = Some(End::Store);
                        end(End::Store);
                        continue;
                    }
                },
            };
            // The lines still to come are the session's: with no one reading, the session ends and they are stored.
            if outer.send(heard).is_err() {
                end(End::Closed);
            }
        }
    });
    reports
}

/// How long a line may wait for the store after the caller's stop.
const STOPPED_KEEP: Duration = Duration::from_secs(1);

/// Resolves `wait` after the caller's stop for the active store write, so a stop ends the session if the store stalls.
async fn cut(stopped: &mut watch::Receiver<bool>, wait: Duration) {
    if stopped.wait_for(|stopped| *stopped).await.is_err() {
        std::future::pending::<()>().await;
    }
    tokio::time::sleep(wait).await;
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::wire::frame::{Outcome, Usage};

    fn sample_usage() -> Usage {
        Usage {
            model: "test-model".into(),
            input: 1,
            output: 2,
            cache_read: 0,
            cache_write: 0,
            cost: Some(0.0),
            started_at: 0,
            duration_ms: 10,
            first_token_ms: Some(5),
            failed: false,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn post_stop_piece_then_delay_keeps_following_fast_line() {
        let (inner_tx, inner_rx) = mpsc::unbounded_channel();
        let (stopped_tx, stopped_rx) = watch::channel(false);
        let ended = Arc::new(Mutex::new(Vec::new()));
        let ended_log = Arc::clone(&ended);

        let mut reports = relay_reports(
            inner_rx,
            stopped_rx,
            STOPPED_KEEP,
            move |end| ended_log.lock().unwrap().push(end),
            |event| {
                let stores = matches!(event, Event::Line(_) | Event::Rewrite { .. });
                Box::pin(async move {
                    if !stores {
                        std::future::pending::<()>().await;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Ok(Fit::Applied)
                })
            },
        );

        stopped_tx.send_replace(true);
        for i in 0..16 {
            let piece = Event::Piece {
                answer: "a1".into(),
                text: format!("chunk-{i}"),
            };
            inner_tx.send(Report::Event(piece.clone())).unwrap();
            assert_eq!(reports.recv().await, Some(Report::Event(piece)));
        }

        // Simulate engine teardown taking longer than STOPPED_KEEP before emitting partial lines.
        tokio::time::advance(STOPPED_KEEP + Duration::from_millis(500)).await;

        inner_tx
            .send(Report::Event(Event::Usage(sample_usage())))
            .unwrap();
        inner_tx
            .send(Report::Event(Event::Line("{\"id\":\"1\"}".into())))
            .unwrap();
        inner_tx
            .send(Report::Event(Event::Rewrite {
                from: 0,
                lines: vec!["{\"id\":\"1\"}".into()],
                size: 11,
            }))
            .unwrap();
        inner_tx
            .send(Report::Event(Event::Settled {
                says: 1,
                outcome: Outcome::Stopped,
            }))
            .unwrap();
        inner_tx.send(Report::End(End::Closed)).unwrap();
        drop(inner_tx);

        let mut received = Vec::new();
        while let Some(report) = reports.recv().await {
            received.push(report);
        }

        assert_eq!(
            received,
            vec![
                Report::Event(Event::Usage(sample_usage())),
                Report::Event(Event::Line("{\"id\":\"1\"}".into())),
                Report::Event(Event::Rewrite {
                    from: 0,
                    lines: vec!["{\"id\":\"1\"}".into()],
                    size: 11,
                }),
                Report::Event(Event::Settled {
                    says: 1,
                    outcome: Outcome::Stopped,
                }),
                Report::End(End::Closed),
            ]
        );
        assert!(ended.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn post_stop_stalled_store_write_cuts_with_store_end() {
        let (inner_tx, inner_rx) = mpsc::unbounded_channel();
        let (stopped_tx, stopped_rx) = watch::channel(false);
        let ended = Arc::new(Mutex::new(Vec::new()));
        let ended_log = Arc::clone(&ended);

        let mut reports = relay_reports(
            inner_rx,
            stopped_rx,
            STOPPED_KEEP,
            move |end| ended_log.lock().unwrap().push(end),
            |_event| Box::pin(std::future::pending()),
        );

        stopped_tx.send_replace(true);
        inner_tx
            .send(Report::Event(Event::Line("{\"id\":\"1\"}".into())))
            .unwrap();
        inner_tx
            .send(Report::Event(Event::Line("{\"id\":\"2\"}".into())))
            .unwrap();
        inner_tx.send(Report::End(End::Closed)).unwrap();
        drop(inner_tx);

        let mut received = Vec::new();
        while let Some(report) = reports.recv().await {
            received.push(report);
        }

        assert_eq!(received, vec![Report::End(End::Store)]);
        assert_eq!(*ended.lock().unwrap(), vec![End::Store]);
    }

    #[tokio::test(start_paused = true)]
    async fn post_stop_fast_line_then_delay_keeps_later_fast_line() {
        let (inner_tx, inner_rx) = mpsc::unbounded_channel();
        let (stopped_tx, stopped_rx) = watch::channel(false);
        let ended = Arc::new(Mutex::new(Vec::new()));
        let ended_log = Arc::clone(&ended);

        let mut reports = relay_reports(
            inner_rx,
            stopped_rx,
            STOPPED_KEEP,
            move |end| ended_log.lock().unwrap().push(end),
            |_event| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Ok(Fit::Applied)
                })
            },
        );

        stopped_tx.send_replace(true);
        inner_tx
            .send(Report::Event(Event::Line("{\"id\":\"1\"}".into())))
            .unwrap();
        assert_eq!(
            reports.recv().await,
            Some(Report::Event(Event::Line("{\"id\":\"1\"}".into())))
        );

        // Next line arrives more than STOPPED_KEEP later while engine finishes teardown.
        tokio::time::advance(STOPPED_KEEP + Duration::from_millis(500)).await;

        inner_tx
            .send(Report::Event(Event::Line("{\"id\":\"2\"}".into())))
            .unwrap();
        inner_tx.send(Report::End(End::Closed)).unwrap();
        drop(inner_tx);

        let mut received = Vec::new();
        while let Some(report) = reports.recv().await {
            received.push(report);
        }

        assert_eq!(
            received,
            vec![
                Report::Event(Event::Line("{\"id\":\"2\"}".into())),
                Report::End(End::Closed),
            ]
        );
        assert!(ended.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn stop_during_stalled_store_write_cuts_after_timeout() {
        let (inner_tx, inner_rx) = mpsc::unbounded_channel();
        let (stopped_tx, stopped_rx) = watch::channel(false);
        let ended = Arc::new(Mutex::new(Vec::new()));
        let ended_log = Arc::clone(&ended);

        let mut reports = relay_reports(
            inner_rx,
            stopped_rx,
            STOPPED_KEEP,
            move |end| ended_log.lock().unwrap().push(end),
            |_event| Box::pin(std::future::pending()),
        );

        inner_tx
            .send(Report::Event(Event::Line("{\"id\":\"1\"}".into())))
            .unwrap();
        tokio::task::yield_now().await;
        tokio::time::advance(STOPPED_KEEP * 5).await;
        assert!(ended.lock().unwrap().is_empty());

        stopped_tx.send_replace(true);
        tokio::task::yield_now().await;
        tokio::time::advance(STOPPED_KEEP - Duration::from_millis(50)).await;
        tokio::task::yield_now().await;
        assert!(ended.lock().unwrap().is_empty());

        tokio::time::advance(Duration::from_millis(100)).await;
        tokio::task::yield_now().await;
        assert_eq!(*ended.lock().unwrap(), vec![End::Store]);

        inner_tx.send(Report::End(End::Closed)).unwrap();
        drop(inner_tx);
        assert_eq!(reports.recv().await, Some(Report::End(End::Store)));
        assert_eq!(reports.recv().await, None);
    }
}
