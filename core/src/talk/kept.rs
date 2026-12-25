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

use super::lines::{self, Conversation, Derived, Fit, Rows};
use crate::panics;
use crate::store::{Store, StoreError, Transaction, report};
use crate::talk::split::Cut;
use crate::wire::frame::Open;
use crate::wire::pump::{self, Handle, Launch, Report, Stop};
use crate::wire::session::{End, Event};

pub(crate) struct KeptReport {
    pub(crate) report: Report,
    pub(crate) held: bool,
}

#[derive(Default)]
struct HeldState {
    /// A tool call ends the hold: work is stored as it happens, and the words held before it are dropped.
    work_ends: bool,
    holding: bool,
    events: Vec<Event>,
}

/// Buffers session lines and rewrites from the first non-empty assistant message onward until a
/// pre-send check passes, keeping held reply text out of `talk.session_lines`, `talk.messages`, and
/// `talk.notices` (lina#1953).
#[derive(Clone, Default)]
pub(crate) struct Held(Arc<Mutex<HeldState>>);

impl Held {
    pub(crate) fn new(work_ends: bool) -> Self {
        let held = Self::default();
        held.state().work_ends = work_ends;
        held
    }

    pub(crate) fn work_ends(&self) -> bool {
        self.state().work_ends
    }

