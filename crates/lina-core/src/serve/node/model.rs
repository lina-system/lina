use std::collections::HashMap;
use std::io;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, FromRequestParts, Path, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{Stream, stream};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{AGENT, TICK};
use crate::goals::recovery::{Cause, classify};
use crate::goals::worker::Engine;
use crate::model::{Magpie, Refused};
use crate::serve::{App, AppState, Refusal};
use crate::store::AgentId;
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

const HELD: &str = "SELECT EXISTS (SELECT FROM goals.runs r
    WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'running' AND r.lease_until > clock_timestamp()
      AND r.tool = 'lina-engine' AND (r.limit_waited <= interval '0' OR
        (r.restored_claim=r.claim AND EXISTS (SELECT FROM goals.resume_points p WHERE p.run_id=r.run_id AND p.revision=r.resume_revision AND p.state='committed' AND p.pins=r.resume_pins))))";
const RESUMES: &str = "SELECT limit_waited > interval '0' FROM goals.runs WHERE run_id = $1";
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
    app.shared(async |tx| Ok(tx.query_one(HELD, &[&run, &claim]).await?.get(0)))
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
            Ok(engine) => Ok(Self { run, claim, engine }),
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

fn checked(body: &[u8], engine: &Engine) -> Result<Vec<u8>, Refusal> {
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
    fields.insert("stream_options".to_owned(), json!({"include_usage": true}));
    serde_json::to_vec(&Value::Object(fields)).map_err(|_| invalid("the request is not JSON"))
}

async fn chat(State(app): AppState, held: Held, body: Bytes) -> Result<Response, Refusal> {
    let Held { run, claim, engine } = held;
    let body = checked(&body, &engine)?;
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
    if !holds(&app, run, claim).await? {
        return Err(super::stale_claim());
    }
    let upstream = match app.services.model.relay(body, &run.to_string()).await {
        Ok(upstream) => upstream,
        Err(e) => return Ok(refused(e)),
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

/// The answer to a refused request. `error.gateway` says what the gateway itself answered, for the attempt's record
/// only: the status and the code beside it stay what the engine acts on. An answer the gateway did not give has none.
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
                        Ok(Some(bytes)) => Some((Ok(bytes), w)),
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
        let sent = checked(request().to_string().as_bytes(), &engine(&["model-a"]))
            .unwrap_or_else(|error| panic!("{}", error.message));
        let sent: Value = serde_json::from_slice(&sent).unwrap();
        assert_eq!(sent["stream_options"], json!({"include_usage": true}));
        assert_eq!(sent["model"], "model-a");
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
