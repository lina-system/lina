//! Settings, the World switch and per-agent settings: `/settings*` and `PATCH /agents/{agent}`.
//! Writes require an owner device; `writable` reflects whether the gate admits the caller.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::IntoResponse;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::gate::Device;
use super::passkeys::refused;
use super::{App, AppState, JsonRes, Refusal, Res, holds, query, stamped};
use crate::application::{relationship_line, tastes};
use crate::goals::{self, spend::Caps};
use crate::model::Embed as _;
use crate::permissions::passkey::{self, Assertion};
use crate::settings::{self, ModelChoice, SettingsEdit, SettingsRevision, SettingsWrite};
use crate::store::AgentId;
use crate::world::agent::{self, Apply, Fault, Levels, SetError, Settings};
use crate::world::assignments::{self, Change, SaveError};
use crate::world::responsibilities;
use crate::world::switch::{self, EngineState, SwitchWrite};

const HISTORY: i64 = 20;
const MOST_HISTORY: i64 = 500;
use crate::settings::{BUILT_IN_RUNNER, PRIOR_RUNNER};

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents/{agent}", get(agent_settings).patch(change_agent))
        .route(
            "/responsibilities",
            get(list_responsibilities)
                .put(set_responsibility)
                .delete(remove_responsibility),
        )
        .route(
            "/person/assignments",
            get(assignments).patch(change_assignments),
        )
        .route("/settings", get(current).patch(patch_settings))
        .route(
            "/settings/models/uses",
            get(model_uses).patch(patch_model_uses),
        )
        .route("/settings/approvals/passkey", put(put_passkey_approvals))
        .route("/settings/history", get(history))
        .route("/settings/history/{rev}", get(one))
        .route("/settings/rollback", post(rollback))
        .route("/settings/route", post(route))
        .route("/settings/world", get(world_switch).put(put_world_switch))
}

fn unknown_revision() -> Refusal {
    Refusal::not_found("unknown_revision", "no settings revision has this number")
}

fn invalid_route() -> Refusal {
    Refusal::bad_request(
        "invalid_route",
        r#"the body is {"labels": [text], "size": "S"|"M"|"L"|null}"#,
    )
}

pub(super) fn invalid_settings(faults: &[(String, String)]) -> Refusal {
    let mut message = match faults.first() {
        Some((path, fault)) if path.is_empty() => fault.clone(),
        Some((path, fault)) => format!("{path}: {fault}"),
        None => String::new(),
    };
    if faults.len() > 1 {
        message.push_str(&format!(" (+{} more)", faults.len() - 1));
    }
    Refusal::unprocessable("invalid_settings", message)
}

fn revision(r: &SettingsRevision) -> Value {
    json!({"id": format!("r{}", r.rev), "at": r.at, "by": r.by, "base": r.base.map(|b| format!("r{b}"))})
}

async fn newest(app: &App) -> Result<SettingsRevision, Refusal> {
    Ok(app
        .shared(async |tx| settings::settings_revision(tx, None).await)
        .await?
        .expect("the newest revision always exists: no row is r0"))
}

async fn has_picture(app: &App) -> bool {
    let home = app.services.home.clone();
    tokio::task::spawn_blocking(move || super::devices::person_has_picture(&home))
        .await
        .unwrap_or(false)
}

