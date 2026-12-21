//! A run's web result at one short-lived address (docs/core/preview.md). The node that holds the run offers its
//! preview by waiting at `next`; the core hands it each request of the owner's client there, and the node posts back
//! what the run's server answered. The core never connects to a node.
//!
//! An address is `/preview/<run>/` and carries no secret. It answers only with the cookie given to the signed-in client
//! that asked for it, while the run runs on the same claim, the node keeps offering it, the address has time left and the
//! pairing that asked is not removed. Every answer carries a sandbox policy, so the page runs at an opaque origin and
//! reads neither the app's token nor the core's other paths.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use subtle::ConstantTimeEq as _;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use uuid::Uuid;

use super::large_files::header_claim;
use super::node::{Machine, stale_claim};
use super::{App, AppState, Caller, JsonRes, Refusal, Res, mint, parse_uuid};
use crate::events;
use crate::permissions::PairingId;
use crate::store::{StoreError, Transaction};

/// How long the node's `next` waits for a request; under the node's 30 s call timeout.
const NEXT_WAIT: Duration = Duration::from_secs(20);
/// An offer whose node has not waited at `next` for this long is closed.
const LAPSE: Duration = Duration::from_secs(30);
/// How long the owner's request waits for the run's answer.
const ANSWER_WAIT: Duration = Duration::from_secs(30);
const SWEEP: Duration = Duration::from_secs(5);
const ASK_LIMIT: usize = 1024 * 1024;
const ANSWER_LIMIT: usize = 8 * 1024 * 1024;
/// Requests queued for one run before the owner's next request is refused.
const QUEUED: usize = 64;
const COOKIE: &str = "lina-preview";

/// Scripts, forms and popups run; `allow-same-origin` is left out on purpose: it is what keeps the page off the app's
/// storage and the core's paths.
const SANDBOX: &str = "sandbox allow-scripts allow-forms allow-popups allow-modals allow-downloads";
/// The owner's request headers handed to the run. Cookies, the app's token and authorization never are.
const ASKED: [HeaderName; 6] = [
    header::ACCEPT,
    header::ACCEPT_LANGUAGE,
    header::CONTENT_TYPE,
    header::IF_MODIFIED_SINCE,
    header::IF_NONE_MATCH,
    header::RANGE,
];
/// The run's answer headers passed on; anything else (cookies, site data, workers, policies) is dropped.
const ANSWERED: [HeaderName; 7] = [
    header::ACCEPT_RANGES,
    header::CONTENT_DISPOSITION,
    header::CONTENT_LANGUAGE,
    header::CONTENT_RANGE,
    header::CONTENT_TYPE,
    header::ETAG,
    header::LAST_MODIFIED,
];

const HOLDS: &str = "SELECT FROM goals.runs WHERE run_id = $1 AND claim = $2 AND state = 'running' AND lease_until > clock_timestamp()";
/// The node holds the run, and the run's task asked for a preview: a node cannot offer one on its own.
const HOLDS_ON: &str = "SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id)
    WHERE r.run_id = $1 AND r.claim = $2 AND r.node_id = $3 AND r.state = 'running'
    AND r.lease_until > clock_timestamp()
    AND (t.needs->'own'->>'preview')::boolean";
const PREVIEW_ASKED: &str = "SELECT coalesce((needs->'own'->>'preview')::boolean, false) FROM goals.tasks WHERE task_id = $1";
const RUNNING: &str = "SELECT run_id FROM goals.runs AS r
    JOIN unnest($1::uuid[], $2::uuid[]) AS o(run_id, claim) USING (run_id)
    WHERE r.claim = o.claim AND r.state = 'running' AND r.lease_until > clock_timestamp()";
const EVENT: &str = "INSERT INTO public.events (source, kind, id) VALUES ('goals', 'preview', $1)";

/// One request of the owner's client, as the node receives it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Ask {
    ask: Uuid,
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    #[serde(serialize_with = "base64")]
    body: Bytes,
}

/// What the run's server answered, as the node sends it.
#[derive(Debug, Deserialize)]
pub(super) struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    #[serde(deserialize_with = "unbase64")]
    body: Vec<u8>,
}

fn base64<S: Serializer>(bytes: &Bytes, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&STANDARD.encode(bytes))
}

fn unbase64<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
    STANDARD
        .decode(String::deserialize(d)?)
        .map_err(serde::de::Error::custom)
}

