//! Nodes, pairings, vault connections, server status checks, and avatars.

mod avatar;

use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path as FsPath;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::gate::Device;
use super::{
    App, AppState, JsonRes, Refusal, Res, etag_hash, json_body, json_field, json_trimmed, mint,
    now, tagged_bytes, tagged_stamped,
};
use crate::goals;
use crate::nodes::{self, Ask, Asked, NotInvited};
use crate::permissions::{self, PairingId};
use crate::push;
use crate::store::AgentId;

const SERVICES: [&str; 2] = ["worker", "proxy"];
/// 32 letters and digits with none that reads as another, so a byte % 32 picks each with the same chance.
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LENGTH: usize = 10;
const CODE_LIFE: Duration = Duration::from_secs(600);
const NAME_LENGTH: usize = 64;
const CONNECTIONS_LIST: &str =
    "SELECT jsonb_build_object('name', title, 'vault', vault, 'ok', error IS NULL,
        'at', extract(epoch FROM read_at)::bigint, 'error', error)
    FROM permissions.connections WHERE vault = $1 ORDER BY title";
const MAX_AGENT_AVATAR_BYTES: u64 = 1_000_000;
const MAX_PERSON_AVATAR_BYTES: u64 = 1 << 20;
const MAX_STATUS_BYTES: u64 = 64 * 1024;
const AVATAR_CACHE: &str = "private, max-age=3600";

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/nodes", get(machines))
        .route(
            "/nodes/invites",
            post(node_invite).patch(|state, device, body| {
                node_update(state, device, Path("invites".to_owned()), body)
            }),
        )
        .route("/nodes/{name}", patch(node_update))
        .route("/nodes/{name}/remove", post(node_remove))
        .route("/nodes/{name}/probe", post(node_probe))
        .route("/nodes/{name}/restart", post(restart))
        .route("/nodes/{name}/sign-in", post(sign_in))
        .route("/nodes/{name}/codex-device-sign-in", post(start_device))
        .route(
            "/nodes/{name}/sign-in/{ask}/prompt",
            get(super::device_sign_in::read),
        )
        .route("/nodes/{name}/sign-in/{ask}/cancel", post(cancel_sign_in))
        .route("/pairings", get(pairings).post(pair_start))
        .route("/pairings/{id}/remove", post(pair_remove))
        .route("/connections", get(connections))
        .route("/status/checks", get(status_checks))
        .route("/agents/{agent}/avatar", get(agent_avatar))
        .route("/person/avatar", get(person_avatar))
}

async fn machines(State(app): AppState, headers: HeaderMap) -> Res {
    let contacts = app.reports.lock().await.timestamps();
    let machines = app
        .shared(async |tx| nodes::machines_with_contacts(tx, Some(&contacts)).await)
        .await?;
    Ok(tagged_stamped(
        &headers,
        json!({"nodes": machines, "silentAfter": app.silence().as_secs()}),
    ))
}

