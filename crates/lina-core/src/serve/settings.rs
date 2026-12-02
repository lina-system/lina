//! The work settings' reads: the settings now, their history, one revision, and the runner the routing rules pick. The
//! core serves no settings write until lina#1107, so `writable` is false and only its own validated writes will change
//! the settings, which is why `warnings` is empty.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::view::{holds, stamped};
use super::{App, Refusal, query};
use crate::work::{self, SettingsRevision};

const HISTORY: i64 = 20;
const MOST_HISTORY: i64 = 500;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/work/settings", get(current))
        .route("/work/settings/history", get(history))
        .route("/work/settings/history/{rev}", get(one))
        .route("/work/settings/route", post(route))
}

fn invalid_limit() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_limit",
        "limit must be a whole number from 1 to 500",
    )
}

fn unknown_revision() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_revision",
        "no settings revision has this number",
    )
}

fn invalid_route() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_route",
        r#"the body is {"labels": [text], "size": "S"|"M"|"L"|null}"#,
    )
}

/// A revision in the contract's `Revision` shape.
fn revision(revision: &SettingsRevision) -> Value {
    json!({
        "id": format!("r{}", revision.rev),
        "at": revision.at,
        "by": revision.by,
        "base": revision.base.map(|base| format!("r{base}")),
    })
}

/// The revision and a hash of its settings, so a read of a revision that changed nothing is 304.
fn etag(revision: &SettingsRevision) -> String {
    let mut hasher = DefaultHasher::new();
    revision.settings.to_string().hash(&mut hasher);
    format!("\"r{}-{:016x}\"", revision.rev, hasher.finish())
}

async fn newest(app: &App) -> Result<SettingsRevision, Refusal> {
    app.services
        .store
        .shared(async |transaction| work::settings_revision(transaction, None).await)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(|| unreachable!("the newest revision always exists: no row is r0"))
}

async fn current(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, Refusal> {
    let newest = newest(&app).await?;
    let etag = etag(&newest);
    if holds(&headers, &etag) {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    let view = stamped(json!({
        "revision": revision(&newest),
        "settings": newest.settings,
        "writable": false,
        "warnings": [],
        "errors": [],
    }));
    Ok(([(header::ETAG, etag)], Json(view)).into_response())
}

async fn history(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let limit = match query(&uri, "limit") {
        None => HISTORY,
        Some(text) => match text.parse::<i64>() {
            Ok(limit) if (1..=MOST_HISTORY).contains(&limit) => limit,
            _ => return Err(invalid_limit()),
        },
    };
    let revisions = app
        .services
        .store
        .shared(async |transaction| work::settings_history(transaction, limit).await)
        .await
        .map_err(Refusal::store)?;
    Ok(Json(stamped(json!({"revisions": revisions}))))
}

/// `r42`, `R42` and `42` name revision 42.
fn revision_number(text: &str) -> Option<i32> {
    let digits = text.strip_prefix(['r', 'R']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

async fn one(State(app): State<Arc<App>>, Path(rev): Path<String>) -> Result<Json<Value>, Refusal> {
    let number = revision_number(&rev).ok_or_else(unknown_revision)?;
    let found = app
        .services
        .store
        .shared(async |transaction| work::settings_revision(transaction, Some(number)).await)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(unknown_revision)?;
    Ok(Json(stamped(
        json!({"revision": revision(&found), "settings": found.settings}),
    )))
}

/// The contract's `RouteRequest`: the labels of an issue, and its size. Parsed into this shape, so a body of any
/// other shape is refused as a whole.
#[derive(Deserialize)]
struct RouteRequest {
    #[serde(default)]
    labels: Option<Vec<String>>,
    #[serde(default)]
    size: Option<Size>,
}

#[derive(Clone, Copy, Deserialize)]
enum Size {
    S,
    M,
    L,
}

impl Size {
    fn as_str(self) -> &'static str {
        match self {
            Size::S => "S",
            Size::M => "M",
            Size::L => "L",
        }
    }
}

async fn route(State(app): State<Arc<App>>, body: Bytes) -> Result<Json<Value>, Refusal> {
    // serde reads a struct from a JSON array too, and the contract's body is an object.
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(invalid_route());
    }
    let Json(request) = Json::<RouteRequest>::from_bytes(&body).map_err(|_| invalid_route())?;
    let (labels, size) = (
        request.labels.unwrap_or_default(),
        request.size.map(Size::as_str),
    );
    let settings = newest(&app).await?.settings;
    let (runner, rule, matched) = match first_rule(&settings, &labels, size) {
        Some(rule) => (
            rule["runner"].clone(),
            rule.get("name").filter(|name| name.is_string()).cloned(),
            true,
        ),
        None => (json!(default_runner(&settings)), None, false),
    };
    Ok(Json(stamped(
        json!({"runner": runner, "rule": rule, "matched": matched}),
    )))
}

const BUILT_IN_RUNNER: &str = "claude";

fn default_runner(settings: &Value) -> &str {
    settings
        .pointer("/worker/default_runner")
        .and_then(Value::as_str)
        .filter(|runner| !runner.is_empty())
        .unwrap_or(BUILT_IN_RUNNER)
}

/// A configured runner that is not switched off, or the built-in one when the settings do not configure it.
fn runner_is_on(settings: &Value, runner: &str) -> bool {
    match settings.pointer(&format!("/worker/runners/{runner}")) {
        Some(Value::Object(spec)) => spec.get("on") != Some(&json!(false)),
        _ => runner == BUILT_IN_RUNNER,
    }
}

/// The first rule of `worker.routing`, in order, whose runner is on and whose `when` holds.
fn first_rule<'a>(settings: &'a Value, labels: &[String], size: Option<&str>) -> Option<&'a Value> {
    settings
        .pointer("/worker/routing")?
        .as_array()?
        .iter()
        .find(|rule| {
            let on = rule
                .get("runner")
                .and_then(Value::as_str)
                .is_some_and(|runner| runner_is_on(settings, runner));
            on && match rule.get("when") {
                None | Some(Value::Null) => true,
                Some(when) => when.is_object() && when_holds(when, labels, size),
            }
        })
}

/// Every condition `when` names holds: `runner_label` is one of the labels, `labels_any` shares one, `size` lists the
/// size. A condition of a wrong type, which a hand edit can leave, never holds, and a `when` with none always does.
fn when_holds(when: &Value, labels: &[String], size: Option<&str>) -> bool {
    let has = |label: &str| labels.iter().any(|held| held == label);
    match when.get("runner_label") {
        None | Some(Value::Null) => {}
        Some(Value::String(label)) if label.is_empty() || has(label) => {}
        Some(_) => return false,
    }
    match when.get("labels_any") {
        None | Some(Value::Null) => {}
        Some(Value::Array(any))
            if any.is_empty() || any.iter().filter_map(Value::as_str).any(has) => {}
        Some(_) => return false,
    }
    match when.get("size") {
        None | Some(Value::Null) => true,
        Some(Value::Array(sizes)) => {
            sizes.is_empty() || size.is_some_and(|size| sizes.iter().any(|held| held == size))
        }
        Some(_) => false,
    }
}