struct Address {
    cookie: String,
    by: Option<PairingId>,
    expires: Instant,
}

/// A request with the cookie of the address it came on.
struct Asked {
    cookie: String,
    ask: Ask,
}

struct Offer {
    claim: Uuid,
    seen: Instant,
    address: Option<Address>,
    queue: mpsc::Sender<Asked>,
    inbox: Arc<tokio::sync::Mutex<mpsc::Receiver<Asked>>>,
    /// Owner requests the run has not answered yet, by ask.
    waiting: HashMap<Uuid, oneshot::Sender<Answer>>,
}

impl Offer {
    fn new(claim: Uuid, now: Instant) -> Self {
        let (queue, inbox) = mpsc::channel(QUEUED);
        Self {
            claim,
            seen: now,
            address: None,
            queue,
            inbox: Arc::new(tokio::sync::Mutex::new(inbox)),
            waiting: HashMap::new(),
        }
    }

    fn live(&self, now: Instant) -> bool {
        now.duration_since(self.seen) < LAPSE
    }

    fn current(&self, now: Instant) -> Option<&Address> {
        self.address.as_ref().filter(|a| now < a.expires)
    }

    /// Drops the address and the requests that came on it; dropping a waiter ends its owner request unanswered.
    fn close_address(&mut self) {
        self.address = None;
        self.waiting.clear();
    }
}

/// Who may see a preview, as the gate admitted it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Admitted {
    claim: Uuid,
}

/// The open offers by run. State lives here only: a restarted core starts with none, and nodes offer again.
pub(super) struct Previews {
    life: Duration,
    offers: Mutex<HashMap<Uuid, Offer>>,
}

pub(super) struct Opened {
    cookie: String,
    life: Duration,
}

impl Previews {
    pub(super) fn new(life: Duration) -> Self {
        Self {
            life,
            offers: Mutex::default(),
        }
    }