/// The button that joins a new node: opens the same single-use invite as `lina-core node invite`, kept by the
/// person's own agent. Asking again for a name that never joined replaces its unused code.
async fn node_invite(
    State(app): AppState,
    device: Device,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes {
    let invalid_name = || Refusal::bad_request("invalid_name", "name must be 1 to 64 characters");
    let fields: Map<String, Value> = json_body(body).unwrap_or_default();
    let name = fields
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(invalid_name)?;
    let roles: Option<Vec<nodes::roster::Role>> = fields
        .get("roles")
        .map(|roles| serde_json::from_value(roles.clone()))
        .transpose()
        .map_err(|error| Refusal::bad_request("invalid_roles", format!("roles: {error}")))?;
    let by = device.by();
    let code = nodes::invite_code();
    app.shared(async |tx| {
        let Some(keeper) = goals::cards::keeper(tx).await? else {
            return Ok(Err(Refusal::conflict(
                "no_keeper",
                "the person has no agent to keep a node",
            )));
        };
        let life = nodes::INVITE_LIFE;
        let invited =
            nodes::machine_invite_as(tx, name, &keeper, &code, life, roles.as_deref(), &by).await?;
        Ok(invited.map(drop).map_err(|refused| match refused {
            NotInvited::Name => invalid_name(),
            NotInvited::Joined => {
                Refusal::conflict("node_exists", "a node with this name has already joined")
            }
            NotInvited::Roles(faults) => {
                Refusal::unprocessable("invalid_roster", nodes::roster::faults_text(&faults))
            }
        }))
    })
    .await??;
    Ok(Json(json!(nodes::NodeInvite {
        name,
        code,
        expires_in: nodes::INVITE_LIFE.as_secs(),
    })))
}

async fn node_update(
    State(app): AppState,
    device: Device,
    Path(name): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes {
    use nodes::UpdateError;
    let invalid = || {
        Refusal::bad_request(
            "invalid_request",
            "send name or keeper as strings, os_only as a boolean, or a combination",
        )
    };
    let mut fields: Map<String, Value> = json_body(body).ok_or_else(invalid)?;
    let new_name = match fields.remove("name") {
        None => None,
        Some(Value::String(s)) => Some(s),
        Some(_) => return Err(invalid()),
    };
    let keeper = match fields.remove("keeper") {
        None => None,
        Some(Value::String(s)) => Some(AgentId::new(s)),
        Some(_) => return Err(invalid()),
    };
    let os_only = match fields.remove("os_only") {
        None => None,
        Some(Value::Bool(b)) => Some(b),
        Some(_) => return Err(invalid()),
    };
    if !fields.is_empty() {
        return Err(invalid());
    }
    let by = device.by();
    let updated = app
        .shared(async |tx| {
            let new_name = new_name.as_deref();
            nodes::machine_update(tx, &name, new_name, keeper.as_ref(), os_only, &by).await
        })
        .await?
        .map_err(|error| {
            let message = error.to_string();
            match error {
                UpdateError::Empty => invalid(),
                UpdateError::InvalidName => Refusal::bad_request("invalid_name", message),
                UpdateError::InvalidKeeper => Refusal::bad_request("invalid_keeper", message),
                UpdateError::NotFound => Refusal::not_found("node_not_found", message),
                UpdateError::NameExists => Refusal::conflict("node_exists", message),
            }
        })?;
    Ok(Json(json!(updated)))
}

async fn node_remove(
    State(app): AppState,
    device: Device,
    Path(name): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes {
    let invalid = || {
        Refusal::bad_request(
            "invalid_request",
            "send an object with an optional boolean renew field",
        )
    };
    let mut fields: Map<String, Value> = json_body(body).ok_or_else(invalid)?;
    let renew = match fields.remove("renew") {
        None => false,
        Some(Value::Bool(renew)) => renew,
        _ => return Err(invalid()),
    };
    if !fields.is_empty() {
        return Err(invalid());
    }
    let by = device.by();
    let mut reports = app.reports.lock().await;
    let (id, change) = app
        .shared(async |tx| nodes::remove_with_id(tx, &name, renew, &by).await)
        .await?
        .ok_or_else(|| Refusal::not_found("node_not_found", "no node has this name"))?;
    reports.forget(id);
    Ok(Json(json!(change)))
}

/// Waits one lease for the node's report: a polling node asks at least twice in that time.
async fn node_probe(State(app): AppState, _d: Device, Path(name): Path<String>) -> JsonRes {
    let outcome = nodes::probe(&app.services.store, &name, app.lease)
        .await
        .map_err(Refusal::store)?
        .map_err(|error| {
            let message = error.to_string();
            match error {
                nodes::ProbeError::NotFound => Refusal::not_found("node_not_found", message),
                nodes::ProbeError::NotJoined => Refusal::conflict("node_not_joined", message),
            }
        })?;
    Ok(Json(json!(outcome)))
}

async fn restart(
    State(app): AppState,
    _d: Device,
    Path(name): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Res {
    let service = json_field(body, "service")
        .filter(|s| SERVICES.contains(&s.as_str()))
        .ok_or_else(|| {
            Refusal::bad_request("invalid_service", "service must be worker or proxy")
        })?;
    ask(&app, &name, Ask::Restart { service: &service }).await
}

pub(super) async fn expire_sign_ins(app: Arc<App>) {
    let mut timer = tokio::time::interval(Duration::from_secs(5));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        app.prompts.expire();
        if app
            .shared(async |tx| nodes::expire_sign_ins(tx, None).await)
            .await
            .is_err()
        {
            eprintln!("lina-core: could not expire node sign-ins");
        }
    }
}

async fn cancel_sign_in(
    State(app): AppState,
    _d: Device,
    Path((name, ask)): Path<(String, Uuid)>,
) -> Res<StatusCode> {
    if app
        .shared(async |tx| nodes::cancel_sign_in(tx, &name, ask).await)
        .await?
    {
        app.prompts.remove(ask);
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Refusal::conflict(
            "stale_sign_in",
            "this sign-in is no longer pending",
        ))
    }
}

async fn start_device(State(app): AppState, device: Device, Path(name): Path<String>) -> Res {
    let id = Uuid::new_v4();
    let response = ask(&app, &name, Ask::CodexDevice(id)).await?;
    app.prompts.start(id, name, device.owner_identity());
    Ok(response)
}

async fn sign_in(
    State(app): AppState,
    _d: Device,
    Path(name): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Res {
    let fields: Map<String, Value> = json_body(body).unwrap_or_default();
    // The field was `runner` until this release; a client still sending it is told its new name.
    if fields.contains_key("runner") && !fields.contains_key("tool") {
        return Err(Refusal::bad_request(
            "renamed_field",
            "the field runner is now tool: send {\"tool\": the name of a tool}",
        ));
    }
    let tool = fields
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::bad_request("invalid_tool", "tool must be the name of a tool"))?;
    ask(&app, &name, Ask::SignIn { tool }).await
}

async fn ask(app: &App, name: &str, ask: Ask<'_>) -> Res {
    let asked = app
        .shared(async |tx| nodes::machine_ask(tx, name, ask).await)
        .await?;
    match asked {
        Asked::Started => {}
        // A restart asked again is idempotent; a second sign-in of one coding tool would race the first.
        Asked::Open if matches!(ask, Ask::Restart { .. }) => {}
        Asked::Open => {
            return Err(Refusal::conflict(
                "sign_in_running",
                "a sign-in of this tool on this machine is already running",
            ));
        }
        Asked::NoMachine => {
            return Err(Refusal::not_found(
                "unknown_device",
                "no work machine has this name",
            ));
        }
        Asked::RunActive => {
            return Err(Refusal::conflict(
                "run_active",
                "a run is active on this machine",
            ));
        }
        Asked::NoTool => {
            return Err(Refusal::bad_request(
                "unknown_tool",
                "the machine reports no tool of this name",
            ));
        }
    }
    let (status, action) = match ask {
        Ask::Restart { .. } => (StatusCode::OK, "restart"),
        Ask::SignIn { .. } => (StatusCode::ACCEPTED, "sign-in"),
        Ask::CodexDevice(id) => {
            return Ok((StatusCode::ACCEPTED, Json(json!({"ask":id}))).into_response());
        }
    };
    Ok((
        status,
        Json(json!({"ok": true, "device": name, "action": action, "state": "started"})),
    )
        .into_response())
}

fn bad_code() -> Refusal {
    Refusal::new(
        StatusCode::UNAUTHORIZED,
        "bad_code",
        "the pairing code is unknown, used or past its time",
    )
}

async fn pair_start(
    State(app): AppState,
    _d: Device,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes {
    let name = json_trimmed(body, "name")
        .filter(|s| s.chars().count() <= NAME_LENGTH)
        .ok_or_else(|| Refusal::bad_request("invalid_name", "name must be 1 to 64 characters"))?;
    let mut bytes = [0u8; CODE_LENGTH];
    getrandom::fill(&mut bytes).expect("the system random source");
    let code: String = bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(b % 32)]))
        .collect();
    let id = app
        .shared(async |tx| permissions::pairing_start(tx, &name, &code, CODE_LIFE).await)
        .await?;
    Ok(Json(
        json!({"ok": true, "id": id.0, "name": name, "code": code, "expires_in": CODE_LIFE.as_secs()}),
    ))
}