    /// What is held, without its words, when `event` is the tool call that ends the hold. The size a rewrite names
    /// would no longer fit, so one that is held keeps the hold.
    fn take_work(&self, event: &Event) -> Option<Vec<Event>> {
        let mut state = self.state();
        let works = matches!(event, Event::Line(line) if lines::starts_work(line));
        if !state.work_ends || !works {
            return None;
        }
        let lines = state
            .events
            .iter()
            .map(|event| match event {
                Event::Line(line) => Some(Event::Line(lines::without_words(line))),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        state.holding = false;
        state.events.clear();
        Some(lines)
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
    ) -> Result<(Fit, Vec<String>), StoreError> {
        let events = {
            let mut state = self.state();
            state.holding = false;
            std::mem::take(&mut state.events)
        };
        let mut saw_rewrite = false;
        let mut settled = Vec::new();
        for event in &events {
            let fit = apply_event(tx, session, rows, fresh, event).await?;
            if fit != Fit::Applied {
                return Ok((fit, Vec::new()));
            }
            match event {
                Event::Line(line) => {
                    settled.extend(crate::application::sessions::host::settled_tool_calls(line));
                }
                Event::Rewrite { lines, .. } => {
                    saw_rewrite = true;
                    for line in lines {
                        settled
                            .extend(crate::application::sessions::host::settled_tool_calls(line));
                    }
                }
                _ => {}
            }
        }
        if saw_rewrite && !fresh {
            settled = lines::read(tx, session)
                .await?
                .into_iter()
                .flat_map(|line| crate::application::sessions::host::settled_tool_calls(&line))
                .collect();
        }
        Ok((Fit::Applied, settled))
    }
}

fn event_triggers_hold(event: &Event) -> bool {
    match event {
        Event::Line(line) => lines::triggers_hold(line),
        Event::Rewrite { lines, .. } => lines.iter().any(|line| lines::triggers_hold(line)),
        _ => false,
    }
}

fn buffer_if_held(held: Option<&Held>, event: &Event, triggers: bool) -> bool {
    let Some(held) = held else {
        return false;
    };
    if !matches!(event, Event::Line(_) | Event::Rewrite { .. }) {
        return false;
    }
    let mut state = held.state();
    if !state.holding {
        if !triggers {
            return false;
        }
        state.holding = true;
    }
    state.events.push(event.clone());
    true
}

fn relay_event(
    after: Stop,
    sent: &mut HashMap<String, String>,
    held: Option<&Held>,
    event: Event,
) -> Option<(Event, bool)> {
    // Evaluate hold eligibility before `cut_to_sent` strips assistant text to empty; otherwise a
    // stop racing ahead of `Event::Piece` leaks an empty (or thinking-bearing) assistant line.
    let triggers = held.is_some() && event_triggers_hold(&event);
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
        (Stop::ToSent, Event::Piece { .. }) => return None,
        (Stop::ToSent, Event::Line(line)) => {
            Event::Line(lines::cut_to_sent(&line, sent).unwrap_or(line))
        }
        (_, event) => event,
    };
    let is_held = buffer_if_held(held, &event, triggers);
    Some((event, is_held))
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
    let history = store
        .scoped(&session.agent, async |tx| lines::read(tx, &session).await)
        .await?;
    let (handle, inner) = pump::start(open, history, launch)?;
    Ok(relay(
        Target {
            store: store.clone(),
            session,
            rows,
            fresh: false,
        },
        None,
        handle,
        inner,
        |report, _| report,
        false,
    ))
}

pub(crate) async fn start_held(
    store: &Store,
    session: Conversation,
    rows: Option<Rows>,
    open: Open,
    launch: Launch,
    held: Option<Held>,
) -> Result<(Handle, mpsc::UnboundedReceiver<KeptReport>), StartError> {
    let history = store
        .scoped(&session.agent, async |tx| lines::read(tx, &session).await)
        .await?;
    let (handle, inner) = pump::start(open, history, launch)?;
    Ok(relay(
        Target {
            store: store.clone(),
            session,
            rows,
            fresh: false,
        },
        held,
        handle,
        inner,
        |report, held| KeptReport { report, held },
        true,
    ))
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
    Ok(relay(
        Target {
            store: store.clone(),
            session,
            rows: Some(rows),
            fresh: true,
        },
        None,
        handle,
        inner,
        |report, _| report,
        false,
    ))
}

pub(crate) fn start_fresh_held(
    store: &Store,
    session: Conversation,
    rows: Rows,
    open: Open,
    launch: Launch,
    lines: Vec<String>,
    held: Option<Held>,
) -> Result<(Handle, mpsc::UnboundedReceiver<KeptReport>), StartError> {
    let (handle, inner) = pump::start(open, lines, launch)?;
    Ok(relay(
        Target {
            store: store.clone(),
            session,
            rows: Some(rows),
            fresh: true,
        },
        held,
        handle,
        inner,
        |report, held| KeptReport { report, held },
        true,
    ))
}

struct Target {
    store: Store,
    session: Conversation,
    rows: Option<Rows>,
    fresh: bool,
}

fn relay<T: Send + 'static>(
    target: Target,
    held: Option<Held>,
    handle: Handle,
    mut inner: mpsc::UnboundedReceiver<Report>,
    wrap: impl Fn(Report, bool) -> T + Send + Sync + 'static,
    arrivals: bool,
) -> (Handle, mpsc::UnboundedReceiver<T>) {
    let Target {
        store,
        session,
        rows,
        fresh,
    } = target;
    let (outer, reports) = mpsc::unbounded_channel();
    let wrap = Arc::new(wrap);
    let (ahead, mut queued) = mpsc::unbounded_channel();
    // Reads on while a line is being stored, so a slow store holds up no request that waits for a result to arrive.
    tokio::spawn({
        let (outer, wrap) = (outer.clone(), wrap.clone());
        async move {
            while let Some(heard) = inner.recv().await {
                if arrivals
                    && let Report::Event(Event::Line(line)) = &heard
                    && let Some((call, tool)) = lines::result_of(line)
                {
                    let _ = outer.send(wrap(Report::Event(Event::Arrived { call, tool }), false));
                }
                let _ = ahead.send(heard);
            }
        }
    });
    let order = handle.ender();
    let (mut stopped, mut stop) = (handle.stopped(), handle.stopped());
    panics::spawn("session lines", async move {
        let (mut failed, mut after) = (None, Stop::Running);
        // The text of each answer passed on before the stop, by its id, until its line comes (lina#735).
        let mut sent: HashMap<String, String> = HashMap::new();
        loop {
            let heard = tokio::select! {
                biased;
                Ok(()) = stop.changed(), if after == Stop::Running => {
                    after = *stop.borrow_and_update();
                    if after == Stop::ToSent && outer.send(wrap(Report::Event(Event::Stopped), false)).is_err() {
                        order.end(End::Closed);
                    }
                    continue;
                }
                heard = queued.recv() => match heard { Some(heard) => heard, None => break },
            };
            let (heard, is_held) = match heard {
                Report::End(end) => (Report::End(failed.take().unwrap_or(end)), false),
                _ if failed.is_some() => continue,
                Report::Event(event) => {
                    let Some((mut event, mut is_held)) =
                        relay_event(after, &mut sent, held.as_ref(), event)
                    else {
                        continue;
                    };
                    let mut stored = Vec::new();
                    if is_held && let Some(work) = held.as_ref().and_then(|h| h.take_work(&event)) {
                        is_held = false;
                        stored = work;
                        event = stored.last().cloned().unwrap_or(event);
                    } else if !is_held {
                        stored.push(event.clone());
                    }
                    // The stream flushed its pending text at the stop, before it knew about calls.
                    let rows = rows.map(|mut rows| {
                        if after == Stop::ToSent {
                            rows.cut = rows.cut.stopped();
                        }
                        rows
                    });
                    let kept = if is_held {
                        Ok(Fit::Applied)
                    } else {
                        tokio::select! {
                            kept = keep(&store, &session, rows, fresh, &stored) => kept,
                            // Dropping the write cancels it with its connection; drop trailing events so kept lines stay a prefix.
                            () = cut(&mut stopped) => {
                                eprintln!("lina-core: a line the store held past a stop is not kept");
                                Err(End::Store)
                            }
                        }
                    };
                    match kept {
                        Ok(Fit::Applied) => (Report::Event(event), is_held),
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
            if outer.send(wrap(heard, is_held)).is_err() {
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
    events: &[Event],
) -> Result<Fit, End> {
    if !events
        .iter()
        .any(|event| matches!(event, Event::Line(_) | Event::Rewrite { .. }))
    {
        return Ok(Fit::Applied);
    }
    store
        .scoped(&session.agent, async |tx| {
            if events.len() > 1 {
                // As in `completed`: before the conversation's row, which each stored line locks.
                tx.execute(crate::events::LOCK, &[]).await?;
            }
            for event in events {
                let fit = apply_event(tx, session, rows, fresh, event).await?;
                if fit != Fit::Applied {
                    return Ok(fit);
                }
            }
            Ok(Fit::Applied)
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
    use serde_json::{Value, json};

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
        let held = Held::new(false);
        let first_event = Event::Line(first.clone());
        let rewrite_event = Event::Rewrite {
            from: 1,
            lines: vec![first, second],
            size: 0,
        };
        assert!(buffer_if_held(
            Some(&held),
            &first_event,
            event_triggers_hold(&first_event)
        ));
        assert!(buffer_if_held(
            Some(&held),
            &rewrite_event,
            event_triggers_hold(&rewrite_event)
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
            let held = Held::new(false);
            let event = Event::Line(line);
            assert!(
                buffer_if_held(Some(&held), &event, event_triggers_hold(&event)),
                "{tool} toolCall line must be held even with no text part"
            );
            assert!(held.is_holding());
        }
    }

    #[test]
    fn a_tool_call_ends_the_hold_and_the_words_before_it_are_dropped() {
        let said = |id: &str, content: Value| {
            Event::Line(json!({"type": "message", "id": id, "message": {"role": "assistant", "timestamp": 1, "content": content}}).to_string())
        };
        let held = Held::new(true);
        let words = json!([{"type": "thinking", "thinking": "Hurt."}, {"type": "text", "text": "You fool."}]);
        let call = json!({"type": "toolCall", "id": "c1", "name": "todo_open", "arguments": {}});
        let (first, second) = (
            said("a1", words),
            said(
                "a2",
                json!([{"type": "text", "text": "One moment."}, call.clone()]),
            ),
        );
        for event in [&first, &second] {
            assert!(buffer_if_held(
                Some(&held),
                event,
                event_triggers_hold(event)
            ));
        }
        assert!(held.take_work(&first).is_none(), "words alone stay held");
        let stored: Vec<Value> = held
            .take_work(&second)
            .unwrap()
            .iter()
            .map(|event| match event {
                Event::Line(line) => {
                    serde_json::from_str::<Value>(line).unwrap()["message"]["content"].clone()
                }
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(stored, [json!([]), json!([call])]);
        assert!(!held.is_holding());
    }

    #[test]
    fn stop_before_piece_still_holds_assistant_line_instead_of_persisting_cut_stub() {
        let line = json!({
            "type": "message",
            "id": "a1",
            "message": {
                "role": "assistant",
                "timestamp": 100,
                "content": [
                    {"type": "thinking", "thinking": "private reasoning"},
                    {"type": "text", "text": "held text\n\n1. item"}
                ]
            }
        })
        .to_string();
        let held = Held::new(false);
        let mut sent = HashMap::new();
        let (_, is_held) = relay_event(
            Stop::ToSent,
            &mut sent,
            Some(&held),
            Event::Line(line.clone()),
        )
        .expect("stopped assistant line is still relayed");
        assert!(
            is_held,
            "assistant line cut to empty text on stop must still be held, not persisted"
        );
        assert!(held.is_holding());

        // Unchecked turns still cut the text and do not hold.
        let (unchecked, unchecked_held) =
            relay_event(Stop::ToSent, &mut sent, None, Event::Line(line))
                .expect("unchecked stopped line is relayed");
        assert!(!unchecked_held);
        let Event::Line(cut) = unchecked else {
            panic!("expected line event");
        };
        assert!(cut.contains("\"type\":\"thinking\""));
        assert!(!cut.contains("held text"));
    }
}