    fn offers(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, Offer>> {
        self.offers.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The node waits for a request of `run` under `claim`. True when this opens the offer, which a new claim does.
    fn offer(
        &self,
        run: Uuid,
        claim: Uuid,
    ) -> (bool, Arc<tokio::sync::Mutex<mpsc::Receiver<Asked>>>) {
        let now = Instant::now();
        let mut offers = self.offers();
        let fresh = offers
            .get(&run)
            .is_none_or(|o| o.claim != claim || !o.live(now));
        if fresh {
            offers.insert(run, Offer::new(claim, now));
        }
        let offer = offers.get_mut(&run).expect("inserted above");
        offer.seen = now;
        (fresh, Arc::clone(&offer.inbox))
    }

    fn seen(&self, run: Uuid, claim: Uuid) {
        if let Some(offer) = self.offers().get_mut(&run).filter(|o| o.claim == claim) {
            offer.seen = Instant::now();
        }
    }

    /// The next request for the node, or `None` after `wait`. A request whose address closed meanwhile is skipped.
    async fn take(&self, run: Uuid, claim: Uuid, wait: Duration) -> Option<Ask> {
        let (_, inbox) = self.offer(run, claim);
        let deadline = Instant::now() + wait;
        let mut inbox = tokio::time::timeout_at(deadline, inbox.lock()).await.ok()?;
        loop {
            let asked = tokio::time::timeout_at(deadline, inbox.recv())
                .await
                .ok()??;
            let now = Instant::now();
            let current = self.offers().get(&run).is_some_and(|o| {
                o.claim == claim
                    && o.current(now).is_some_and(|a| a.cookie == asked.cookie)
                    && o.waiting.contains_key(&asked.ask.ask)
            });
            if current {
                self.seen(run, claim);
                return Some(asked.ask);
            }
        }
    }

    /// Hands the run's answer to the owner request waiting for it. False when none waits.
    fn answer(&self, run: Uuid, claim: Uuid, ask: Uuid, answer: Answer) -> bool {
        let waiter = self
            .offers()
            .get_mut(&run)
            .filter(|o| o.claim == claim)
            .and_then(|o| o.waiting.remove(&ask));
        waiter.is_some_and(|tx| tx.send(answer).is_ok())
    }

    /// The runs a node offers now, with their claims.
    fn live(&self) -> Vec<(Uuid, Uuid)> {
        let now = Instant::now();
        self.offers()
            .iter()
            .filter(|(_, o)| o.live(now))
            .map(|(&run, o)| (run, o.claim))
            .collect()
    }

    fn claim(&self, run: Uuid) -> Option<Uuid> {
        let now = Instant::now();
        self.offers()
            .get(&run)
            .filter(|o| o.live(now))
            .map(|o| o.claim)
    }

    /// A new address of `run` for the client `by`; an earlier one closes. `None` when no node offers the run.
    fn open(&self, run: Uuid, claim: Uuid, by: Option<PairingId>) -> Option<Opened> {
        let now = Instant::now();
        let mut offers = self.offers();
        let offer = offers
            .get_mut(&run)
            .filter(|o| o.claim == claim && o.live(now))?;
        offer.close_address();
        let cookie = mint();
        offer.address = Some(Address {
            cookie: cookie.clone(),
            by,
            expires: now + self.life,
        });
        Some(Opened {
            cookie,
            life: self.life,
        })
    }

    /// The claim a request with `cookie` may be answered under.
    fn admit(&self, run: Uuid, cookie: Option<&str>) -> Option<Admitted> {
        let now = Instant::now();
        let offers = self.offers();
        let offer = offers.get(&run).filter(|o| o.live(now))?;
        let address = offer.current(now)?;
        let admitted =
            cookie.is_some_and(|c| bool::from(address.cookie.as_bytes().ct_eq(c.as_bytes())));
        admitted.then_some(Admitted { claim: offer.claim })
    }

    /// Queues the owner's request for the node. `None` when the address closed or the queue is full.
    fn ask(&self, run: Uuid, cookie: &str, ask: Ask) -> Option<Waiting<'_>> {
        let now = Instant::now();
        let mut offers = self.offers();
        let offer = offers.get_mut(&run).filter(|o| o.live(now))?;
        offer.current(now).filter(|a| a.cookie == cookie)?;
        let (tx, rx) = oneshot::channel();
        let id = ask.ask;
        offer
            .queue
            .try_send(Asked {
                cookie: cookie.to_owned(),
                ask,
            })
            .ok()?;
        offer.waiting.insert(id, tx);
        Some(Waiting {
            previews: self,
            run,
            ask: id,
            answer: rx,
        })
    }

    fn forget(&self, run: Uuid, ask: Uuid) {
        if let Some(offer) = self.offers().get_mut(&run) {
            offer.waiting.remove(&ask);
        }
    }

    /// Closes the addresses a removed pairing asked for, and the requests on them.
    pub(super) fn revoke(&self, pairing: PairingId) {
        for offer in self.offers().values_mut() {
            if offer
                .address
                .as_ref()
                .is_some_and(|a| a.by == Some(pairing))
            {
                offer.close_address();
            }
        }
    }

    fn close(&self, run: Uuid) -> bool {
        self.offers().remove(&run).is_some()
    }

    /// Closes lapsed offers and spent addresses; returns the runs whose offer closed.
    fn sweep(&self) -> Vec<Uuid> {
        let now = Instant::now();
        let mut offers = self.offers();
        let lapsed: Vec<Uuid> = offers
            .iter()
            .filter(|(_, o)| !o.live(now))
            .map(|(&run, _)| run)
            .collect();
        for run in &lapsed {
            offers.remove(run);
        }
        for offer in offers.values_mut() {
            if offer.address.is_some() && offer.current(now).is_none() {
                offer.close_address();
            }
        }
        lapsed
    }
}

/// An owner request waiting for the run's answer; dropping it (the client went away) forgets it.
struct Waiting<'a> {
    previews: &'a Previews,
    run: Uuid,
    ask: Uuid,
    answer: oneshot::Receiver<Answer>,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.previews.forget(self.run, self.ask);
    }
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/previews", get(list))
        .route("/runs/{run}/preview", post(open))
}

pub(super) fn node_routes() -> Router<Arc<App>> {
    Router::new()
        .route("/runs/{run}/preview/next", post(next))
        .route(
            "/runs/{run}/preview/answers/{ask}",
            // Base64 and the JSON around it.
            post(answer).layer(DefaultBodyLimit::max(ANSWER_LIMIT / 3 * 4 + 64 * 1024)),
        )
}