/// Trades a code for the device's token; lower-case and dashes are stripped so typed codes still pair.
pub(super) async fn pair(State(app): AppState, body: Result<Bytes, BytesRejection>) -> JsonRes {
    let code: String = json_field(body, "code")
        .ok_or_else(|| Refusal::bad_request("invalid_code", "the body is {\"code\": text}"))?
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if code.len() != CODE_LENGTH || !code.bytes().all(|b| ALPHABET.contains(&b)) {
        return Err(bad_code());
    }
    let token = mint();
    let (id, name) = app
        .shared(async |tx| permissions::pairing_redeem(tx, &code, &token).await)
        .await?
        .ok_or_else(bad_code)?;
    Ok(Json(json!({"token": token, "id": id.0, "name": name})))
}

async fn pairings(State(app): AppState, headers: HeaderMap) -> Res {
    let pairings: Vec<Value> = app
        .shared(async |tx| permissions::pairings(tx).await)
        .await?
        .into_iter()
        .map(|p| json!({"id": p.id.0, "name": p.name, "paired_at": p.paired_at}))
        .collect();
    Ok(tagged_stamped(&headers, json!({"pairings": pairings})))
}

/// Non-UUIDs name no row, removing nothing idempotently. Removal runs detached so a client that
/// disconnects mid-request cannot stop the revocation signal after the row commits.
async fn pair_remove(State(app): AppState, _d: Device, Path(id): Path<String>) -> JsonRes {
    let removed = match Uuid::parse_str(&id) {
        Ok(id) => remove_pairing(&app, PairingId(id)).await?,
        Err(_) => false,
    };
    Ok(Json(json!({"ok": true, "removed": removed})))
}

