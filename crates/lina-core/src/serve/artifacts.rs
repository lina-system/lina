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
use crate::artifacts;
use crate::forge::{self, Forge as _};
use crate::work::{self, Artifact, RunId};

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
    let bytes = read(&app, run, &name, &artifact)
        .await
        .map_err(|unread| match unread {
            Unread::Missing => unknown_artifact(),
            Unread::Forge(error) => forge_error(&error),
        })?;
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response())
}

/// Why the bytes of a file that is not large were not read.
#[derive(Debug, thiserror::Error)]
pub(super) enum Unread {
    #[error("its staged copy is gone")]
    Missing,
    #[error("the forge that holds it cannot be read: {0}")]
    Forge(String),
}

/// The bytes of the run's file `name`, which is not large: from the forge once its row names a commit, from the staging
/// folder before.
pub(super) async fn read(
    app: &App,
    run: RunId,
    name: &str,
    artifact: &Artifact,
) -> Result<Vec<u8>, Unread> {
    match (&artifact.commit, &app.forge) {
        (Some(commit), Some(forge)) => {
            let path = forge::path(artifact.goal, name);
            forge
                .read(&commit.repo, Some(&commit.id), &path)
                .await
                .map_err(|error| Unread::Forge(error.to_string()))
        }
        (Some(_), None) => Err(Unread::Forge("the core runs with no --forge".to_owned())),
        (None, _) => {
            let path = artifacts::blob(&app.services.home, run, &artifact.sha256);
            // A file read may be slow, so it leaves the async threads alone.
            tokio::task::spawn_blocking(move || std::fs::read(path))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or(Unread::Missing)
        }
    }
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
        .forge
        .as_ref()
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
