//! A session whose lines the core keeps: every `line` and `rewrite` is persisted in order before later reports
//! reach the caller. A line stalled past [`STOPPED_KEEP`] after a stop is dropped with anything after it so a stalled
//! store never holds up a stop. After [`Handle::stop_to_sent`] it passes no more pieces and cuts each answer's line to
//! what it passed of that answer before [`Event::Stopped`] before the line is kept. [`start_fresh`] keeps derived
//! message rows only.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{mpsc, watch};

use super::frame::Open;
use super::lines::{self, Conversation, Derived, Fit, Rows};
use super::pump::{self, Handle, Launch, Report, Stop};
use super::session::{End, Event};
use crate::store::{Store, StoreError, Transaction, report};
use crate::talk::split::Cut;

#[derive(Default)]
struct HeldState {
    holding: bool,
    events: Vec<Event>,
}

/// Buffers session lines and rewrites from the first non-empty assistant message onward until a
/// pre-send check passes, keeping held reply text out of `talk.session_lines`, `talk.messages`, and
/// `talk.notices` (lina#1953).
#[derive(Clone, Default)]
pub(crate) struct Held(Arc<Mutex<HeldState>>);

impl Held {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, HeldState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_holding(&self) -> bool {
        self.state().holding
    }

    pub(crate) fn discard(&self) {
        let mut state = self.state();
        state.holding = false;
        state.events.clear();
    }

    pub(crate) fn assistant_texts(&self, cut: Cut) -> Vec<String> {
        let state = self.state();
        let mut seen = HashSet::new();
        let mut texts = Vec::new();
        let mut push_line = |line: &str| {
            for row in lines::derive(line, Some(cut)) {
                if let Derived::Assistant {
                    id,
                    bubble,
                    content,
                    ..
                } = row
                    && !content.is_empty()
                    && seen.insert((id, bubble))
                {
                    texts.push(content);
                }
            }
        };
        for event in &state.events {
            match event {
                Event::Line(line) => push_line(line),
                Event::Rewrite { lines, .. } => {
                    for line in lines {
                        push_line(line);
                    }
                }
                _ => {}
            }
        }
        texts
    }

    pub(crate) async fn commit_in_tx(
        &self,
        tx: &Transaction<'_>,
        session: &Conversation,
        rows: Option<Rows>,
        fresh: bool,
    ) -> Result<Fit, StoreError> {
        let events = {
            let mut state = self.state();
            state.holding = false;
            std::mem::take(&mut state.events)
        };
        for event in &events {
            let fit = apply_event(tx, session, rows, fresh, event).await?;
            if fit != Fit::Applied {
                return Ok(fit);
            }
        }
        Ok(Fit::Applied)
    }
}

fn buffer_if_held(held: Option<&Held>, event: &Event) -> bool {
    let Some(held) = held else {
        return false;
    };
    if !matches!(event, Event::Line(_) | Event::Rewrite { .. }) {
        return false;
    }
    let mut state = held.state();
    if !state.holding {
        let triggers = match event {
            Event::Line(line) => lines::triggers_hold(line),
            Event::Rewrite { lines, .. } => lines.iter().any(|line| lines::triggers_hold(line)),
            _ => false,
        };
        if !triggers {
            return false;
        }
        state.holding = true;
    }
    state.events.push(event.clone());
    true
}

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
    start_held(store, session, rows, open, launch, None).await
}

pub(crate) async fn start_held(
    store: &Store,
    session: Conversation,
    rows: Option<Rows>,
    open: Open,
    launch: Launch,
    held: Option<Held>,
) -> Result<(Handle, mpsc::UnboundedReceiver<Report>), StartError> {
    let history = store
        .scoped(&session.agent, async |tx| lines::read(tx, &session).await)
        .await?;
    let (handle, inner) = pump::start(open, history, launch)?;
    Ok(relay(store, session, rows, false, held, handle, inner))
}

