//! The work settings: the settings now, their history, one revision, the runner the routing rules pick, and the two
//! writes, a merge patch and a rollback, each made on the ETag the app read last and only from one of the owner's
//! devices. `writable` says whether the gate admits the caller. Only the core's own validated writes change the
//! settings, which is why `warnings` is empty.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::gate::Device;
use super::view::{holds, stamped};
use super::{App, Refusal, query};
use crate::work::{self, SettingsEdit, SettingsRevision, SettingsWrite};

const HISTORY: i64 = 20;
const MOST_HISTORY: i64 = 500;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/work/settings", get(current).patch(patch))
        .route("/work/settings/history", get(history))
        .route("/work/settings/history/{rev}", get(one))
        .route("/work/settings/rollback", post(rollback))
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

fn precondition_required() -> Refusal {
    Refusal::new(
        StatusCode::PRECONDITION_REQUIRED,
        "precondition_required",
        "send the ETag of the settings read last as If-Match",
    )
}

fn invalid_patch() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_patch",
        "the body is a JSON merge patch: an object",
    )
}

fn stale() -> Refusal {
    Refusal::new(
        StatusCode::PRECONDITION_FAILED,
        "stale",
        "the settings changed since this ETag; read them again",
    )
}

/// The first fault and how many more, as the Python layer named them.
fn invalid_settings(faults: &[(String, String)]) -> Refusal {
    let mut message = match faults.first() {
        Some((path, fault)) if path.is_empty() => fault.clone(),
        Some((path, fault)) => format!("{path}: {fault}"),
        None => String::new(),
    };
    if faults.len() > 1 {
        message.push_str(&format!(" (+{} more)", faults.len() - 1));
    }
    Refusal::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_settings",
        message,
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

async fn newest(app: &App) -> Result<SettingsRevision, Refusal> {
    app.services
        .store
        .shared(async |transaction| work::settings_revision(transaction, None).await)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(|| unreachable!("the newest revision always exists: no row is r0"))
}

async fn person(app: &App) -> Result<(work::Person, bool), Refusal> {
    let person = app
        .services
        .store
        .shared(async |transaction| work::person(transaction).await)
        .await
        .map_err(Refusal::store)?;
    let home = app.services.home.clone();
    let picture = tokio::task::spawn_blocking(move || super::local::person_has_picture(&home))
        .await
        .unwrap_or(false);
    Ok((person, picture))
}

fn tag(
    revision: &SettingsRevision,
    person: &work::Person,
    picture: bool,
    writable: bool,
) -> String {
    let tag = revision.etag_with(person, picture);
    match writable {
        true => tag,
        // A caller the gate does not admit gets a tag of its own. Its read after the gate's answer changed, such as
        // after a whois that failed, is then no 304, and it never writes, so it needs no tag to write on.
        false => format!("{}-ro\"", tag.trim_end_matches('"')),
    }
}

fn with_person(mut view: Value, person: &work::Person, picture: bool) -> Value {
    if let Some(id) = &person.lina_agent {
        view["lina_agent"] = json!(id);
    }
    if let Some(id) = &person.watch_agent {
        view["watch_agent"] = json!(id);
    }
    if let Some(name) = &person.name {
        view["person_name"] = json!(name);
    }
    if picture {
        view["person_picture"] = json!(true);
    }
    view
}

async fn current(
    State(app): State<Arc<App>>,
    device: Option<Device>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let newest = newest(&app).await?;
    let (person, picture) = person(&app).await?;
    let etag = tag(&newest, &person, picture, device.is_some());
    if holds(&headers, &etag) {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    let view = stamped(with_person(
        json!({
            "revision": revision(&newest),
            "settings": newest.settings,
            "writable": device.is_some(),
            "warnings": [],
            "errors": [],
        }),
        &person,
        picture,
    ));
    Ok(([(header::ETAG, etag)], Json(view)).into_response())
}

/// The ETag the write is made on; a weak one names the same revision.
fn if_match(headers: &HeaderMap) -> Result<String, Refusal> {
    let held = headers
        .get(header::IF_MATCH)
        .ok_or_else(precondition_required)?;
    let held = String::from_utf8_lossy(held.as_bytes());
    Ok(held.strip_prefix("W/").unwrap_or(&held).to_owned())
}

async fn patch(
    State(app): State<Arc<App>>,
    device: Device,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Refusal> {
    let expect = if_match(&headers)?;
    // Any other JSON value would replace the settings whole.
    let Json(patch) = Json::<Map<String, Value>>::from_bytes(&body).map_err(|_| invalid_patch())?;
    let patch = Value::Object(patch);
    write(&app, &expect, SettingsEdit::Patch(&patch), &device).await
}

async fn rollback(
    State(app): State<Arc<App>>,
    device: Device,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let expect = if_match(&headers)?;
    write(&app, &expect, SettingsEdit::Rollback, &device).await
}

async fn write(
    app: &App,
    expect: &str,
    edit: SettingsEdit<'_>,
    device: &Device,
) -> Result<Response, Refusal> {
    let by = device.by();
    let home = app.services.home.clone();
    let picture = tokio::task::spawn_blocking(move || super::local::person_has_picture(&home))
        .await
        .unwrap_or(false);
    let written = app
        .services
        .store
        .shared(async |transaction| {
            work::settings_write(transaction, expect, edit, &by, picture).await
        })
        .await
        .map_err(Refusal::store)?;
    match written {
        SettingsWrite::Written {
            revision: written,
            changes,
            etag,
        } => {
            let result = json!({"ok": true, "revision": revision(&written), "changes": changes});
            Ok(([(header::ETAG, etag)], Json(result)).into_response())
        }
        SettingsWrite::Stale { etag, .. } => Ok(([(header::ETAG, etag)], stale()).into_response()),
        SettingsWrite::Invalid(faults) => Err(invalid_settings(&faults)),
    }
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
    match settings
        .pointer("/worker/runners")
        .and_then(|runners| runners.get(runner))
    {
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

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::runner_is_on;

    #[test]
    fn runner_lookup_handles_slash_and_tilde_in_names() {
        let settings = json!({
            "worker": {
                "runners": {
                    "team/runner": {"on": true},
                    "off/runner": {"on": false},
                    "a~b": {"on": true},
                    "claude": {"on": false}
                }
            }
        });
        assert!(runner_is_on(&settings, "team/runner"));
        assert!(!runner_is_on(&settings, "off/runner"));
        assert!(runner_is_on(&settings, "a~b"));
        assert!(!runner_is_on(&settings, "claude"));
        assert!(!runner_is_on(&settings, "missing"));
    }
}
