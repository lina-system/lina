//! A run's file over POINTER_LIMIT goes from this machine to the large-file store directly, never through the core
//! (docs/design/storage-by-address.md, "Direct transfer"). The core signs the address and records the file once the
//! store holds it.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use futures_util::stream;
use lina_core::large_files::{POINTER_LIMIT, Sha256};
use reqwest::header::CONTENT_LENGTH;
use reqwest::{Body, StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256 as Hasher};
use tokio::fs::File;
use tokio::io::AsyncReadExt as _;

use crate::protocol::{CallError, Core, Held};

/// The most of a file in memory at once, while it is hashed or sent.
const CHUNK: usize = 1024 * 1024;

/// Which way a file went.
pub enum Large {
    /// The store holds it and the core recorded it.
    Stored,
    /// It goes through the core, by the old path: it is at or under POINTER_LIMIT, or the core has no store.
    ByCore,
}

#[derive(Debug, thiserror::Error)]
pub enum LargeError {
    #[error(transparent)]
    Core(#[from] CallError),
    #[error("the file could not be read: {0}")]
    Read(#[from] io::Error),
    #[error("the large-file store could not be reached: {0}")]
    Unreachable(reqwest::Error),
    #[error("the large-file store answered {0}")]
    Status(StatusCode),
}

#[derive(Serialize)]
struct Ask {
    sha256: String,
    size: u64,
}

/// A signed upload: the store takes the bytes at `url` only with exactly these headers.
#[derive(Deserialize)]
struct Upload {
    url: String,
    headers: BTreeMap<String, String>,
}

/// The file's sha256 and size, read a chunk at a time, so a file of gigabytes never sits in memory whole.
async fn hash(path: &Path) -> io::Result<(Sha256, u64)> {
    let mut file = File::open(path).await?;
    let mut hasher = Hasher::new();
    let mut chunk = vec![0; CHUNK];
    let mut size = 0;
    loop {
        let read = file.read(&mut chunk).await?;
        if read == 0 {
            return Ok((Sha256(hasher.finalize().into()), size));
        }
        hasher.update(&chunk[..read]);
        size += read as u64;
    }
}

/// Sends the file to the store when it is over POINTER_LIMIT and the core has a store. No try is repeated here: the
/// caller starts the file again while the core is away, and logs any other failure.
pub async fn upload(core: &Core, held: Held, name: &str, path: &Path) -> Result<Large, LargeError> {
    if tokio::fs::metadata(path).await?.len() <= POINTER_LIMIT {
        return Ok(Large::ByCore);
    }
    let (sha256, size) = hash(path).await?;
    let ask = Ask {
        sha256: sha256.to_string(),
        size,
    };
    let upload = match ask_core(core, held, name, &ask).await? {
        Asked::Off => return Ok(Large::ByCore),
        Asked::Recorded => return Ok(Large::Stored),
        Asked::Upload(upload) => upload,
    };
    put(&upload, path, size).await?;
    match ask_core(core, held, name, &ask).await? {
        Asked::Recorded => Ok(Large::Stored),
        Asked::Off => Err(CallError::Status(StatusCode::SERVICE_UNAVAILABLE).into()),
        Asked::Upload(_) => Err(CallError::Status(StatusCode::ACCEPTED).into()),
    }
}

/// What the core said to the ask.
enum Asked {
    /// 503: the core has no large-file store.
    Off,
    /// 204: the store holds the bytes and the row is written.
    Recorded,
    /// 202: the store does not hold them yet.
    Upload(Upload),
}

async fn ask_core(core: &Core, held: Held, name: &str, ask: &Ask) -> Result<Asked, CallError> {
    let mut url = Url::parse(&core.base)?;
    // As for the PUT of a run's file: each part of the name is escaped on its own.
    if let Ok(mut segments) = url.path_segments_mut() {
        segments
            .extend(["runs", &held.run.to_string(), "large-artifacts"])
            .extend(name.split('/'));
    }
    let response = core
        .client
        .post(url)
        .bearer_auth(&core.token)
        .header("x-lina-claim", held.claim.to_string())
        .json(ask)
        .send()
        .await?;
    match response.status() {
        StatusCode::SERVICE_UNAVAILABLE => Ok(Asked::Off),
        StatusCode::NO_CONTENT => Ok(Asked::Recorded),
        StatusCode::ACCEPTED => Ok(Asked::Upload(response.json().await?)),
        status => Err(CallError::Status(status)),
    }
}

/// PUTs the file to the signed address as a stream with its length named: a store refuses a chunked body. The client
/// has no whole-request time limit, since a large file may take long to send; the core's calls keep theirs.
async fn put(upload: &Upload, path: &Path, size: u64) -> Result<(), LargeError> {
    let file = File::open(path).await?;
    let chunks = stream::try_unfold(file, |mut file| async move {
        let mut chunk = vec![0; CHUNK];
        let read = file.read(&mut chunk).await?;
        chunk.truncate(read);
        Ok::<_, io::Error>((read > 0).then_some((chunk, file)))
    });
    let mut request = reqwest::Client::new()
        .put(upload.url.as_str())
        .header(CONTENT_LENGTH, size)
        .body(Body::wrap_stream(chunks));
    for (name, value) in &upload.headers {
        request = request.header(name, value);
    }
    // The cause without the address, which carries a signature and would go into the task's log.
    let response = request
        .send()
        .await
        .map_err(|error| LargeError::Unreachable(error.without_url()))?;
    match response.status() {
        status if status.is_success() => Ok(()),
        status => Err(LargeError::Status(status)),
    }
}
