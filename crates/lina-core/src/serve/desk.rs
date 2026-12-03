//! The Desk (lina#1422): the workbench the person and the agents share, held as the forge's repositories, one for each
//! area some goal names and the inbox. This file is the Desk's boundary: a request's repository, path and commits are
//! checked here, once, before any of them reaches a git command line.

use std::ffi::OsStr;
use std::fmt::Display;
use std::iter;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::gate::Device;
use super::{App, Refusal, query};
use crate::artifacts;
use crate::forge::{self, Change, Entry, EntryKind, Forge as _, ForgeError, Git};
use crate::work;

const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;

const MAX_HITS: usize = 200;

/// The `Content-Type` of a file by its extension, matched ignoring case; any other is application/octet-stream.
const MEDIA_TYPES: &[(&str, &str)] = &[
    ("csv", "text/csv; charset=utf-8"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("flac", "audio/flac"),
    ("gif", "image/gif"),
    ("jpeg", "image/jpeg"),
    ("jpg", "image/jpeg"),
    ("json", "application/json"),
    ("m4a", "audio/mp4"),
    ("md", "text/markdown; charset=utf-8"),
    ("mov", "video/quicktime"),
    ("mp3", "audio/mpeg"),
    ("mp4", "video/mp4"),
    ("ogg", "audio/ogg"),
    ("pdf", "application/pdf"),
    ("png", "image/png"),
    (
        "pptx",
        "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    ),
    ("svg", "image/svg+xml"),
    ("txt", "text/plain; charset=utf-8"),
    ("wav", "audio/wav"),
    ("webm", "video/webm"),
    ("webp", "image/webp"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
];

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/desk/diff", get(diff))
        .route(
            "/desk/file",
            get(file).merge(put(save).layer(DefaultBodyLimit::max(MAX_FILE_BYTES))),
        )
        .route("/desk/history", get(history))
        .route("/desk/lookup", get(lookup))
        .route("/desk/restore", post(restore))
        .route("/desk/search", get(search))
        .route("/desk/tree", get(tree))
}

fn invalid_path() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_path",
        "path must be a file's path inside the repository",
    )
}

fn invalid_commit() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_commit",
        "a commit is 40 or 64 hex digits",
    )
}

fn invalid_query() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_query",
        "q must not be empty",
    )
}

fn invalid_body() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_body",
        "the body must be {repo, path, commit}",
    )
}

