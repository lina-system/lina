use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{Stream, stream};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::named::{Event, Named};
use super::{AGENT, TICK};
use crate::goals::recovery::{Cause, classify};
use crate::goals::requests::{self, asks_under_claim};
use crate::goals::worker::Engine;
use crate::model::{Magpie, Refused, WorkerCall};
use crate::serve::{App, AppState, Refusal};
use crate::store::{AgentId, Store};
use crate::wire::frame::{Effort, Subagents, UnknownEffort};

const BODY_LIMIT: usize = 64 * 1024 * 1024;
const FIELDS: [&str; 27] = [
    "model",
    "messages",
    "stream",
    "stream_options",
    "store",
    "temperature",
    "top_p",
    "top_k",
    "min_p",
    "presence_penalty",
    "frequency_penalty",
    "repetition_penalty",
    "stop",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "max_tokens",
    "max_completion_tokens",
    "reasoning_effort",
    "prompt_cache_key",
    "prompt_cache_options",
    "thinking",
    "enable_thinking",
    "reasoning",
    "chat_template_kwargs",
    "preserve_thinking",
    "tool_stream",
];
const LEAD: usize = 1;
const SUMMARY: usize = 1;

const HELD: &str = concat!(
    "SELECT EXISTS (SELECT FROM goals.runs r WHERE ",
    asks_under_claim!("$3"),
    ")"
);
/// The engine's id for one HTTP request, and who in the run made it (agent-runtime/lina/host.ts). They end here: the gateway
/// is sent neither. A caller that names no id (an external agent, lina#1825) sends neither, and the core names the
/// request itself, so it is kept and counted all the same.
const REQUEST: &str = "x-lina-request";
const REQUEST_BY: &str = "x-lina-request-by";
const RESUMES: &str = "SELECT resume_revision IS NOT NULL FROM goals.runs WHERE run_id = $1";
/// The model the run's own first request named. A run that resumes after a usage limit stays on it, though the agent's
/// model changed while it waited.
const STARTED_ON: &str =
    "SELECT model FROM public.model_calls WHERE run_id = $1 AND purpose = 'worker'
    ORDER BY call_id LIMIT 1";

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route(
        Magpie::RELAY_ROUTE,
        post(chat).layer(DefaultBodyLimit::max(BODY_LIMIT)),
    )
}

pub(super) async fn engine(app: &App, run: Uuid) -> Result<Result<Engine, String>, Refusal> {
    let owner = app
        .shared(async |tx| {
            Ok(tx
                .query_opt(AGENT, &[&run])
                .await?
                .map(|row| AgentId::new(row.get::<_, String>(0))))
        })
        .await?
        .ok_or_else(super::stale_claim)?;
    app.scoped(&owner, async |tx| {
        let Some(agent) = crate::talk::agent(tx, &owner).await? else {
            return Ok(Err("model: the goal's agent has no model chosen".to_owned()));
        };
        let resume: bool = tx.query_one(RESUMES, &[&run]).await?.get(0);
        let started_on = if resume {
            tx.query_opt(STARTED_ON, &[&run])
                .await?
                .map(|row| row.get::<_, String>(0))
        } else {
            None
        };
        let model: String = started_on.unwrap_or_else(|| agent.get("model"));
        let effort: String = agent.get("reasoning_effort");
        let window = u64::try_from(agent.get::<_, i32>("context_window")).unwrap_or(0);
        let effort: Effort = match effort.parse() {
            Ok(effort) => effort,
            Err(UnknownEffort(word)) => {
                return Ok(Err(format!("model: {word:?} is not a reasoning effort")));
            }
        };
        let choices = crate::settings::subagent_models(tx).await?;
        let services = &app.services;
        let mut models = vec![services.model.worker_model(&model, window, true)];
        for choice in choices.values() {
            if !models.iter().any(|m| m.id == choice.model) {
                models.push(services.model.worker_model(&choice.model, window, true));
            }
        }
        Ok(Ok(Engine {
            models,
            model,
            effort,
            subagents: Subagents {
                models: choices,
                ..crate::talk::subagent::LIMITS
            },
            tool_limit: services.tool_limit.as_secs(),
            resume,
        }))
    })
    .await
}

async fn holds(app: &App, run: Uuid, claim: Uuid) -> Result<bool, Refusal> {
    let tools = crate::goals::node_tools::asking();
    app.shared(async |tx| Ok(tx.query_one(HELD, &[&run, &claim, &tools]).await?.get(0)))
        .await
}

fn unauthorized() -> Refusal {
    Refusal::new(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "the claim is missing or malformed",
    )
}

pub(super) struct Held {
    run: Uuid,
    claim: Uuid,
    engine: Engine,
    request: Option<(Uuid, WorkerCall)>,
}

