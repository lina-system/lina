//! The large-file store (docs/design/storage-by-address.md): an S3 endpoint that holds a run's file over
//! [`POINTER_LIMIT`] under its sha256, while the forge holds a [`Pointer`] in its place. The core holds the only key and
//! hands out signed addresses, so the bytes move between a work machine and the store and never through the core. Its
//! own HEAD, list and delete are signed the same way, so one signer serves every call.

use std::collections::HashSet;
use std::fmt;
use std::str::{self, FromStr};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use regex::Regex;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Deserializer};
use sha2_0_11::Digest as _;
use tokio::sync::{OwnedRwLockReadGuard, RwLock};
use url::Url;

/// Over this a file is a pointer, on a core with a large-file store.
pub const POINTER_LIMIT: u64 = 8 * 1024 * 1024;
/// The most one PUT carries.
pub const LARGEST: u64 = 5 * 1024 * 1024 * 1024;
/// The life of a signed address.
pub const ADDRESS_LIFE: Duration = Duration::from_secs(3600);

/// The core's own calls to the store, as its other outbound calls are limited.
const CALL_LIMIT: Duration = Duration::from_secs(30);

const POINTER_HEAD: &[u8] = b"lina-large-file 1\nsha256 ";

static CONTENTS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<Contents>(.*?)</Contents>").unwrap());
static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<Key>(.*?)</Key>").unwrap());
static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<Size>(\d+)</Size>").unwrap());
static MODIFIED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"<LastModified>(.*?)</LastModified>").unwrap());
static NEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<NextContinuationToken>(.*?)</NextContinuationToken>").unwrap()
});

/// A sha256, read from 64 hex digits and shown as lowercase hex.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Sha256(pub [u8; 32]);

#[derive(Debug, thiserror::Error)]
#[error("a sha256 is 64 hex digits")]
pub struct NotSha256;

impl FromStr for Sha256 {
    type Err = NotSha256;

    fn from_str(text: &str) -> Result<Self, NotSha256> {
        // Every byte is checked, since `u8::from_str_radix` would take a sign such as "+f".
        if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(NotSha256);
        }
        let mut digest = [0; 32];
        for (byte, pair) in digest.iter_mut().zip(text.as_bytes().chunks(2)) {
            let pair = str::from_utf8(pair).map_err(|_| NotSha256)?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| NotSha256)?;
        }
        Ok(Self(digest))
    }
}

impl fmt::Display for Sha256 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0
            .iter()
            .try_for_each(|byte| write!(formatter, "{byte:02x}"))
    }
}

impl<'de> Deserialize<'de> for Sha256 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Owned, since a path segment that was percent-decoded and a JSON string with an escape are not borrowed.
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// The file the forge holds in place of a large file's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    pub sha256: Sha256,
    pub size: u64,
}

impl Pointer {
    /// The pointer these bytes are, only when they are exactly its shape; any other file is itself.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let rest = str::from_utf8(bytes.strip_prefix(POINTER_HEAD)?).ok()?;
        let (sha256, size) = rest.strip_suffix('\n')?.split_once("\nsize ")?;
        let pointer = Self {
            sha256: sha256.parse().ok()?,
            size: size.parse().ok()?,
        };
        // Upper-case hex, a sign or a leading zero parse too, and are not the shape.
        (pointer.bytes() == bytes).then_some(pointer)
    }

    pub fn bytes(&self) -> Vec<u8> {
        format!(
            "lina-large-file 1\nsha256 {}\nsize {}\n",
            self.sha256, self.size
        )
        .into_bytes()
    }
}

/// Which of the two buckets. The address names the first; the second is that name with `-brain` added.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bucket {
    Files,
    Brain,
}

/// Who is handed an address: a work machine is signed for `--large-files`, the app for `--large-files-app`, which names
/// the same bucket as the app reaches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum For {
    Machine,
    App,
}

