//! What `lina-core serve` serves under `/api/lina`: token check, shared state, views, events socket, and `Error`
//! refusals. Each domain lives in a file under `serve/`.

mod desk;
mod devices;
mod gate;
mod items;
mod large_files;
mod magpie;
mod push;
mod runner;
mod settings;
mod talk;

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher as _};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify, broadcast};
use tokio::time::Instant;
use url::form_urlencoded;

use crate::events;
use crate::forge::Git;
use crate::large_files::LargeFiles;
use crate::model::Magpie;
use crate::refine;
use crate::removal;
use crate::services::{AppTools, Services};
use crate::shells::Shells;
use crate::store::{self, AgentId, OwnerStore, Store, StoreError, Transaction};
use crate::talk::run::Engine;
use crate::talk::steer::Steers;
use crate::work::secrets::Vault;
use crate::work::{self, PairingId};

/// Kills every engine that runs with its process group; `main` calls it as the core shuts down.
pub use crate::wire::pump::end_engines;
pub use gate::{Origin, Owner};

const VERSION: u32 = 1;
type AppState = State<Arc<App>>;
type Res<T = Response> = Result<T, Refusal>;
type JsonRes<T = Value> = Result<Json<T>, Refusal>;

/// What `main` starts the core with. Fields are in name order, as [`App`]'s are.
pub struct Core {
    /// The one origin CORS answers for. None sends no CORS header.
    pub cors: Option<Origin>,
    /// Where proven run files commit and brain pages live; None keeps files staged and indexes no page.
    pub forge: Option<Git>,
    /// The engine program every turn and subagent run runs on (docs/core/engine.md).
    pub engine: PathBuf,
    /// Whether the goals' rules (crate::drive) run. Off is for tests: a core started so drives no goal.
    pub goal_driver: bool,
    /// How long a silent machine's run waits for it before another machine may take it.
    pub hold: Duration,
    /// The LINA home, whose credential stores the tools never read.
    pub home: PathBuf,
    /// Where a run's file over 8 MiB goes straight from the work machine; None routes every file through the core.
    pub large_files: Option<LargeFiles>,
    /// How long a runner's claim holds its run without a poll.
    pub lease: Duration,
    pub model: Magpie,
    /// Who may write through the app.
    pub owner: Owner,
    /// The owner's connection, for the writes `lina_app` cannot make.
    pub owner_store: OwnerStore,
    /// The install's vault; None answers every secrets operation `secrets_off`.
    pub secrets: Option<Arc<Vault>>,
    /// The collectors' spool the keep job reads; None stores nothing.
    pub spool: Option<PathBuf>,
    pub store: Store,
    /// How long a ticket for the events socket works.
    pub ticket_life: Duration,
    /// The longest a tool call may hold a turn.
    pub tool_limit: Duration,
    pub token: String,
}

struct App {
    engine: Engine,
    hold: Duration,
    large_files: Option<LargeFiles>,
    lease: Duration,
    night: Notify,
    owner: Owner,
    owner_store: OwnerStore,
    push_key: Option<String>,
    services: Services,
    spool: Option<PathBuf>,
    /// When this core started. No silent run is taken before one lease after it.
    started: Instant,
    /// Agents the owner stopped; subscribed before reference expansion so stops never block on locks.
    stops: broadcast::Sender<AgentId>,
    /// One-time tickets for `/events`, held in memory so a restart forgets them.
    tickets: Tickets,
    token: String,
    /// Turns waiting per conversation in `seq` order; entries exist exactly while their task lives.
    waiting: Mutex<talk::Queues>,
}

impl App {
    async fn shared<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, Refusal> {
        self.services
            .store
            .shared(work)
            .await
            .map_err(Refusal::store)
    }

    async fn scoped<R>(
        &self,
        agent: &AgentId,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, Refusal> {
        self.services
            .store
            .scoped(agent, work)
            .await
            .map_err(Refusal::store)
    }
}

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
    fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }
    fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, message)
    }
    fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }
    fn unprocessable(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, code, message)
    }
    fn too_large(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, code, message)
    }
    fn unavailable(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, code, message)
    }
    fn store(error: StoreError) -> Self {
        store::report(&error);
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "store_error",
            store::STORE_FAILED,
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
        Self::not_found("unknown_agent", format!("no agent {}", agent.as_str()))
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({"error": {"code": self.code, "message": self.message}})),
        )
            .into_response()
    }
}

