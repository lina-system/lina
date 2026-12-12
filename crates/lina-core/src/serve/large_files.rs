//! Large-file routes and helpers shared by Desk and node artifact paths (docs/core/storage.md).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{FromRequest, Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::desk::media_type;
use super::node::{Machine, invalid_name, stale_claim};
use super::{App, AppState, JsonRes, Refusal, Res};
use crate::artifacts;
use crate::goals::{self, Claim, RunId};
use crate::large_files::{
    Bucket, For, LARGEST, LargeFiles, LargeFilesError, POINTER_LIMIT, Sha256,
};

const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
const LARGE_FILE: &str = "application/vnd.lina.large-file+json";
/// How much of an oversized body is drained before responding so the sender sees the refusal, not a reset.
const DRAINED: usize = 64 * 1024 * 1024;

#[derive(Deserialize)]
pub(super) struct Ask {
    pub(super) sha256: Sha256,
    pub(super) size: u64,
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/runs/{run}/large-artifacts/{*name}", post(ask))
        .route("/large-files/{sha256}", get(download))
}

/// Pointer limit when a large-file store is configured, else 64 MiB.
pub(super) fn file_limit(app: &App) -> usize {
    if app.large_files.is_some() {
        POINTER_LIMIT as usize
    } else {
        MAX_FILE_BYTES
    }
}

pub(super) fn pointer_as_file() -> Refusal {
    Refusal::unprocessable(
        "pointer_as_file",
        "the body is a large-file pointer, which only the core writes",
    )
}

pub(super) fn header_claim(headers: &HeaderMap) -> Result<Claim, Refusal> {
    headers
        .get("x-lina-claim")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .map(Claim)
        .ok_or_else(stale_claim)
}

/// PUT file body; with a large-file store, drains up to [`DRAINED`] bytes and returns the contract's `Error` shape.
pub(super) struct FileBody(pub(super) Bytes);

impl FromRequest<Arc<App>> for FileBody {
    type Rejection = Response;

    async fn from_request(request: Request, app: &Arc<App>) -> Result<Self, Response> {
        if app.large_files.is_none() {
            return Bytes::from_request(request, app)
                .await
                .map(Self)
                .map_err(IntoResponse::into_response);
        }
        let mut body = request.into_body().into_data_stream();
        let (mut bytes, mut read) = (Vec::new(), 0);
        while let Some(chunk) = body.next().await {
            let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST.into_response())?;
            read += chunk.len();
            if read > DRAINED {
                break;
            }
            if read <= POINTER_LIMIT as usize {
                bytes.extend_from_slice(&chunk);
            }
        }
        if read > POINTER_LIMIT as usize {
            return Err(Refusal::too_large(
                "large_file",
                "a file over 8 MiB goes to the large-file store",
            )
            .into_response());
        }
        Ok(Self(bytes.into()))
    }
}

pub(super) fn off() -> Refusal {
    Refusal::unavailable("large_files_off", "the core runs with no --large-files")
}

pub(super) fn size_mismatch() -> Refusal {
    Refusal::unprocessable(
        "size_mismatch",
        "an object already exists at that sha256 with a different size",
    )
}

pub(super) fn unreachable() -> Refusal {
    Refusal::new(
        StatusCode::BAD_GATEWAY,
        "large_files_error",
        "the large-file store cannot be reached",
    )
}

pub(super) fn store(app: &App) -> Result<&LargeFiles, Refusal> {
    app.large_files.as_ref().ok_or_else(off)
}

pub(super) fn store_for(app: &App, size: u64) -> Result<&LargeFiles, Refusal> {
    let large_files = store(app)?;
    if size <= POINTER_LIMIT {
        return Err(Refusal::unprocessable(
            "small_file",
            "a file of 8 MiB or less is sent to the core",
        ));
    }
    if size > LARGEST {
        return Err(Refusal::too_large(
            "too_large",
            "a large file is at most 5 GiB",
        ));
    }
    Ok(large_files)
}

/// Checks whether the store already holds `ask`, or answers `202` with a signed upload.
pub(super) async fn check_or_upload(
    large_files: &LargeFiles,
    bucket: Bucket,
    ask: &Ask,
    for_who: For,
    path: &str,
) -> Result<Option<Response>, Refusal> {
    let held = large_files
        .holds(bucket, &ask.sha256, ask.size)
        .await
        .map_err(|error| match error {
            LargeFilesError::SizeMismatch => size_mismatch(),
            _ => {
                eprintln!("lina-core: the large-file store: {error}");
                unreachable()
            }
        })?;
    if held {
        return Ok(None);
    }
    let upload = large_files.upload(for_who, bucket, &ask.sha256, media_type(path));
    let headers: Map<String, Value> = upload
        .headers
        .into_iter()
        .map(|(k, v)| (k.to_owned(), Value::String(v)))
        .collect();
    let body =
        json!({"url": upload.url.as_str(), "headers": headers, "expires_at": upload.expires_at});
    Ok(Some((StatusCode::ACCEPTED, Json(body)).into_response()))
}

pub(super) fn stored(sha256: &[u8]) -> Sha256 {
    Sha256(sha256.try_into().expect("a stored sha256 is 32 bytes"))
}

async fn ask(
    State(app): AppState,
    Machine(_machine): Machine,
    Path((run, name)): Path<(Uuid, String)>,
    headers: HeaderMap,
    Json(ask): Json<Ask>,
) -> Res {
    store(&app)?;
    if !artifacts::valid(&name) {
        return Err(invalid_name());
    }
    let large_files = store_for(&app, ask.size)?;
    let (run, claim) = (RunId(run), header_claim(&headers)?);
    if !app
        .shared(async |tx| goals::artifact_claim_holds(tx, run, claim).await)
        .await?
    {
        return Err(stale_claim());
    }
    let _pin = large_files.using(ask.sha256).await;
    if let Some(answer) =
        check_or_upload(large_files, Bucket::Files, &ask, For::Machine, &name).await?
    {
        return Ok(answer);
    }
    let size = ask.size.cast_signed();
    if !app
        .shared(async |tx| {
            goals::artifact_add(tx, run, Some(claim), &name, &ask.sha256.0, size, true).await
        })
        .await?
    {
        return Err(stale_claim());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Signed GET for a node reading a pointer; restricted to `Bucket::Files` so brain objects stay unreachable.
async fn download(
    State(app): AppState,
    Machine(_machine): Machine,
    Path(sha256): Path<Sha256>,
) -> JsonRes {
    let download = store(&app)?.download(For::Machine, Bucket::Files, &sha256);
    Ok(Json(
        json!({"url": download.url.as_str(), "expires_at": download.expires_at}),
    ))
}

pub(super) fn large_artifact(app: &App, sha256: &[u8], size: i64) -> Res {
    large_answer(app, Bucket::Files, &stored(sha256), size.cast_unsigned())
}

pub(super) fn large_answer(app: &App, bucket: Bucket, sha256: &Sha256, size: u64) -> Res {
    let download = store(app)?.download(For::App, bucket, sha256);
    let body = json!({
        "sha256": sha256.to_string(), "size": size,
        "url": download.url.as_str(), "expires_at": download.expires_at,
    });
    Ok(([(header::CONTENT_TYPE, LARGE_FILE)], body.to_string()).into_response())
}