fn named_request(headers: &HeaderMap) -> Result<Option<(Uuid, WorkerCall)>, Refusal> {
    let Some(id) = headers.get(REQUEST) else {
        return Ok(None);
    };
    let id = id.to_str().ok().and_then(|v| v.parse().ok());
    let by = headers
        .get(REQUEST_BY)
        .and_then(|v| v.to_str().ok())
        .and_then(requests::by);
    match (id, by) {
        (Some(id), Some(by)) => Ok(Some((id, by))),
        _ => Err(invalid("the request's id or who made it is malformed")),
    }
}

impl FromRequestParts<Arc<App>> for Held {
    type Rejection = Refusal;

    async fn from_request_parts(parts: &mut Parts, app: &Arc<App>) -> Result<Self, Refusal> {
        let claim: Uuid = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .and_then(|v| v.parse().ok())
            .ok_or_else(unauthorized)?;
        let Path(run) = Path::<Uuid>::from_request_parts(parts, app)
            .await
            .map_err(|_| unauthorized())?;
        if !holds(app, run, claim).await? {
            return Err(super::stale_claim());
        }
        match engine(app, run).await? {
            Ok(engine) => Ok(Self {
                run,
                claim,
                engine,
                request: named_request(&parts.headers)?,
            }),
            Err(cause) => Err(Refusal::conflict("model_unavailable", cause)),
        }
    }
}

static BUSY: LazyLock<Mutex<HashMap<Uuid, usize>>> = LazyLock::new(Mutex::default);

struct Slot(Uuid);

impl Slot {
    fn take(run: Uuid, most: usize) -> Option<Self> {
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        let open = busy.entry(run).or_insert(0);
        if *open >= most {
            return None;
        }
        *open += 1;
        Some(Self(run))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(open) = busy.get_mut(&self.0) {
            *open -= 1;
            if *open == 0 {
                busy.remove(&self.0);
            }
        }
    }
}

fn invalid(message: impl Into<String>) -> Refusal {
    Refusal::unprocessable("invalid_model_request", message)
}

fn checked(body: &[u8], engine: &Engine) -> Result<(Vec<u8>, String), Refusal> {
    let Ok(Value::Object(mut fields)) = serde_json::from_slice::<Value>(body) else {
        return Err(Refusal::bad_request(
            "invalid_model_request",
            "Send a chat completions request as a JSON object.",
        ));
    };
    if let Some(name) = fields.keys().find(|k| !FIELDS.contains(&k.as_str())) {
        let name: String = name.chars().take(40).collect();
        return Err(invalid(format!("the field {name:?} is not relayed")));
    }
    let Some(model) = fields.get("model").and_then(Value::as_str) else {
        return Err(invalid("the request names no model"));
    };
    let Some(allowed) = engine.models.iter().find(|m| m.id == model) else {
        return Err(Refusal::new(
            StatusCode::FORBIDDEN,
            "model_not_allowed",
            "the run may not use this model",
        ));
    };
    if fields
        .get("messages")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        return Err(invalid("messages must be a list with a message"));
    }
    if fields.get("stream") != Some(&Value::Bool(true)) {
        return Err(invalid("only a streamed request is relayed"));
    }
    if fields.get("tools").is_some_and(|t| !t.is_array()) {
        return Err(invalid("tools must be a list"));
    }
    if let Some(effort) = fields.get("reasoning_effort").filter(|e| !e.is_null())
        && !effort
            .as_str()
            .is_some_and(|e| crate::world::agent::EFFORTS.contains(&e))
    {
        return Err(invalid("reasoning_effort is not a reasoning effort"));
    }
    for key in ["max_tokens", "max_completion_tokens"] {
        if let Some(limit) = fields.get(key)
            && !limit.as_u64().is_some_and(|n| n <= allowed.max_output)
        {
            return Err(invalid(format!(
                "{key} must be a number of at most {}",
                allowed.max_output
            )));
        }
    }
    let model = allowed.id.clone();
    fields.insert("stream_options".to_owned(), json!({"include_usage": true}));
    let body = serde_json::to_vec(&Value::Object(fields))
        .map_err(|_| invalid("the request is not JSON"))?;
    Ok((body, model))
}

/// The requests this core's relay still serves, as (run, request). Settling leaves them alone until the relay has kept
/// what it saw of them, so a stopped run's row keeps that; a core that restarts holds none.
static LIVE: LazyLock<Mutex<HashSet<(Uuid, Uuid)>>> = LazyLock::new(Mutex::default);

fn live() -> std::sync::MutexGuard<'static, HashSet<(Uuid, Uuid)>> {
    LIVE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One reserved request on its way. Dropping it, however the request ends, leaves what the relay saw of it with the
/// reservation, or takes the reservation off when the request never went out.
struct Sent {
    store: Store,
    run: Uuid,
    id: Uuid,
    began: Instant,
    /// Settled once: the body may leave, or this was dropped first and it never does.
    out: Arc<OnceLock<bool>>,
    answer: Answer,
    status: Option<u16>,
}