pub async fn serve(listener: TcpListener, core: Core) -> io::Result<()> {
    // A crash can leave a forge call's clone behind, and no call is running yet.
    if let Some(forge) = &core.forge
        && let Err(error) = tokio::fs::remove_dir_all(&forge.scratch).await
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("lina-core: emptying {}: {error}", forge.scratch.display());
    }
    let (cors, goal_driver) = (core.cors, core.goal_driver);
    let vapid = push::Vapid::from_env();
    // Engine runs in its home when the agent has no workdir, so it must exist before the first turn.
    let home = core.home.join("engine");
    std::fs::create_dir_all(&home)?;
    let app = Arc::new(App {
        engine: Engine {
            program: core.engine,
            home,
        },
        hold: core.hold,
        large_files: core.large_files,
        lease: core.lease,
        night: Notify::new(),
        owner: core.owner,
        owner_store: core.owner_store,
        push_key: vapid.as_ref().map(|v| v.public.clone()),
        services: Services {
            app_tools: AppTools::All,
            embed: core.model.embedding(),
            forge: core.forge.map(Arc::new),
            home: core.home,
            model: core.model.recording(core.store.clone()),
            refine: Notify::new(),
            secrets: core.secrets,
            shells: Shells::default(),
            steers: Steers::default(),
            store: core.store,
            tool_limit: core.tool_limit,
        },
        spool: core.spool,
        started: Instant::now(),
        stops: broadcast::Sender::new(talk::STOPS),
        tickets: Tickets::new(core.ticket_life),
        token: core.token,
        waiting: Mutex::default(),
    });
    // One token layer over `/api/lina` so a route added later cannot miss the token check.
    let api = Router::new()
        .merge(desk::routes(large_files::file_limit(&app)))
        .merge(devices::routes())
        .route("/events/ticket", post(issue_ticket))
        .route("/events", get(changes))
        .merge(items::routes())
        .merge(magpie::routes())
        .merge(push::routes())
        .merge(settings::routes())
        .merge(talk::routes())
        .layer(DefaultBodyLimit::max(talk::MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            require_token,
        ));
    // Outside the token layer, so a preflight returns before that gate. Unset adds no layer.
    let api = match cors {
        Some(origin) => api.layer(middleware::from_fn_with_state(origin, gate::cors_layer)),
        None => api,
    };
    let router = Router::new()
        .nest("/api/lina", api)
        // Beside `/api/lina`: work machines use a machine token, and `/pair` trades a pairing code before having one.
        .nest(
            "/api/lina/runner",
            runner::routes(large_files::file_limit(&app)).merge(large_files::routes()),
        )
        .route("/api/lina/pair", post(devices::pair))
        .with_state(Arc::clone(&app));
    if let Some(vapid) = vapid {
        tokio::spawn(push::sender(Arc::clone(&app), vapid));
    }
    tokio::spawn(runner::leases(Arc::clone(&app)));
    tokio::spawn(runner::verifying(Arc::clone(&app)));
    if goal_driver {
        tokio::spawn(talk::goals(Arc::clone(&app)));
    } else {
        eprintln!("lina-core: the goal driver is off; no goal is driven");
    }
    if app.services.forge.is_some() {
        tokio::spawn(desk::committing(Arc::clone(&app)));
        tokio::spawn(desk::indexing(Arc::clone(&app)));
    }
    let refining = Arc::clone(&app);
    tokio::spawn(async move { refine::run(&refining.services, &refining.night).await });
    let removing = Arc::clone(&app);
    tokio::spawn(async move {
        let s = &removing.services;
        removal::daily(
            &s.store,
            &s.home,
            s.forge.as_deref(),
            removing.large_files.as_ref(),
        )
        .await;
    });
    tokio::spawn(talk::routines(app));
    // The gate checks the direct peer, so each request carries the address it came from.
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
}

#[derive(Clone, Copy)]
enum Caller {
    App,
    Paired(PairingId),
}

/// Looked up on every call so a revoked device token is refused on the next request.
async fn admits(app: &App, token: Option<&[u8]>) -> Result<Option<Caller>, StoreError> {
    if bool::from(token.unwrap_or_default().ct_eq(app.token.as_bytes())) {
        return Ok(Some(Caller::App));
    }
    let Some(token) = token.and_then(|t| str::from_utf8(t).ok()) else {
        return Ok(None);
    };
    Ok(app
        .services
        .store
        .shared(async |tx| work::pairing_by_token(tx, token).await)
        .await?
        .map(Caller::Paired))
}