/// Served beside `/api/lina`, outside its token layer: the address and its cookie are the preview's own gate.
pub(super) fn page_routes() -> Router<Arc<App>> {
    Router::new()
        .route("/preview/{run}/", any(page))
        .route("/preview/{run}/{*rest}", any(page))
        .layer(DefaultBodyLimit::max(ASK_LIMIT))
}

/// Closes lapsed offers and spent addresses, and tells the app's clients a run's preview closed.
pub(super) async fn sweeping(app: Arc<App>) {
    let mut every = tokio::time::interval(SWEEP);
    loop {
        every.tick().await;
        let mut closed = app.previews.sweep();
        let live = app.previews.live();
        let held = app
            .shared(async |tx| running(tx, &live).await)
            .await
            .unwrap_or_else(|_| live.iter().map(|(run, _)| *run).collect());
        for (run, _) in &live {
            if !held.contains(run) && app.previews.close(*run) {
                closed.push(*run);
            }
        }
        for run in closed {
            let _ = changed(&app, run).await;
        }
    }
}

async fn changed(app: &App, run: Uuid) -> Result<(), Refusal> {
    app.shared(async |tx| {
        tx.execute(events::LOCK, &[]).await?;
        tx.execute(EVENT, &[&run.to_string()]).await?;
        Ok(())
    })
    .await
}

async fn running(tx: &Transaction<'_>, offers: &[(Uuid, Uuid)]) -> Result<Vec<Uuid>, StoreError> {
    if offers.is_empty() {
        return Ok(Vec::new());
    }
    let (runs, claims): (Vec<Uuid>, Vec<Uuid>) = offers.iter().copied().unzip();
    Ok(tx
        .query(RUNNING, &[&runs, &claims])
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect())
}

/// Whether the person asked to look at the task's web result while its run runs.
pub(super) async fn asked(tx: &Transaction<'_>, task: Uuid) -> Result<bool, StoreError> {
    Ok(tx.query_one(PREVIEW_ASKED, &[&task]).await?.get(0))
}

async fn holds(app: &App, run: Uuid, claim: Uuid) -> Result<bool, Refusal> {
    app.shared(async |tx| Ok(tx.query_opt(HOLDS, &[&run, &claim]).await?.is_some()))
        .await
}

fn not_offered() -> Refusal {
    Refusal::not_found("not_offered", "no node offers this run's preview")
}

async fn next(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    headers: HeaderMap,
) -> Res {
    let claim = header_claim(&headers)?.0;
    let held = app
        .shared(async |tx| {
            Ok(tx
                .query_opt(HOLDS_ON, &[&run, &claim, &machine.0])
                .await?
                .is_some())
        })
        .await?;
    if !held {
        return Err(stale_claim());
    }
    let (opened, _) = app.previews.offer(run, claim);
    if opened {
        changed(&app, run).await?;
    }
    Ok(match app.previews.take(run, claim, NEXT_WAIT).await {
        Some(ask) => Json(ask).into_response(),
        None => {
            app.previews.seen(run, claim);
            StatusCode::NO_CONTENT.into_response()
        }
    })
}

async fn answer(
    State(app): AppState,
    Machine(_machine): Machine,
    Path((run, ask)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    body: Bytes,
) -> Res<StatusCode> {
    let claim = header_claim(&headers)?.0;
    let Ok(Json(answer)) = Json::<Answer>::from_bytes(&body) else {
        return Err(Refusal::unprocessable(
            "invalid_answer",
            "the answer is not a preview answer",
        ));
    };
    if !(200..=599).contains(&answer.status) {
        return Err(Refusal::unprocessable(
            "invalid_answer",
            "the status is not between 200 and 599",
        ));
    }
    if answer.body.len() > ANSWER_LIMIT {
        return Err(Refusal::too_large(
            "answer_too_large",
            "the answer's body is above 8 MiB",
        ));
    }
    if app.previews.answer(run, claim, ask, answer) {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Refusal::not_found(
            "not_waiting",
            "no request waits for this answer",
        ))
    }
}

#[derive(Serialize)]
struct Listed {
    run: Uuid,
}

async fn list(State(app): AppState) -> JsonRes {
    let live = app.previews.live();
    let mut held = app.shared(async |tx| running(tx, &live).await).await?;
    held.sort();
    let previews: Vec<Listed> = held.into_iter().map(|run| Listed { run }).collect();
    Ok(Json(serde_json::json!({ "previews": previews })))
}