/// `<S3 endpoint url>/<bucket>` of `--large-files` or `--large-files-app`.
#[derive(Clone, Debug)]
pub struct Address {
    endpoint: Url,
    bucket: String,
}

impl Address {
    /// None when the url names no bucket: it has no last path segment.
    pub fn parse(text: &str) -> Option<Self> {
        let mut endpoint = Url::parse(text).ok()?;
        let bucket = endpoint
            .path_segments()?
            .next_back()
            .filter(|bucket| !bucket.is_empty())?
            .to_owned();
        endpoint.path_segments_mut().ok()?.pop();
        Some(Self { endpoint, bucket })
    }

    /// The bucket's address, with no trailing slash.
    fn bucket(&self, bucket: Bucket) -> String {
        let endpoint = self.endpoint.as_str().trim_end_matches('/');
        let name = &self.bucket;
        match bucket {
            Bucket::Files => format!("{endpoint}/{name}"),
            Bucket::Brain => format!("{endpoint}/{name}-brain"),
        }
    }

    fn object(&self, bucket: Bucket, key: &str) -> Url {
        Url::parse(&format!("{}/{}", self.bucket(bucket), encode(key)))
            .expect("an encoded key keeps the endpoint an address")
    }
}

/// What signing needs besides the request.
struct Key {
    id: String,
    secret: String,
    region: String,
}

/// Holds the `gc_gate` read lock while an endpoint checks [`LargeFiles::holds`] and records the object, so daily GC
/// cannot delete an object that is being reused or concurrently committed.
#[derive(Debug)]
pub struct UsingGuard {
    _guard: OwnedRwLockReadGuard<()>,
}

/// The core's client of the store.
pub struct LargeFiles {
    address: Address,
    app: Address,
    key: Key,
    client: Client,
    gc_gate: Arc<RwLock<()>>,
    pinned: Arc<Mutex<HashSet<Sha256>>>,
}

/// A signed GET of an object.
#[derive(Debug)]
pub struct Download {
    pub url: Url,
    /// Unix epoch seconds.
    pub expires_at: i64,
}

