//! The runner's paths of the large-file store (docs/design/storage-by-address.md): a run's file over
//! [`POINTER_LIMIT`] moves between the work machine and the store by an address the core signs, so its bytes never pass
//! through the core. The core asks the store whether it holds the bytes before it writes the row, and keeps nothing
//! between the two asks of one upload. Also what the Desk's and the run's file paths share for a large file: the
//! refusals, the limit of a file sent through the core, the signed upload and the large answer of a read.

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
use super::runner::{bearer, invalid_name, stale_claim, unauthorized};
use super::{App, Refusal};
use crate::artifacts;
use crate::large_files::{
    Bucket, For, LARGEST, LargeFiles, LargeFilesError, POINTER_LIMIT, Sha256, Upload,
};
use crate::work::{self, Claim, RunId};

/// With no store, how big a file sent through the core may be.
const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;

/// The content type of a large file's answer, which carries an address in place of the bytes.
const LARGE_FILE: &str = "application/vnd.lina.large-file+json";

/// The sender names the large file it sends or has sent.
#[derive(Deserialize)]
pub(super) struct Ask {
    pub(super) sha256: Sha256,
    pub(super) size: u64,
}

/// Under `/api/lina/runner`, beside the runner's other paths.
pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/runs/{run}/large-artifacts/{*name}", post(ask))
        .route("/large-files/{sha256}", get(download))
}

/// How big a run's file or a Desk save sent through the core may be: the pointer limit on a core with a store, so that
/// one number says which way a file goes, and 64 MiB, as before, on one without.
pub(super) fn file_limit(app: &App) -> usize {
    if app.large_files.is_some() {
        POINTER_LIMIT as usize
    } else {
        MAX_FILE_BYTES
    }
}

pub(super) fn large_files_off() -> Refusal {
    Refusal::new(
        StatusCode::SERVICE_UNAVAILABLE,
        "large_files_off",
        "the core runs with no --large-files",
    )
}

/// The detail goes to stderr, never into the answer.
pub(super) fn large_files_error(error: &LargeFilesError) -> Refusal {
    match error {
        LargeFilesError::SizeMismatch => Refusal::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "size_mismatch",
            "an object already exists at that sha256 with a different size",
        ),
        _ => {
            eprintln!("lina-core: the large-file store: {error}");
            Refusal::new(
                StatusCode::BAD_GATEWAY,
                "large_files_error",
                "the large-file store cannot be reached",
            )
        }
    }
}

fn small_file() -> Refusal {
    Refusal::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "small_file",
        "a file of 8 MiB or less is sent to the core",
    )
}

fn too_large() -> Refusal {
    Refusal::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "too_large",
        "a large file is at most 5 GiB",
    )
}

fn large_file() -> Refusal {
    Refusal::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "large_file",
        "a file over 8 MiB goes to the large-file store",
    )
}

/// Only the core writes a pointer, for an object it checked the store holds.
pub(super) fn pointer_as_file() -> Refusal {
    Refusal::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        "pointer_as_file",
        "the body is a large-file pointer, which only the core writes",
    )
}

/// A file as a PUT carries it, a run's or a Desk save. On a core with a store, a body over the limit is refused in the
/// `Error` shape, after the core reads and drops the rest of it up to [`DRAINED`], so the sender reads the refusal and
/// not a reset connection; on one without, the refusal stays axum's own.
pub(super) struct FileBody(pub(super) Bytes);

/// How much of a body over the limit the core reads before it answers; past it, it answers and closes.
const DRAINED: usize = 64 * 1024 * 1024;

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
        let mut bytes = Vec::new();
        let mut read = 0;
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
            return Err(large_file().into_response());
        }
        Ok(Self(bytes.into()))
    }
}

/// The machine token names a machine.
async fn machine(app: &App, headers: &HeaderMap) -> Result<(), Refusal> {
    let token = bearer(headers)?;
    let known = app
        .services
        .store
        .shared(async |transaction| Ok(work::machine_by_token(transaction, token).await?.is_some()))
        .await
        .map_err(Refusal::store)?;
    if known { Ok(()) } else { Err(unauthorized()) }
}

pub(super) fn store(app: &App) -> Result<&LargeFiles, Refusal> {
    app.large_files.as_ref().ok_or_else(large_files_off)
}

