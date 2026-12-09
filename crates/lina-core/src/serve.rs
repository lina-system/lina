//! What `lina-core serve` serves the app under `/api/lina`: the token check, the state the handlers share and the
//! errors in the contract's `Error` shape. Each part is a file of `serve/` with its own routes, handlers and refusals;
//! this file only composes them.

mod agent_usage;
mod agents;
mod artifacts;
mod automations;
mod brain;
mod connections;
mod cors;
mod desk;
mod devices;
mod events;
mod gate;
mod items;
mod large_files;
mod local;
mod magpie;
mod notices;
mod pairings;
mod push;
mod questions;
mod reports;
mod runner;
mod settings;
mod talk;
mod view;

use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::json;
use subtle::ConstantTimeEq as _;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify, broadcast};
use tokio::time::Instant;
use url::form_urlencoded;

use crate::ask::Questions;
use crate::forge::Git;
use crate::hooks::Hooks;
use crate::large_files::LargeFiles;
use crate::mcp::Servers;
use crate::model::Magpie;
use crate::refine;
use crate::removal;
use crate::shells::Shells;
use crate::steer::Steers;
use crate::store::{self, AgentId, OwnerStore, Store, StoreError};
use crate::work;

use crate::talk::run::Engine;
/// Ends every running terminal command with its group; `main` calls it as the core shuts down.
pub use crate::tools::end_terminals;
use crate::turn::{AppTools, Running, Services};
use crate::work::secrets::Vault;

/// Kills every engine that runs with its process group; `main` calls it as the core shuts down.
pub use crate::wire::pump::end_engines;
pub use cors::Origin;
pub use gate::Owner;

