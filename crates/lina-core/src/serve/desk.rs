//! The Desk (lina#1422): the workbench the person and the agents share, held as the forge's repositories, one for each
//! area some goal names, the inbox, and the brain repository when the forge has it (lina#1505). This file is the Desk's
//! boundary: a request's repository, path and commits are checked here, once, before any of them reaches a git command
//! line.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fmt::Display;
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
use super::large_files::{
    Ask, FileBody, large_answer, large_files_error, pointer_as_file, store, store_for,
    upload_answer,
};
use super::{App, Refusal, query};
use crate::artifacts;
use crate::forge::{self, Author, Change, Forge as _, ForgeError, Git, Listed, ListedKind};
use crate::large_files::{Bucket, For, Pointer};
use crate::work::{self, GoalFolder};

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

/// `file_limit` is the largest body of a save.
pub(super) fn routes(file_limit: usize) -> Router<Arc<App>> {
    Router::new()
        .route("/desk/accept", post(accept))
        .route("/desk/diff", get(diff))
        .route(
            "/desk/file",
            get(file).merge(put(save).layer(DefaultBodyLimit::max(file_limit))),
        )
        .route("/desk/history", get(history))
        .route("/desk/large-file", post(save_large))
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

fn invalid_accept() -> Refusal {
    Refusal::new(
        StatusCode::BAD_REQUEST,
        "invalid_body",
        "the body must be {repo, path}",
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
    app.services
        .forge
        .as_deref()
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
        .shared(async |transaction| work::area_repos(transaction).await)
        .await
        .map_err(Refusal::store)
}

/// The Desk repository a request names: the inbox, an area repository the inventory still names, or the brain
/// repository when the forge has it. No other name reaches the forge.
async fn desk_repo(app: &App, repo: Option<String>) -> Result<String, Refusal> {
    let repo = repo.ok_or_else(unknown_repo)?;
    if repo == forge::INBOX {
        return Ok(repo);
    }
    if repo == forge::BRAIN {
        return if brain_present(app).await? {
            Ok(repo)
        } else {
            Err(unknown_repo())
        };
    }
    if !work::valid_area(&repo) {
        return Err(Refusal::new(
            StatusCode::BAD_REQUEST,
            "invalid_repo",
            "repo must be a single repository name",
        ));
    }
    if areas(app).await?.contains(&repo) {
        return Ok(repo);
    }
    Err(unknown_repo())
}

/// The forge has a `brain` repository. One that does not is not a failure of the Desk's other repositories.
async fn brain_present(app: &App) -> Result<bool, Refusal> {
    match forge(app)?.head(forge::BRAIN).await {
        Ok(_) => Ok(true),
        Err(error) if forge::repository_absent(&error) => Ok(false),
        Err(error) => Err(refused(error)),
    }
}

/// The brain's objects live in a bucket of their own, so no file of an area keeps a forgotten one alive.
fn bucket(repo: &str) -> Bucket {
    if repo == forge::BRAIN {
        Bucket::Brain
    } else {
        Bucket::Files
    }
}

pub(super) fn media_type(path: &str) -> &'static str {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    MEDIA_TYPES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(extension))
        .map_or("application/octet-stream", |(_, media)| media)
}

/// An author as `/desk/history` and `/desk/tree` name one: a commit by the core is the agents'.
fn author(author: &Author) -> Value {
    let kind = if author.is_core() { "agent" } else { "person" };
    json!({"kind": kind, "name": author.name})
}

/// A repository in the contract's `DeskRepo` shape. A folder whose path is a goal's id also carries that goal, and
/// each goal of this repository whose folder holds no file yet is listed as an empty folder changed at its start.
fn listed(repo: &str, mut entries: Vec<Listed>, goals: &HashMap<Uuid, GoalFolder>) -> Value {
    for folder in goals.values() {
        let id = folder.goal.to_string();
        if forge::repo(folder.area.as_deref()) != repo
            || entries.iter().any(|entry| entry.path == id)
        {
            continue;
        }
        // git lists a folder's own path with a `/` after it when it orders the root's names.
        let key = format!("{id}/");
        let at = entries
            .iter()
            .position(|entry| root_name(entry) > key)
            .unwrap_or(entries.len());
        let empty = Listed {
            path: id,
            changed_at: folder.started_at,
            kind: ListedKind::Folder,
        };
        entries.insert(at, empty);
    }
    let entries: Vec<Value> = entries
        .iter()
        .map(|entry| {
            let mut value = json!({"path": entry.path, "changed_at": entry.changed_at});
            match &entry.kind {
                ListedKind::Folder => {
                    value["kind"] = json!("folder");
                    if let Some(goal) = Uuid::parse_str(&entry.path)
                        .ok()
                        .and_then(|id| goals.get(&id))
                    {
                        value["goal"] = json!({
                            "id": goal.goal,
                            "title": goal.title,
                            "started_at": goal.started_at,
                            "state": if goal.done { "done" } else { "open" },
                        });
                    }
                }
                ListedKind::File { size, changed_by } => {
                    value["kind"] = json!("file");
                    value["size"] = json!(size);
                    value["changed_by"] = author(changed_by);
                }
            }
            value
        })
        .collect();
    json!({"repo": repo, "entries": entries})
}

/// The first name of an entry's path as git orders the root: a folder's with a `/` after it.
fn root_name(entry: &Listed) -> String {
    match entry.path.split_once('/') {
        Some((root, _)) => format!("{root}/"),
        None if matches!(entry.kind, ListedKind::Folder) => format!("{}/", entry.path),
        None => entry.path.clone(),
    }
}

async fn goal_folders(app: &App) -> Result<HashMap<Uuid, GoalFolder>, Refusal> {
    let rows = app
        .services
        .store
        .shared(async |transaction| work::goal_folders(transaction).await)
        .await
        .map_err(Refusal::store)?;
    Ok(rows
        .into_iter()
        .map(|folder| (folder.goal, folder))
        .collect())
}

async fn tree(State(app): State<Arc<App>>) -> Result<Json<Value>, Refusal> {
    let forge = forge(&app)?;
    let goals = goal_folders(&app).await?;
    let mut areas_listed = Vec::new();
    for area in areas(&app).await? {
        let repo = forge::repo(Some(&area));
        let entries = match forge.listing(repo).await {
            Ok(entries) => entries,
            // A repository not created yet holds no file, and still holds the folder of each goal in its area now.
            Err(error)
                if forge::repository_absent(&error)
                    && goals
                        .values()
                        .any(|goal| goal.area.as_deref() == Some(&area)) =>
            {
                Vec::new()
            }
            // A name kept after the last goal left, whose repository was never created.
            Err(error) if forge::repository_absent(&error) => continue,
            Err(error) => return Err(refused(error)),
        };
        areas_listed.push(json!({"area": area, "repos": [listed(repo, entries, &goals)]}));
    }
    let inbox = forge.listing(forge::INBOX).await.map_err(refused)?;
    let mut body = json!({
        "areas": areas_listed,
        "inbox": listed(forge::INBOX, inbox, &goals),
    });
    if brain_present(&app).await? {
        let entries = forge.listing(forge::BRAIN).await.map_err(refused)?;
        body["brain"] = listed(forge::BRAIN, entries, &goals);
    }
    Ok(Json(body))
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
    if let Some(pointer) = Pointer::parse(&bytes) {
        return large_answer(&app, bucket(&repo), &pointer.sha256, pointer.size);
    }
    Ok(([(header::CONTENT_TYPE, media_type(&path))], bytes).into_response())
}

async fn save(
    State(app): State<Arc<App>>,
    device: Device,
    uri: Uri,
    FileBody(body): FileBody,
) -> Result<Json<Value>, Refusal> {
    let path = file_path(query(&uri, "path"))?;
    if Pointer::parse(&body).is_some() {
        return Err(pointer_as_file());
    }
    let forge = forge(&app)?;
    let repo = desk_repo(&app, query(&uri, "repo")).await?;
    let message = format!("Save {path}");
    let commit = forge
        .commit(
            &repo,
            Change::Write(&[(path, body.to_vec())]),
            &device.author(),
            &message,
        )
        .await
        .map_err(refused)?;
    Ok(Json(json!({"commit": commit})))
}

/// A large file's save, asked twice: a signed upload until the store holds the named bytes, then the pointer committed
/// as `Save <path>`, the same write as the PUT's. The core keeps nothing between the two asks.
async fn save_large(
    State(app): State<Arc<App>>,
    device: Device,
    uri: Uri,
    Json(ask): Json<Ask>,
) -> Result<Response, Refusal> {
    store(&app)?;
    let path = file_path(query(&uri, "path"))?;
    let large_files = store_for(&app, ask.size)?;
    let forge = forge(&app)?;
    let repo = desk_repo(&app, query(&uri, "repo")).await?;
    let bucket = bucket(&repo);
    let holds = large_files
        .holds(bucket, &ask.sha256, ask.size)
        .await
        .map_err(|error| large_files_error(&error))?;
    if !holds {
        let upload = large_files.upload(For::App, bucket, &ask.sha256, media_type(&path));
        return Ok(upload_answer(upload));
    }
    let pointer = Pointer {
        sha256: ask.sha256,
        size: ask.size,
    };
    let message = format!("Save {path}");
    let commit = forge
        .commit(
            &repo,
            Change::Write(&[(path, pointer.bytes())]),
            &device.author(),
            &message,
        )
        .await
        .map_err(refused)?;
    Ok(Json(json!({"commit": commit})).into_response())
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
            json!({
                "commit": version.commit,
                "at": version.at,
                "author": author(&version.author),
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
    let restored = forge
        .commit(
            &repo,
            Change::Write(&[(path, bytes)]),
            &device.author(),
            &message,
        )
        .await
        .map_err(refused)?;
    Ok(Json(json!({"commit": restored})))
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

/// The goal and name of a run's file at `path`: it is at `<goal>/<name>` (forge::path), and no run wrote a path of
/// another shape.
fn run_file(path: &str) -> Option<(Uuid, &str)> {
    path.split_once('/')
        .and_then(|(goal, name)| Some((Uuid::parse_str(goal).ok()?, name)))
        .filter(|(goal, name)| forge::path(*goal, name) == path)
}

/// Reads only the store, so it answers with no forge.
async fn lookup(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let path = file_path(query(&uri, "path"))?;
    let repo = desk_repo(&app, query(&uri, "repo")).await?;
    looked_up(&app, repo, path).await
}

/// The contract's `DeskAccept`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Accept {
    repo: String,
    path: String,
}

/// The person takes the runs' file at the path: from now on the lookup says it is final. It answers the lookup.
async fn accept(
    State(app): State<Arc<App>>,
    _device: Device,
    body: Bytes,
) -> Result<Json<Value>, Refusal> {
    let Json(accept) = Json::<Accept>::from_bytes(&body).map_err(|_| invalid_accept())?;
    let path = file_path(Some(accept.path))?;
    let repo = desk_repo(&app, Some(accept.repo)).await?;
    if let Some((goal, name)) = run_file(&path) {
        app.services
            .store
            .shared(async |transaction| work::artifact_accept(transaction, &repo, goal, name).await)
            .await
            .map_err(Refusal::store)?;
    }
    looked_up(&app, repo, path).await
}

/// The contract's `ArtifactLookup` of a file.
async fn looked_up(app: &App, repo: String, path: String) -> Result<Json<Value>, Refusal> {
    let touches = match run_file(&path) {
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

/// The inbox first, then the brain repository when the forge has it, then the areas in name order, until MAX_HITS.
async fn search(State(app): State<Arc<App>>, uri: Uri) -> Result<Json<Value>, Refusal> {
    let q = query(&uri, "q")
        .filter(|q| !q.is_empty())
        .ok_or_else(invalid_query)?;
    let forge = forge(&app)?;
    let areas = areas(&app).await?;
    let mut repos = Vec::with_capacity(areas.len() + 2);
    repos.push(forge::INBOX.to_owned());
    if brain_present(&app).await? {
        repos.push(forge::BRAIN.to_owned());
    }
    repos.extend(areas);
    let mut hits = Vec::new();
    for repo in repos {
        let found = match forge.search(&repo, &q).await {
            Ok(found) => found,
            Err(error) if forge::repository_absent(&error) && repo != forge::INBOX => continue,
            Err(error) => return Err(refused(error)),
        };
        hits.extend(found.into_iter().take(MAX_HITS - hits.len()).map(
            |hit| json!({"repo": repo, "path": hit.path, "line": hit.line, "text": hit.text}),
        ));
        if hits.len() == MAX_HITS {
            break;
        }
    }
    Ok(Json(json!({"hits": hits})))
}