/// A signed PUT of an object, valid only with exactly these headers.
#[derive(Debug)]
pub struct Upload {
    pub url: Url,
    pub headers: Vec<(&'static str, String)>,
    /// Unix epoch seconds.
    pub expires_at: i64,
}

/// One object of a bucket, as the store lists it.
#[derive(Debug, PartialEq, Eq)]
pub struct Object {
    pub key: String,
    pub size: u64,
    /// Unix epoch seconds.
    pub modified: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum LargeFilesError {
    /// The cause without the address, which carries a signature.
    #[error("the large-file store could not be reached: {0}")]
    Unreachable(reqwest::Error),
    #[error("the large-file store answered {0}")]
    Status(StatusCode),
    #[error("the large-file store's answer does not parse: {0}")]
    Parse(&'static str),
    #[error("an object already exists at that sha256 with a different size")]
    SizeMismatch,
}

impl From<reqwest::Error> for LargeFilesError {
    fn from(error: reqwest::Error) -> Self {
        Self::Unreachable(error.without_url())
    }
}

impl LargeFiles {
    /// Without an app's address the app is given the first.
    pub fn new(
        address: Address,
        app: Option<Address>,
        region: &str,
        key_id: String,
        secret: String,
    ) -> Self {
        let client = Client::builder()
            .timeout(CALL_LIMIT)
            .build()
            .expect("a client with a time limit builds");
        Self {
            app: app.unwrap_or_else(|| address.clone()),
            address,
            key: Key {
                id: key_id,
                secret,
                region: region.to_owned(),
            },
            client,
            gc_gate: Arc::new(RwLock::new(())),
            pinned: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Pins `sha256` while an endpoint runs [`Self::holds`] through recording its reference, and for the remainder of
    /// any active GC pass. Acquires `gc_gate` first so an in-progress [`Self::begin_gc`] clears `pinned` before this
    /// hash is recorded.
    pub async fn using(&self, sha256: Sha256) -> UsingGuard {
        let guard = Arc::clone(&self.gc_gate).read_owned().await;
        self.pinned
            .lock()
            .expect("pinned hashes lock poisoned")
            .insert(sha256);
        UsingGuard { _guard: guard }
    }

    /// Starts a GC pass: waits for active [`Self::using`] guards to finish recording, then resets the pinned set.
    pub(crate) async fn begin_gc(&self) {
        let _gate = self.gc_gate.write().await;
        self.pinned
            .lock()
            .expect("pinned hashes lock poisoned")
            .clear();
    }

    /// Deletes `key` only when it is not pinned by an active or post-`begin_gc` [`Self::using`] call.
    pub(crate) async fn delete_if_unpinned(
        &self,
        bucket: Bucket,
        key: &str,
    ) -> Result<bool, LargeFilesError> {
        let _gate = self.gc_gate.write().await;
        if let Ok(sha256) = key.parse::<Sha256>()
            && self
                .pinned
                .lock()
                .expect("pinned hashes lock poisoned")
                .contains(&sha256)
        {
            return Ok(false);
        }
        self.delete(bucket, key).await?;
        Ok(true)
    }

    /// The bucket's name, as the operator made it.
    pub fn name(&self, bucket: Bucket) -> String {
        match bucket {
            Bucket::Files => self.address.bucket.clone(),
            Bucket::Brain => format!("{}-brain", self.address.bucket),
        }
    }

    /// The address signed for whoever is handed it; the core's own calls go to the first.
    fn reached(&self, to: For) -> &Address {
        match to {
            For::Machine => &self.address,
            For::App => &self.app,
        }
    }

    /// A signed GET of the object. Signs without asking the store.
    pub fn download(&self, to: For, bucket: Bucket, sha256: &Sha256) -> Download {
        let now = now();
        Download {
            url: self.sign(
                "GET",
                self.reached(to).object(bucket, &sha256.to_string()),
                &[],
                now,
            ),
            expires_at: expires_at(now),
        }
    }

    /// A signed PUT whose signed headers carry `x-amz-checksum-sha256` (base64 of the digest) and `content-type`, so
    /// the store refuses other bytes and serves these typed.
    pub fn upload(&self, to: For, bucket: Bucket, sha256: &Sha256, content_type: &str) -> Upload {
        let now = now();
        let checksum = STANDARD.encode(sha256.0);
        let url = self.sign(
            "PUT",
            self.reached(to).object(bucket, &sha256.to_string()),
            &[
                ("content-type", content_type),
                ("x-amz-checksum-sha256", &checksum),
            ],
            now,
        );
        Upload {
            url,
            headers: vec![
                ("content-type", content_type.to_owned()),
                ("x-amz-checksum-sha256", checksum),
            ],
            expires_at: expires_at(now),
        }
    }

    /// HEAD with `x-amz-checksum-mode: ENABLED`. True when the answer's `x-amz-checksum-sha256` and `Content-Length`
    /// match, false on 404, and an error (including [`LargeFilesError::SizeMismatch`]) when an object already exists at
    /// that key with a different size or checksum so a caller cannot overwrite it with a fresh PUT.
    pub async fn holds(
        &self,
        bucket: Bucket,
        sha256: &Sha256,
        size: u64,
    ) -> Result<bool, LargeFilesError> {
        const MODE: (&str, &str) = ("x-amz-checksum-mode", "ENABLED");
        let url = self.sign(
            "HEAD",
            self.address.object(bucket, &sha256.to_string()),
            &[MODE],
            now(),
        );
        let answer = self.client.head(url).header(MODE.0, MODE.1).send().await?;
        match answer.status() {
            StatusCode::NOT_FOUND => Ok(false),
            StatusCode::OK => {
                let header = |name| {
                    answer
                        .headers()
                        .get(name)
                        .and_then(|value| value.to_str().ok())
                };
                // `Response::content_length` is the body's, which a HEAD answer has none of.
                let checksum = STANDARD.encode(sha256.0);
                let checksum_matches = header("x-amz-checksum-sha256") == Some(checksum.as_str());
                let size_matches = header("content-length") == Some(size.to_string().as_str());
                if checksum_matches && size_matches {
                    Ok(true)
                } else if !size_matches {
                    Err(LargeFilesError::SizeMismatch)
                } else {
                    Err(LargeFilesError::Parse(
                        "an existing object has a missing or mismatched x-amz-checksum-sha256",
                    ))
                }
            }
            status => Err(LargeFilesError::Status(status)),
        }
    }

    /// Every object of the bucket, following the store's continuation tokens.
    pub async fn list(&self, bucket: Bucket) -> Result<Vec<Object>, LargeFilesError> {
        let mut objects = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut address = format!("{}?list-type=2", self.address.bucket(bucket));
            if let Some(token) = &token {
                address.push_str(&format!("&continuation-token={}", encode(token)));
            }
            let url = Url::parse(&address).expect("an encoded query keeps the bucket an address");
            let answer = self
                .client
                .get(self.sign("GET", url, &[], now()))
                .send()
                .await?;
            if answer.status() != StatusCode::OK {
                return Err(LargeFilesError::Status(answer.status()));
            }
            let body = answer.text().await?;
            for contents in CONTENTS.captures_iter(&body) {
                objects.push(object(&contents[1])?);
            }
            match NEXT.captures(&body) {
                Some(next) => token = Some(next[1].to_owned()),
                None => return Ok(objects),
            }
        }
    }

    pub async fn delete(&self, bucket: Bucket, key: &str) -> Result<(), LargeFilesError> {
        let url = self.sign("DELETE", self.address.object(bucket, key), &[], now());
        let answer = self.client.delete(url).send().await?;
        if answer.status().is_success() {
            Ok(())
        } else {
            Err(LargeFilesError::Status(answer.status()))
        }
    }

    fn sign(&self, method: &str, url: Url, headers: &[(&str, &str)], now: DateTime<Utc>) -> Url {
        presign(method, url, headers, &self.key, now)
    }
}

/// One `<Contents>` block of a list; the key as the XML has it.
fn object(contents: &str) -> Result<Object, LargeFilesError> {
    let field = |regex: &Regex, name| {
        regex
            .captures(contents)
            .map(|found| found[1].to_owned())
            .ok_or(LargeFilesError::Parse(name))
    };
    let modified = field(&MODIFIED, "an object has no LastModified")?;
    Ok(Object {
        key: field(&KEY, "an object has no Key")?,
        size: field(&SIZE, "an object has no Size")?
            .parse()
            .map_err(|_| LargeFilesError::Parse("an object's Size is out of range"))?,
        modified: DateTime::parse_from_rfc3339(&modified)
            .map_err(|_| LargeFilesError::Parse("an object's LastModified is not a time"))?
            .timestamp(),
    })
}

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from(SystemTime::now())
}

fn expires_at(now: DateTime<Utc>) -> i64 {
    now.timestamp() + ADDRESS_LIFE.as_secs().cast_signed()
}

/// S3's URI encoding: every byte but the unreserved ones as `%XX`.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac =
        Hmac::<sha2_0_11::Sha256>::new_from_slice(key).expect("HMAC takes a key of any length");
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

/// SigV4 in its query-string form for service `s3`, with an unsigned payload and the address's own path and query as
/// they are written: `url` must already be S3-encoded. The signed headers are `host` and `headers`, which the request
/// must then send.
fn presign(
    method: &str,
    mut url: Url,
    headers: &[(&str, &str)],
    key: &Key,
    now: DateTime<Utc>,
) -> Url {
    let date = now.format("%Y%m%d").to_string();
    let time = now.format("%Y%m%dT%H%M%SZ").to_string();
    let scope = format!("{date}/{}/s3/aws4_request", key.region);
    // `Url::port` is None for the scheme's default port, which the Host header leaves out too.
    let host = match url.port() {
        Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
        None => url.host_str().unwrap_or_default().to_owned(),
    };
    let mut signed: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| {
            let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
            (name.to_ascii_lowercase(), value)
        })
        .chain([("host".to_owned(), host)])
        .collect();
    signed.sort();
    let names = signed
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_headers: String = signed
        .iter()
        .map(|(name, value)| format!("{name}:{value}\n"))
        .collect();
    let auth = format!(
        "X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential={}&X-Amz-Date={time}&X-Amz-Expires={}\
         &X-Amz-SignedHeaders={}",
        encode(&format!("{}/{scope}", key.id)),
        ADDRESS_LIFE.as_secs(),
        encode(&names),
    );
    let query = match url.query().filter(|query| !query.is_empty()) {
        Some(query) => format!("{query}&{auth}"),
        None => auth,
    };
    let mut pairs: Vec<(&str, &str)> = query
        .split('&')
        .map(|pair| pair.split_once('=').unwrap_or((pair, "")))
        .collect();
    pairs.sort_unstable();
    let canonical_query = pairs
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let request = format!(
        "{method}\n{}\n{canonical_query}\n{canonical_headers}\n{names}\nUNSIGNED-PAYLOAD",
        url.path()
    );
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{time}\n{scope}\n{}",
        hex(&sha2_0_11::Sha256::digest(request.as_bytes()))
    );
    let signing_key = ["s3", "aws4_request"].iter().fold(
        hmac(
            &hmac(format!("AWS4{}", key.secret).as_bytes(), &date),
            &key.region,
        ),
        |key, part| hmac(&key, part),
    );
    let signature = hex(&hmac(&signing_key, &to_sign));
    url.set_query(Some(&format!("{query}&X-Amz-Signature={signature}")));
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    const CHECKSUM: &str = "n4bQgYhMfWWaL+qgxVrQFaO/TxsrC4Is0V1sFbDwCgg=";