fn query(uri: &Uri, name: &str) -> Option<String> {
    form_urlencoded::parse(uri.query()?.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// Token gate over `/api/lina` (`/` already stripped). Browsers cannot set headers on WebSocket upgrades, so `/events`
/// also admits a one-time `?ticket=` checked before upgrading.
async fn require_token(State(app): AppState, mut request: Request, next: Next) -> Response {
    let ticket = (request.uri().path() == "/events")
        .then(|| query(request.uri(), "ticket"))
        .flatten();
    let token = request
        .headers()
        .get("x-hermes-session-token")
        .map(HeaderValue::as_bytes);
    match admits(&app, token).await {
        Ok(Some(caller)) => {
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        Ok(None) if app.tickets.redeem(ticket.as_deref()).await => next.run(request).await,
        Ok(None) => Refusal::unauthorized().into_response(),
        Err(error) => Refusal::store(error).into_response(),
    }
}

fn json_body<T: DeserializeOwned>(body: Result<Bytes, BytesRejection>) -> Option<T> {
    Json::from_bytes(&body.ok()?).ok().map(|Json(v)| v)
}

fn json_field(body: Result<Bytes, BytesRejection>, name: &str) -> Option<String> {
    json_body::<Map<String, Value>>(body)?
        .get(name)?
        .as_str()
        .map(str::to_owned)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn mint() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the system random source");
    hex(&bytes)
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

fn stamped(fields: Value) -> Value {
    let mut view = json!({"version": VERSION, "at": now()});
    if let (Some(view), Value::Object(fields)) = (view.as_object_mut(), fields) {
        view.extend(fields);
    }
    view
}

fn etag_hash<T: Hash + ?Sized>(value: &T) -> String {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

fn holds(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|held| held.as_bytes() == etag.as_bytes())
}

fn tagged_bytes(
    headers: &HeaderMap,
    etag: String,
    media: &'static str,
    body: Vec<u8>,
    cache: Option<&'static str>,
) -> Response {
    let mut res = if holds(headers, &etag) {
        (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response()
    } else {
        (
            [
                (header::CONTENT_TYPE, media.to_owned()),
                (header::ETAG, etag),
            ],
            body,
        )
            .into_response()
    };
    if let Some(cache) = cache {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    }
    res
}

fn tagged_json(headers: &HeaderMap, body: &Value, strip_at: bool) -> Response {
    let raw = body.to_string();
    let etag = if strip_at {
        let mut stripped = body.clone();
        if let Some(fields) = stripped.as_object_mut() {
            fields.remove("at");
        }
        etag_hash(&stripped.to_string())
    } else {
        etag_hash(&raw)
    };
    tagged_bytes(headers, etag, "application/json", raw.into_bytes(), None)
}

fn tagged(headers: &HeaderMap, body: &Value) -> Response {
    tagged_json(headers, body, false)
}

fn tagged_stamped(headers: &HeaderMap, fields: Value) -> Response {
    tagged_json(headers, &stamped(fields), true)
}

struct Ticket {
    expires: Instant,
    pairing: Option<PairingId>,
}

struct Tickets {
    life: Duration,
    open: Mutex<HashMap<String, Ticket>>,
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

    async fn issue(&self, pairing: Option<PairingId>) -> IssuedTicket {
        let ticket = mint();
        let mut open = self.open.lock().await;
        let now = Instant::now();
        // Drop unredeemed tickets so they do not accumulate until restart.
        open.retain(|_, entry| now < entry.expires);
        open.insert(
            ticket.clone(),
            Ticket {
                expires: now + self.life,
                pairing,
            },
        );
        IssuedTicket {
            ticket,
            expires_in: self.life.as_secs(),
        }
    }

    async fn redeem(&self, ticket: Option<&str>) -> bool {
        let Some(ticket) = ticket else { return false };
        matches!(self.open.lock().await.remove(ticket), Some(entry) if Instant::now() < entry.expires)
    }

    async fn revoke(&self, pairing: PairingId) {
        self.open
            .lock()
            .await
            .retain(|_, entry| entry.pairing != Some(pairing));
    }
}

async fn issue_ticket(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
) -> Json<IssuedTicket> {
    let pairing = match caller {
        Caller::App => None,
        Caller::Paired(id) => Some(id),
    };
    Json(app.tickets.issue(pairing).await)
}

async fn changes(State(app): AppState, uri: Uri, upgrade: WebSocketUpgrade) -> Response {
    let since = query(&uri, "since");
    upgrade.on_upgrade(async move |socket| events::stream(socket, &app.services.store, since).await)
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[tokio::test]
    async fn revoking_a_pairing_drops_its_pending_tickets_and_keeps_others() {
        let tickets = Tickets::new(Duration::from_secs(60));
        let (first, second) = (PairingId(Uuid::new_v4()), PairingId(Uuid::new_v4()));
        let (t1, t2, t_app) = (
            tickets.issue(Some(first)).await.ticket,
            tickets.issue(Some(second)).await.ticket,
            tickets.issue(None).await.ticket,
        );
        tickets.revoke(first).await;
        assert!(!tickets.redeem(Some(&t1)).await);
        assert!(tickets.redeem(Some(&t2)).await);
        assert!(!tickets.redeem(Some(&t2)).await);
        assert!(tickets.redeem(Some(&t_app)).await);
    }
}
