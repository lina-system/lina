//! What `lina-core serve` serves under `/api/lina`: token check, shared state, views, events socket, and `Error`
//! refusals. `talk` and `channels` bring their own routes; the rest are files under `serve/`.

mod access;
mod agent_skills;
mod app;
mod capture;
mod decisions;
mod desk;
mod device_sign_in;
mod devices;
mod duties;
mod feed;
mod forge;
pub(crate) mod gate;
pub(crate) mod goal_sources;
pub(crate) mod intake;
pub(crate) mod items;
pub(crate) mod large_files;
mod machines;
mod magpie;
mod mail_period;
mod mail_recovery;
mod node;
mod notebook;
mod oauth;
mod outgoing;
mod passkeys;
mod preview;
mod push;
mod queued_edit;
mod receipt;
mod scenarios;
mod settings;
pub(crate) mod talk;
mod views;
mod work_search;

use std::{
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher as _},
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Request, State, rejection::BytesRejection, ws::WebSocketUpgrade},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq as _;
use tokio::{
    net::TcpListener,
    sync::{Mutex, Notify, broadcast, watch},
    time::Instant,
};
use tokio_postgres::types::ToSql;
use url::form_urlencoded;
use uuid::Uuid;

use crate::{
    events,
    forge::Git,
    forge::sync::OutsideSync,
    large_files::LargeFiles,
    memory::refine,
    model::Magpie,
    panics,
    permissions::{self, PairingId, secrets::Vault},
    removal,
    services::{AppTools, Services},
    store::{self, AgentId, OwnerStore, Store, StoreError, Transaction},
    talk::{run::Engine, running::Running, shells::Shells, steer::Steers},
};

/// Kills every engine that runs with its process group; `main` calls it as the core shuts down.
pub use crate::wire::pump::end_engines;
pub use gate::{HalfOwner, Origin, Owner, PublicUrl};
pub use receipt::goal_receipt;

pub const DEFAULT_ENGINE_LIMIT: std::num::NonZeroU16 = std::num::NonZeroU16::new(4).unwrap();