/// Whether the gateway gave an answer and ended it: an event with data, then the event that closes a chat stream. Each
/// is read as a whole line, so a cut between chunks hides neither, and text of the model that reads like the closing
/// event is not one, since a line break inside it is escaped. A stream of the closing event alone answered nothing.
/// Also the model the answer named, as the engine reads it: the first event's `model` that is not empty, kept only when
/// it is a model id. An event runs to its blank line or the end of the answer, and its `data:` lines are one text with a
/// line break between them.
/// And the usage the answer gave: the last event's that gave a count or a cost, with the fields the ledger reads
/// ([`kept`]).
#[derive(Default)]
struct Answer {
    /// The start of the line so far.
    line: Vec<u8>,
    /// The last line ended in a carriage return, so a line feed right after it ends no other line.
    returned: bool,
    /// The event so far.
    event: Event,
    said: bool,
    ended: bool,
    named: Named,
    usage: Option<Value>,
    /// The usage is the request's total, and not a count of the answer so far.
    total: bool,
    /// A choice gave its `finish_reason`, or the stream closed: a usage from here on is the total.
    finished: bool,
}

/// What the ledger's sums read of a usage. One without any of them measures nothing.
const AMOUNTS: [&str; 6] = [
    "total_tokens",
    "prompt_tokens",
    "input_tokens",
    "completion_tokens",
    "output_tokens",
    "cost",
];
/// The cache counts and the reasoning count of a usage.
const CACHE_HIT: &str = "prompt_cache_hit_tokens";
const DETAILS: [(&str, &[&str]); 2] = [
    (
        "prompt_tokens_details",
        &["cached_tokens", "cache_write_tokens"],
    ),
    ("completion_tokens_details", &["reasoning_tokens"]),
];
/// The largest count a node may report (`usage::Payload`), so the largest the relay keeps.
const MOST: f64 = ((1_u64 << 53) - 1) as f64;

/// A number the ledger's sums can cast: from zero to [`MOST`].
fn amount(value: &Value) -> Option<Value> {
    let number = value.as_number()?;
    // Through `f64`, since a number is kept as it was written and `1e-99999` is none for PostgreSQL.
    let n = number.as_f64().filter(|n| (0.0..=MOST).contains(n))?;
    Some(if number.is_u64() {
        value.clone()
    } else {
        json!(n)
    })
}

/// The known amounts of a usage, or nothing when it measures nothing. The rest of the gateway's object stays out: one
/// that nests deep, or has a key or a text of an odd kind, could be written with the reservation and never read back.
fn kept(usage: &Value) -> Option<Value> {
    let amounts = |of: &Value, names: &[&str]| -> Map<String, Value> {
        let known = names
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), amount(&of[*name])?)));
        known.collect()
    };
    let mut kept = amounts(usage, &AMOUNTS);
    if kept.is_empty() {
        return None;
    }
    kept.extend(amounts(usage, &[CACHE_HIT]));
    for (name, parts) in DETAILS {
        let parts = amounts(&usage[name], parts);
        if !parts.is_empty() {
            kept.insert(name.to_owned(), Value::Object(parts));
        }
    }
    Some(Value::Object(kept))
}

/// Enough to tell the closing event from any other.
const LINE: usize = 16;
const DATA: &[u8] = b"data:";

impl Answer {
    fn passed(&mut self, bytes: &[u8]) {
        for part in bytes.split_inclusive(|b| matches!(b, b'\r' | b'\n')) {
            let more = part.strip_suffix(b"\n").or(part.strip_suffix(b"\r"));
            let ends = more.is_some();
            let more = more.unwrap_or(part);
            let returned = std::mem::replace(&mut self.returned, part.ends_with(b"\r"));
            if returned && part == b"\n" {
                continue;
            }
            let prefix = DATA.len().saturating_sub(self.line.len());
            let room = (LINE + 1).saturating_sub(self.line.len());
            self.line.extend_from_slice(&more[..more.len().min(room)]);
            let data = self.line.starts_with(DATA);
            if data {
                self.event.read(&more[prefix..]);
            }
            if !ends {
                continue;
            }
            let line = std::mem::take(&mut self.line);
            if data && line[DATA.len()..].trim_ascii() == b"[DONE]" {
                (self.total, self.finished) = (true, true);
            }
            if line.is_empty() {
                self.event_ended();
            } else if line.trim_ascii_end() == b"data: [DONE]" {
                self.ended = self.said;
            } else if data {
                self.said = true;
                self.event.read(b"\n");
            }
        }
    }