pub fn start_fresh(
    store: &Store,
    session: Conversation,
    rows: Rows,
    open: Open,
    launch: Launch,
    lines: Vec<String>,
) -> Result<(Handle, mpsc::UnboundedReceiver<Report>), StartError> {
    start_fresh_held(store, session, rows, open, launch, lines, None)
}

pub(crate) fn start_fresh_held(
    store: &Store,
    session: Conversation,
    rows: Rows,
    open: Open,
    launch: Launch,
    lines: Vec<String>,
    held: Option<Held>,
) -> Result<(Handle, mpsc::UnboundedReceiver<Report>), StartError> {
    let (handle, inner) = pump::start(open, lines, launch)?;
    Ok(relay(store, session, Some(rows), true, held, handle, inner))
}

fn relay(
    store: &Store,
    session: Conversation,
    rows: Option<Rows>,
    fresh: bool,
    held: Option<Held>,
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
                    let kept = if buffer_if_held(held.as_ref(), &event) {
                        Ok(Fit::Applied)
                    } else {
                        tokio::select! {
                            kept = keep(&store, &session, rows, fresh, &event) => kept,
                            // Dropping the write cancels it with its connection; drop trailing events so kept lines stay a prefix.
                            () = cut(&mut stopped) => {
                                eprintln!("lina-core: a line the store held past a stop is not kept");
                                Err(End::Store)
                            }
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

async fn apply_event(
    tx: &Transaction<'_>,
    session: &Conversation,
    rows: Option<Rows>,
    fresh: bool,
    event: &Event,
) -> Result<Fit, StoreError> {
    match (fresh, event) {
        (false, Event::Line(line)) => lines::append(tx, session, rows, line).await?,
        (false, Event::Rewrite { from, lines, size }) => {
            return lines::rewrite(tx, session, rows, *from, lines, *size).await;
        }
        (true, Event::Line(line)) => {
            lines::derived(tx, session, rows, std::slice::from_ref(line)).await?
        }
        (true, Event::Rewrite { lines, .. }) => lines::derived(tx, session, rows, lines).await?,
        _ => {}
    }
    Ok(Fit::Applied)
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
            apply_event(tx, session, rows, fresh, event).await
        })
        .await
        .map_err(|error| {
            report(&error);
            End::Store
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn held_assistant_texts_keeps_earlier_messages_across_suffix_rewrite() {
        let first = json!({
            "type": "message",
            "id": "a1",
            "message": {
                "role": "assistant",
                "timestamp": 100,
                "content": [{"type": "text", "text": "first held line"}]
            }
        })
        .to_string();
        let second = json!({
            "type": "message",
            "id": "a2",
            "message": {
                "role": "assistant",
                "timestamp": 200,
                "content": [{"type": "text", "text": "rewritten suffix"}]
            }
        })
        .to_string();
        let held = Held::new();
        assert!(buffer_if_held(Some(&held), &Event::Line(first.clone())));
        assert!(buffer_if_held(
            Some(&held),
            &Event::Rewrite {
                from: 1,
                lines: vec![first, second],
                size: 0,
            }
        ));
        assert_eq!(
            held.assistant_texts(Cut::default()),
            vec!["first held line".to_owned(), "rewritten suffix".to_owned()]
        );
    }

    #[test]
    fn textless_delivery_tool_calls_trigger_hold() {
        for tool in ["report", "view", "notice"] {
            let line = json!({
                "type": "message",
                "id": format!("a-{tool}"),
                "message": {
                    "role": "assistant",
                    "timestamp": 300,
                    "content": [{
                        "type": "toolCall",
                        "id": "c1",
                        "name": tool,
                        "arguments": {"title": "Private title", "line": "Private line"}
                    }]
                }
            })
            .to_string();
            let held = Held::new();
            assert!(
                buffer_if_held(Some(&held), &Event::Line(line)),
                "{tool} toolCall line must be held even with no text part"
            );
            assert!(held.is_holding());
        }
    }
}
