//! The app's talk route and its stop path: the handlers, and the turns that wait in each conversation.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::stream;
use serde::Deserialize;
use tokio::sync::broadcast;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use uuid::Uuid;

use super::{App, Refusal};
use crate::frames::{Envelope, Frame};
use crate::store::AgentId;
use crate::tick;
use crate::turn::{self, Admission, History, Turn};

const MAX_CHARS: usize = 4000;
/// Room for a message of MAX_CHARS with every character escaped as a surrogate pair, 12 bytes each.
pub(super) const MAX_BODY_BYTES: usize = 64 * 1024;
const KEEPALIVE: Duration = Duration::from_secs(10);
/// The stops a turn may fall behind while it waits; one owner sends them by hand.
pub(super) const STOPS: usize = 16;
/// How often the due schedules fire.
const TICK: Duration = Duration::from_secs(10);

/// The contract's `TalkRequest`. As the relay does, a body without a string `message` is an empty message.
#[derive(Default, Deserialize)]
struct TalkRequest {
    message: Option<String>,
}

/// A turn that waits, with the channel of its response's frames and the stops it hears.
type Waiting = (Turn, UnboundedSender<Frame>, broadcast::Receiver<AgentId>);

pub(super) type Queues = HashMap<Uuid, VecDeque<Waiting>>;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents/{agent}/talk", post(talk).get(history))
        .route("/agents/{agent}/talk/stop", post(stop))
}

fn empty() -> Refusal {
    Refusal::new(StatusCode::BAD_REQUEST, "empty_message", "message is empty")
}

fn too_long() -> Refusal {
    Refusal::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "message_too_long",
        format!("message is longer than {MAX_CHARS} characters"),
    )
}

async fn talk(
    State(app): State<Arc<App>>,
    Path(agent): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Refusal> {
    // The limit admits every message the contract allows, so a body over it is refused as too long.
    let body = body.map_err(|_| too_long())?;
    let Json(request) = Json::<TalkRequest>::from_bytes(&body).unwrap_or_default();
    let message = request.message.unwrap_or_default();
    let words = message.trim();
    if words.is_empty() {
        return Err(empty());
    }
    if message.chars().count() > MAX_CHARS {
        return Err(too_long());
    }
    let (receiver, envelope) = enqueue(&app, AgentId::new(agent), words).await?;
    let events = stream::unfold(
        (receiver, envelope),
        |(mut receiver, mut envelope)| async move {
            let frame = receiver.recv().await?;
            Some((
                Ok::<_, Infallible>(envelope.seal(frame)),
                (receiver, envelope),
            ))
        },
    );
    let keepalive = KeepAlive::new().interval(KEEPALIVE).text("keepalive");
    Ok((
        [("x-accel-buffering", "no")],
        Sse::new(events).keep_alive(keepalive),
    )
        .into_response())
}

/// Tells every turn of the agent, running or waiting, to stop, and answers at once: it takes no lock and makes no store
/// call, so a stalled round, store or stream reader cannot delay it. Each turn ends itself when it hears the stop; with
/// none, nothing changes.
async fn stop(State(app): State<Arc<App>>, Path(agent): Path<String>) -> StatusCode {
    let _ = app.stops.send(AgentId::new(agent));
    StatusCode::NO_CONTENT
}

/// Admits a turn and queues it behind the earlier turns of its conversation, starting the conversation's task when it
/// has none. The lock is held from before the admission to the push, so a queue's order is `seq` order.
async fn enqueue(
    app: &Arc<App>,
    agent: AgentId,
    words: &str,
) -> Result<(UnboundedReceiver<Frame>, Envelope), Refusal> {
    // First, so the turn hears a stop sent once its request began.
    let stops = app.stops.subscribe();
    let mut waiting = app.waiting.lock().await;
    let turn = match turn::admit(&app.store, &agent, words)
        .await
        .map_err(Refusal::store)?
    {
        Admission::Admitted(turn) => turn,
        Admission::UnknownAgent => return Err(Refusal::unknown_agent(&agent)),
    };
    let envelope = Envelope::new(turn.conversation.to_string(), turn.id.to_string());
    let (frames, receiver) = mpsc::unbounded_channel();
    let _ = frames.send(Frame::TalkStarted {
        agent: turn.agent.as_str().to_owned(),
        session_id: turn.conversation.to_string(),
        message_id: turn.message.clone(),
    });
    push(app, &mut waiting, (turn, frames, stops));
    Ok((receiver, envelope))
}

/// Queues a turn behind the earlier turns of its conversation, starting the conversation's task when it has none.
fn push(app: &Arc<App>, waiting: &mut Queues, turn: Waiting) {
    let conversation = turn.0.conversation;
    match waiting.entry(conversation) {
        Entry::Occupied(mut queue) => queue.get_mut().push_back(turn),
        Entry::Vacant(entry) => {
            entry.insert(VecDeque::from([turn]));
            tokio::spawn(work(Arc::clone(app), conversation));
        }
    }
}

/// Fires the due schedules every TICK, the first at once, and queues their turns. The lock is held from before the
/// tick to the last push, as in [`enqueue`], so a queue's order is `seq` order.
pub(super) async fn schedules(app: Arc<App>) {
    let mut interval = tokio::time::interval(TICK);
    loop {
        interval.tick().await;
        let mut waiting = app.waiting.lock().await;
        for turn in tick::tick(&app.store, SystemTime::now().into()).await {
            // A fire has no client to read its frames.
            let (frames, _) = mpsc::unbounded_channel();
            push(&app, &mut waiting, (turn, frames, app.stops.subscribe()));
        }
    }
}

/// Runs a conversation's turns one at a time, in `seq` order. It finds its queue empty and removes it under the lock
/// admission holds until its push, so a turn admitted as the task ends finds no entry and starts a new task.
async fn work(app: Arc<App>, conversation: Uuid) {
    loop {
        let mut waiting = app.waiting.lock().await;
        let next = waiting.get_mut(&conversation).and_then(VecDeque::pop_front);
        let Some((turn, frames, stops)) = next else {
            waiting.remove(&conversation);
            return;
        };
        drop(waiting);
        let stop = stopped(stops, turn.agent.clone());
        turn::run(
            &app.store,
            &app.model,
            &app.questions,
            &app.servers,
            turn,
            frames,
            stop,
        )
        .await;
    }
}

/// Resolves when the agent is stopped, so a stop ends the running turn and, as the task reaches each, every turn that
/// waited behind it. A turn that fell behind the stops cannot tell whether one was its own, so it ends too.
async fn stopped(mut stops: broadcast::Receiver<AgentId>, agent: AgentId) {
    while stops.recv().await.is_ok_and(|stopped| stopped != agent) {}
}

async fn history(
    State(app): State<Arc<App>>,
    Path(agent): Path<String>,
) -> Result<Json<History>, Refusal> {
    let agent = AgentId::new(agent);
    match turn::history(&app.store, &agent)
        .await
        .map_err(Refusal::store)?
    {
        Some(history) => Ok(Json(history)),
        None => Err(Refusal::unknown_agent(&agent)),
    }
}