async fn current(State(app): AppState, device: Option<Device>, headers: HeaderMap) -> Res {
    let newest = newest(&app).await?;
    let person = app.shared(async |tx| goals::person(tx).await).await?;
    let areas = app
        .shared(async |tx| responsibilities::list_areas(tx).await)
        .await?;
    let picture = has_picture(&app).await;
    let tag = newest.etag_with_responsibilities(&person, picture, &areas);
    // Unadmitted callers get a distinct tag so a subsequent admitted read (after a transient whois failure)
    // does not hit 304; unadmitted callers cannot write anyway.
    let etag = if device.is_some() {
        tag
    } else {
        format!("{}-ro\"", tag.trim_end_matches('"'))
    };
    if holds(&headers, &etag) {
        return Ok((StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response());
    }
    let spending = Caps::from_settings(&newest.settings).map_err(Refusal::store)?;
    let mut inner = json!({
        "revision": revision(&newest), "settings": newest.settings, "spending": spending,
        "writable": device.is_some(), "warnings": [], "errors": [],
    });
    for (key, value) in [
        ("lina_agent", &person.lina_agent),
        ("watch_agent", &person.watch_agent),
        ("person_name", &person.name),
    ] {
        if let Some(value) = value {
            inner[key] = json!(value);
        }
    }
    if picture {
        inner["person_picture"] = json!(true);
    }
    if !areas.is_empty() {
        inner["responsibilities"] = json!(areas);
    }
    Ok(([(header::ETAG, etag)], Json(stamped(inner))).into_response())
}

async fn model_uses(State(app): AppState, device: Option<Device>) -> Res {
    let revision = newest(&app).await?;
    let person = app.shared(async |tx| goals::person(tx).await).await?;
    let etag = revision.etag_with_responsibilities(
        &person,
        has_picture(&app).await,
        &app.shared(async |tx| responsibilities::list_areas(tx).await)
            .await?,
    );
    let view = stamped(json!({
        "writable": device.is_some(),
        "uses": {
            "goal": revision.settings["model_uses"]["goal"],
            "judge": revision.settings["model_uses"]["judge"],
            "subagent": revision.settings["model_uses"]["subagent"].as_object().cloned().unwrap_or_default(),
            "embedding": {"model": app.services.embed.model()},
        },
    }));
    Ok(([(header::ETAG, etag)], Json(view)).into_response())
}

async fn model_levels(app: &App) -> Levels {
    app.services
        .model
        .read("/models")
        .await
        .map_or_else(|_| Levels::default(), |listing| Levels::read(&listing))
}

async fn patch_model_uses(
    State(app): AppState,
    device: Device,
    headers: HeaderMap,
    body: Bytes,
) -> Res {
    let expect = if_match(&headers)?;
    let invalid = || {
        Refusal::bad_request(
            "invalid_model_uses",
            "send goal, judge or subagent sizes S, M, L with a model and reasoning_effort or null",
        )
    };
    let Json(entries) = Json::<Map<String, Value>>::from_bytes(&body).map_err(|_| invalid())?;
    let mut choices = Vec::new();
    let mut collect = |path: String, value: &Value| {
        if value.is_null() {
            return Ok(());
        }
        if !value.is_object() {
            return Err(invalid());
        }
        let choice: ModelChoice = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
        choices.push((path, choice));
        Ok(())
    };
    if entries.is_empty() {
        return Err(invalid());
    }
    for (key, value) in &entries {
        match key.as_str() {
            "goal" | "judge" => collect(key.clone(), value)?,
            "subagent" => {
                let sizes = value
                    .as_object()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(invalid)?;
                for (size, choice) in sizes {
                    if !matches!(size.as_str(), "S" | "M" | "L") {
                        return Err(invalid());
                    }
                    collect(format!("subagent.{size}"), choice)?;
                }
            }
            _ => return Err(invalid()),
        }
    }
    if !choices.is_empty() {
        let levels = model_levels(&app).await;
        for (path, choice) in choices {
            levels
                .check(&choice.model, &choice.reasoning_effort)
                .map_err(|fault| {
                    invalid_settings(&[(format!("{path}.{}", fault.field()), fault.to_string())])
                })?;
        }
    }
    let patch = Value::Object(entries);
    write(&app, &expect, SettingsEdit::ModelUses(&patch), &device).await
}

fn if_match(headers: &HeaderMap) -> Result<String, Refusal> {
    let held = headers.get(header::IF_MATCH).ok_or_else(|| {
        Refusal::new(
            StatusCode::PRECONDITION_REQUIRED,
            "precondition_required",
            "send the ETag of the settings read last as If-Match",
        )
    })?;
    let held = String::from_utf8_lossy(held.as_bytes());
    Ok(held.strip_prefix("W/").unwrap_or(&held).to_owned())
}

async fn patch_settings(
    State(app): AppState,
    device: Device,
    headers: HeaderMap,
    body: Bytes,
) -> Res {
    let expect = if_match(&headers)?;
    // Any other JSON value would replace the settings whole.
    let Json(patch) = Json::<Map<String, Value>>::from_bytes(&body).map_err(|_| {
        Refusal::bad_request("invalid_patch", "the body is a JSON merge patch: an object")
    })?;
    write(
        &app,
        &expect,
        SettingsEdit::Patch(&Value::Object(patch)),
        &device,
    )
    .await
}

async fn rollback(State(app): AppState, device: Device, headers: HeaderMap) -> Res {
    write(&app, &if_match(&headers)?, SettingsEdit::Rollback, &device).await
}

/// Whether an approval needs a passkey. Only a registered passkey turns that on, or off again (lina#84).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PasskeyApprovals {
    on: bool,
    #[serde(default)]
    passkey: Option<Assertion>,
}

