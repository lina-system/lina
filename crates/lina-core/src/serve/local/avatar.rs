//! An agent's picture, where the Python tree keeps it: `<home>/profiles/<agent>/assets/avatar.png` or `.jpg`. It is
//! served as stored, so a file that is not a PNG or a JPEG, is empty or is over 1 MB is no picture.

use std::fs::File;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::Read as _;
use std::path::Path;

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::serve::view::holds;
use crate::serve::{App, Refusal};
use crate::work;

const MAX_BYTES: u64 = 1 << 20;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG: &[u8] = b"\xff\xd8\xff";
const CACHE: &str = "private, max-age=3600";

fn unknown_avatar(message: &'static str) -> Refusal {
    Refusal::new(StatusCode::NOT_FOUND, "unknown_avatar", message)
}

pub(super) async fn read(
    app: &App,
    agent: String,
    headers: &HeaderMap,
) -> Result<Response, Refusal> {
    if !is_name(&agent) {
        return Err(unknown_avatar("no picture for this agent"));
    }
    let agents = app
        .services
        .store
        .shared(async |transaction| work::agents(transaction).await)
        .await
        .map_err(Refusal::store)?;
    if agents.iter().all(|known| known.id != agent) {
        return Err(unknown_avatar("no picture for this agent"));
    }
    let home = app.services.home.clone();
    let found = tokio::task::spawn_blocking(move || stored(&home, &agent)).await;
    serve(headers, found.ok().flatten(), "no picture for this agent")
}

pub(super) async fn person(app: &App, headers: &HeaderMap) -> Result<Response, Refusal> {
    let home = app.services.home.clone();
    let found = tokio::task::spawn_blocking(move || stored_in(&home.join("person"))).await;
    serve(headers, found.ok().flatten(), "no picture for the person")
}

pub(super) fn has_picture(home: &Path) -> bool {
    stored_in(&home.join("person")).is_some()
}

fn serve(
    headers: &HeaderMap,
    found: Option<(&'static str, Vec<u8>)>,
    missing: &'static str,
) -> Result<Response, Refusal> {
    let (media, bytes) = found.ok_or_else(|| unknown_avatar(missing))?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let etag = format!("\"{:016x}\"", hasher.finish());
    if holds(headers, &etag) {
        return Ok((
            StatusCode::NOT_MODIFIED,
            [
                (header::ETAG, etag),
                (header::CACHE_CONTROL, CACHE.to_owned()),
            ],
        )
            .into_response());
    }
    Ok((
        [
            (header::CONTENT_TYPE, media.to_owned()),
            (header::ETAG, etag),
            (header::CACHE_CONTROL, CACHE.to_owned()),
        ],
        bytes,
    )
        .into_response())
}

/// A plain name, so the id never reaches a path as `..` or with a separator.
fn is_name(agent: &str) -> bool {
    !agent.is_empty()
        && agent
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The media type and bytes of the agent's picture, the first of `avatar.png` and `avatar.jpg` that is a regular file.
fn stored(home: &Path, agent: &str) -> Option<(&'static str, Vec<u8>)> {
    // The default profile's folder is the home itself, as in the Python tree, so its picture stays where it is.
    let profile = match agent {
        "default" => home.to_path_buf(),
        agent => home.join("profiles").join(agent),
    }
    .canonicalize()
    .ok()?;
    let assets = profile.join("assets").canonicalize().ok()?;
    if !assets.starts_with(&profile) {
        return None;
    }
    stored_in(&assets)
}

fn stored_in(folder: &Path) -> Option<(&'static str, Vec<u8>)> {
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
    let mut bytes = Vec::new();
    File::open(file)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let media = if bytes.starts_with(PNG) {
        "image/png"
    } else if bytes.starts_with(JPEG) {
        "image/jpeg"
    } else {
        return None;
    };
    Some((media, bytes))
}
