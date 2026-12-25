//! Standing duties for the owner: `/goals/duties*`. Every change needs the owner's device.

use std::{sync::Arc, time::SystemTime};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{StatusCode, Uri},
    response::IntoResponse,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{App, AppState, JsonRes, Refusal, Res, gate::Device, parse_uuid, query};
use crate::goals::{self, DutyChange, DutyError, DutyId, DutyMove};
use crate::store::{AgentId, StoreError, Transaction};

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/goals/duties", get(list).post(add))
        .route("/goals/duties/{id}", get(one).patch(change))
        .route("/goals/duties/{id}/pause", post(pause))
        .route("/goals/duties/{id}/resume", post(resume))
        .route("/goals/duties/{id}/end", post(end))
}

fn unknown_duty() -> Refusal {
    Refusal::not_found("unknown_duty", "no duty has this id")
}

fn invalid(message: impl Into<String>) -> Refusal {
    Refusal::bad_request("invalid_duty", message)
}

fn refused(error: &DutyError) -> Refusal {
    match error {
        DutyError::Unknown => unknown_duty(),
        DutyError::Agent(_) => Refusal::not_found("unknown_agent", error.to_string()),
        DutyError::Ended => Refusal::conflict("duty_ended", error.to_string()),
        _ => invalid(error.to_string()),
    }
}

fn id(id: &str) -> Result<DutyId, Refusal> {
    parse_uuid(id, unknown_duty).map(DutyId)
}

async fn load(tx: &Transaction<'_>, id: DutyId) -> Result<Result<Value, Refusal>, StoreError> {
    let found = goals::duties(tx, None, Some(id)).await?.pop();
    Ok(found.ok_or_else(unknown_duty))
}

async fn list(State(app): AppState, uri: Uri) -> JsonRes {
    let agent = query(&uri, "agent").map(AgentId::new);
    let duties = app
        .shared(async |tx| goals::duties(tx, agent.as_ref(), None).await)
        .await?;
    Ok(Json(json!({"duties": duties})))
}

async fn one(State(app): AppState, Path(path): Path<String>) -> JsonRes {
    let id = id(&path)?;
    Ok(Json(app.shared(async |tx| load(tx, id).await).await??))
}

async fn add(State(app): AppState, _device: Device, body: Bytes) -> Res {
    let mut body: Value = serde_json::from_slice(&body)
        .map_err(|_| invalid("the body must be a duty as a JSON object"))?;
    let agent = match body
        .as_object_mut()
        .and_then(|fields| fields.remove("agent"))
    {
        Some(Value::String(agent)) if !agent.trim().is_empty() => AgentId::new(agent.trim()),
        _ => return Err(invalid("name the agent that is responsible")),
    };
    let duty = set(&app, &agent, None, body).await?;
    Ok((StatusCode::CREATED, Json(duty)).into_response())
}

async fn change(
    State(app): AppState,
    _device: Device,
    Path(path): Path<String>,
    body: Bytes,
) -> JsonRes {
    let id = id(&path)?;
    let body = serde_json::from_slice(&body)
        .map_err(|_| invalid("the body must be the changed fields as a JSON object"))?;
    let agent = agent_of(&app, id).await?;
    Ok(Json(set(&app, &agent, Some(id), body).await?))
}

async fn set(
    app: &App,
    agent: &AgentId,
    id: Option<DutyId>,
    body: Value,
) -> Result<Value, Refusal> {
    let change: DutyChange =
        serde_json::from_value(body).map_err(|error| invalid(error.to_string()))?;
    app.scoped(agent, async |tx| {
        match goals::duty_set(tx, agent, id, change, SystemTime::now().into()).await? {
            Ok(id) => load(tx, id).await,
            Err(error) => Ok(Err(refused(&error))),
        }
    })
    .await?
}

async fn agent_of(app: &App, id: DutyId) -> Result<AgentId, Refusal> {
    app.shared(async |tx| goals::duty_agent(tx, id).await)
        .await?
        .ok_or_else(unknown_duty)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Why {
    why: String,
}

fn why(body: &Bytes) -> Result<String, Refusal> {
    let Why { why } = serde_json::from_slice(body)
        .map_err(|_| invalid("say why in one sentence, as {\"why\": \"...\"}"))?;
    match why.trim() {
        "" => Err(invalid("why is empty")),
        why => Ok(why.to_owned()),
    }
}

async fn pause(
    State(app): AppState,
    _device: Device,
    Path(path): Path<String>,
    body: Bytes,
) -> JsonRes {
    moved(&app, &path, DutyMove::Pause(&why(&body)?)).await
}

async fn resume(State(app): AppState, _device: Device, Path(path): Path<String>) -> JsonRes {
    moved(&app, &path, DutyMove::Resume).await
}

async fn end(
    State(app): AppState,
    _device: Device,
    Path(path): Path<String>,
    body: Bytes,
) -> JsonRes {
    moved(&app, &path, DutyMove::End(&why(&body)?)).await
}

async fn moved(app: &App, path: &str, to: DutyMove<'_>) -> JsonRes {
    let id = id(path)?;
    let agent = agent_of(app, id).await?;
    let duty = app
        .scoped(&agent, async |tx| {
            match goals::duty_move(tx, &agent, id, to, SystemTime::now().into()).await? {
                Ok(()) => load(tx, id).await,
                Err(error) => Ok(Err(refused(&error))),
            }
        })
        .await??;
    Ok(Json(duty))
}