async fn put_passkey_approvals(
    State(app): AppState,
    device: Device,
    headers: HeaderMap,
    body: Bytes,
) -> Res {
    let expect = if_match(&headers)?;
    let Json(wanted) = Json::<PasskeyApprovals>::from_bytes(&body).map_err(|_| {
        Refusal::bad_request(
            "invalid_passkey_approvals",
            "the body holds on and passkey, which signed that the check may be switched",
        )
    })?;
    let (by, name, picture) = (
        device.by(),
        device.owner_identity(),
        has_picture(&app).await,
    );
    let written = app
        .shared(async |tx| {
            tx.execute(crate::events::LOCK, &[]).await?;
            let site = app.owner.passkey_site();
            let signed = wanted.passkey.as_ref();
            if let Err(why) = passkey::may_switch(tx, site, wanted.on, &name, signed).await? {
                return Ok(Err(refused(why)));
            }
            let edit = SettingsEdit::PasskeyApprovals(wanted.on);
            Ok(Ok(settings::settings_write(
                tx, &expect, edit, &by, picture,
            )
            .await?))
        })
        .await??;
    answered(written)
}

async fn write(app: &App, expect: &str, edit: SettingsEdit<'_>, device: &Device) -> Res {
    let (by, picture) = (device.by(), has_picture(app).await);
    answered(
        app.shared(async |tx| settings::settings_write(tx, expect, edit, &by, picture).await)
            .await?,
    )
}

fn answered(written: SettingsWrite) -> Res {
    match written {
        SettingsWrite::Written {
            revision: w,
            changes,
            etag,
        } => {
            let result = json!({"ok": true, "revision": revision(&w), "changes": changes});
            Ok(([(header::ETAG, etag)], Json(result)).into_response())
        }
        SettingsWrite::Stale { etag, .. } => Ok((
            [(header::ETAG, etag)],
            Refusal::new(
                StatusCode::PRECONDITION_FAILED,
                "stale",
                "the settings changed since this ETag; read them again",
            ),
        )
            .into_response()),
        SettingsWrite::Invalid(faults) => Err(invalid_settings(&faults)),
    }
}

async fn history(State(app): AppState, uri: Uri) -> JsonRes {
    let limit = match query(&uri, "limit") {
        None => HISTORY,
        Some(text) => match text.parse::<i64>() {
            Ok(limit) if (1..=MOST_HISTORY).contains(&limit) => limit,
            _ => {
                return Err(Refusal::bad_request(
                    "invalid_limit",
                    "limit must be a whole number from 1 to 500",
                ));
            }
        },
    };
    let revisions = app
        .shared(async |tx| settings::settings_history(tx, limit).await)
        .await?;
    Ok(Json(stamped(json!({"revisions": revisions}))))
}

async fn one(State(app): AppState, Path(rev): Path<String>) -> JsonRes {
    let digits = rev.strip_prefix(['r', 'R']).unwrap_or(&rev);
    let number = (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| digits.parse::<i32>().ok())
        .flatten()
        .ok_or_else(unknown_revision)?;
    let found = app
        .shared(async |tx| settings::settings_revision(tx, Some(number)).await)
        .await?
        .ok_or_else(unknown_revision)?;
    Ok(Json(stamped(
        json!({"revision": revision(&found), "settings": found.settings}),
    )))
}

fn world_etag(state: &EngineState) -> String {
    format!("\"w{}\"", state.generation)
}

fn world_view(state: &EngineState, writable: bool) -> Res {
    let view = json!({
        "enabled": state.enabled, "version": state.generation, "changed_at": state.toggled_at,
        "resumed_at": state.resumed_at, "writable": writable,
    });
    Ok(([(header::ETAG, world_etag(state))], Json(view)).into_response())
}

