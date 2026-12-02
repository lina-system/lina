//! What `lina-core serve` serves the app under `/api/lina`: the token check, the state the handlers share and the
//! errors in the contract's `Error` shape. Each part is a file of `serve/` with its own routes, handlers and refusals;
//! this file only composes them.

mod events;
mod items;
mod talk;

use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::json;
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, broadcast};
use url::form_urlencoded;

use crate::model::Magpie;
use crate::store::{AgentId, Store, StoreError};
use crate::turn;

/// What `main` starts the core with. Its fields are in name order, as [`App`]'s are: a new one has its own place, so
/// two changes that each add one do not meet at the tail.
pub struct Core {
    /// The LINA home, whose credential stores the tools never read.
    pub home: PathBuf,
    pub model: Magpie,
    pub store: Store,
    pub token: String,
}

struct App {
    home: PathBuf,
    model: Magpie,
    /// The agents the owner stopped. A talk turn hears them from before its admission and a schedule's turn from when
    /// it is queued, so the stop path takes no lock.
    stops: broadcast::Sender<AgentId>,
    store: Store,
    token: String,
    /// The turns that wait, by conversation, in `seq` order. A conversation has an entry exactly while its task lives.
    waiting: Mutex<talk::Queues>,
}

/// An error in the contract's `Error` shape. A refusal only one part gives is a function of that part's file.
struct Refusal {
    status: StatusCode,
    code: &'static str,
    message: String,
}

impl Refusal {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn store(error: StoreError) -> Self {
        turn::report(&error);
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store_error",
            turn::STORE_FAILED,
        )
    }

    fn unauthorized() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "the session token is missing or wrong",
        )
    }

    fn unknown_agent(agent: &AgentId) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "unknown_agent",
            format!("no agent {}", agent.as_str()),
        )
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let body = json!({"error": {"code": self.code, "message": self.message}});
        (self.status, Json(body)).into_response()
    }
}

pub async fn serve(listener: TcpListener, core: Core) -> io::Result<()> {
    let app = Arc::new(App {
        home: core.home,
        model: core.model,
        stops: broadcast::Sender::new(talk::STOPS),
        store: core.store,
        token: core.token,
        waiting: Mutex::default(),
    });
    // The parts, in name order. One layer over the whole prefix, so a route added later cannot miss the token check.
    let api = Router::new()
        .merge(events::routes())
        .merge(items::routes())
        .merge(talk::routes())
        .layer(DefaultBodyLimit::max(talk::MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            require_token,
        ));
    let router = Router::new()
        .nest("/api/lina", api)
        .with_state(Arc::clone(&app));
    tokio::spawn(talk::schedules(app));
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
        Refusal::unauthorized().into_response()
    }
}
