//! The app's talk route and its stop path: the handlers, and the turns that wait in each conversation.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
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
use crate::frames::{Delivery, Envelope, Frame};
use crate::references::{self, Scope, TooLarge};
use crate::steer::Steer;
use crate::store::AgentId;
use crate::tick;
use crate::turn::{self, Admission, History, Turn};

const MAX_CHARS: usize = 4000;
/// Room for a message of MAX_CHARS with every character escaped as a surrogate pair, 12 bytes each.
pub(super) const MAX_BODY_BYTES: usize = 64 * 1024;
/// The images of one message, as data URLs, together; the Python tree capped one data URL at 20 MB of base64.
const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
const KEEPALIVE: Duration = Duration::from_secs(10);
/// The stops a turn may fall behind while it waits; one owner sends them by hand.
pub(super) const STOPS: usize = 16;
/// How often the due schedules fire.
const TICK: Duration = Duration::from_secs(10);

/// The contract's `TalkRequest`. As the relay does, a body without a string `message` is an empty message.
#[derive(Default, Deserialize)]
struct TalkRequest {
    message: Option<String>,
    /// Queue the message behind the running turn instead of steering it.
    #[serde(default)]
    after_this: bool,
    /// The images sent with the message, as data URLs.
    #[serde(default)]
    images: Vec<String>,
}

/// A turn that waits, with the channel of its response's frames and the stops it hears.
type Waiting = (Turn, UnboundedSender<Frame>, broadcast::Receiver<AgentId>);

pub(super) type Queues = HashMap<Uuid, VecDeque<Waiting>>;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route(
            "/agents/{agent}/talk",
            post(talk)
                .layer(DefaultBodyLimit::max(MAX_BODY_BYTES + MAX_IMAGE_BYTES))
                .get(history),
        )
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

fn too_large() -> Refusal {
    Refusal::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "image_too_large",
        format!(
            "the images are larger than {} MiB together",
            MAX_IMAGE_BYTES / 1024 / 1024
        ),
    )
}

fn references_too_large(TooLarge { limit }: TooLarge) -> Refusal {
    Refusal::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "references_too_large",
        format!(
            "the references in the message hold more than half of the model's context window, {limit} tokens"
        ),
    )
}