async fn open(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    Path(run): Path<String>,
) -> Res {
    let run = parse_uuid(&run, not_offered)?;
    let claim = app.previews.claim(run).ok_or_else(not_offered)?;
    if !holds(&app, run, claim).await? {
        return Err(not_offered());
    }
    let by = match caller {
        Caller::App => None,
        Caller::Paired(pairing) => Some(pairing),
    };
    let opened = app.previews.open(run, claim, by).ok_or_else(not_offered)?;
    let address = format!("/preview/{run}/");
    let life = opened.life.as_secs();
    // Secure and SameSite=None: the sandboxed page is an opaque origin, and only such a cookie goes with its own
    // requests. The path keeps it off every other address of the core.
    let cookie = format!(
        "{COOKIE}={}; Path={address}; Max-Age={life}; HttpOnly; Secure; SameSite=None",
        opened.cookie
    );
    let mut res =
        Json(serde_json::json!({ "address": address, "expires_in": life })).into_response();
    let headers = res.headers_mut();
    headers.insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("hex and ASCII"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(res)
}

fn cookie(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| pair.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

/// `/preview/<run>/<rest>` as the run and the path its server sees: the whole path, query included, since the run
/// serves under `LINA_PREVIEW_BASE`, which is that address.
fn parts(uri: &Uri) -> Option<(Uuid, String)> {
    let rest = uri.path().strip_prefix("/preview/")?;
    let (run, _) = rest.split_once('/')?;
    let query = uri.query().map_or_else(String::new, |q| format!("?{q}"));
    Some((run.parse().ok()?, format!("{}{query}", uri.path())))
}

/// What a closed, unknown or unadmitted address answers alike, so it tells nothing.
fn closed() -> Response {
    guarded(StatusCode::NOT_FOUND.into_response())
}

fn guarded(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(SANDBOX),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

const METHODS: [Method; 6] = [
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
];

async fn page(
    State(app): AppState,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some((run, path)) = parts(&uri) else {
        return closed();
    };
    let Some(cookie) = cookie(&headers) else {
        return closed();
    };
    let Some(admitted) = app.previews.admit(run, Some(cookie)) else {
        return closed();
    };
    match holds(&app, run, admitted.claim).await {
        Ok(true) => {}
        Ok(false) => return closed(),
        Err(refusal) => return refusal.into_response(),
    }
    if !METHODS.contains(&method) {
        return guarded(StatusCode::METHOD_NOT_ALLOWED.into_response());
    }
    let ask = Ask {
        ask: Uuid::new_v4(),
        method: method.to_string(),
        path,
        headers: ASKED
            .iter()
            .flat_map(|name| headers.get_all(name).iter().map(move |v| (name, v)))
            .filter_map(|(name, v)| Some((name.as_str().to_owned(), v.to_str().ok()?.to_owned())))
            .collect(),
        body,
    };
    let Some(mut waiting) = app.previews.ask(run, cookie, ask) else {
        return guarded(StatusCode::SERVICE_UNAVAILABLE.into_response());
    };
    let answer = match tokio::time::timeout(ANSWER_WAIT, &mut waiting.answer).await {
        Ok(Ok(answer)) => answer,
        // The address or the offer closed while the request waited.
        Ok(Err(_)) => return closed(),
        Err(_) => return guarded(StatusCode::GATEWAY_TIMEOUT.into_response()),
    };
    answered(answer, &format!("/preview/{run}/"))
}

fn answered(answer: Answer, prefix: &str) -> Response {
    let mut res = Response::new(Body::from(answer.body));
    *res.status_mut() = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let h = res.headers_mut();
    for (name, value) in &answer.headers {
        let Ok(name) = HeaderName::from_bytes(name.as_bytes()) else {
            continue;
        };
        let value = if name == header::LOCATION {
            match moved(value, prefix) {
                Some(value) => value,
                None => continue,
            }
        } else if ANSWERED.contains(&name) {
            value.clone()
        } else {
            continue;
        };
        if let Ok(value) = HeaderValue::from_str(&value) {
            h.append(name, value);
        }
    }
    guarded(res)
}

/// A redirect stays inside the address: a path under it or a relative one is kept as it is, another path from the
/// server's root is put under it, and one to another origin is dropped.
fn moved(location: &str, prefix: &str) -> Option<String> {
    let under = location
        .strip_prefix(prefix.trim_end_matches('/'))
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']));
    if under {
        return Some(location.to_owned());
    }
    if let Some(path) = location.strip_prefix('/') {
        return (!path.starts_with('/') && !path.starts_with('\\'))
            .then(|| format!("{prefix}{path}"));
    }
    let scheme = location.split_once(':').is_some_and(|(s, _)| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
    });
    (!scheme && !location.starts_with('\\')).then(|| location.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(path: &str) -> Ask {
        Ask {
            ask: Uuid::new_v4(),
            method: "GET".into(),
            path: path.into(),
            headers: Vec::new(),
            body: Bytes::new(),
        }
    }

    fn answer(body: &str) -> Answer {
        Answer {
            status: 200,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_address_answers_only_with_its_own_cookie_while_it_has_time() {
        let previews = Previews::new(Duration::from_secs(60));
        let (run, claim) = (Uuid::new_v4(), Uuid::new_v4());
        assert!(
            previews.open(run, claim, None).is_none(),
            "no offer, no address"
        );
        previews.offer(run, claim);
        let first = previews.open(run, claim, None).unwrap();
        let admitted = Some(Admitted { claim });
        assert_eq!(previews.admit(run, Some(&first.cookie)), admitted);
        for cookie in [None, Some("0"), Some(&first.cookie[1..])] {
            assert_eq!(previews.admit(run, cookie), None);
        }
        assert_eq!(previews.admit(Uuid::new_v4(), Some(&first.cookie)), None);
        let second = previews.open(run, claim, None).unwrap();
        assert_eq!(
            previews.admit(run, Some(&first.cookie)),
            None,
            "a new address closes the old"
        );
        assert_eq!(previews.admit(run, Some(&second.cookie)), admitted);
        // The node keeps offering, so only the address runs out.
        for _ in 0..3 {
            tokio::time::advance(Duration::from_secs(20)).await;
            previews.seen(run, claim);
        }
        assert_eq!(previews.admit(run, Some(&second.cookie)), None);
    }

    #[tokio::test(start_paused = true)]
    async fn an_offer_the_node_stops_waiting_at_closes_with_its_address() {
        let previews = Previews::new(Duration::from_secs(1800));
        let (run, claim) = (Uuid::new_v4(), Uuid::new_v4());
        previews.offer(run, claim);
        let opened = previews.open(run, claim, None).unwrap();
        assert_eq!(previews.live(), [(run, claim)]);
        tokio::time::advance(LAPSE).await;
        assert!(previews.live().is_empty());
        assert_eq!(previews.admit(run, Some(&opened.cookie)), None);
        assert_eq!(previews.sweep(), [run]);
        // A new claim on the run is a new offer, with no address of the old one.
        previews.offer(run, claim);
        let other = Uuid::new_v4();
        assert!(previews.offer(run, other).0);
        assert_eq!(previews.admit(run, Some(&opened.cookie)), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_reaches_the_node_and_its_answer_reaches_the_owner() {
        let previews = Previews::new(Duration::from_secs(60));
        let (run, claim) = (Uuid::new_v4(), Uuid::new_v4());
        previews.offer(run, claim);
        let opened = previews.open(run, claim, None).unwrap();
        let sent = ask("/index.html?a=1");
        let mut waiting = previews.ask(run, &opened.cookie, sent.clone()).unwrap();
        let taken = previews.take(run, claim, NEXT_WAIT).await.unwrap();
        assert_eq!(taken, sent);
        assert!(
            !previews.answer(run, Uuid::new_v4(), taken.ask, answer("x")),
            "another claim"
        );
        assert!(previews.answer(run, claim, taken.ask, answer("hello")));
        assert_eq!((&mut waiting.answer).await.unwrap().body, b"hello");
        assert!(
            !previews.answer(run, claim, taken.ask, answer("again")),
            "answered once"
        );
        assert_eq!(
            previews.take(run, claim, NEXT_WAIT).await,
            None,
            "nothing more queued"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn closing_an_address_ends_its_waiting_requests_and_the_node_never_sees_queued_ones() {
        let previews = Previews::new(Duration::from_secs(60));
        let (run, claim, pairing) = (Uuid::new_v4(), Uuid::new_v4(), PairingId(Uuid::new_v4()));
        previews.offer(run, claim);
        let opened = previews.open(run, claim, Some(pairing)).unwrap();
        let mut in_flight = previews.ask(run, &opened.cookie, ask("/a")).unwrap();
        let taken = previews.take(run, claim, NEXT_WAIT).await.unwrap();
        let mut queued = previews.ask(run, &opened.cookie, ask("/b")).unwrap();
        previews.revoke(PairingId(Uuid::new_v4()));
        assert!(
            previews.admit(run, Some(&opened.cookie)).is_some(),
            "another pairing"
        );
        previews.revoke(pairing);
        assert_eq!(previews.admit(run, Some(&opened.cookie)), None);
        assert!(
            (&mut in_flight.answer).await.is_err(),
            "the request in flight ends unanswered"
        );
        assert!((&mut queued.answer).await.is_err());
        assert!(!previews.answer(run, claim, taken.ask, answer("late")));
        assert_eq!(
            previews.take(run, claim, NEXT_WAIT).await,
            None,
            "the queued request is skipped"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_goes_away_leaves_no_waiter() {
        let previews = Previews::new(Duration::from_secs(60));
        let (run, claim) = (Uuid::new_v4(), Uuid::new_v4());
        previews.offer(run, claim);
        let opened = previews.open(run, claim, None).unwrap();
        drop(previews.ask(run, &opened.cookie, ask("/")).unwrap());
        assert_eq!(previews.take(run, claim, NEXT_WAIT).await, None);
    }

    #[test]
    fn the_answer_keeps_only_listed_headers_and_always_carries_the_sandbox() {
        let prefix = "/preview/r/";
        let res = answered(
            Answer {
                status: 301,
                headers: [
                    ("content-type", "text/html"),
                    ("set-cookie", "a=1"),
                    ("clear-site-data", "\"*\""),
                    ("service-worker-allowed", "/"),
                    ("content-security-policy", "default-src *"),
                    ("access-control-allow-origin", "*"),
                    ("location", "/sub/"),
                ]
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .to_vec(),
                body: Vec::new(),
            },
            prefix,
        );
        let h = res.headers();
        assert_eq!(h[header::CONTENT_TYPE], "text/html");
        assert_eq!(h[header::LOCATION], "/preview/r/sub/");
        assert_eq!(
            h.get_all(header::CONTENT_SECURITY_POLICY)
                .iter()
                .collect::<Vec<_>>(),
            [SANDBOX]
        );
        assert_eq!(h[header::REFERRER_POLICY], "no-referrer");
        for gone in [
            "set-cookie",
            "clear-site-data",
            "service-worker-allowed",
            "access-control-allow-origin",
        ] {
            assert!(h.get(gone).is_none(), "{gone}");
        }
        assert!(!SANDBOX.contains("allow-same-origin"));
    }

    #[test]
    fn a_redirect_never_leaves_the_address() {
        let prefix = "/preview/r/";
        for (location, kept) in [
            ("/preview/r/x?y=1", Some("/preview/r/x?y=1")),
            ("/preview/r", Some("/preview/r")),
            ("/preview/rr/x", Some("/preview/r/preview/rr/x")),
            ("/x?y=1", Some("/preview/r/x?y=1")),
            ("sub/", Some("sub/")),
            ("../up", Some("../up")),
            ("//evil.example/", None),
            ("/\\evil.example/", None),
            ("https://evil.example/", None),
            ("javascript:alert(1)", None),
            ("\\\\evil", None),
        ] {
            assert_eq!(moved(location, prefix).as_deref(), kept, "{location}");
        }
    }

    #[test]
    fn the_owner_s_cookie_and_token_never_reach_the_run() {
        assert!(
            !ASKED
                .iter()
                .any(|h| [header::COOKIE, header::AUTHORIZATION].contains(h))
        );
        assert!(ASKED.iter().all(|h| !h.as_str().starts_with("x-lina")));
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("other=1; lina-preview=abc"),
        );
        assert_eq!(cookie(&headers), Some("abc"));
        headers.clear();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("lina-previewx=abc"),
        );
        assert_eq!(cookie(&headers), None);
        let uri: Uri = "/preview/6e2c7d1e-8a4f-4c1a-9a43-6b1f0e7f6f21/a/b.js?v=2"
            .parse()
            .unwrap();
        assert_eq!(
            parts(&uri).unwrap().1,
            "/preview/6e2c7d1e-8a4f-4c1a-9a43-6b1f0e7f6f21/a/b.js?v=2"
        );
    }
}