async fn world_switch(State(app): AppState, device: Option<Device>) -> Res {
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    let tx = client
        .transaction()
        .await
        .map_err(|e| Refusal::store(e.into()))?;
    let state = switch::engine_state(&tx).await.map_err(Refusal::store)?;
    world_view(&state, device.is_some())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorldSwitch {
    enabled: bool,
}

async fn put_world_switch(
    State(app): AppState,
    _device: Device,
    headers: HeaderMap,
    body: Bytes,
) -> Res {
    let expect = if_match(&headers)?;
    let Json(input) = Json::<WorldSwitch>::from_bytes(&body).map_err(|_| {
        Refusal::bad_request("invalid_world", r#"the body is {"enabled": true or false}"#)
    })?;
    // No version is 0, so a tag this route never gave is stale.
    let version = expect
        .trim_matches('"')
        .strip_prefix('w')
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    let tx = client
        .transaction()
        .await
        .map_err(|e| Refusal::store(e.into()))?;
    match switch::switch(&tx, version, input.enabled)
        .await
        .map_err(Refusal::store)?
    {
        SwitchWrite::Written(state) => {
            tx.commit().await.map_err(|e| Refusal::store(e.into()))?;
            app.services.store.notify();
            world_view(&state, true)
        }
        SwitchWrite::Stale(state) => Ok((
            [(header::ETAG, world_etag(&state))],
            Refusal::new(
                StatusCode::PRECONDITION_FAILED,
                "stale",
                "the World switch changed since this ETag; read it again",
            ),
        )
            .into_response()),
    }
}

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

async fn route(State(app): AppState, body: Bytes) -> JsonRes {
    // serde reads a struct from a JSON array too, and the contract's body is an object.
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(invalid_route());
    }
    let Json(request) = Json::<RouteRequest>::from_bytes(&body).map_err(|_| invalid_route())?;
    let labels = request.labels.unwrap_or_default();
    let size = request.size.map(|s| match s {
        Size::S => "S",
        Size::M => "M",
        Size::L => "L",
    });
    let settings = newest(&app).await?.settings;
    let (runner, rule, matched) = match first_rule(&settings, &labels, size) {
        Some(rule) => (
            rule["runner"].clone(),
            rule.get("name").filter(|n| n.is_string()).cloned(),
            true,
        ),
        None => {
            let def = settings
                .pointer("/worker/default_runner")
                .and_then(Value::as_str)
                .filter(|r| !r.is_empty())
                .unwrap_or(BUILT_IN_RUNNER);
            (json!(def), None, false)
        }
    };
    let starts = runner.as_str().map_or(runner.clone(), |r| {
        json!(goals::node_tools::for_new_work(Some(r)))
    });
    Ok(Json(stamped(
        json!({"runner": starts, "rule": rule, "matched": matched}),
    )))
}

fn runner_is_on(settings: &Value, runner: &str) -> bool {
    match settings
        .pointer("/worker/runners")
        .and_then(|r| r.get(runner))
    {
        Some(Value::Object(spec)) => spec.get("on") != Some(&json!(false)),
        _ => runner == BUILT_IN_RUNNER || runner == PRIOR_RUNNER,
    }
}

fn first_rule<'a>(settings: &'a Value, labels: &[String], size: Option<&str>) -> Option<&'a Value> {
    settings
        .pointer("/worker/routing")?
        .as_array()?
        .iter()
        .find(|rule| {
            let on = rule
                .get("runner")
                .and_then(Value::as_str)
                .is_some_and(|r| runner_is_on(settings, r));
            on && match rule.get("when") {
                None | Some(Value::Null) => true,
                Some(when) => when.is_object() && when_holds(when, labels, size),
            }
        })
}

