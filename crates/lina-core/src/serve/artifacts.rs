//! The one read path of a run's file: the bytes the run uploaded, as the work record's `work.artifacts` row names them,
//! from the forge once the row names a commit and from the staging folder before, and for a large file an address of the
//! large-file store; and the pass that commits them.

use std::sync::Arc;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use uuid::Uuid;

use super::large_files::large_artifact;
use super::runner::TICK;
use super::{App, Refusal};
use crate::artifacts::{self, Unread};
use crate::forge;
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
    let artifact = row.ok_or_else(unknown_artifact)?;
    if artifact.large {
        return large_artifact(&app, &artifact.sha256, artifact.bytes);
    }
    let bytes = artifacts::read_settled(
        &app.services.store,
        &app.services.home,
        app.services.forge.as_deref(),
        run,
        &name,
        &artifact,
    )
    .await
    .map_err(Refusal::store)?
    .map_err(|unread| match unread {
        Unread::Missing => unknown_artifact(),
        Unread::Forge(error) => forge_error(&error),
    })?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

fn forge_error(error: &dyn std::fmt::Display) -> Refusal {
    eprintln!("lina-core: reading a file from the forge: {error}");
    Refusal::new(
        StatusCode::BAD_GATEWAY,
        "forge_error",
        "the forge that holds the file cannot be read",
    )
}

/// Checks out the inbox for the agents' file tools, then commits the files of the proven runs at once and every TICK,
/// so a commit that failed is tried again.
pub(super) async fn committing(app: Arc<App>) {
    let forge = app
        .services
        .forge
        .as_deref()
        .expect("the core commits only to a forge");
    if let Err(error) = forge.check_out_inbox().await {
        eprintln!("lina-core: checking out the inbox: {error}");
    }
    let mut interval = tokio::time::interval(TICK);
    loop {
        interval.tick().await;
        forge::drive(&app.services.store, &app.services.home, forge).await;
    }
}