async fn remove_pairing(app: &Arc<App>, id: PairingId) -> Result<bool, Refusal> {
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let removed = app
            .services
            .store
            .shared_quiet(async |tx| {
                let removed = permissions::pairing_remove(tx, id).await?;
                push::push_remove_pairing(tx, id).await?;
                Ok(removed)
            })
            .await
            .map_err(Refusal::store)?;
        app.revoked.send_modify(|set| {
            set.insert(id);
        });
        app.tickets.revoke(id).await;
        app.previews.revoke(id);
        // Notify after revocation state updates so woken streams do not observe the removal event first.
        app.services.store.notify();
        Ok(removed)
    })
    .await
    .map_err(|error| {
        eprintln!("lina-core: pairing removal failed: {error}");
        Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "pairing_removal_failed",
            "pairing removal failed",
        )
    })?
}

/// Rows of the vault the core started with: ignores items from earlier starts with another vault.
async fn connections(State(app): AppState) -> JsonRes {
    let Some(vault) = app.services.secrets.as_deref() else {
        return Ok(Json(json!({"connections": []})));
    };
    let connections = app.shared_json(CONNECTIONS_LIST, &[&vault.name()]).await?;
    Ok(Json(json!({"connections": connections})))
}

async fn status_checks(State(app): AppState, headers: HeaderMap) -> axum::response::Response {
    let folder = app.services.home.join("status");
    let checks = tokio::task::spawn_blocking(move || read_status_checks(&folder, now()))
        .await
        .unwrap_or_default();
    tagged_stamped(
        &headers,
        json!({"core_version": crate::VERSION, "checks": checks, "engines": app.engine.engines.counts()}),
    )
}

#[derive(Serialize)]
struct StatusRow {
    name: String,
    ok: bool,
    line: String,
    at: f64,
    #[serde(rename = "staleAfter")]
    stale_after: Option<f64>,
    stale: bool,
    state: &'static str,
    file: String,
}

struct StatusCheck {
    name: String,
    ok: bool,
    line: String,
    at: f64,
    stale_after: f64,
}

fn read_status_checks(folder: &FsPath, now: f64) -> Vec<StatusRow> {
    let Ok(entries) = fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut files: Vec<_> = entries
        .flatten()
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(name, _)| name.ends_with(".json") && !name.starts_with('.'))
        .collect();
    files.sort();
    let mut rows: Vec<StatusRow> = files
        .iter()
        .map(|(name, path)| status_row(path, name, now))
        .collect();
    rows.sort_by(|a, b| b.at.total_cmp(&a.at));
    rows
}

fn status_row(path: &FsPath, file: &str, now: f64) -> StatusRow {
    let metadata = fs::metadata(path);
    // Non-regular entries (directories, FIFOs) are refused before opening so reading never blocks.
    let read = match &metadata {
        Ok(meta) if meta.is_file() => read_check(path),
        Ok(_) => Err("not a regular file".to_owned()),
        Err(_) => Err("unreadable".to_owned()),
    };
    match read {
        Ok(c) => {
            let stale = now - c.at > c.stale_after;
            let state = if stale {
                "stale"
            } else if c.ok {
                "ok"
            } else {
                "failing"
            };
            StatusRow {
                name: c.name,
                ok: c.ok,
                line: c.line,
                at: c.at,
                stale_after: Some(c.stale_after),
                stale,
                state,
                file: file.to_owned(),
            }
        }
        Err(reason) => {
            let at = metadata.and_then(|m| m.modified()).map_or(now, |t| {
                t.duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs_f64()
            });
            StatusRow {
                name: file.strip_suffix(".json").unwrap_or(file).to_owned(),
                ok: false,
                line: format!("{file}: {reason}"),
                at,
                stale_after: None,
                stale: false,
                state: "error",
                file: file.to_owned(),
            }
        }
    }
}

