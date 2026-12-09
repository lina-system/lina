//! The app's reads of what lives outside the work view: the machines of the record, the hub's status files and an
//! agent's picture. Each answers with an ETag, so a view that reads again gets a 304 while nothing changed.

mod avatar;
mod status;

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use serde_json::json;

use super::view::{now, stamped, tagged};
use super::{App, Refusal};
use crate::work;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents/{agent}/avatar", get(avatar))
        .route("/person/avatar", get(person_avatar))
        .route("/devices", get(devices))
        .route("/status/checks", get(status_checks))
}

async fn devices(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, Refusal> {
    let machines = app
        .services
        .store
        .shared(async |transaction| work::machines(transaction).await)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &stamped(json!({"machines": machines}))))
}

async fn status_checks(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    let folder = app.services.home.join("status");
    // A status file is read from disk, which may be slow, so the read leaves the async threads alone.
    let checks = tokio::task::spawn_blocking(move || status::checks(&folder, now()))
        .await
        .unwrap_or_default();
    tagged(
        &headers,
        &stamped(json!({"core_version": crate::VERSION, "checks": checks})),
    )
}

async fn avatar(
    State(app): State<Arc<App>>,
    Path(agent): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    avatar::read(&app, agent, &headers).await
}

async fn person_avatar(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    avatar::person(&app, &headers).await
}

pub(super) fn person_has_picture(home: &std::path::Path) -> bool {
    avatar::has_picture(home)
}