    fn key(region: &str) -> Key {
        Key {
            id: "AKIAIOSFODNN7EXAMPLE".to_owned(),
            secret: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".to_owned(),
            region: region.to_owned(),
        }
    }

    /// One request and the URL botocore 1.44.18 signs for it (`vectors.py` of lina#1588's build).
    struct Vector {
        method: &'static str,
        headers: &'static [(&'static str, &'static str)],
        region: &'static str,
        signed: &'static str,
    }

    const VECTORS: [Vector; 6] = [
        Vector {
            method: "PUT",
            headers: &[
                ("content-type", "video/mp4"),
                ("x-amz-checksum-sha256", CHECKSUM),
            ],
            region: "us-east-1",
            signed: "http://127.0.0.1:9000/files/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=content-type%3Bhost%3Bx-amz-checksum-sha256&X-Amz-Signature=62f6dbd5388010718858be5ee877a5b5e4f67e5bbebc075e42a8f54c2458cc0b",
        },
        Vector {
            method: "PUT",
            headers: &[
                ("content-type", "text/csv; charset=utf-8"),
                ("x-amz-checksum-sha256", CHECKSUM),
            ],
            region: "us-east-1",
            signed: "http://127.0.0.1:9000/files/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=content-type%3Bhost%3Bx-amz-checksum-sha256&X-Amz-Signature=248001cfcd9a508e95bbbbfe817788909259797c27b50e3298d8d318b0a52a80",
        },
        Vector {
            method: "GET",
            headers: &[],
            region: "us-east-1",
            signed: "http://127.0.0.1:9000/files/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&X-Amz-Signature=46173cfaaac53fa266f8418e822ea2ebacb8cc18df5ca0806a616e12c4b098ca",
        },
        Vector {
            method: "HEAD",
            headers: &[("x-amz-checksum-mode", "ENABLED")],
            region: "eu-west-1",
            signed: "https://store.example.com/files-brain/9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261203%2Feu-west-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host%3Bx-amz-checksum-mode&X-Amz-Signature=0139d6c9a04a5813179ef913864607d721094cba6c0b804c1ee7c0928c3b0c61",
        },
        Vector {
            method: "GET",
            headers: &[],
            region: "us-east-1",
            signed: "https://store.example.com/files?list-type=2&continuation-token=a%2Fb%2Bc%3D%20d&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&X-Amz-Signature=a40f19ff9f4e791391c035c74101c07b13f201a1ee871866790834135ad89ff6",
        },
        Vector {
            method: "DELETE",
            headers: &[],
            region: "us-east-1",
            signed: "https://store.example.com/prefix/files/odd%20key%2Bname?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20261203%2Fus-east-1%2Fs3%2Faws4_request&X-Amz-Date=20261203T040506Z&X-Amz-Expires=3600&X-Amz-SignedHeaders=host&X-Amz-Signature=725a5ecd01a7ff4447180af978d6abe4e0e7606110ee19cd863faad30dba9d9d",
        },
    ];

