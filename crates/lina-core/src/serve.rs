//! The app's talk route, its stop path and its events socket: the token, the one-time ticket, the handlers, the turns
//! that wait in each conversation, and the errors in the contract's `Error` shape.

mod items;
mod local;
mod magpie;
mod reports;
mod settings;
mod view;

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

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
use serde::{Deserialize, Serialize};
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
    /// The public key of the VAPID key in the environment when the core started; None when push is off.
    push_key: Option<String>,
    /// One-time tickets for the events socket. The map is this process's memory, so a restart forgets them.
    tickets: Tickets,
}

/// 32 random bytes, hex-encoded, each kept with the instant it stops working.
struct Tickets {
    life: Duration,
    open: Mutex<HashMap<String, Instant>>,
}

#[derive(Serialize)]
struct IssuedTicket {
    ticket: String,
    expires_in: u64,
}

impl Tickets {
    fn new(life: Duration) -> Self {
        Self {
            life,
            open: Mutex::default(),
        }
    }

    async fn issue(&self) -> IssuedTicket {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).expect("the system random source");
        let mut ticket = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            ticket.push_str(&format!("{byte:02x}"));
        }
        let mut open = self.open.lock().await;
        let now = Instant::now();
        // A ticket nobody redeems would stay until restart.
        open.retain(|_, end| now < *end);
        open.insert(ticket.clone(), now + self.life);
        IssuedTicket {
            ticket,
            expires_in: self.life.as_secs(),
        }
    }

    async fn redeem(&self, ticket: Option<&str>) -> bool {
        let Some(ticket) = ticket else {
            return false;
        };
        matches!(
            self.open.lock().await.remove(ticket),
            Some(end) if Instant::now() < end
        )
    }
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
    InvalidRange,
    UnknownItem,
    InvalidVersion,
    UnknownReport,
    InvalidLimit,
    UnknownRevision,
    InvalidRoute,
    UnknownAvatar,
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
            Self::InvalidRange => (
                StatusCode::BAD_REQUEST,
                "invalid_range",
                "range must be today, 7d or 30d".to_owned(),
            ),
            Self::UnknownItem => (
                StatusCode::NOT_FOUND,
                "unknown_item",
                "no goal, task or wait has this id".to_owned(),
            ),
            Self::InvalidVersion => (
                StatusCode::BAD_REQUEST,
                "invalid_version",
                "version must be a whole number from 1".to_owned(),
            ),
            Self::UnknownReport => (
                StatusCode::NOT_FOUND,
                "unknown_report",
                "no report or version has this id".to_owned(),
            ),
            Self::InvalidLimit => (
                StatusCode::BAD_REQUEST,
                "invalid_limit",
                "limit must be a whole number from 1 to 500".to_owned(),
            ),
            Self::UnknownRevision => (
                StatusCode::NOT_FOUND,
                "unknown_revision",
                "no settings revision has this number".to_owned(),
            ),
            Self::InvalidRoute => (
                StatusCode::BAD_REQUEST,
                "invalid_route",
                r#"the body is {"labels": [text], "size": "S"|"M"|"L"|null}"#.to_owned(),
            ),
            Self::UnknownAvatar => (
                StatusCode::NOT_FOUND,
                "unknown_avatar",
                "no picture for this agent".to_owned(),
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
    ticket_life: Duration,
) -> io::Result<()> {
    let app = Arc::new(App {
        store,
        model,
        token,
        waiting: Mutex::default(),
        stops: broadcast::Sender::new(STOPS),
        home,
        push_key: local::push::public_key(),
        tickets: Tickets::new(ticket_life),
    });
    // One layer over the whole prefix, so a route added later cannot miss the token check.
    let api = Router::new()
        .route("/agents", get(items::agents))
        .route("/agents/{agent}/talk", post(talk).get(history))
        .route("/agents/{agent}/talk/stop", post(stop))
        .route("/agents/{agent}/avatar", get(local::avatar))
        .route("/devices", get(local::devices))
        .route("/status/checks", get(local::status_checks))
        .route("/push/key", get(local::push_key))
        .route("/work/items", get(items::list))
        .route("/work/items/{id}", get(items::one))
        .route("/reports", get(reports::list))
        .route("/reports/{id}", get(reports::one))
        .route("/work/settings", get(settings::current))
        .route("/work/settings/history", get(settings::history))
        .route("/work/settings/history/{rev}", get(settings::one))
        .route("/work/settings/route", post(settings::route))
        .route("/models/state", get(magpie::models_state))
        .route("/quota", get(magpie::quota))
        .route("/usage", get(magpie::usage))
        .route("/work/settings/models", get(magpie::models))
        .route("/events/ticket", post(issue_ticket))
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

/// One layer over the prefix. The nest has stripped `/api/lina` from the path this sees. A browser cannot set a
/// header on the socket, so `/events` also takes a one-time ticket as `?ticket=`. The token in the address is not a
/// credential. This runs before the upgrade, so a request with neither the header nor a live ticket is answered 401.
async fn require_token(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let ticket = (request.uri().path() == "/events")
        .then(|| query(request.uri(), "ticket"))
        .flatten();
    if holds_token(&app, header_token(&request)) || app.tickets.redeem(ticket.as_deref()).await {
        next.run(request).await
    } else {
        Refusal::Unauthorized.into_response()
    }
}

async fn issue_ticket(State(app): State<Arc<App>>) -> Json<IssuedTicket> {
    Json(app.tickets.issue().await)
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
