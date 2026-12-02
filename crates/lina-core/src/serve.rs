//! The app's talk route, its stop path and the events socket: the token, the handlers, the turns that wait in each
//! conversation, and the errors in the contract's `Error` shape.

mod items;

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::sync::{Mutex, broadcast};
use url::form_urlencoded;
use uuid::Uuid;

use crate::events;
use crate::frames::{Envelope, Frame};
use crate::model::Magpie;
use crate::store::{AgentId, Store, StoreError};
use crate::tick;
use crate::turn::{self, Admission, History, Turn};

const MAX_CHARS: usize = 4000;
/// Room for a message of MAX_CHARS with every character escaped as a surrogate pair, 12 bytes each.
const MAX_BODY_BYTES: usize = 64 * 1024;
const KEEPALIVE: Duration = Duration::from_secs(10);
/// The stops a turn may fall behind while it waits; one owner sends them by hand.
const STOPS: usize = 16;
/// How often the due schedules fire.
const TICK: Duration = Duration::from_secs(10);

/// The contract's `TalkRequest`. As the relay does, a body without a string `message` is an empty message.
#[derive(Default, Deserialize)]
struct TalkRequest {
    message: Option<String>,
}

struct App {
    store: Store,
    model: Magpie,
    token: String,
    /// The turns that wait, by conversation, in `seq` order. A conversation has an entry exactly while its task lives.
    waiting: Mutex<Queues>,
    /// The agents the owner stopped. A talk turn hears them from before its admission and a schedule's turn from when
    /// it is queued, so the stop path takes no lock.
    stops: broadcast::Sender<AgentId>,
    /// The LINA home, whose credential stores the tools never read.
    home: PathBuf,
}

/// A turn that waits, with the channel of its response's frames and the stops it hears.
type Waiting = (Turn, UnboundedSender<Frame>, broadcast::Receiver<AgentId>);

type Queues = HashMap<Uuid, VecDeque<Waiting>>;

enum Refusal {
    Unauthorized,
    Empty,
    TooLong,
    UnknownAgent(AgentId),
    InvalidFilter,
    UnknownItem,
    EmptyText,
    InvalidDue,
    InvalidAnswer,
    NotAnOption,
    NoRecommendation,
    NotOpen,
    Store,
}

impl Refusal {
    fn store(error: StoreError) -> Self {
        turn::report(&error);
        Self::Store
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, code, message) = match self {
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "the session token is missing or wrong".to_owned(),
            ),
            Self::Empty => (
                StatusCode::BAD_REQUEST,
                "empty_message",
                "message is empty".to_owned(),
            ),
            Self::TooLong => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "message_too_long",
                format!("message is longer than {MAX_CHARS} characters"),
            ),
            Self::UnknownAgent(agent) => (
                StatusCode::NOT_FOUND,
                "unknown_agent",
                format!("no agent {}", agent.as_str()),
            ),
            Self::InvalidFilter => (
                StatusCode::BAD_REQUEST,
                "invalid_filter",
                "conversation must be a uuid and limit a whole number above 0".to_owned(),
            ),
            Self::UnknownItem => (
                StatusCode::NOT_FOUND,
                "unknown_item",
                "no goal, task or wait has this id".to_owned(),
            ),
            Self::EmptyText => (
                StatusCode::BAD_REQUEST,
                "empty_text",
                "text is empty".to_owned(),
            ),
            Self::InvalidDue => (
                StatusCode::BAD_REQUEST,
                "invalid_due",
                "due must be a date as YYYY-MM-DD".to_owned(),
            ),
            Self::InvalidAnswer => (
                StatusCode::BAD_REQUEST,
                "invalid_answer",
                "the body holds exactly one of option, text and rest: as_recommended".to_owned(),
            ),
            Self::NotAnOption => (
                StatusCode::BAD_REQUEST,
                "not_an_option",
                "the wait offers no such option".to_owned(),
            ),
            Self::NoRecommendation => (
                StatusCode::BAD_REQUEST,
                "no_recommendation",
                "the wait has no recommendation".to_owned(),
            ),
            Self::NotOpen => (
                StatusCode::CONFLICT,
                "not_open",
                "the item is not an open wait".to_owned(),
            ),
            Self::Store => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                turn::STORE_FAILED.to_owned(),
            ),
        };
        let body = json!({"error": {"code": code, "message": message}});
        (status, Json(body)).into_response()
    }
}

pub async fn serve(
    listener: TcpListener,
    store: Store,
    model: Magpie,
    token: String,
    home: PathBuf,
) -> io::Result<()> {
    let app = Arc::new(App {
        store,
        model,
        token,
        waiting: Mutex::default(),
        stops: broadcast::Sender::new(STOPS),
        home,
    });
    // One layer over the whole prefix, so a route added later cannot miss the token check.
    let api = Router::new()
        .route("/agents", get(items::agents))
        .route("/agents/{agent}/talk", post(talk).get(history))
        .route("/agents/{agent}/talk/stop", post(stop))
        .route("/work/items", get(items::list).post(items::add))
        .route("/work/items/{id}", get(items::one))
        .route("/work/items/{id}/answer", post(items::answer))
        .route("/events", get(changes))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            require_token,
        ));
    let router = Router::new()
        .nest("/api/lina", api)
        .with_state(Arc::clone(&app));
    tokio::spawn(schedules(app));
    axum::serve(listener, router).await
}

fn holds_token(app: &App, token: Option<&[u8]>) -> bool {
    token.unwrap_or_default().ct_eq(app.token.as_bytes()).into()
}

fn header_token(request: &Request) -> Option<&[u8]> {
    request
        .headers()
        .get("x-hermes-session-token")
        .map(HeaderValue::as_bytes)
}

/// The first value of a query parameter, decoded.
fn query(uri: &Uri, name: &str) -> Option<String> {
    form_urlencoded::parse(uri.query()?.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// A browser cannot set a header on a WebSocket, so the socket alone also takes the token as `?token=`, until its
/// ticket (lina#1366). The nest has stripped `/api/lina` from the path this sees. It runs before the upgrade, so a
/// request without the token is answered 401 whether or not it asks for one.
async fn require_token(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let socket_token = (request.uri().path() == "/events")
        .then(|| query(request.uri(), "token"))
        .flatten();
    if holds_token(&app, header_token(&request))
        || holds_token(&app, socket_token.as_deref().map(str::as_bytes))
    {
        next.run(request).await
    } else {
        Refusal::Unauthorized.into_response()
    }
}

async fn talk(
    State(app): State<Arc<App>>,
    Path(agent): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Refusal> {
    // The limit admits every message the contract allows, so a body over it is refused as too long.
    let body = body.map_err(|_| Refusal::TooLong)?;
    let Json(request) = Json::<TalkRequest>::from_bytes(&body).unwrap_or_default();
    let message = request.message.unwrap_or_default();
    let words = message.trim();
    if words.is_empty() {
        return Err(Refusal::Empty);
    }
    if message.chars().count() > MAX_CHARS {
        return Err(Refusal::TooLong);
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
        Admission::UnknownAgent => return Err(Refusal::UnknownAgent(agent)),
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
async fn schedules(app: Arc<App>) {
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
        turn::run(&app.store, &app.model, &app.home, turn, frames, stop).await;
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
        None => Err(Refusal::UnknownAgent(agent)),
    }
}

async fn changes(State(app): State<Arc<App>>, uri: Uri, upgrade: WebSocketUpgrade) -> Response {
    let since = query(&uri, "since");
    upgrade.on_upgrade(async move |socket| events::stream(socket, &app.store, since).await)
}