fn read_check(path: &FsPath) -> Result<StatusCheck, String> {
    let mut raw = Vec::new();
    File::open(path)
        .and_then(|f| f.take(MAX_STATUS_BYTES + 1).read_to_end(&mut raw))
        .map_err(|_| "unreadable")?;
    if raw.len() as u64 > MAX_STATUS_BYTES {
        return Err("too large".to_owned());
    }
    let text = str::from_utf8(&raw).map_err(|_| "not UTF-8")?;
    let Value::Object(data) = serde_json::from_str(text).map_err(|_| "not JSON")? else {
        return Err("not a JSON object".to_owned());
    };
    let field = |k| data.get(k).ok_or_else(|| format!("missing {k}"));
    let str_f = |k| match field(k)? {
        Value::String(s) => Ok(s.clone()),
        _ => Err(format!("{k} is not a string")),
    };
    let bool_f = |k| match field(k)? {
        Value::Bool(b) => Ok(*b),
        _ => Err(format!("{k} is not a boolean")),
    };
    // Finite check: `1e999` parses as JSON, yet is no time the app could show.
    let num_f = |k| match field(k)? {
        Value::Number(n) => n
            .as_f64()
            .filter(|s| s.is_finite())
            .ok_or_else(|| format!("{k} is not a finite number")),
        _ => Err(format!("{k} is not a number")),
    };
    let stale_after = num_f("stale_after")?;
    if stale_after < 0.0 {
        return Err("stale_after is negative".to_owned());
    }
    Ok(StatusCheck {
        name: str_f("name")?,
        ok: bool_f("ok")?,
        line: str_f("line")?,
        at: num_f("at")?,
        stale_after,
    })
}

async fn agent_avatar(State(app): AppState, Path(agent): Path<String>, headers: HeaderMap) -> Res {
    let missing = "no picture for this agent";
    let valid = !agent.is_empty()
        && agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid {
        return Err(Refusal::not_found("unknown_avatar", missing));
    }
    let agents = app.shared(async |tx| goals::agents(tx).await).await?;
    if agents.iter().all(|known| known.id != agent) {
        return Err(Refusal::not_found("unknown_avatar", missing));
    }
    let home = app.services.home.clone();
    let found = tokio::task::spawn_blocking(move || stored_avatar(&home, &agent)).await;
    serve_avatar(&headers, found.ok().flatten(), missing)
}

async fn person_avatar(State(app): AppState, headers: HeaderMap) -> Res {
    let home = app.services.home.clone();
    let found = tokio::task::spawn_blocking(move || stored_in(&home.join("person"))).await;
    serve_avatar(&headers, found.ok().flatten(), "no picture for the person")
}

pub(super) fn person_has_picture(home: &FsPath) -> bool {
    stored_in(&home.join("person")).is_some()
}

fn serve_avatar(
    headers: &HeaderMap,
    found: Option<(&'static str, Vec<u8>)>,
    missing: &'static str,
) -> Res {
    let (media, bytes) = found.ok_or_else(|| Refusal::not_found("unknown_avatar", missing))?;
    Ok(tagged_bytes(
        headers,
        etag_hash(bytes.as_slice()),
        media,
        bytes,
        Some(AVATAR_CACHE),
    ))
}

fn stored_avatar(home: &FsPath, agent: &str) -> Option<(&'static str, Vec<u8>)> {
    let home = home.canonicalize().ok()?;
    let profile = match agent {
        "default" => home,
        agent => home.join("agents").join(agent),
    };
    let assets = profile.join("assets");
    if assets.canonicalize().ok()? != assets {
        return None;
    }
    let file = avatar_file(&assets)?;
    if file.metadata().ok()?.len() > MAX_AGENT_AVATAR_BYTES {
        return avatar::fit(file);
    }
    read_avatar(file, MAX_AGENT_AVATAR_BYTES)
}

fn stored_in(folder: &FsPath) -> Option<(&'static str, Vec<u8>)> {
    read_avatar(avatar_file(folder)?, MAX_PERSON_AVATAR_BYTES)
}

fn avatar_file(folder: &FsPath) -> Option<File> {
    let folder = folder.canonicalize().ok()?;
    // is_file follows a link, so a FIFO or a directory is passed over and never opened.
    let file = ["avatar.png", "avatar.jpg"]
        .map(|name| folder.join(name))
        .into_iter()
        .find(|file| file.is_file())?
        .canonicalize()
        .ok()?;
    if !file.starts_with(&folder) {
        return None;
    }
    File::open(file).ok()
}

fn read_avatar(file: File, limit: u64) -> Option<(&'static str, Vec<u8>)> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > limit {
        return None;
    }
    let media = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else {
        return None;
    };
    Some((media, bytes))
}