/// The store, for a size that is a large file's.
pub(super) fn store_for(app: &App, size: u64) -> Result<&LargeFiles, Refusal> {
    let large_files = store(app)?;
    if size <= POINTER_LIMIT {
        return Err(small_file());
    }
    if size > LARGEST {
        return Err(too_large());
    }
    Ok(large_files)
}

/// `202` with the signed upload; the sender PUTs the bytes, then asks again.
pub(super) fn upload_answer(upload: Upload) -> Response {
    let headers: Map<String, Value> = upload
        .headers
        .into_iter()
        .map(|(name, value)| (name.to_owned(), Value::String(value)))
        .collect();
    let body = json!({
        "url": upload.url.as_str(),
        "headers": headers,
        "expires_at": upload.expires_at,
    });
    (StatusCode::ACCEPTED, Json(body)).into_response()
}

/// A sha256 the core wrote itself, always 32 bytes.
pub(super) fn stored(sha256: &[u8]) -> Sha256 {
    Sha256(sha256.try_into().expect("a stored sha256 is 32 bytes"))
}

/// A run's large file under its claim. The row is written only when the store holds the named bytes; until then the
/// answer is a signed upload, and the sender asks again after it. A claim that is missing or malformed holds nothing.
async fn ask(
    State(app): State<Arc<App>>,
    Path((run, name)): Path<(Uuid, String)>,
    headers: HeaderMap,
    Json(ask): Json<Ask>,
) -> Result<Response, Refusal> {
    machine(&app, &headers).await?;
    store(&app)?;
    if !artifacts::valid(&name) {
        return Err(invalid_name());
    }
    let large_files = store_for(&app, ask.size)?;
    let run = RunId(run);
    let claim = headers
        .get("x-lina-claim")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .map(Claim)
        .ok_or_else(stale_claim)?;
    let held = app
        .services
        .store
        .shared(async |transaction| work::artifact_claim_holds(transaction, run, claim).await)
        .await
        .map_err(Refusal::store)?;
    if !held {
        return Err(stale_claim());
    }
    let _pin = large_files.using(ask.sha256).await;
    let holds = large_files
        .holds(Bucket::Files, &ask.sha256, ask.size)
        .await
        .map_err(|error| large_files_error(&error))?;
    if !holds {
        let upload =
            large_files.upload(For::Machine, Bucket::Files, &ask.sha256, media_type(&name));
        return Ok(upload_answer(upload));
    }
    let size = ask.size.cast_signed();
    let added = app
        .services
        .store
        .shared(async |transaction| {
            work::artifact_add(
                transaction,
                run,
                Some(claim),
                &name,
                &ask.sha256.0,
                size,
                true,
            )
            .await
        })
        .await
        .map_err(Refusal::store)?;
    if !added {
        return Err(stale_claim());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// A signed GET of a large file, for a work machine that read its pointer. Only of the first bucket, whatever the hash:
/// nothing of the brain's bucket is handed to a work machine.
async fn download(
    State(app): State<Arc<App>>,
    Path(sha256): Path<Sha256>,
    headers: HeaderMap,
) -> Result<Json<Value>, Refusal> {
    machine(&app, &headers).await?;
    let download = store(&app)?.download(For::Machine, Bucket::Files, &sha256);
    Ok(Json(json!({
        "url": download.url.as_str(),
        "expires_at": download.expires_at,
    })))
}

/// A run's large file on its read path: an address of the store signed from the row's hash, so the read needs neither
/// the staging folder nor the forge.
pub(super) fn large_artifact(app: &App, sha256: &[u8], size: i64) -> Result<Response, Refusal> {
    large_answer(app, Bucket::Files, &stored(sha256), size.cast_unsigned())
}

/// The read of a large file, by the app: an address of the store in place of the bytes.
pub(super) fn large_answer(
    app: &App,
    bucket: Bucket,
    sha256: &Sha256,
    size: u64,
) -> Result<Response, Refusal> {
    let download = store(app)?.download(For::App, bucket, sha256);
    let body = json!({
        "sha256": sha256.to_string(),
        "size": size,
        "url": download.url.as_str(),
        "expires_at": download.expires_at,
    });
    Ok(([(header::CONTENT_TYPE, LARGE_FILE)], body.to_string()).into_response())
}
