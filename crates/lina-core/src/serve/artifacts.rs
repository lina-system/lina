//! The one read path of a run's file: the bytes the run uploaded, as the work record's `work.artifacts` row names them.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use uuid::Uuid;

use super::{App, Refusal};
use crate::artifacts;
use crate::work::{self, RunId};

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/runs/{run}/artifacts/{*name}", get(one))
}

fn unknown_artifact() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_artifact",
        "the run uploaded no file of this name",
    )
}

async fn one(
    State(app): State<Arc<App>>,
    Path((run, name)): Path<(Uuid, String)>,
) -> Result<Response, Refusal> {
    let run = RunId(run);
    let row = app
        .services
        .store
        .shared(async |transaction| work::artifact(transaction, run, &name).await)
        .await
        .map_err(Refusal::store)?;
    let (sha256, _) = row.ok_or_else(unknown_artifact)?;
    let path = artifacts::blob(&app.services.home, run, &sha256);
    // A file read may be slow, so it leaves the async threads alone.
    let bytes = tokio::task::spawn_blocking(move || std::fs::read(path))
        .await
        .ok()
        .and_then(Result::ok)
        .ok_or_else(unknown_artifact)?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}