macro_rules! store_loops {
    ($($variant:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        enum StoreLoop {
            $($variant,)+
        }

        impl StoreLoop {
            const ALL: &'static [Self] = &[$(Self::$variant,)+];
        }
    };
}

// Single list read by both the loop spawner in `serve_with_routine_clock` and `background_connections`.
// Every loop that `serve` can start and that uses the store belongs here.
store_loops!(
    PushNotices,
    PushDispatch,
    BackgroundWakes,
    GoalDriver,
    DeskCommits,
    ForgeCopy,
    DeskIndexing,
    PreviewSweep,
    QuotaSamples,
    NodeRequests,
    DeviceSignIns,
    InnerLife,
    Refining,
    SelfRefining,
    ChannelReaders,
    DailyRemoval,
    GoalActivity,
    Routines,
);

/// Store connections reserved for the background loops [`serve`] can start, aside from the outside
/// Forge copy (`--forge-sync`), which adds one more when enabled.
pub const BACKGROUND_CONNECTIONS: usize = background_connections(false);

pub const fn background_connections(forge_sync: bool) -> usize {
    let mut count = 0;
    let mut i = 0;
    while i < StoreLoop::ALL.len() {
        if forge_sync || !matches!(StoreLoop::ALL[i], StoreLoop::ForgeCopy) {
            count += 1;
        }
        i += 1;
    }
    count
}

const VERSION: u32 = 1;
pub(crate) type AppState = State<Arc<App>>;
pub(crate) type Res<T = Response> = Result<T, Refusal>;
pub(crate) type JsonRes<T = Value> = Result<Json<T>, Refusal>;

/// What `main` starts the core with. Fields are in name order, as [`App`]'s are.
pub struct Core {
    /// The built web app, served under `/app/`. Unset serves no app.
    pub app: Option<PathBuf>,
    pub cors: Option<Origin>,
    pub forge: Option<Git>,
    /// The outside host the Forge's branches are copied to. Unset copies them nowhere.
    pub forge_sync: Option<OutsideSync>,
    pub engine: PathBuf,
    pub engine_limit: std::num::NonZeroU16,
    /// Off is for tests: a core started so drives no goal.
    pub goal_driver: bool,
    pub hold: Duration,
    pub home: PathBuf,
    pub large_files: LargeFiles,
    pub lease: Duration,
    pub model: Magpie,
    pub owner: Owner,
    pub owner_store: OwnerStore,
    /// How long an address of a run's preview answers (docs/core/preview.md).
    pub preview_life: Duration,
    /// Where the owner's browsers open this core. Unset, no sign-in is offered the core's callback page as its
    /// address (docs/core/mcp.md).
    pub public_url: Option<PublicUrl>,
    /// The program that prints another tool's screen summaries (crate::capture::outside). It runs only while the owner
    /// has its source switched on. Unset adds no source.
    pub screen_summaries: Option<PathBuf>,
    pub secrets: Option<Arc<Vault>>,
    pub spool: Option<PathBuf>,
    /// When a quiet running run wakes its goal session, and when the core stops it (crate::goals::stall).
    pub stall: crate::goals::Stall,
    pub store: Store,
    pub ticket_life: Duration,
    pub tool_limit: Duration,
    pub token: String,
}

pub(crate) struct App {
    pub(crate) clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
    prompts: device_sign_in::Prompts,
    engine: Engine,
    edit_released: watch::Sender<u64>,
    /// Random id made in memory at each core start so event cursors from before a restart resync.
    events_boot: String,
    hold: Duration,
    /// Held while an import of earlier channel messages runs.
    importing: Mutex<()>,
    pub(crate) large_files: LargeFiles,
    lease: Duration,
    activity: Arc<Notify>,
    night: Notify,
    /// The same nightly wake, for the self refiner.
    self_night: Notify,
    mail_recovery: Mutex<Option<mail_recovery::Hold>>,
    mail_periods: Mutex<HashMap<Uuid, crate::scheduler::period::Binding>>,
    mail_endpoint: String,
    owner: Owner,
    pub(crate) owner_store: OwnerStore,
    previews: preview::Previews,
    push_key: Option<String>,
    /// Pairings removed during this core process; open streams watch it and close immediately.
    revoked: watch::Sender<HashSet<PairingId>>,
    pub(crate) services: Services,
    spool: Option<PathBuf>,
    stall: crate::goals::Stall,
    /// When this core started. No silent run is taken before one lease after it.
    pub(crate) started: Instant,
    reports: Mutex<node::live::Reports>,
    /// Agents the owner stopped; subscribed before reference expansion so stops never block on locks.
    pub(crate) stops: broadcast::Sender<AgentId>,
    pub(crate) replies: talk::Replies,
    tickets: Tickets,
    token: String,
    driving: Mutex<()>,
    pub(crate) waiting: Mutex<talk::Queues>,
}

impl App {
    pub(crate) fn now(&self) -> f64 {
        (self.clock)()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64()
    }

    /// How long a node goes unheard before it counts as silent, for the alert (lina#2557) and for the app alike.
    fn silence(&self) -> Duration {
        self.lease + self.hold
    }

    pub(crate) async fn shared<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> Result<R, Refusal> {
        self.services
            .store
            .shared(work)
            .await
            .map_err(Refusal::store)
    }
    pub(crate) async fn scoped<R>(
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
    async fn shared_json(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Value>, Refusal> {
        self.shared(async |tx| {
            Ok(tx
                .query(sql, params)
                .await?
                .iter()
                .map(|r| r.get(0))
                .collect())
        })
        .await
    }
    pub(crate) fn revocation(&self, caller: Caller) -> Option<events::Revocation> {
        match caller {
            Caller::App => None,
            Caller::Paired(id) => Some(events::Revocation::new(id, self.revoked.subscribe())),
        }
    }
    fn is_revoked(&self, caller: Caller) -> bool {
        match caller {
            Caller::App => false,
            Caller::Paired(id) => self.revoked.borrow().contains(&id),
        }
    }
}

pub(crate) struct Refusal {
    status: StatusCode,
    code: &'static str,
    message: String,
}

macro_rules! refusal_ctors {
    ($($name:ident => $status:ident),* $(,)?) => {
        $(pub(crate) fn $name(code: &'static str, message: impl Into<String>) -> Self { Self::new(StatusCode::$status, code, message) })*
    };
}

impl Refusal {
    pub(crate) fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
    refusal_ctors!(bad_request => BAD_REQUEST, not_found => NOT_FOUND, conflict => CONFLICT, unprocessable => UNPROCESSABLE_ENTITY, too_large => PAYLOAD_TOO_LARGE, unavailable => SERVICE_UNAVAILABLE);
    pub(crate) fn store(error: StoreError) -> Self {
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
    pub(crate) fn unknown_agent(agent: &AgentId) -> Self {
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
    serve_with_readers(
        listener,
        core,
        crate::channels::readers::Endpoints::default(),
    )
    .await
}

pub async fn serve_with_readers(
    listener: TcpListener,
    core: Core,
    endpoints: crate::channels::readers::Endpoints,
) -> io::Result<()> {
    serve_with_routine_clock(
        listener,
        core,
        endpoints,
        SystemTime::now,
        watch::Sender::new(0),
    )
    .await
}

/// `reader_passes` counts the channel reader passes that have finished, their mail backfills included.
pub async fn serve_with_routine_clock(
    listener: TcpListener,
    mut core: Core,
    endpoints: crate::channels::readers::Endpoints,
    routine_now: impl Fn() -> SystemTime + Send + Sync + 'static,
    reader_passes: watch::Sender<u64>,
) -> io::Result<()> {
    for agent in crate::world::folders::adopt(&core.home)? {
        eprintln!(
            "lina-core: moved {0}/profiles/{1} to {0}/agents/{1}",
            core.home.display(),
            agent
        );
    }
    // A crash can leave a forge call's clone behind, and no call is running yet.
    if let Some(forge) = &core.forge
        && let Err(error) = tokio::fs::remove_dir_all(&forge.scratch).await
        && error.kind() != io::ErrorKind::NotFound
    {
        eprintln!("lina-core: emptying {}: {error}", forge.scratch.display());
    }
    if let Err(error) = core.large_files.clear_unfinished().await {
        eprintln!("lina-core: emptying the unfinished uploads: {error}");
    }
    let (cors, goal_driver, forge_sync) = (core.cors, core.goal_driver, core.forge_sync);
    let screen_summaries = core.screen_summaries;
    let app_folder = core.app;
    let vapid = push::Vapid::from_env();
    let model = core.model.recording(core.store.clone());
    let world_clock = crate::application::context::system_clock();
    // Engine runs in its home when the agent has no workdir, so it must exist before the first turn.
    let home = core.home.join(crate::permissions::policy::ENGINE);
    std::fs::create_dir_all(&home)?;
    let mcp_oauth = Arc::new(
        permissions::mcp_oauth::McpOAuthRuntime::serving(
            core.home.clone(),
            core.store.clone(),
            core.owner_store.clone(),
            core.public_url.map(PublicUrl::into_origin),
        )
        .await?,
    );
    mcp_oauth.proxy.start().await?;
    let clock: Arc<dyn Fn() -> SystemTime + Send + Sync> = Arc::new(routine_now);
    let app = Arc::new(App {
        clock: Arc::clone(&clock),
        prompts: Default::default(),
        engine: Engine {
            engines: crate::wire::engines::Engines::new(usize::from(core.engine_limit.get())),
            program: core.engine,
            home,
        },
        edit_released: watch::Sender::new(0),
        events_boot: Uuid::new_v4().simple().to_string(),
        hold: core.hold,
        large_files: core.large_files,
        lease: core.lease,
        activity: Arc::default(),
        importing: Mutex::default(),
        night: Notify::new(),
        self_night: Notify::new(),
        mail_recovery: Mutex::default(),
        mail_periods: Mutex::default(),
        mail_endpoint: endpoints.mail.clone(),
        owner: core.owner.listening_on(listener.local_addr()?.port()),
        owner_store: core.owner_store,
        previews: preview::Previews::new(core.preview_life),
        push_key: vapid.as_ref().map(|v| v.public.clone()),
        revoked: watch::Sender::new(HashSet::new()),
        services: Services {
            app_tools: AppTools::All,
            background: crate::talk::background::Background::default(),
            briefing: crate::memory::briefing::Options::default(),
            embed: model.embedding(),
            forge: core.forge.map(Arc::new),
            home: core.home,
            learned_findings: crate::memory::learn::findings::delivery_enabled(),
            mcp_oauth: Some(mcp_oauth),
            presend: Arc::new(crate::talk::bond_guard::BondReplyBoundary::new(
                core.store.clone(),
                Arc::new(model.clone()),
                Arc::new(crate::application::inner_layer::StoredInner(
                    core.store.clone(),
                )),
                Arc::clone(&world_clock),
            )),
            model,
            inner_life: Notify::new(),
            refine: Notify::new(),
            running: Running::default(),
            secrets: core.secrets,
            shells: Shells::default(),
            steers: Steers::default(),
            world_state: Arc::new(crate::application::inner_layer::LiveInner::new(
                core.store.clone(),
                world_clock,
            )),
            store: core.store,
            summary_claims: crate::memory::refine::summary::Claims::default(),
            tool_limit: core.tool_limit,
        },
        spool: core.spool,
        stall: core.stall,
        started: Instant::now(),
        reports: Mutex::new(node::live::Reports::new(core.hold)),
        stops: broadcast::Sender::new(talk::STOPS),
        replies: talk::Replies::default(),
        tickets: Tickets::new(core.ticket_life),
        token: core.token,
        driving: Mutex::default(),
        waiting: Mutex::default(),
    });
    // Fail jobs the last run left running before any leftover turn can start a new one.
    match crate::talk::background::recover(&app.services.store).await {
        Ok(ready) if !ready.is_empty() => app.services.background.notify(),
        Ok(_) => {}
        Err(error) => crate::store::report(&error),
    }
    items::recover_registrations(&app).await;
    // One token layer over `/api/lina` so a route added later cannot miss the token check.
    let mut api = Router::new()
        .merge(capture::routes())
        .merge(crate::channels::routes::routes())
        .merge(mail_recovery::routes())
        .merge(decisions::routes())
        .merge(desk::routes())
        .merge(views::routes())
        .merge(access::routes())
        .merge(agent_skills::routes())
        .merge(devices::routes())
        .merge(duties::routes())
        .merge(feed::routes())
        .merge(machines::routes())
        .merge(forge::routes())
        .route("/events/ticket", post(issue_ticket))
        .route("/events", get(changes))
        .merge(intake::routes())
        .merge(items::routes())
        .merge(large_files::app_routes())
        .route("/goals/search", post(work_search::search))
        .merge(magpie::routes())
        .merge(notebook::routes())
        .merge(oauth::routes())
        .merge(outgoing::routes())
        .merge(passkeys::routes())
        .merge(preview::routes())
        .merge(push::routes())
        .merge(queued_edit::routes())
        .merge(scenarios::routes())
        .merge(settings::routes())
        .merge(talk::routes())
        .merge(crate::talk::routes::routes())
        .layer(DefaultBodyLimit::max(talk::MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&app),
            require_token,
        ));
    // Outside the token layer, so a preflight returns before that gate. Unset adds no layer.
    if let Some(origin) = cors {
        api = api.layer(middleware::from_fn_with_state(origin, gate::cors_layer));
    }
    let mut router = Router::new()
        .nest("/api/lina", api)
        // Beside `/api/lina`: nodes use a node token, and `/pair` trades a pairing code before having one.
        .nest(
            "/api/lina/node",
            node::routes()
                .merge(large_files::routes())
                .merge(preview::node_routes()),
        )
        .route("/api/lina/pair", post(devices::pair))
        .merge(large_files::signed_routes())
        .merge(preview::page_routes())
        .merge(oauth::page_routes())
        .with_state(Arc::clone(&app));
    if let Some(folder) = app_folder {
        router = router.merge(app::routes(folder));
    }
    let pending = crate::scheduler::pending(&app.services.store)
        .await
        .map_err(io::Error::other)?;
    {
        let mut waiting = app.waiting.lock().await;
        for turn in pending {
            talk::push_quiet(&app, &mut waiting, turn);
        }
    }
    let mut recovered = crate::intake::recover_pending_deliveries(&app.services.store)
        .await
        .map_err(io::Error::other)?;
    recovered.extend(
        crate::talk::pending_openers(&app.services.store)
            .await
            .map_err(io::Error::other)?,
    );
    if !recovered.is_empty() {
        let mut waiting = app.waiting.lock().await;
        for turn in recovered {
            talk::push_quiet(&app, &mut waiting, turn);
        }
    }
    let mut vapid = vapid;
    let mut forge_sync = forge_sync;
    let mut endpoints = Some(endpoints);
    let mut screen_summaries = Some(screen_summaries);
    let mut reader_passes = Some(reader_passes);
    for &loop_kind in StoreLoop::ALL {
        match loop_kind {
            StoreLoop::PushNotices => {
                if let Some(vapid) = vapid.take() {
                    panics::spawn("push notices", push::sender(Arc::clone(&app), vapid));
                }
            }
            StoreLoop::PushDispatch => {
                panics::spawn("push dispatch", push::dispatcher(Arc::clone(&app)));
            }
            StoreLoop::BackgroundWakes => {
                panics::spawn("background wakes", talk::background_wakes(Arc::clone(&app)));
            }
            StoreLoop::GoalDriver => {
                if goal_driver {
                    panics::spawn("goal driver", talk::goals(Arc::clone(&app)));
                } else {
                    eprintln!("lina-core: the goal driver is off; no goal is driven");
                }
            }
            StoreLoop::DeskCommits => {
                if app.services.forge.is_some() {
                    panics::spawn("Desk commits", desk::committing(Arc::clone(&app)));
                }
            }
            StoreLoop::ForgeCopy => {
                if app.services.forge.is_some()
                    && let Some(sync) = forge_sync.take()
                {
                    panics::spawn("Forge copy", desk::copying(Arc::clone(&app), sync));
                }
            }
            StoreLoop::DeskIndexing => {
                if app.services.forge.is_some() {
                    panics::spawn("Desk indexing", desk::indexing(Arc::clone(&app)));
                }
            }
            StoreLoop::PreviewSweep => {
                panics::spawn("preview sweep", preview::sweeping(Arc::clone(&app)));
            }
            StoreLoop::QuotaSamples => {
                panics::spawn("quota samples", magpie::sampling_quota(Arc::clone(&app)));
            }
            StoreLoop::NodeRequests => {
                panics::spawn("node requests", node::requests_settling(Arc::clone(&app)));
            }
            StoreLoop::DeviceSignIns => {
                panics::spawn(
                    "device sign-ins",
                    devices::expire_sign_ins(Arc::clone(&app)),
                );
            }
            StoreLoop::InnerLife => {
                let feeling = Arc::clone(&app);
                panics::spawn("inner life", async move {
                    crate::application::inner_life::run(&feeling.services).await
                });
            }
            StoreLoop::Refining => {
                let refining = Arc::clone(&app);
                panics::spawn("refining", async move {
                    refine::run(
                        &refining.services,
                        &refining.night,
                        crate::world::read::served,
                    )
                    .await
                });
            }
            StoreLoop::SelfRefining => {
                let knowing = Arc::clone(&app);
                panics::spawn("self refining", async move {
                    crate::application::self_refiner::run(&knowing.services, &knowing.self_night)
                        .await;
                });
            }
            StoreLoop::ChannelReaders => {
                let reading = Arc::clone(&app);
                let endpoints = endpoints.take().expect("spawned once");
                let screen_summaries = screen_summaries.take().expect("spawned once");
                let reader_passes = reader_passes.take().expect("spawned once");
                panics::spawn("channel readers", async move {
                    let mut interval =
                        tokio::time::interval(crate::channels::readers::PASS_INTERVAL);
                    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    let state_path = reading.services.home.join("channel-readers-state.json");
                    let mut state = crate::channels::readers::ReaderState::load(&state_path);
                    let mut imported = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
                    loop {
                        interval.tick().await;
                        let now = chrono::DateTime::<chrono::Utc>::from(SystemTime::now());
                        let before = state.clone();
                        let reports = crate::channels::readers::run_once(
                            &reading.services.store,
                            &reading.owner_store,
                            reading.services.secrets.as_deref(),
                            &endpoints,
                            &mut state,
                            now,
                        )
                        .await;
                        if let Some(account) = reports.iter().find_map(|r| r.refused_mail) {
                            *reading.mail_recovery.lock().await =
                                Some(mail_recovery::Hold::new(now, account, &endpoints.mail));
                        }
                        if state != before
                            && let Err(error) = state.save(&state_path)
                        {
                            eprintln!("lina-core: saving channel reader state failed: {error}");
                        }
                        if reports.iter().any(|r| {
                            r.channel == "mail" && !r.skipped_held && r.error_code.is_none()
                        }) && let Err(error) = mail_period::recover(&reading).await
                        {
                            crate::store::report(&error);
                        }
                        if reports.iter().any(|r| r.written > 0) {
                            reading.services.refine.notify_one();
                        }
                        if let Some(program) = &screen_summaries {
                            let now = SystemTime::now().into();
                            let pass = crate::capture::outside::import(
                                &reading.services.store,
                                program,
                                crate::capture::outside::LIMIT,
                                crate::channels::readers::NODE,
                                imported,
                                now,
                            )
                            .await;
                            match pass {
                                Ok(_) => imported = now,
                                Err(error) => {
                                    eprintln!(
                                        "lina-core: importing screen summaries failed: {error}"
                                    )
                                }
                            }
                        }
                        reader_passes.send_modify(|passes| *passes += 1);
                    }
                });
            }
            StoreLoop::DailyRemoval => {
                let removing = Arc::clone(&app);
                panics::spawn("daily removal", async move {
                    let s = &removing.services;
                    removal::daily(&s.store, &s.home, s.forge.as_deref(), &removing.large_files)
                        .await;
                });
            }
            StoreLoop::GoalActivity => {
                panics::spawn(
                    "goal activity",
                    crate::goals::activity::notifications(
                        app.services.store.clone(),
                        app.activity.clone(),
                    ),
                );
            }
            StoreLoop::Routines => {
                let clock = Arc::clone(&clock);
                panics::spawn(
                    "routines",
                    talk::routines(Arc::clone(&app), move || clock()),
                );
            }
        }
    }
    // The gate checks the direct peer, so each request carries the address it came from.
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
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
        .shared(async |tx| permissions::pairing_by_token(tx, token).await)
        .await?
        .map(Caller::Paired))
}

pub(crate) fn query(uri: &Uri, name: &str) -> Option<String> {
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
        .get("x-lina-token")
        .map(HeaderValue::as_bytes);
    let caller = match admits(&app, token).await {
        Ok(Some(caller)) => Some(caller),
        Ok(None) => app.tickets.redeem(ticket.as_deref()).await,
        Err(error) => return Refusal::store(error).into_response(),
    };
    match caller {
        Some(caller) if !app.is_revoked(caller) => {
            request.extensions_mut().insert(caller);
            next.run(request).await
        }
        _ => Refusal::unauthorized().into_response(),
    }
}

pub(crate) fn parse_uuid(id: &str, err: fn() -> Refusal) -> Result<Uuid, Refusal> {
    Uuid::parse_str(id).map_err(|_| err())
}
fn json_body<T: DeserializeOwned>(body: Result<Bytes, BytesRejection>) -> Option<T> {
    Json::from_bytes(&body.ok()?).ok().map(|Json(v)| v)
}
pub(crate) fn json_field(body: Result<Bytes, BytesRejection>, name: &str) -> Option<String> {
    json_body::<Map<String, Value>>(body)?
        .get(name)?
        .as_str()
        .map(str::to_owned)
}
fn json_trimmed(body: Result<Bytes, BytesRejection>, name: &str) -> Option<String> {
    json_field(body, name)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}
fn mint() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("the system random source");
    base16ct::lower::encode_string(&bytes)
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

pub(crate) fn etag_hash<T: Hash + ?Sized>(value: &T) -> String {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    format!("\"{:016x}\"", hasher.finish())
}

fn holds(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|held| held.as_bytes() == etag.as_bytes())
}

pub(crate) fn tagged_bytes(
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

    async fn redeem(&self, ticket: Option<&str>) -> Option<Caller> {
        let ticket = ticket?;
        let entry = self.open.lock().await.remove(ticket)?;
        (Instant::now() < entry.expires).then_some(match entry.pairing {
            Some(id) => Caller::Paired(id),
            None => Caller::App,
        })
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

async fn changes(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    asker: gate::Asker,
    uri: Uri,
    upgrade: WebSocketUpgrade,
) -> Response {
    let since = query(&uri, "since");
    let revoked = app.revocation(caller);
    upgrade.on_upgrade(async move |socket| {
        events::stream(
            socket,
            &app.services.store,
            &app.events_boot,
            since,
            revoked,
            || {
                let app = Arc::clone(&app);
                async move { asker.rights(&app.owner).await }
            },
        )
        .await
    })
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
        assert_eq!(tickets.redeem(Some(&t1)).await, None);
        assert_eq!(
            tickets.redeem(Some(&t2)).await,
            Some(Caller::Paired(second))
        );
        assert_eq!(tickets.redeem(Some(&t2)).await, None);
        assert_eq!(tickets.redeem(Some(&t_app)).await, Some(Caller::App));
    }

    #[test]
    fn store_loop_counts_every_unique_loop() {
        let unique: HashSet<_> = StoreLoop::ALL.iter().copied().collect();
        assert_eq!(unique.len(), StoreLoop::ALL.len());
        assert_eq!(BACKGROUND_CONNECTIONS, 17);
        assert_eq!(background_connections(false), 17);
        assert_eq!(background_connections(true), 18);
    }
}
