//! The app's talk route and events socket: the token, the handlers and their errors in the contract's `Error` shape.

use std::convert::Infallible;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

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
use tokio::sync::mpsc;
use url::form_urlencoded;

use crate::events;
use crate::frames::Envelope;
use crate::model::Magpie;
use crate::store::{AgentId, Store, StoreError};
use crate::turn::{self, Admission, History};

const MAX_CHARS: usize = 4000;
/// Room for a message of MAX_CHARS with every character escaped as a surrogate pair, 12 bytes each.
const MAX_BODY_BYTES: usize = 64 * 1024;
const KEEPALIVE: Duration = Duration::from_secs(10);

/// The contract's `TalkRequest`. As the relay does, a body without a string `message` is an empty message.
#[derive(Default, Deserialize)]
struct TalkRequest {
    message: Option<String>,
}

struct App {
    store: Store,
    model: Magpie,
    token: String,
    /// The LINA home, whose credential stores the tools never read.
    home: PathBuf,
}

enum Refusal {
    Unauthorized,
    Empty,
    TooLong,
    UnknownAgent(AgentId),
    Busy,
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
            Self::Busy => (
                StatusCode::TOO_MANY_REQUESTS,
                "busy",
                "a turn of this conversation is still running".to_owned(),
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
        home,
    });
    let router = Router::new()
        .route("/api/lina/agents/{agent}/talk", post(talk).get(history))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            require_token,
        ))
        .route(
            "/api/lina/events",
            get(changes).layer(middleware::from_fn_with_state(
                Arc::clone(&app),
                require_socket_token,
            )),
        )
        .with_state(app);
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

async fn require_token(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    if holds_token(&app, header_token(&request)) {
        next.run(request).await
    } else {
        Refusal::Unauthorized.into_response()
    }
}

/// A browser cannot set a header on a WebSocket, so the socket also takes the token as `?token=`. It runs before the
/// upgrade, so a request without the token is answered 401 whether or not it asks for one.
async fn require_socket_token(
    State(app): State<Arc<App>>,
    request: Request,
    next: Next,
) -> Response {
    let token = query(request.uri(), "token");
    if holds_token(&app, header_token(&request))
        || holds_token(&app, token.as_deref().map(str::as_bytes))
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
    let agent = AgentId::new(agent);
    let turn = match turn::admit(&app.store, &agent, words)
        .await
        .map_err(Refusal::store)?
    {
        Admission::Admitted(turn) => turn,
        Admission::UnknownAgent => return Err(Refusal::UnknownAgent(agent)),
        Admission::Busy => return Err(Refusal::Busy),
    };
    let envelope = Envelope::new(turn.conversation.to_string(), turn.id.to_string());
    let (frames, receiver) = mpsc::unbounded_channel();
    tokio::spawn(async move { turn::run(&app.store, &app.model, &app.home, turn, frames).await });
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