    fn event_ended(&mut self) {
        let event = std::mem::take(&mut self.event);
        self.finished |= event.finished();
        if let Some(usage) = event.usage() {
            match serde_json::from_slice::<Value>(usage) {
                // `{}` or counts of null say no more than a usage of null does.
                Ok(usage) => {
                    if let Some(usage) = kept(&usage) {
                        self.usage = Some(usage);
                        self.total = self.finished || event.bare();
                    }
                }
                // Too long to keep, or with half a surrogate pair in a text: the count before it is not the last.
                Err(_) => self.usage = None,
            }
        }
        if self.named == Named::NotYet {
            self.named = event.named();
        }
    }

    /// The model the answer named and the usage it gave, once no more of it comes. An answer that broke off after a count
    /// so far gives no usage: a gateway may count as it goes, and that count is not the request's.
    fn over(&mut self) -> (Option<String>, Option<Value>) {
        self.event_ended();
        let model = match std::mem::take(&mut self.named) {
            Named::Model(model) => Some(model),
            _ => None,
        };
        (model, self.usage.take().filter(|_| self.total))
    }
}

impl Sent {
    /// Runs before the body leaves, and lets it leave only once the reservation says so: a core that stops at any point
    /// knows of every request the gateway can have.
    fn going_out(&self) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let (store, run, id) = (self.store.clone(), self.run, self.id);
        let out = Arc::clone(&self.out);
        async move {
            store
                .shared(async |tx| requests::note(tx, run, id, &json!({"sent": true})).await)
                .await
                .map_err(io::Error::other)?;
            if *out.get_or_init(|| true) {
                Ok(())
            } else {
                Err(io::Error::other("the relay let go of the request"))
            }
        }
    }
}

impl Drop for Sent {
    fn drop(&mut self) {
        let (store, run, id) = (self.store.clone(), self.run, self.id);
        let seen = self.out.get_or_init(|| false).then(|| {
            let (named, usage) = self.answer.over();
            let ended = self.answer.ended;
            let took = self.began.elapsed();
            requests::seen(took, ended, named.as_deref(), usage, self.status)
        });
        tokio::spawn(async move {
            keep(&store, run, id, seen).await;
            live().remove(&(run, id));
        });
    }
}

async fn keep(store: &Store, run: Uuid, id: Uuid, seen: Option<Value>) {
    let kept = store
        .shared(async |tx| match &seen {
            Some(seen) => requests::note(tx, run, id, seen).await,
            None => requests::take_off(tx, run, id).await,
        })
        .await;
    if let Err(error) = kept {
        eprintln!("lina-core: a worker request's reservation was not updated: {error}");
    }
}

/// Writes the rows of the requests that runs left behind when they ended, at the start and then every [`TICK`].
pub(in crate::adapters::serve) async fn settling(app: Arc<App>) {
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let serving = |run, id| live().contains(&(run, id));
        if let Err(error) = requests::settle(&app.services.store, serving).await {
            eprintln!("lina-core: the requests of ended runs were not settled: {error}");
        }
    }
}

async fn chat(State(app): AppState, held: Held, body: Bytes) -> Result<Response, Refusal> {
    let Held {
        run,
        claim,
        engine,
        request,
    } = held;
    let (body, model) = checked(&body, &engine)?;
    let most = usize::try_from(engine.subagents.at_once)
        .unwrap_or(0)
        .saturating_add(LEAD + SUMMARY);
    let Some(slot) = Slot::take(run, most) else {
        return Err(Refusal::new(
            StatusCode::TOO_MANY_REQUESTS,
            "too_many_requests",
            "the run has the most model requests it may have open",
        ));
    };
    let named = request.is_some();
    let (id, by) = request.unwrap_or_else(|| (Uuid::new_v4(), WorkerCall::Own));
    let reserved = app
        .shared(async |tx| requests::reserve(tx, run, claim, id, &model, by).await)
        .await?;
    if !reserved {
        if named && holds(&app, run, claim).await? {
            return Err(Refusal::conflict(
                "request_repeated",
                "a request with this id is on its way",
            ));
        }
        return Err(super::stale_claim());
    }
    live().insert((run, id));
    let mut sent = Sent {
        store: app.services.store.clone(),
        run,
        id,
        began: Instant::now(),
        out: Arc::default(),
        answer: Answer::default(),
        status: None,
    };
    let going_out = sent.going_out();
    let relayed = app
        .services
        .model
        .relay(body, &run.to_string(), going_out)
        .await;
    let upstream = match relayed {
        Ok(upstream) => upstream,
        Err(e) => {
            sent.status = e.gateway.map(|g| g.status);
            return Ok(refused(e));
        }
    };
    if !holds(&app, run, claim).await? {
        return Err(super::stale_claim());
    }
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("text/event-stream"));
    let watch = Watch {
        tick: tick(),
        upstream,
        app,
        run,
        claim,
        done: false,
        _slot: slot,
        sent,
    };
    let mut response = Response::new(Body::from_stream(watched(watch)));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// A refusal of the core's credential reaches the engine in words the node classifies as authentication, never as a
