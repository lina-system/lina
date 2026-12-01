//! The app's talk route: the token, the two handlers and their errors in the contract's `Error` shape.

use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::sse::{KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::stream;
use serde_json::{Value, json};
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

use crate::frames::Envelope;
use crate::model::Magpie;
use crate::store::{AgentId, Store, StoreError};
use crate::turn::{self, Admission, History};

const MAX_CHARS: usize = 4000;
const KEEPALIVE: Duration = Duration::from_secs(10);

struct App {
    store: Store,
    model: Magpie,
    token: String,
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
) -> io::Result<()> {
    let app = Arc::new(App {
        store,
        model,
        token,
    });
    let router = Router::new()
        .route("/api/lina/agents/{agent}/talk", post(talk).get(history))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            require_token,
        ))
        .with_state(app);
    axum::serve(listener, router).await
}

async fn require_token(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get("x-hermes-session-token")
        .map_or(&[][..], |token| token.as_bytes());
    if token.ct_eq(app.token.as_bytes()).into() {
        next.run(request).await
    } else {
        Refusal::Unauthorized.into_response()
    }
}

async fn talk(
    State(app): State<Arc<App>>,
    Path(agent): Path<String>,
    body: Bytes,
) -> Result<Response, Refusal> {
    // As the relay does: a body without a string `message` is an empty message.
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let message = body["message"].as_str().unwrap_or_default();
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
    tokio::spawn(async move { turn::run(&app.store, &app.model, turn, frames).await });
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