async fn talk(
    State(app): State<Arc<App>>,
    Path(agent): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Refusal> {
    // The limit admits every message the contract allows with the largest images, so only images make a body over it.
    let body = body.map_err(|_| too_large())?;
    let Json(request) = Json::<TalkRequest>::from_bytes(&body).unwrap_or_default();
    let message = request.message.unwrap_or_default();
    let words = message.trim();
    if words.is_empty() {
        return Err(empty());
    }
    if message.chars().count() > MAX_CHARS {
        return Err(too_long());
    }
    if request.images.iter().map(String::len).sum::<usize>() > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    let agent = AgentId::new(agent);
    // Before expansion, so the turn hears a stop sent once its request began.
    let stops = app.stops.subscribe();
    let words = expand(&app, &agent, words).await?;
    let (receiver, envelope) = enqueue(
        &app,
        agent,
        &words,
        request.images,
        request.after_this,
        stops,
    )
    .await?;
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

/// The words with their references expanded (crate::references), before any lock is taken, since a fetch may be slow.
/// Words without a reference make no store call.
async fn expand(app: &App, agent: &AgentId, words: &str) -> Result<String, Refusal> {
    if references::parse(words).is_empty() {
        return Ok(words.to_owned());
    }
    let (workdir, window) = turn::workspace(&app.services.store, agent)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(|| Refusal::unknown_agent(agent))?;
    let scope = Scope {
        home: &app.services.home,
        workdir,
        window,
    };
    references::expand(words, &scope)
        .await
        .map_err(references_too_large)
}

/// Tells every turn of the agent, running or waiting, to stop, and answers at once: it takes no lock and makes no store
/// call, so a stalled round, store or stream reader cannot delay it. Each turn ends itself when it hears the stop; with
/// none, nothing changes.
async fn stop(State(app): State<Arc<App>>, Path(agent): Path<String>) -> StatusCode {
    let _ = app.stops.send(AgentId::new(agent));
    StatusCode::NO_CONTENT
}

/// Settles a message: it answers the question open in its conversation, steers the turn that runs there, or is
/// admitted as a turn and queued behind the earlier turns of its conversation, starting the conversation's task when it
/// has none; 'after this' only queues. An answer is words alone, so a message with images never answers. The lock is
/// held from before the admission to the push, so a queue's order is `seq` order and a steer is pushed only while the
/// task lives that takes it.
async fn enqueue(
    app: &Arc<App>,
    agent: AgentId,
    words: &str,
    images: Vec<String>,
    after_this: bool,
    stops: broadcast::Receiver<AgentId>,
) -> Result<(UnboundedReceiver<Frame>, Envelope), Refusal> {
    let mut waiting = app.waiting.lock().await;
    let conversation = turn::conversation(&app.services.store, &agent)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(|| Refusal::unknown_agent(&agent))?;
    let session_id = conversation.to_string();
    let started = |message_id, delivery| Frame::TalkStarted {
        agent: agent.as_str().to_owned(),
        session_id: session_id.clone(),
        message_id,
        delivery,
    };
    let (frames, receiver) = mpsc::unbounded_channel();
    if !after_this && images.is_empty() && app.services.questions.say(conversation, words) {
        // The answer is the call's result, not a message, so the stream names no message and no turn.
        turn::send(&frames, started(None, Some(Delivery::Answered)));
        turn::send(&frames, Frame::Done);
        let envelope = Envelope::new(session_id.clone(), Uuid::new_v4().to_string());
        return Ok((receiver, envelope));
    }
    let alive = waiting.contains_key(&conversation);
    if !after_this && alive {
        let steer = Steer {
            agent: agent.clone(),
            id: Uuid::new_v4(),
            words: words.to_owned(),
            images,
            frames,
            stops,
        };
        let message = turn::opening(&agent, steer.id);
        turn::send(
            &steer.frames,
            started(Some(message), Some(Delivery::Steered)),
        );
        let envelope = Envelope::new(session_id.clone(), steer.id.to_string());
        app.services.steers.push(conversation, steer);
        return Ok((receiver, envelope));
    }
    let id = Uuid::new_v4();
    let turn = match turn::admit(&app.services.store, &agent, id, words, &images)
        .await
        .map_err(Refusal::store)?
    {
        Admission::Admitted(turn) => turn,
        Admission::UnknownAgent => return Err(Refusal::unknown_agent(&agent)),
    };
    let delivery = alive.then_some(Delivery::Queued);
    turn::send(&frames, started(Some(turn.message.clone()), delivery));
    let envelope = Envelope::new(session_id.clone(), id.to_string());
    push(app, &mut waiting, (turn, frames, stops));
    Ok((receiver, envelope))
}

/// Queues a turn behind the earlier turns of its conversation, starting the conversation's task when it has none.
pub(super) fn push(app: &Arc<App>, waiting: &mut Queues, turn: Waiting) {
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
        for turn in tick::tick(&app.services.store, SystemTime::now().into()).await {
            // A fire has no client to read its frames.
            let (frames, _) = mpsc::unbounded_channel();
            push(&app, &mut waiting, (turn, frames, app.stops.subscribe()));
        }
    }
}

/// Runs a conversation's turns one at a time, in `seq` order; when none is left, the first steer no turn took opens
/// the next, and the steers after it join that turn at its first step. It finds both empty and removes its entry under
/// the lock admission holds until its push, so a message that arrives as the task ends finds no entry and starts a new
/// task.
async fn work(app: Arc<App>, conversation: Uuid) {
    loop {
        let mut waiting = app.waiting.lock().await;
        let next = match waiting.get_mut(&conversation).and_then(VecDeque::pop_front) {
            Some(next) => next,
            None => match app.services.steers.pop(conversation) {
                Some(steer) => match open(&app, steer).await {
                    Some(next) => next,
                    None => continue,
                },
                None => {
                    waiting.remove(&conversation);
                    return;
                }
            },
        };
        drop(waiting);
        let (turn, frames, stops) = next;
        let stop = stopped(stops, turn.agent.clone());
        turn::run(&app.services, turn, frames, stop).await;
        // However the turn ended, its rows may make a summary due; the loop runs beside this task, never in it.
        app.services.refine.notify_one();
    }
}

/// Admits the turn a steer opens, under the id its stream named. One that cannot open a turn ends its stream with
/// the error.
async fn open(app: &App, steer: Steer) -> Option<Waiting> {
    let admitted = turn::admit(
        &app.services.store,
        &steer.agent,
        steer.id,
        &steer.words,
        &steer.images,
    )
    .await;
    let message = match admitted {
        Ok(Admission::Admitted(turn)) => return Some((turn, steer.frames, steer.stops)),
        Ok(Admission::UnknownAgent) => format!("no agent {}", steer.agent.as_str()),
        Err(error) => turn::stored(error),
    };
    turn::send(&steer.frames, Frame::Error { message });
    turn::send(&steer.frames, Frame::Done);
    None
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
    match turn::history(&app.services.store, &agent)
        .await
        .map_err(Refusal::store)?
    {
        Some(history) => Ok(Json(history)),
        None => Err(Refusal::unknown_agent(&agent)),
    }
}