/// Every condition `when` names holds; wrong-typed conditions (hand edits) never hold, empty `when` always holds.
fn when_holds(when: &Value, labels: &[String], size: Option<&str>) -> bool {
    let has = |label: &str| labels.iter().any(|held| held == label);
    let runner_ok = match when.get("runner_label") {
        None | Some(Value::Null) => true,
        Some(Value::String(label)) => label.is_empty() || has(label),
        Some(_) => false,
    };
    let any_ok = match when.get("labels_any") {
        None | Some(Value::Null) => true,
        Some(Value::Array(any)) => any.is_empty() || any.iter().filter_map(Value::as_str).any(has),
        Some(_) => false,
    };
    let size_ok = match when.get("size") {
        None | Some(Value::Null) => true,
        Some(Value::Array(sizes)) => {
            sizes.is_empty() || size.is_some_and(|s| sizes.iter().any(|held| held == s))
        }
        Some(_) => false,
    };
    runner_ok && any_ok && size_ok
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResponsibilityBody {
    area: String,
    scope: Option<String>,
    label: Option<String>,
    keywords: Option<Vec<String>>,
    agent: String,
    default: Option<bool>,
}

fn invalid_responsibility(message: impl Into<String>) -> Refusal {
    Refusal::bad_request("invalid_responsibility", message)
}

async fn list_responsibilities(State(app): AppState) -> JsonRes {
    let areas = app
        .shared(async |tx| responsibilities::list_areas(tx).await)
        .await?;
    Ok(Json(json!({ "areas": areas })))
}

async fn set_responsibility(State(app): AppState, _device: Device, body: Bytes) -> Res {
    let Json(input) = Json::<ResponsibilityBody>::from_bytes(&body)
        .map_err(|_| invalid_responsibility("body must name area and agent"))?;
    let req = responsibilities::SetRequest {
        area: &input.area,
        scope: input.scope.as_deref(),
        label: input.label.as_deref(),
        keywords: input.keywords.as_deref(),
        agent_id: &input.agent,
        make_default: input.default,
    };
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    match responsibilities::assign(&mut client, &req).await {
        Ok(view) => {
            app.services.store.notify();
            Ok(Json(view).into_response())
        }
        Err(responsibilities::SetError::Fault(responsibilities::Fault::UnknownAgent(id))) => {
            Err(Refusal::unknown_agent(&AgentId::new(id)))
        }
        Err(responsibilities::SetError::Fault(fault)) => Err(invalid_responsibility(format!(
            "{}: {fault}",
            fault.field()
        ))),
        Err(responsibilities::SetError::Postgres(error)) => Err(Refusal::store(error.into())),
    }
}

async fn remove_responsibility(State(app): AppState, _device: Device, uri: Uri) -> Res {
    let area = query(&uri, "area")
        .ok_or_else(|| invalid_responsibility("area query parameter is required"))?;
    let agent = query(&uri, "agent")
        .ok_or_else(|| invalid_responsibility("agent query parameter is required"))?;
    let scope = query(&uri, "scope");
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    match responsibilities::remove(&mut client, &area, scope.as_deref(), &agent).await {
        Ok(removed) => {
            if removed {
                app.services.store.notify();
            }
            Ok(Json(json!({ "ok": true, "removed": removed })).into_response())
        }
        Err(responsibilities::SetError::Fault(fault)) => Err(invalid_responsibility(format!(
            "{}: {fault}",
            fault.field()
        ))),
        Err(responsibilities::SetError::Postgres(error)) => Err(Refusal::store(error.into())),
    }
}

/// Who leads, keeps the person's to-dos and watches progress, and the person's time zone, as the core reads them now.
async fn assignments(State(app): AppState) -> JsonRes {
    let person = app.shared(async |tx| goals::person(tx).await).await?;
    let zone = goals::drive::person_zone(&app.services.store)
        .await
        .map_err(Refusal::store)?;
    Ok(Json(json!({
        "lead": person.lina_agent,
        "todo_agent": person.keeper(),
        "watch_agent": person.watch_agent,
        "timezone": zone,
    })))
}

fn invalid_assignments(message: impl Into<String>) -> Refusal {
    Refusal::bad_request("invalid_assignments", message)
}

/// Changes only what the body names. An agent is taken only while the gateway lists its model, so a change made during
/// an outage is refused and the saved assignments stand.
async fn change_assignments(State(app): AppState, _device: Device, body: Bytes) -> JsonRes {
    let Json(body) = Json::<Map<String, Value>>::from_bytes(&body)
        .map_err(|_| invalid_assignments("the body must be a JSON object"))?;
    if body.is_empty() {
        return Err(invalid_assignments(
            "name lead, todo_agent, watch_agent or timezone",
        ));
    }
    let mut change = Change::default();
    for (key, value) in &body {
        let text = value.as_str().filter(|text| !text.is_empty());
        match key.as_str() {
            "lead" if text.is_some() => change.lead = text,
            "timezone" if text.is_some() => change.timezone = text,
            "todo_agent" if text.is_some() || value.is_null() => change.todo_agent = Some(text),
            "watch_agent" if text.is_some() || value.is_null() => change.watch_agent = Some(text),
            _ => return Err(invalid_assignments(format!("{key} cannot take this value"))),
        }
    }
    let levels = if change.agents().next().is_some() {
        let listing = app.services.model.read("/models").await.map_err(|_| {
            Refusal::unavailable(
                "models_unreachable",
                "the gateway did not list its models, so nothing was changed",
            )
        })?;
        Levels::read(&listing)
    } else {
        Levels::default()
    };
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    let saved: Result<(), SaveError> = async {
        let tx = client.transaction().await?;
        assignments::save(&tx, &change, &levels).await?;
        Ok(tx.commit().await?)
    }
    .await;
    match saved {
        Ok(()) => app.services.store.notify(),
        Err(SaveError::Fault(fault)) => {
            return Err(match fault {
                assignments::Fault::NotActive(id) => Refusal::unknown_agent(&AgentId::new(id)),
                assignments::Fault::Unreachable { .. } => {
                    Refusal::conflict("agent_unreachable", fault.to_string())
                }
                assignments::Fault::TimeZone(_) => invalid_assignments(fault.to_string()),
            });
        }
        Err(SaveError::Postgres(error)) => return Err(Refusal::store(error.into())),
    }
    assignments(State(app)).await
}

async fn agent_settings(
    State(app): AppState,
    Path(agent): Path<String>,
    _device: Device,
) -> JsonRes {
    let id = AgentId::new(agent);
    let view = app
        .scoped(&id, async |tx| {
            let mut view = agent::settings_view(tx, &id).await?;
            if let Some(view) = &mut view {
                view["relationship"] = Value::String(relationship_line::shown(tx, &id).await?);
                if let Some(summary) = tastes::summary(tx).await? {
                    view["taste_summary"] = Value::String(summary);
                }
            }
            Ok(view)
        })
        .await?
        .ok_or_else(|| Refusal::unknown_agent(&id))?;
    Ok(Json(view))
}

fn invalid_agent(message: impl Into<String>) -> Refusal {
    Refusal::bad_request("invalid_agent", message)
}

async fn change_agent(
    State(app): AppState,
    Path(agent): Path<String>,
    _device: Device,
    body: Bytes,
) -> Res {
    let Json(body) = Json::<Map<String, Value>>::from_bytes(&body)
        .map_err(|_| invalid_agent("the body must be a JSON object"))?;
    let mut settings = Settings::default();
    for (key, value) in &body {
        let col = match key.as_str() {
            "display_name" => &mut settings.display_name,
            "color" => &mut settings.color,
            "specialty" => &mut settings.specialty,
            "model" => &mut settings.model,
            "reasoning_effort" => &mut settings.reasoning_effort,
            "timezone" => &mut settings.timezone,
            _ => return Err(invalid_agent(format!("{key} is not a setting this writes"))),
        };
        *col = Some(
            value
                .as_str()
                .ok_or_else(|| invalid_agent(format!("{key} must be a string")))?,
        );
    }
    let levels = if settings.sets_model_or_effort() {
        model_levels(&app).await
    } else {
        Levels::default()
    };
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    match agent::set(&mut client, &agent, &settings, &levels, Apply::Existing).await {
        Ok(committed) if committed.event => app.services.store.notify(),
        Ok(_) => {}
        Err(SetError::Fault(Fault::Missing)) => {
            return Err(Refusal::unknown_agent(&AgentId::new(agent)));
        }
        Err(SetError::Fault(fault)) => {
            return Err(invalid_agent(format!("{}: {fault}", fault.field())));
        }
        Err(SetError::Postgres(error)) => return Err(Refusal::store(error.into())),
    }
    let id = AgentId::new(agent);
    let written = app
        .shared(async |tx| goals::agents(tx).await)
        .await?
        .into_iter()
        .find(|w| w.id == id.as_str())
        .ok_or_else(|| Refusal::unknown_agent(&id))?;
    Ok(Json(written).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_engine_is_on_without_a_setting_and_the_prior_built_in_runner_stays_on() {
        let settings = json!({});
        assert!(runner_is_on(&settings, "lina-engine"));
        assert!(runner_is_on(&settings, "claude"));
        assert!(!runner_is_on(&settings, "codex"));
        let off = json!({"worker": {"runners": {"lina-engine": {"on": false}}}});
        assert!(!runner_is_on(&off, "lina-engine"));
    }

    #[test]
    fn runner_lookup_handles_slash_and_tilde_in_names() {
        let settings = json!({"worker": {"runners": {
            "team/runner": {"on": true}, "off/runner": {"on": false},
            "a~b": {"on": true}, "claude": {"on": false}
        }}});
        for (name, on) in [
            ("team/runner", true),
            ("off/runner", false),
            ("a~b", true),
            ("claude", false),
            ("missing", false),
        ] {
            assert_eq!(runner_is_on(&settings, name), on);
        }
    }
}