fn unknown_repo() -> Refusal {
    Refusal::new(
        StatusCode::NOT_FOUND,
        "unknown_repo",
        "the Desk has no repository of this name",
    )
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

/// A path inside the repository, as `artifacts::valid` has it.
fn file_path(value: Option<String>) -> Result<String, Refusal> {
    value
        .filter(|path| artifacts::valid(path))
        .ok_or_else(invalid_path)
}

/// Lowercase hex digits only, so a commit never reaches git as an option or a revision expression.
fn hex_commit(value: Option<String>) -> Result<String, Refusal> {
    value
        .filter(|commit| {
            matches!(commit.len(), 40 | 64)
                && commit
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
        .ok_or_else(invalid_commit)
}

async fn areas(app: &App) -> Result<Vec<String>, Refusal> {
    app.services
        .store
        .shared(async |transaction| work::areas(transaction).await)
        .await
        .map_err(Refusal::store)
}

/// The Desk repository a request names: the inbox or an area some goal names. No other name reaches the forge.
async fn desk_repo(app: &App, repo: Option<String>) -> Result<String, Refusal> {
    let repo = repo.ok_or_else(unknown_repo)?;
    if repo == forge::INBOX || areas(app).await?.contains(&repo) {
        Ok(repo)
    } else {
        Err(unknown_repo())
    }
}

/// Where a Desk write of `path` to `repo` goes: the area of the goal whose inbox folder it is, once the goal has one,
/// so no write puts a file back in a folder that left the inbox (crate::forge); else `repo`. Asked under the forge's
/// lock, which the move holds for its whole length.
async fn write_repo(app: &App, repo: String, path: &str) -> Result<String, Refusal> {
    let goal = path.split('/').next().and_then(|folder| {
        Uuid::parse_str(folder)
            .ok()
            .filter(|goal| goal.to_string() == folder)
    });
    let Some(goal) = goal.filter(|_| repo == forge::INBOX) else {
        return Ok(repo);
    };
    let area = app
        .services
        .store
        .shared(async |transaction| work::goal_area_of(transaction, goal).await)
        .await
        .map_err(Refusal::store)?;
    Ok(area.unwrap_or(repo))
}

fn media_type(path: &str) -> &'static str {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    MEDIA_TYPES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(extension))
        .map_or("application/octet-stream", |(_, media)| media)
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

async fn file(State(app): State<Arc<App>>, uri: Uri) -> Result<Response, Refusal> {
    let path = file_path(query(&uri, "path"))?;
    let commit = query(&uri, "commit")
        .map(|commit| hex_commit(Some(commit)))
        .transpose()?;
    let forge = forge(&app)?;
    let repo = desk_repo(&app, query(&uri, "repo")).await?;
    let bytes = forge
        .read(&repo, commit.as_deref(), &path)
        .await
        .map_err(refused)?;
    Ok(([(header::CONTENT_TYPE, media_type(&path))], bytes).into_response())
}

async fn save(
    State(app): State<Arc<App>>,
    device: Device,
    uri: Uri,
    body: Bytes,
) -> Result<Json<Value>, Refusal> {
    let path = file_path(query(&uri, "path"))?;
    let forge = forge(&app)?;
    let repo = desk_repo(&app, query(&uri, "repo")).await?;
    let message = format!("Save {path}");
    let writes = forge.lock().await;
    let repo = write_repo(&app, repo, &path).await?;
    let commit = forge
        .commit_held(
            &writes,
            &repo,
            Change::Write(&[(path, body.to_vec())]),
            &device.author(),
            &message,
        )
        .await
        .map_err(refused)?;
    Ok(Json(json!({"repo": repo, "commit": commit})))
}

async fn history(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let path = file_path(query(&uri, "path"))?;
    let forge = forge(&app)?;
    let repo = desk_repo(&app, query(&uri, "repo")).await?;
    let versions: Vec<Value> = forge
        .history(&repo, &path)
        .await
        .map_err(refused)?
        .into_iter()
        .map(|version| {
            let kind = if version.author.is_core() {
                "agent"
            } else {
                "person"
            };
            json!({
                "commit": version.commit,
                "at": version.at,
                "author": {"kind": kind, "name": version.author.name},
                "message": version.message,
            })
        })
        .collect();
    Ok(Json(json!({"versions": versions})))
}

async fn diff(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let path = file_path(query(&uri, "path"))?;
    let from = hex_commit(query(&uri, "from"))?;
    let to = hex_commit(query(&uri, "to"))?;
    let forge = forge(&app)?;
    let repo = desk_repo(&app, query(&uri, "repo")).await?;
    let diff = forge
        .diff(&repo, &path, &from, &to)
        .await
        .map_err(refused)?;
    Ok(Json(json!({"diff": diff})))
}

/// The contract's `DeskRestore`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Restore {
    repo: String,
    path: String,
    commit: String,
}

/// A new commit on the head with the file's bytes at `commit`; the history is never rewritten.
async fn restore(
    State(app): State<Arc<App>>,
    device: Device,
    body: Bytes,
) -> Result<Json<Value>, Refusal> {
    let Json(restore) = Json::<Restore>::from_bytes(&body).map_err(|_| invalid_body())?;
    let path = file_path(Some(restore.path))?;
    let commit = hex_commit(Some(restore.commit))?;
    let forge = forge(&app)?;
    let repo = desk_repo(&app, Some(restore.repo)).await?;
    let bytes = forge
        .read(&repo, Some(&commit), &path)
        .await
        .map_err(refused)?;
    let message = format!("Restore {path} to {}", &commit[..12]);
    let writes = forge.lock().await;
    let repo = write_repo(&app, repo, &path).await?;
    let restored = forge
        .commit_held(
            &writes,
            &repo,
            Change::Write(&[(path, bytes)]),
            &device.author(),
            &message,
        )
        .await
        .map_err(refused)?;
    Ok(Json(json!({"repo": repo, "commit": restored})))
}

/// Each id once, in the order first met.
fn once_each(ids: impl Iterator<Item = Uuid>) -> Vec<Uuid> {
    let mut seen = Vec::new();
    for id in ids {
        if !seen.contains(&id) {
            seen.push(id);
        }
    }
    seen
}

/// Reads only the store, so it answers with no forge.
async fn lookup(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let path = file_path(query(&uri, "path"))?;
    let repo = desk_repo(&app, query(&uri, "repo")).await?;
    // A run's file is at `<goal>/<name>` (forge::path); no run wrote a path of another shape.
    let run_file = path
        .split_once('/')
        .and_then(|(goal, name)| Some((Uuid::parse_str(goal).ok()?, name)))
        .filter(|(goal, name)| forge::path(*goal, name) == path);
    let touches = match run_file {
        Some((goal, name)) => app
            .services
            .store
            .shared(async |transaction| work::artifact_lookup(transaction, &repo, goal, name).await)
            .await
            .map_err(Refusal::store)?,
        None => Vec::new(),
    };
    let artifacts: Vec<Value> = touches
        .iter()
        .map(|touch| {
            json!({
                "run": touch.run,
                "task": touch.task,
                "goal": touch.goal,
                "repo": repo,
                "path": path,
                "commit": touch.commit,
                "kind": if touch.accepted { "final" } else { "draft" },
            })
        })
        .collect();
    Ok(Json(json!({
        "repo": repo,
        "path": path,
        "artifacts": artifacts,
        "runs": once_each(touches.iter().map(|touch| touch.run)),
        "tasks": once_each(touches.iter().map(|touch| touch.task)),
        "goals": once_each(touches.iter().map(|touch| touch.goal)),
    })))
}

/// The inbox first, then the areas in name order, until MAX_HITS.
async fn search(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let q = query(&uri, "q")
        .filter(|q| !q.is_empty())
        .ok_or_else(invalid_query)?;
    let forge = forge(&app)?;
    let areas = areas(&app).await?;
    let repos = iter::once(forge::INBOX).chain(areas.iter().map(|area| forge::repo(Some(area))));
    let mut hits = Vec::new();
    for repo in repos {
        let found = forge.search(repo, &q).await.map_err(refused)?;
        hits.extend(found.into_iter().take(MAX_HITS - hits.len()).map(
            |hit| json!({"repo": repo, "path": hit.path, "line": hit.line, "text": hit.text}),
        ));
        if hits.len() == MAX_HITS {
            break;
        }
    }
    Ok(Json(json!({"hits": hits})))
}
