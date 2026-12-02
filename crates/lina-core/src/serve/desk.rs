//! The Desk (lina#1422): the workbench the person and the agents share, held as the forge's repositories, one for each
//! area some goal names and the inbox. This file is the Desk's boundary: a request's repository, path and commits are
//! checked here, once, before any of them reaches a git command line.

use std::fmt::Display;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{App, Refusal};
use crate::forge::{self, Entry, EntryKind, Forge as _, ForgeError, Git};
use crate::work;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/desk/tree", get(tree))
}

fn unknown_file() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_file",
        "the repository has no such file or version",
    )
}

/// The detail goes to stderr, never into the answer.
fn forge_error(error: &dyn Display) -> Refusal {
    eprintln!("lina-core: the Desk's forge: {error}");
    Refusal::new(
        StatusCode::BAD_GATEWAY,
        "forge_error",
        "the forge that holds the Desk cannot be reached",
    )
}

fn refused(error: ForgeError) -> Refusal {
    match error {
        ForgeError::Missing => unknown_file(),
        error => forge_error(&error),
    }
}

fn forge(app: &App) -> Result<&Git, Refusal> {
    app.forge
        .as_ref()
        .ok_or_else(|| forge_error(&"the core runs with no --forge"))
}

async fn areas(app: &App) -> Result<Vec<String>, Refusal> {
    app.services
        .store
        .shared(async |transaction| work::areas(transaction).await)
        .await
        .map_err(Refusal::store)
}

/// A repository in the contract's `DeskRepo` shape.
fn listed(repo: &str, entries: &[Entry]) -> Value {
    let entries: Vec<Value> = entries
        .iter()
        .map(|entry| {
            let kind = match entry.kind {
                EntryKind::Folder => "folder",
                EntryKind::File => "file",
            };
            json!({"path": entry.path, "kind": kind})
        })
        .collect();
    json!({"repo": repo, "entries": entries})
}

async fn tree(State(app): State<Arc<App>>) -> Result<Json<Value>, Refusal> {
    let forge = forge(&app)?;
    let mut areas_listed = Vec::new();
    for area in areas(&app).await? {
        let repo = forge::repo(Some(&area));
        let entries = forge.tree(repo).await.map_err(refused)?;
        areas_listed.push(json!({"area": area, "repos": [listed(repo, &entries)]}));
    }
    let inbox = forge.tree(forge::INBOX).await.map_err(refused)?;
    Ok(Json(json!({
        "areas": areas_listed,
        "inbox": listed(forge::INBOX, &inbox),
    })))
}