/// What `main` starts the core with. Its fields are in name order, as [`App`]'s are: a new one has its own place, so
/// two changes that each add one do not meet at the tail.
pub struct Core {
    /// The one origin CORS answers for. None sends no CORS header.
    pub cors: Option<Origin>,
    /// Where a proven run's files are committed and the brain's page files are read; None keeps the files staged in the
    /// home and indexes no page.
    pub forge: Option<Git>,
    /// The engine program every turn and subagent run runs on; None runs them on the core's own loop. Temporary: it goes
    /// when that loop is deleted (docs/core/engine.md).
    pub engine: Option<PathBuf>,
    /// Whether the goals' rules (crate::drive) run. Off is for tests: a core started so drives no goal.
    pub goal_driver: bool,
    /// How long a silent machine's run waits for it before another machine may take it.
    pub hold: Duration,
    /// The LINA home, whose credential stores the tools never read.
    pub home: PathBuf,
    /// The shell hooks of the home, read once when the core starts.
    pub hooks: Hooks,
    /// Where a run's file over 8 MiB goes, straight from the work machine; None sends every file through the core.
    pub large_files: Option<LargeFiles>,
    /// How long a runner's claim holds its run without a poll.
    pub lease: Duration,
    pub model: Magpie,
    /// Who may write through the app.
    pub owner: Owner,
    /// The owner's connection, for the writes `lina_app` cannot make.
    pub owner_store: OwnerStore,
    /// The longest a question to the person holds a turn; then it becomes their to-do.
    pub question_limit: Duration,
    /// The install's vault; None answers every secrets operation `secrets_off`.
    pub secrets: Option<Arc<Vault>>,
    /// The MCP servers of the home; every turn offers their tools.
    pub servers: Servers,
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
    /// The engine every turn and subagent run runs on; None runs them on the core's own loop.
    engine: Option<Engine>,
    hold: Duration,
    large_files: Option<LargeFiles>,
    lease: Duration,
    /// Wakes the refine loop for the nightly batch.
    night: Notify,
    owner: Owner,
    owner_store: OwnerStore,
    /// The public key of the VAPID key in the environment when the core started; None when push is off.
    push_key: Option<String>,
    services: Services,
    spool: Option<PathBuf>,
    /// When this core started. No silent run is taken before one lease after it.
    started: Instant,
    /// The agents the owner stopped. A talk turn hears them from when its request is accepted, before a reference
    /// is fetched, and a routine's turn from when it is queued, so the stop path takes no lock.
    stops: broadcast::Sender<AgentId>,
    /// One-time tickets for the events socket. The map is this process's memory, so a restart forgets them.
    tickets: events::Tickets,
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
    // A crash can leave a forge call's clone behind, and no call is running yet.
    if let Some(forge) = &core.forge
        && let Err(error) = tokio::fs::remove_dir_all(&forge.scratch).await
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("lina-core: emptying {}: {error}", forge.scratch.display());
    }
    let cors = core.cors;
    let goal_driver = core.goal_driver;
    let vapid = push::Vapid::from_env();
    // The engine runs in its home when the agent has no working folder, so the folder is there before a turn.
    let engine = match core.engine {
        Some(program) => {
            let home = core.home.join("engine");
            std::fs::create_dir_all(&home)?;
            Some(Engine { program, home })
        }
        None => None,
    };
    let app = Arc::new(App {
        engine,
        hold: core.hold,
        large_files: core.large_files,
        lease: core.lease,
        night: Notify::new(),
        owner: core.owner,
        owner_store: core.owner_store,
        push_key: vapid.as_ref().map(|vapid| vapid.public.clone()),
        services: Services {
            app_tools: AppTools::All,
            embed: core.model.embedding(),
            forge: core.forge.map(Arc::new),
            home: core.home,
            hooks: core.hooks,
            model: core.model.recording(core.store.clone()),
            questions: Arc::new(Questions::new(core.question_limit)),
            refine: Notify::new(),
            running: Running::default(),
            secrets: core.secrets,
            servers: core.servers,
            shells: Shells::default(),
            steers: Steers::default(),
            store: core.store,
            tool_limit: core.tool_limit,
        },
        spool: core.spool,
        started: Instant::now(),
        stops: broadcast::Sender::new(talk::STOPS),
        tickets: events::Tickets::new(core.ticket_life),
        token: core.token,
        waiting: Mutex::default(),
    });
    // The parts, in name order. One layer over the whole prefix, so a route added later cannot miss the token check.
    let api = Router::new()
        .merge(agent_usage::routes())
        .merge(agents::routes())
        .merge(artifacts::routes())
        .merge(automations::routes())
        .merge(desk::routes(large_files::file_limit(&app)))
        .merge(devices::routes())
        .merge(events::routes())
        .merge(items::routes())
        .merge(local::routes())
        .merge(magpie::routes())
        .merge(notices::routes())
        .merge(pairings::routes())
        .merge(push::routes())
        .merge(questions::routes())
        .merge(connections::routes())
        .merge(reports::routes())
        .merge(settings::routes())
        .merge(talk::routes())
        .layer(DefaultBodyLimit::max(talk::MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            require_token,
        ));
    // Outside the token layer, so a preflight returns before that gate. Unset adds no layer.
    let api = match cors {
        Some(origin) => api.layer(middleware::from_fn_with_state(origin, cors::layer)),
        None => api,
    };
    let router = Router::new()
        .nest("/api/lina", api)
        // Beside the layer above: a work machine holds its machine token, not the app's.
        .nest(
            "/api/lina/runner",
            runner::routes(large_files::file_limit(&app)).merge(large_files::routes()),
        )
        // Beside the layer too: a device trades its pairing code here before it holds a token.
        .route("/api/lina/pair", post(pairings::pair))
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
        tokio::spawn(artifacts::committing(Arc::clone(&app)));
        tokio::spawn(brain::indexing(Arc::clone(&app)));
    }
    let refining = Arc::clone(&app);
    tokio::spawn(async move { refine::run(&refining.services, &refining.night).await });
    let removing = Arc::clone(&app);
    tokio::spawn(async move {
        let services = &removing.services;
        let (forge, large_files) = (services.forge.as_deref(), removing.large_files.as_ref());
        removal::daily(&services.store, &services.home, forge, large_files).await;
    });
    tokio::spawn(talk::routines(app));
    // The gate checks the direct peer, so each request carries the address it came from.
    let service = router.into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(listener, service).await
}

fn holds_token(app: &App, token: Option<&[u8]>) -> bool {
    token.unwrap_or_default().ct_eq(app.token.as_bytes()).into()
}

/// Whether the header holds the app token or a paired device's. A device's is looked up on every call, so one taken
/// back is refused on the next.
async fn admits(app: &App, token: Option<&[u8]>) -> Result<bool, StoreError> {
    if holds_token(app, token) {
        return Ok(true);
    }
    let Some(token) = token.and_then(|token| str::from_utf8(token).ok()) else {
        return Ok(false);
    };
    app.services
        .store
        .shared(async |transaction| work::pairing_by_token(transaction, token).await)
        .await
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
/// credential. This runs before the upgrade, so a request with neither a token in the header nor a live ticket is
/// answered 401.
async fn require_token(State(app): State<Arc<App>>, request: Request, next: Next) -> Response {
    let ticket = (request.uri().path() == "/events")
        .then(|| query(request.uri(), "ticket"))
        .flatten();
    let token = header_token(&request);
    let admitted = match admits(&app, token).await {
        Ok(admitted) => admitted,
        Err(error) => return Refusal::store(error).into_response(),
    };
    if admitted || app.tickets.redeem(ticket.as_deref()).await {
        next.run(request).await
    } else {
        Refusal::unauthorized().into_response()
    }
}