    /// The signer matches a real S3 client's for the same requests at the same time.
    #[test]
    fn presign_matches_botocore() {
        let now = DateTime::parse_from_rfc3339("2026-12-03T04:05:06Z")
            .unwrap()
            .with_timezone(&Utc);
        for vector in VECTORS {
            // The request is the signed URL up to its first X-Amz parameter.
            let (unsigned, _) = vector.signed.split_once("X-Amz-Algorithm").unwrap();
            let unsigned = Url::parse(&unsigned[..unsigned.len() - 1]).unwrap();
            let signed = presign(
                vector.method,
                unsigned,
                vector.headers,
                &key(vector.region),
                now,
            );
            assert_eq!(signed.as_str(), vector.signed, "{}", vector.method);
        }
    }

    #[test]
    fn a_pointer_is_exactly_its_three_lines() {
        let pointer = Pointer {
            sha256: SHA.parse().unwrap(),
            size: 9_000_000,
        };
        let bytes = pointer.bytes();
        assert_eq!(
            bytes,
            format!("lina-large-file 1\nsha256 {SHA}\nsize 9000000\n").into_bytes()
        );
        assert_eq!(Pointer::parse(&bytes), Some(pointer));
        let off = [
            format!("lina-large-file 1\nsha256 {SHA}\nsize 9000000"),
            format!("lina-large-file 1\nsha256 {SHA}\nsize 9000000\n\n"),
            format!("lina-large-file 2\nsha256 {SHA}\nsize 9000000\n"),
            format!(
                "lina-large-file 1\nsha256 {}\nsize 9000000\n",
                SHA.to_uppercase()
            ),
            format!("lina-large-file 1\nsha256 {}\nsize 9000000\n", &SHA[1..]),
            format!("lina-large-file 1\nsha256 {SHA}\nsize +9000000\n"),
            format!("lina-large-file 1\nsha256 {SHA}\nsize 09000000\n"),
            format!("lina-large-file 1\r\nsha256 {SHA}\r\nsize 9000000\r\n"),
        ];
        for text in off {
            assert_eq!(Pointer::parse(text.as_bytes()), None, "{text:?}");
        }
    }

