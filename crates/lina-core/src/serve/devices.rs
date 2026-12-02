//! What the owner asks of a work machine: a restart of one of its services or a sign-in of one of its runners. The core
//! cannot reach a machine, so it records the ask and the machine's own runner carries it out and ends it; how a sign-in
//! ended shows in `runners[].signIn` of `GET /devices`. A reply carries only the machine's name and one word.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Map, Value, json};

use super::gate::Device;
use super::{App, Refusal};
use crate::work::{self, Ask, Asked};

/// The services of a machine the owner may restart: its worker and its local magpie.
const SERVICES: [&str; 2] = ["worker", "proxy"];

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/devices/{name}/restart", post(restart))
        .route("/devices/{name}/sign-in", post(sign_in))
}

fn invalid_service() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_service",
        "service must be worker or proxy",
    )
}

fn invalid_runner() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_runner",
        "runner must be the name of a runner",
    )
}

fn unknown_runner() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "unknown_runner",
        "the machine reports no runner of this name",
    )
}

fn unknown_device() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_device",
        "no work machine has this name",
    )
}

fn run_active() -> Refusal {
    Refusal::new(
        StatusCode::CONFLICT,
        "run_active",
        "a run is active on this machine",
    )
}

fn sign_in_running() -> Refusal {
    Refusal::new(
        StatusCode::CONFLICT,
        "sign_in_running",
        "a sign-in of this runner on this machine is already running",
    )
}

/// The text of the body's field `name`; None when the body is not a JSON object with a string there.
fn text(body: Result<Bytes, BytesRejection>, name: &str) -> Option<String> {
    let Json(body) = Json::<Map<String, Value>>::from_bytes(&body.ok()?).ok()?;
    body.get(name)?.as_str().map(str::to_owned)
}

async fn restart(
    State(app): State<Arc<App>>,
    _device: Device,
    Path(name): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Refusal> {
    let service = text(body, "service")
        .filter(|service| SERVICES.contains(&service.as_str()))
        .ok_or_else(invalid_service)?;
    ask(&app, name, Ask::Restart { service: &service }).await
}

async fn sign_in(
    State(app): State<Arc<App>>,
    _device: Device,
    Path(name): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, Refusal> {
    let runner = text(body, "runner").ok_or_else(invalid_runner)?;
    ask(&app, name, Ask::SignIn { runner: &runner }).await
}

async fn ask(app: &App, name: String, ask: Ask<'_>) -> Result<Response, Refusal> {
    let asked = app
        .services
        .store
        .shared(async |transaction| work::machine_ask(transaction, &name, ask).await)
        .await
        .map_err(Refusal::store)?;
    let (status, action) = match ask {
        Ask::Restart { .. } => (StatusCode::OK, "restart"),
        Ask::SignIn { .. } => (StatusCode::ACCEPTED, "sign-in"),
    };
    match asked {
        Asked::Started => {}
        // A restart asked again is the same restart; a second sign-in of one runner would race the first.
        Asked::Open if matches!(ask, Ask::Restart { .. }) => {}
        Asked::Open => return Err(sign_in_running()),
        Asked::NoMachine => return Err(unknown_device()),
        Asked::RunActive => return Err(run_active()),
        Asked::NoRunner => return Err(unknown_runner()),
    }
    let body = json!({"ok": true, "device": name, "action": action, "state": "started"});
    Ok((status, Json(body)).into_response())
}