/// limit to wait out, even when the gateway answered `429`. The gateway's own words stay in the core (lina#70).
const CREDENTIAL_REFUSED: &str = "authentication failed: the gateway refused the core's credential";

fn refusal_of(status: u16, message: String) -> Refusal {
    if classify(Some(status), &message) == Cause::Authentication {
        return Refusal::new(
            StatusCode::BAD_GATEWAY,
            "model_authentication",
            CREDENTIAL_REFUSED,
        );
    }
    let (status, code) = match status {
        429 => (StatusCode::TOO_MANY_REQUESTS, "model_limit"),
        400 | 413 | 422 => (
            StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
            "model_refused",
        ),
        _ => (StatusCode::BAD_GATEWAY, "model_unavailable"),
    };
    Refusal::new(status, code, message)
}

/// The answer to a refused request. `error.gateway` says what the gateway itself answered, for the attempt's record and
/// for a part whose model is not served; on any other failure the engine acts on the status and the code beside it. An
/// answer the gateway did not give has none.
fn refused(refused: Refused) -> Response {
    let refusal = refusal_of(refused.status, refused.message);
    let limited = refusal.status == StatusCode::TOO_MANY_REQUESTS;
    let mut error = json!({"code": refusal.code, "message": refusal.message});
    if let Some(gateway) = refused.gateway {
        error["gateway"] = json!(gateway);
    }
    let mut response = (refusal.status, Json(json!({"error": error}))).into_response();
    if let Some(wait) = refused.retry_after.filter(|_| limited) {
        response.headers_mut().insert(header::RETRY_AFTER, wait);
    }
    response
}

fn tick() -> tokio::time::Interval {
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick
}

struct Watch {
    upstream: reqwest::Response,
    tick: tokio::time::Interval,
    app: Arc<App>,
    run: Uuid,
    claim: Uuid,
    done: bool,
    _slot: Slot,
    sent: Sent,
}