    #[tokio::test]
    async fn holds_returns_size_mismatch_when_existing_object_has_different_length() {
        use axum::Router;
        use axum::extract::Path;
        use axum::http::HeaderMap;
        use axum::response::IntoResponse;
        use axum::routing::head;
        use tokio::net::TcpListener;

        let sha: Sha256 = SHA.parse().unwrap();
        let other: Sha256 = "0000000000000000000000000000000000000000000000000000000000000001"
            .parse()
            .unwrap();
        let no_checksum_key = "0000000000000000000000000000000000000000000000000000000000000002";
        let no_checksum: Sha256 = no_checksum_key.parse().unwrap();

        let router = Router::new().route(
            "/files/{key}",
            head(move |Path(key): Path<String>| async move {
                if key == SHA {
                    let mut headers = HeaderMap::new();
                    headers.insert("content-length", "123".parse().unwrap());
                    headers.insert("x-amz-checksum-sha256", CHECKSUM.parse().unwrap());
                    (StatusCode::OK, headers).into_response()
                } else if key == no_checksum_key {
                    let mut headers = HeaderMap::new();
                    headers.insert("content-length", "123".parse().unwrap());
                    (StatusCode::OK, headers).into_response()
                } else {
                    StatusCode::NOT_FOUND.into_response()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/files", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });

        let large_files = LargeFiles::new(
            Address::parse(&base).unwrap(),
            None,
            "us-east-1",
            "id".to_owned(),
            "secret".to_owned(),
        );
        assert!(large_files.holds(Bucket::Files, &sha, 123).await.unwrap());
        assert!(!large_files.holds(Bucket::Files, &other, 123).await.unwrap());
        assert!(matches!(
            large_files.holds(Bucket::Files, &sha, 456).await,
            Err(LargeFilesError::SizeMismatch)
        ));
        assert!(matches!(
            large_files.holds(Bucket::Files, &no_checksum, 456).await,
            Err(LargeFilesError::SizeMismatch)
        ));
    }

    #[tokio::test]
    async fn using_pins_hash_and_blocks_delete_if_unpinned_until_next_begin_gc() {
        use axum::Router;
        use axum::extract::{Path, State};
        use axum::routing::delete;
        use tokio::net::TcpListener;

        let deleted = Arc::new(Mutex::new(Vec::<String>::new()));
        let router =
            Router::new()
                .route(
                    "/files/{key}",
                    delete(
                        |State(deleted): State<Arc<Mutex<Vec<String>>>>,
                         Path(key): Path<String>| async move {
                            deleted.lock().unwrap().push(key);
                            StatusCode::NO_CONTENT
                        },
                    ),
                )
                .with_state(Arc::clone(&deleted));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/files", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });

        let large_files = Arc::new(LargeFiles::new(
            Address::parse(&base).unwrap(),
            None,
            "us-east-1",
            "id".to_owned(),
            "secret".to_owned(),
        ));
        let sha_a: Sha256 = SHA.parse().unwrap();
        let sha_b: Sha256 = "0000000000000000000000000000000000000000000000000000000000000001"
            .parse()
            .unwrap();

        large_files.begin_gc().await;
        // Drop guard before delete_if_unpinned runs to simulate a concurrent reuse that finished mid-pass.
        let guard_a = large_files.using(sha_a).await;
        drop(guard_a);
        assert!(
            !large_files
                .delete_if_unpinned(Bucket::Files, &sha_a.to_string())
                .await
                .unwrap()
        );
        assert!(deleted.lock().unwrap().is_empty());

        // Hold guard_b across a concurrent delete_if_unpinned call.
        let guard_b = large_files.using(sha_b).await;
        let lf = Arc::clone(&large_files);
        let waiter = tokio::spawn(async move {
            lf.delete_if_unpinned(Bucket::Files, &sha_b.to_string())
                .await
        });
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished());
        assert!(deleted.lock().unwrap().is_empty());
        drop(guard_b);
        assert!(!waiter.await.unwrap().unwrap());
        assert!(deleted.lock().unwrap().is_empty());

        // Next GC pass clears pins so unpinned objects delete normally.
        large_files.begin_gc().await;
        assert!(
            large_files
                .delete_if_unpinned(Bucket::Files, &sha_a.to_string())
                .await
                .unwrap()
        );
        assert_eq!(deleted.lock().unwrap().as_slice(), &[SHA.to_owned()]);
    }
}
