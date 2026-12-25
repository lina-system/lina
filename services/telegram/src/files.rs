use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs};

use futures_util::{StreamExt, stream};
use lina_core::large_files::{LARGEST, Threshold, transfer_address};
use reqwest::StatusCode;
use reqwest::header::CONTENT_LENGTH;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::client::{Client, refusal};
use crate::error::Error;

/// A big file has no fixed transfer time, so only a stall ends a download.
const STALL: Duration = Duration::from_secs(60);
/// Matches the one-hour expiry of the signed upload URL from the core.
const UPLOAD_LIFE: Duration = Duration::from_secs(60 * 60);
const SPOOL_CHUNK: usize = 64 * 1024;

pub(crate) struct Fetched {
    pub(crate) path: String,
    pub(crate) body: Body,
}

/// Decided from the bytes that arrive, never the size Telegram announced.
pub(crate) enum Body {
    Inline(Vec<u8>),
    Spooled(Spool),
}

impl Body {
    fn push(&mut self, chunk: &[u8], threshold: Threshold) -> Result<(), Error> {
        match self {
            Self::Inline(bytes) if (bytes.len() + chunk.len()) as u64 <= threshold.bytes() => {
                bytes.extend_from_slice(chunk);
            }
            Self::Inline(bytes) => {
                let mut spool = Spool::create().map_err(Error::Spool)?;
                spool.write(bytes)?;
                spool.write(chunk)?;
                *self = Self::Spooled(spool);
            }
            Self::Spooled(spool) => spool.write(chunk)?,
        }
        Ok(())
    }
}

pub(crate) struct Spool {
    path: PathBuf,
    file: File,
    hasher: Sha256,
    pub(crate) size: u64,
}

impl Spool {
    fn create() -> std::io::Result<Self> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = env::temp_dir().join(format!("lina-telegram-{}-{nanos}", std::process::id()));
        let mut open = fs::OpenOptions::new();
        // Another account on this machine must not read the owner's file, and `create_new` refuses a planted link.
        open.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let file = open.open(&path)?;
        Ok(Self {
            path,
            file,
            hasher: Sha256::new(),
            size: 0,
        })
    }

    // Each bot works one message at a time on a task of its own, so a blocking write to the local disk stalls no other.
    fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.size += chunk.len() as u64;
        if self.size > LARGEST {
            return Err(Error::TooBig);
        }
        self.file.write_all(chunk).map_err(Error::Spool)?;
        self.hasher.update(chunk);
        Ok(())
    }

    pub(crate) fn sha256(&self) -> String {
        base16ct::lower::encode_string(&self.hasher.clone().finalize())
    }
}

impl Drop for Spool {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The signed address is a credential, so nothing prints it.
#[derive(Deserialize)]
struct Upload {
    url: String,
    headers: BTreeMap<String, String>,
}

impl Client {
    /// Read for each file, since the core can come back with another setting while the bridge runs.
    async fn threshold(&self) -> Result<Threshold, Error> {
        let resp = self
            .core_get("large-files")
            .send()
            .await
            .map_err(Error::http)?;
        match resp.status() {
            StatusCode::NOT_FOUND => Ok(Threshold::DEFAULT),
            status if status.is_success() => resp.json().await.map_err(Error::http),
            _ => Err(refusal(resp).await),
        }
    }

    pub(crate) async fn fetch(&self, file_id: &str) -> Result<Fetched, Error> {
        let threshold = self.threshold().await?;
        let info = self
            .bot_api(
                "getFile",
                json!({"file_id": file_id}),
                Duration::from_secs(30),
            )
            .await?;
        let Some(path) = info["file_path"].as_str() else {
            return Err(Error::Refused {
                method: "getFile",
                description: "it gave no path for the file".to_owned(),
            });
        };
        let resp = within(
            STALL,
            "Telegram",
            self.http.get(format!("{}/{path}", self.files)).send(),
        )
        .await?
        .map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(Error::Download(resp.status()));
        }
        let (mut chunks, mut body) = (resp.bytes_stream(), Body::Inline(Vec::new()));
        while let Some(chunk) = within(STALL, "Telegram", chunks.next()).await? {
            body.push(&chunk.map_err(Error::http)?, threshold)?;
        }
        Ok(Fetched {
            path: path.to_owned(),
            body,
        })
    }

    async fn ask(&self, spool: &Spool) -> Result<Option<Upload>, Error> {
        let ask = json!({"sha256": spool.sha256(), "size": spool.size});
        let resp = self
            .core_post("talk/files")
            .json(&ask)
            .send()
            .await
            .map_err(Error::http)?;
        match resp.status() {
            StatusCode::NO_CONTENT => Ok(None),
            StatusCode::ACCEPTED => resp.json().await.map(Some).map_err(Error::http),
            _ => Err(refusal(resp).await),
        }
    }

    pub(crate) async fn store(&self, spool: &Spool) -> Result<(), Error> {
        let Some(upload) = self.ask(spool).await? else {
            return Ok(());
        };
        let reader = File::open(&spool.path).map_err(Error::Spool)?;
        let chunks = stream::unfold(reader, |mut reader| async move {
            let mut chunk = vec![0; SPOOL_CHUNK];
            match reader.read(&mut chunk) {
                Ok(0) => None,
                Ok(n) => {
                    chunk.truncate(n);
                    Some((Ok(chunk), reader))
                }
                Err(e) => Some((Err(e), reader)),
            }
        });
        let to = transfer_address(&self.core, &upload.url)
            .map_err(|_| Error::Store("gave an upload address that is not a URL".to_owned()))?;
        let mut put = self
            .http
            .put(to)
            .header(CONTENT_LENGTH, spool.size)
            .body(reqwest::Body::wrap_stream(chunks));
        for (name, value) in &upload.headers {
            put = put.header(name, value);
        }
        let resp = within(UPLOAD_LIFE, "the large-file store", put.send())
            .await?
            .map_err(|e| Error::Store(format!("did not take the upload ({})", e.without_url())))?;
        if !resp.status().is_success() {
            return Err(Error::Store(format!(
                "refused the file ({})",
                resp.status()
            )));
        }
        match self.ask(spool).await? {
            None => Ok(()),
            Some(_) => Err(Error::Store(
                "does not hold the file after it took the upload".to_owned(),
            )),
        }
    }
}

async fn within<T>(
    limit: Duration,
    who: &'static str,
    step: impl Future<Output = T>,
) -> Result<T, Error> {
    tokio::time::timeout(limit, step)
        .await
        .map_err(|_| Error::TimedOut(who))
}