fn watched(watch: Watch) -> impl Stream<Item = Result<Bytes, io::Error>> {
    stream::unfold(watch, |mut w| async move {
        if w.done {
            return None;
        }
        loop {
            tokio::select! {
                chunk = w.upstream.chunk() => {
                    return match chunk {
                        Ok(Some(bytes)) => {
                            w.sent.answer.passed(&bytes);
                            Some((Ok(bytes), w))
                        }
                        Ok(None) => None,
                        Err(_) => {
                            w.done = true;
                            Some((Err(io::Error::other("the gateway's answer broke off")), w))
                        }
                    };
                }
                _ = w.tick.tick() => {
                    if !holds(&w.app, w.run, w.claim).await.unwrap_or(false) {
                        w.done = true;
                        return Some((Err(io::Error::other("the claim no longer holds the run")), w));
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Gateway;
    use crate::wire::frame::Model;

    fn engine(ids: &[&str]) -> Engine {
        let model = |id: &str| Model {
            id: id.to_owned(),
            api: "openai-completions".to_owned(),
            base_url: String::new(),
            api_key: None,
            context_window: 200_000,
            max_output: 1_000,
            reasoning: true,
            images: true,
        };
        Engine {
            models: ids.iter().map(|id| model(id)).collect(),
            model: ids[0].to_owned(),
            effort: Effort::Medium,
            subagents: crate::talk::subagent::LIMITS,
            tool_limit: 600,
            resume: false,
        }
    }

    fn refusal(body: Value, engine: &Engine) -> (StatusCode, String) {
        let Err(refusal) = checked(body.to_string().as_bytes(), engine) else {
            panic!("the request was relayed: {body}");
        };
        (refusal.status, refusal.code.to_owned())
    }

    fn request() -> Value {
        json!({
            "model": "model-a", "stream": true, "messages": [{"role": "user", "content": "hi"}],
            "max_completion_tokens": 1_000, "reasoning_effort": "low", "tools": []
        })
    }

    #[test]
    fn a_request_goes_on_streamed_with_usage_and_its_own_fields() {
        let (sent, model) = checked(request().to_string().as_bytes(), &engine(&["model-a"]))
            .unwrap_or_else(|error| panic!("{}", error.message));
        let sent: Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(sent["stream_options"], json!({"include_usage": true}));
        assert_eq!(
            (sent["model"].as_str(), model.as_str()),
            (Some("model-a"), "model-a")
        );
        assert_eq!(sent["messages"][0]["content"], "hi");
    }

    #[test]
    fn a_request_the_run_may_not_make_is_refused() {
        let run = engine(&["model-a"]);
        let with = |key: &str, value: Value| {
            let mut body = request();
            body[key] = value;
            body
        };
        let forbidden = (StatusCode::FORBIDDEN, "model_not_allowed".to_owned());
        let invalid = (
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_model_request".to_owned(),
        );
        assert_eq!(refusal(with("model", json!("model-b")), &run), forbidden);
        assert_eq!(refusal(with("stream", json!(false)), &run), invalid);
        assert_eq!(refusal(with("messages", json!([])), &run), invalid);
        assert_eq!(
            refusal(with("base_url", json!("http://x.example")), &run),
            invalid
        );
        assert_eq!(refusal(with("n", json!(8)), &run), invalid);
        assert_eq!(
            refusal(with("reasoning_effort", json!("loud")), &run),
            invalid
        );
        assert_eq!(
            refusal(with("max_completion_tokens", json!(1_001)), &run),
            invalid
        );
        assert_eq!(refusal(with("max_tokens", json!(-1)), &run), invalid);
        let (status, _) = refusal(json!([1]), &run);
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(checked(request().to_string().as_bytes(), &run).is_ok());
    }

    #[test]
    fn an_answer_has_ended_at_its_closing_event_however_it_is_cut_and_not_at_text_that_reads_like_it()
     {
        let ended = |parts: &[&str]| {
            let mut answer = Answer::default();
            parts.iter().for_each(|p| answer.passed(p.as_bytes()));
            answer.ended
        };
        let whole = "data: {\"choices\":[]}\n\ndata: [DONE]\n\n";
        for at in 0..whole.len() {
            assert!(ended(&[&whole[..at], &whole[at..]]), "{at}");
        }
        let each: Vec<&str> = whole.split("").collect();
        assert!(ended(&each));
        assert!(ended(&[
            "data: {\"choices\":[]}\r\n\r\ndata: [DONE]\r\n\r\n"
        ]));
        for not in [
            "data: {\"content\":\"\\ndata: [DONE]\"}\n\n",
            "data: {\"content\":\"data: [DONE]\"}\n\n",
            "data: {\"choices\":[]}\n\ndata: [DO",
            "data: {\"choices\":[]}\n\n",
            "data: [DONE]\n\n",
            ": waiting\n\ndata: [DONE]\n\n",
        ] {
            assert!(!ended(&[not]), "{not}");
        }
    }

    #[test]
    fn an_answer_names_the_model_of_its_first_event_that_names_one_however_it_is_cut() {
        let named = |parts: &[&str]| {
            let mut answer = Answer::default();
            parts.iter().for_each(|p| answer.passed(p.as_bytes()));
            answer.over().0
        };
        let whole = "data: {\"choices\":[]}\n\ndata: {\"model\":\"gw-model-1\",\"choices\":[]}\n\ndata: {\"model\":\"gw-model-2\"}\n\n";
        for at in 0..whole.len() {
            assert_eq!(
                named(&[&whole[..at], &whole[at..]]).as_deref(),
                Some("gw-model-1"),
                "{at}"
            );
        }
        assert_eq!(named(&[whole.split_at(40).0]), None);
        for none in [
            "data: {\"model\":\"\"}\n\ndata: [DONE]\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"{\\\"model\\\":\\\"x\\\"}\"}}]}\n\n",
            "data: {\"model\":\"Some Model (free)\"}\n\ndata: {\"model\":\"gw-model-2\"}\n\n",
            ": {\"model\":\"gw-model-1\"}\n\n",
        ] {
            assert_eq!(named(&[none]), None, "{none}");
        }
        for length in [64 * 1024 - 1, 64 * 1024, 64 * 1024 + 1, 3 * 1024 * 1024] {
            let around = "data: {\"choices\":[\"\"],\"model\":\"gw-model-1\"}";
            let pad = "x".repeat(length - around.len());
            let long = format!("{}\n\n", around.replace("[\"", &format!("[\"{pad}")));
            for at in [1, 6, 16, 17, 64 * 1024, long.len() - 14, long.len() - 1] {
                let parts = [&long[..at.min(long.len())], &long[at.min(long.len())..]];
                assert_eq!(
                    named(&parts).as_deref(),
                    Some("gw-model-1"),
                    "{length} {at}"
                );
            }
            let broken_off = &long[..long.len() - 3];
            assert_eq!(named(&[broken_off]), None, "an event that broke off");
        }
    }

    #[test]
    fn the_data_lines_of_one_event_are_read_as_one_text_and_those_of_two_events_are_not() {
        let named = |text: &str, at: usize| {
            let mut answer = Answer::default();
            let (head, tail) = text.as_bytes().split_at(at);
            answer.passed(head);
            answer.passed(tail);
            answer.over().0
        };
        let long = "x".repeat(70 * 1024);
        for (event, model) in [
            (
                "data: {\"choices\":[],\ndata: \"model\":\"gw-1\"}\n\n",
                Some("gw-1"),
            ),
            (
                "data: {\ndata:\ndata:\"model\"\ndata\ndata: :\ndata: \"gw-1\"\ndata: }\n\n",
                Some("gw-1"),
            ),
            (
                "event: chunk\ndata: {\"model\":\n: wait\nid: 7\ndata: \"gw-1\"}\n\n",
                Some("gw-1"),
            ),
            (
                "data: {\"a\":1,\ndata: \"model\":\"gw-1\"}\n\ndata: {\"model\":\"gw-2\"}\n\n",
                Some("gw-1"),
            ),
            // The answer ends without the event's blank line.
            ("data: {\"a\":1,\ndata: \"model\":\"gw-1\"}", Some("gw-1")),
            // Two events, each a half.
            ("data: {\"a\":1,\n\ndata: \"model\":\"gw-1\"}\n\n", None),
            (
                "data: {\"a\":1,\n\ndata: \"model\":\"gw-1\"}\n\ndata: {\"model\":\"gw-2\"}\n\n",
                Some("gw-2"),
            ),
            // One event that is no JSON: whole only up to its first line, or broken inside a word.
            (
                "data: {\"model\":\"gw-1\"}\ndata: {\"model\":\"gw-2\"}\n\n",
                None,
            ),
            ("data: {\"model\":\"gw\ndata: -1\"}\n\n", None),
            ("data: {\"model\":\"gw-1\",\"a\":tr\ndata: ue}\n\n", None),
            ("data: {\"choices\":[],\ndata: \"n\":1}\n\n", None),
        ] {
            for ends in ["\n", "\r\n", "\r"] {
                let event = event.replace('\n', ends);
                for at in 0..=event.len() {
                    assert_eq!(named(&event, at).as_deref(), model, "{event:?} cut at {at}");
                }
                let event = event.replacen("{", &format!("{{\"pad\":\"{long}\",{}", ""), 1);
                let whole = event.len();
                for at in [5, 64 * 1024, 70 * 1024, whole - 3, whole] {
                    // Padding the first half leaves every verdict as it was.
                    assert_eq!(named(&event, at).as_deref(), model, "long, cut at {at}");
                }
            }
        }
    }

    #[test]
    fn an_answer_gives_its_last_usage_however_it_is_cut_and_one_that_broke_off_no_count_so_far() {
        let given = |parts: &[&[u8]]| {
            let mut answer = Answer::default();
            parts.iter().for_each(|part| answer.passed(part));
            answer.over().1
        };
        let usage = json!({"prompt_tokens": 11, "completion_tokens": 3, "total_tokens": 14,
            "prompt_tokens_details": {"cached_tokens": 4}, "completion_tokens_details": {"reasoning_tokens": 2},
            "cost": 0.25});
        let mut sent = usage.clone();
        sent["note"] = json!("a \"}\" b");
        let text = r#"data: {"choices":[{"delta":{"content":"\"usage\":{\"total_tokens\":9}"}}],"usage":null}"#;
        let so_far =
            r#"data: {"choices":[{"usage":{"total_tokens":8}}],"usage":{"total_tokens":7}}"#;
        let object = sent.to_string();
        let (first, last) = object.split_at(object.find(',').unwrap() + 1);
        for event in [
            format!("data: {{\"choices\":[],\"usage\":{sent}}}"),
            format!("data: {{\"choices\":[],\"usage\":{first}\ndata: {last}\ndata: }}"),
        ] {
            for ends in ["\n", "\r\n", "\r"] {
                let open =
                    format!("{text}\n\n{so_far}\n\n{event}\n\n{text}\n\n").replace('\n', ends);
                let whole = format!("{open}data: [DONE]{ends}{ends}");
                for at in 0..=whole.len() {
                    let (head, tail) = whole.as_bytes().split_at(at);
                    assert_eq!(
                        given(&[head, tail]).as_ref(),
                        Some(&usage),
                        "{whole:?} cut at {at}"
                    );
                }
                let total = given(&[open.as_bytes()]);
                assert_eq!(total.as_ref(), Some(&usage), "no closing event");
            }
        }
        let finish = r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        let goes_on = r#"data: {"choices":[{"finish_reason":"","delta":{"finish_reason":"stop"}},{"finish_reason":null}],"finish_reason":"stop"}"#;
        let with_reason =
            r#"data: {"usage":{"total_tokens":7},"choices":[{"finish_reason":"stop"}]}"#;
        let seven = Some(json!({"total_tokens": 7}));
        for (events, usage) in [
            (vec![so_far], &None),
            (vec![goes_on, so_far], &None),
            (vec![so_far, finish], &None),
            (vec![finish, so_far], &seven),
            (vec![with_reason], &seven),
            (vec![so_far, "data:[DONE]"], &seven),
        ] {
            let answer = format!("{}\n\n", events.join("\n\n"));
            for at in 0..=answer.len() {
                let (head, tail) = answer.as_bytes().split_at(at);
                assert_eq!(&given(&[head, tail]), usage, "{answer:?} cut at {at}");
            }
        }
        let after = |event: &str| {
            given(&[format!("{so_far}\n\ndata: {event}\n\ndata: [DONE]\n\n").as_bytes()])
        };
        for nothing in [
            "null",
            "{}",
            "[]",
            "[7]",
            "7",
            "\"7\"",
            r#"{"total_tokens":null}"#,
            r#"{"total_tokens":"9"}"#,
            r#"{"total_tokens":-1}"#,
        ] {
            assert_eq!(
                after(&format!("{{\"usage\":{nothing}}}")),
                seven,
                "{nothing}"
            );
        }
        let odd = r#"{"usage":{"total_tokens":1e30,"prompt_tokens":-1,"completion_tokens":3,"cost":1e-99999,
            "input_tokens":9007199254740991,"output_tokens":9007199254740992,"a\u0000":1,
            "prompt_cache_hit_tokens":5,"prompt_tokens_details":{"cached_tokens":1e400,"cache_write_tokens":2,"b":1},
            "completion_tokens_details":[{"note":"\u0000"}]}}"#;
        assert_eq!(
            after(&odd.replace('\n', " ")),
            Some(
                json!({"completion_tokens": 3, "cost": 0.0, "input_tokens": 9_007_199_254_740_991_u64,
                "prompt_cache_hit_tokens": 5, "prompt_tokens_details": {"cache_write_tokens": 2}})
            ),
            "only what the ledger reads and can hold"
        );
        assert_eq!(
            after("{\"usage\":{\"total_tokens\":9}"),
            seven,
            "an event that is no JSON"
        );
        let long = "x".repeat(3 * 1024 * 1024);
        let beside = format!("{{\"choices\":[\"{long}\"],\"usage\":{usage}}}");
        assert_eq!(after(&beside), Some(usage), "beside a long text");
        let inside = format!("{{\"usage\":{{\"total_tokens\":9,\"x\":\"{long}\"}}}}");
        assert_eq!(
            after(&inside),
            None,
            "too long to keep, and the count so far is not the last"
        );
    }

    #[test]
    fn a_run_has_a_most_of_open_requests_and_a_closed_one_frees_its_place() {
        let run = Uuid::new_v4();
        let first = Slot::take(run, 2).unwrap();
        let second = Slot::take(run, 2).unwrap();
        assert!(Slot::take(run, 2).is_none() && Slot::take(Uuid::new_v4(), 2).is_some());
        drop(first);
        let third = Slot::take(run, 2).unwrap();
        drop((second, third));
        assert!(!BUSY.lock().unwrap().contains_key(&run));
    }

    fn gateway_said(status: u16, wait: Option<HeaderValue>, message: &str) -> Refused {
        Refused {
            status,
            retry_after: wait,
            message: message.into(),
            gateway: Some(Gateway { status, code: None }),
        }
    }

    async fn error_of(response: Response) -> Value {
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice::<Value>(&body).unwrap()["error"].take()
    }

    #[tokio::test]
    async fn an_answer_says_the_gateways_own_status_only_when_the_gateway_gave_one() {
        for status in [401, 404, 429, 529] {
            let error = error_of(refused(gateway_said(status, None, "no"))).await;
            assert_eq!(error["gateway"], json!({"status": status}));
        }
        let own = Refused {
            gateway: None,
            ..gateway_said(502, None, "model request failed")
        };
        let error = error_of(refused(own)).await;
        assert_eq!(
            error,
            json!({"code": "model_unavailable", "message": "model request failed"})
        );
    }

    #[test]
    fn a_refused_credential_reaches_the_engine_as_authentication_and_never_as_a_limit() {
        for (status, message) in [
            (401, "rate limit"),
            (403, "quota exceeded"),
            (429, "invalid_api_key: try again in 60 seconds"),
        ] {
            let refusal = refusal_of(status, message.into());
            assert_eq!(
                (refusal.status, refusal.code, refusal.message.as_str()),
                (
                    StatusCode::BAD_GATEWAY,
                    "model_authentication",
                    CREDENTIAL_REFUSED
                ),
                "{status} {message}"
            );
            let answer = refused(gateway_said(
                status,
                Some(HeaderValue::from_static("7")),
                message,
            ));
            assert!(answer.headers().get(header::RETRY_AFTER).is_none());
        }
        assert_eq!(refusal_of(429, "out of quota".into()).code, "model_limit");
    }

    #[test]
    fn the_gateways_refusals_reach_the_engine_as_the_cores_own() {
        let wait = HeaderValue::from_static("7");
        let limited = refused(gateway_said(429, Some(wait.clone()), "out of quota"));
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(limited.headers()[header::RETRY_AFTER], wait);
        let long = refused(gateway_said(400, Some(wait.clone()), "context length"));
        assert_eq!(long.status(), StatusCode::BAD_REQUEST);
        assert!(long.headers().get(header::RETRY_AFTER).is_none());
        for status in [401, 403, 404, 500, 503] {
            let answer = refused(gateway_said(status, None, "no"));
            assert_eq!(answer.status(), StatusCode::BAD_GATEWAY, "{status}");
        }
    }
}
