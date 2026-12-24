//! Thin Telegram test client for the talk route (lina#1128): long-polls the test bot, posts
//! owner messages to `POST /api/lina/agents/{agent}/talk`, and sends replies back to the chat.

#![cfg_attr(not(test), warn(clippy::allow_attributes_without_reason))]

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{env, fs};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, SecondsFormat};
use futures_util::{StreamExt, stream};
use lina_core::large_files::{LARGEST, Threshold, transfer_address};
use reqwest::StatusCode;
use reqwest::header::CONTENT_LENGTH;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const USAGE: &str = "usage: lina-telegram --core <url of /api/lina> --agent <agent> \
--owner <telegram user id> --receipts <file> [--bot-api <url>]";
const DEFAULT_BOT_API: &str = "https://api.telegram.org";
const MAX_MESSAGE_UTF16: usize = 4096;
/// Bot API drops unconfirmed updates after 24h; update ids can reset after silence, so a
/// high-water mark is unsafe.
const RECEIPT_LIFE: Duration = Duration::from_secs(24 * 60 * 60);
const POLL_SECONDS: u64 = 30;
const RETRY: Duration = Duration::from_secs(1);
/// A big file has no fixed transfer time, so only a stall ends a download.
const STALL: Duration = Duration::from_secs(60);
/// Matches the one-hour expiry of the signed upload URL from the core.
const UPLOAD_LIFE: Duration = Duration::from_secs(60 * 60);
const SPOOL_CHUNK: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("{USAGE}")]
    Usage,
    #[error("{0} must be set")]
    Unset(&'static str),
    /// Bot API URLs carry the bot token, so `without_url()` strips it before logging.
    #[error("{0}")]
    Http(reqwest::Error),
    #[error("the Bot API refused {method}: {description}")]
    Refused {
        method: &'static str,
        description: String,
    },
    #[error("Telegram would not hand over the file ({0})")]
    Download(reqwest::StatusCode),
    #[error("{0} took too long")]
    TimedOut(&'static str),
    #[error("the bridge could not keep the file while it downloaded: {0}")]
    Spool(std::io::Error),
    #[error("that file is larger than the 5 GiB the large-file store takes")]
    TooBig,
    #[error("the large-file store {0}")]
    Store(String),
    #[error("the core refused the message: {0}")]
    Core(String),
    #[error("receipts file: {0}")]
    Receipts(#[from] std::io::Error),
}

impl Error {
    fn http(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

#[derive(Deserialize)]
struct Message {
    chat: Chat,
    text: Option<String>,
    caption: Option<String>,
    #[serde(default)]
    photo: Vec<PhotoSize>,
    document: Option<Document>,
    /// Kept as it came: a kind of origin this bridge does not know still marks the text as forwarded.
    forward_origin: Option<Value>,
}

#[derive(Deserialize)]
struct Chat {
    id: i64,
}

#[derive(Deserialize)]
struct PhotoSize {
    file_id: String,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
}

#[derive(Deserialize)]
struct Document {
    file_id: String,
    file_name: Option<String>,
    mime_type: Option<String>,
}

struct Inbound {
    chat: i64,
    words: Option<String>,
    forwarded: Option<Origin>,
    attachment: Option<Attachment>,
}

/// Where a forwarded message was first written, in plain words, and when.
struct Origin {
    from: String,
    date: Option<String>,
}

impl Origin {
    /// Bot API `MessageOrigin`: `user` and `hidden_user` name a person, `chat` and `channel` a place.
    fn of(origin: &Value) -> Self {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let named = |names: &[String], handle: &Value| {
            let mut name = names
                .iter()
                .filter(|n| !n.is_empty())
                .cloned()
                .collect::<Vec<_>>()
                .join(" ");
            if let Some(handle) = handle.as_str() {
                name = format!("{name} (@{handle})");
            }
            name
        };
        let who = match origin["type"].as_str() {
            Some("user") => {
                let user = &origin["sender_user"];
                let names = [text(&user["first_name"]), text(&user["last_name"])];
                format!("user {}", named(&names, &user["username"]))
            }
            Some("hidden_user") => format!("user {}", text(&origin["sender_user_name"])),
            Some("chat") => {
                let chat = &origin["sender_chat"];
                format!("chat {}", named(&[text(&chat["title"])], &chat["username"]))
            }
            Some("channel") => {
                let chat = &origin["chat"];
                format!(
                    "channel {}",
                    named(&[text(&chat["title"])], &chat["username"])
                )
            }
            _ => String::new(),
        };
        Self {
            from: format!("telegram {who}").trim().to_owned(),
            date: origin["date"]
                .as_i64()
                .and_then(|at| DateTime::from_timestamp(at, 0))
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Secs, true)),
        }
    }
}

struct Attachment {
    file_id: String,
    shape: Shape,
}

enum Shape {
    Photo,
    Document { name: String, media_type: String },
}

impl Inbound {
    fn from_message(message: &Value) -> Option<Self> {
        let Message {
            chat,
            text,
            caption,
            photo,
            document,
            forward_origin,
        } = serde_json::from_value(message.clone()).ok()?;
        let largest = photo
            .into_iter()
            .max_by_key(|p| u64::from(p.width) * u64::from(p.height))
            .map(|p| Attachment {
                file_id: p.file_id,
                shape: Shape::Photo,
            });
        let attachment = largest.or_else(|| {
            document.map(|d| Attachment {
                file_id: d.file_id,
                shape: Shape::Document {
                    name: d.file_name.unwrap_or_else(|| "file".to_owned()),
                    media_type: d
                        .mime_type
                        .unwrap_or_else(|| "application/octet-stream".to_owned()),
                },
            })
        });
        let words = text.or(caption);
        (words.is_some() || attachment.is_some()).then_some(Self {
            chat: chat.id,
            words,
            forwarded: forward_origin.as_ref().map(Origin::of),
            attachment,
        })
    }
}

impl Attachment {
    fn inline_part(&self, path: &str, bytes: &[u8]) -> Value {
        let data = STANDARD.encode(bytes);
        let image = |media_type: &str| json!({"type": "image", "url": format!("data:{media_type};base64,{data}")});
        match &self.shape {
            Shape::Photo => image(picture_type(path)),
            Shape::Document { media_type, .. } if media_type.starts_with("image/") => {
                image(media_type)
            }
            Shape::Document { name, media_type } => {
                json!({"type": "file", "name": name, "media_type": media_type, "data": data})
            }
        }
    }

    fn stored_part(&self, path: &str, spool: &Spool) -> Value {
        let (name, media_type) = match &self.shape {
            Shape::Photo => (path.rsplit('/').next().unwrap_or(path), picture_type(path)),
            Shape::Document { name, media_type } => (name.as_str(), media_type.as_str()),
        };
        json!({
            "type": "file", "name": name, "media_type": media_type,
            "sha256": spool.sha256(), "size": spool.size,
        })
    }
}

/// Telegram sends pictures as JPEG, and says so in the extension of the path it gives.
fn picture_type(path: &str) -> &'static str {
    match path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        _ => "image/jpeg",
    }
}

struct Fetched {
    path: String,
    body: Body,
}

/// Decided from the bytes that arrive, never the size Telegram announced.
enum Body {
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

struct Spool {
    path: PathBuf,
    file: File,
    hasher: Sha256,
    size: u64,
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

    // The bridge works one message at a time, so a blocking write to the local disk stalls nothing else.
    fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.size += chunk.len() as u64;
        if self.size > LARGEST {
            return Err(Error::TooBig);
        }
        self.file.write_all(chunk).map_err(Error::Spool)?;
        self.hasher.update(chunk);
        Ok(())
    }

    fn sha256(&self) -> String {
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

struct Config {
    agent: String,
    bot_api: String,
    core: String,
    owner: i64,
    receipts: PathBuf,
}

fn parse_config(args: &[String]) -> Result<Config, Error> {
    let (mut agent, mut bot_api, mut core, mut owner, mut receipts) =
        (None, None, None, None, None);
    for pair in args.chunks(2) {
        let [flag, val] = pair else {
            return Err(Error::Usage);
        };
        match flag.as_str() {
            "--agent" => agent = Some(val.as_str()),
            "--bot-api" => bot_api = Some(val.as_str()),
            "--core" => core = Some(val.as_str()),
            "--owner" => owner = Some(val.as_str()),
            "--receipts" => receipts = Some(val.as_str()),
            _ => return Err(Error::Usage),
        }
    }
    Ok(Config {
        agent: agent.ok_or(Error::Usage)?.to_owned(),
        bot_api: bot_api.unwrap_or(DEFAULT_BOT_API).to_owned(),
        core: core.ok_or(Error::Usage)?.trim_end_matches('/').to_owned(),
        owner: owner
            .ok_or(Error::Usage)?
            .parse()
            .map_err(|_| Error::Usage)?,
        receipts: receipts.ok_or(Error::Usage)?.into(),
    })
}

fn required(name: &'static str) -> Result<String, Error> {
    env::var(name)
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or(Error::Unset(name))
}

struct Receipts {
    path: PathBuf,
    taken: BTreeMap<i64, u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CursorPos {
    after: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after_id: Option<String>,
}

/// Persisted `(after, after_id)` cursor for `/outgoing/released` stored alongside `--receipts`.
/// Restored on restart so notifications released while the bridge was down are not lost and
/// already-delivered notifications are not replayed; initialized to `now` only on first start.
struct ReleasedCursor {
    path: PathBuf,
    pos: CursorPos,
}

impl ReleasedCursor {
    fn path_for(receipts_path: &Path) -> PathBuf {
        let mut name = receipts_path.file_name().unwrap_or_default().to_os_string();
        name.push(".outgoing-cursor.json");
        receipts_path.with_file_name(name)
    }

    fn load_or_init(receipts_path: &Path) -> Result<Self, Error> {
        let path = Self::path_for(receipts_path);
        match fs::read(&path) {
            Ok(bytes) => {
                if let Ok(pos) = serde_json::from_slice::<CursorPos>(&bytes)
                    && !pos.after.is_empty()
                {
                    return Ok(Self { path, pos });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let cursor = Self {
            path,
            pos: CursorPos {
                after: DateTime::<chrono::Utc>::from(SystemTime::now())
                    .to_rfc3339_opts(SecondsFormat::Micros, true),
                after_id: None,
            },
        };
        cursor.save()?;
        Ok(cursor)
    }

    fn save(&self) -> Result<(), Error> {
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&self.pos).unwrap_or_default())?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    fn advance(&mut self, after: String, after_id: Option<String>) -> Result<(), Error> {
        self.pos = CursorPos { after, after_id };
        self.save()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct OutgoingDelivery {
    text: String,
    silent: bool,
    cursor: Option<CursorPos>,
}

/// Groups contiguous `later_digest` rows by `delivery_tag` into one silent title list
/// (`disable_notification: true`) while keeping `single` rows individual.
fn build_outgoing_deliveries(rows: &[Value]) -> Vec<OutgoingDelivery> {
    let mut out = Vec::new();
    let mut idx = 0;
    while idx < rows.len() {
        let row = &rows[idx];
        let kind = row["delivery_kind"].as_str().unwrap_or("single");
        if kind == "later_digest" {
            let group_tag = row["delivery_tag"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    format!(
                        "{kind}:{}",
                        row["sent_at_rfc3339"].as_str().unwrap_or_default()
                    )
                });
            let mut lines = Vec::new();
            let mut last_cursor = None;
            while idx < rows.len() {
                let cur = &rows[idx];
                let cur_kind = cur["delivery_kind"].as_str().unwrap_or("single");
                let cur_tag = cur["delivery_tag"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        format!(
                            "{cur_kind}:{}",
                            cur["sent_at_rfc3339"].as_str().unwrap_or_default()
                        )
                    });
                if cur_kind != kind || cur_tag != group_tag {
                    break;
                }
                let title = cur["title"].as_str().unwrap_or_default().trim();
                if !title.is_empty() {
                    let agent = cur["agent"].as_str().unwrap_or_default().trim();
                    if agent.is_empty() {
                        lines.push(format!("- {title}"));
                    } else {
                        lines.push(format!("- {agent} - {title}"));
                    }
                }
                if let Some(sent_at) = cur["sent_at_rfc3339"].as_str() {
                    last_cursor = Some(CursorPos {
                        after: sent_at.to_owned(),
                        after_id: cur["id"].as_str().map(str::to_owned),
                    });
                }
                idx += 1;
            }
            let text = if lines.is_empty() {
                String::new()
            } else {
                format!("Waiting items\n{}", lines.join("\n"))
            };
            out.push(OutgoingDelivery {
                text,
                silent: true,
                cursor: last_cursor,
            });
        } else {
            let title = row["title"].as_str().unwrap_or_default().trim();
            let body = row["body"].as_str().unwrap_or_default().trim();
            let text = if body.is_empty() {
                title.to_owned()
            } else {
                format!("{title}\n{body}")
            };
            let cursor = row["sent_at_rfc3339"].as_str().map(|sent_at| CursorPos {
                after: sent_at.to_owned(),
                after_id: row["id"].as_str().map(str::to_owned),
            });
            out.push(OutgoingDelivery {
                text,
                silent: false,
                cursor,
            });
            idx += 1;
        }
    }
    out
}

impl Receipts {
    fn load(path: &Path) -> Result<Self, Error> {
        let taken = match fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            path: path.to_owned(),
            taken,
        })
    }

    /// Records the update before work starts so a crash loses a reply rather than doubling it.
    fn take(&mut self, update_id: i64) -> Result<bool, Error> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.taken
            .retain(|_, t| now.saturating_sub(*t) < RECEIPT_LIFE.as_secs());
        if self.taken.insert(update_id, now).is_some() {
            return Ok(false);
        }
        let tmp = self.path.with_extension("tmp");
        fs::write(&tmp, serde_json::to_vec(&self.taken).unwrap_or_default())?;
        fs::rename(&tmp, &self.path)?;
        Ok(true)
    }
}

struct Client {
    http: reqwest::Client,
    /// `<bot api>/bot<token>`; never printed.
    bot: String,
    /// `<bot api>/file/bot<token>`; never printed.
    files: String,
    app_token: String,
    config: Config,
}

impl Client {
    async fn bot_api(
        &self,
        method: &'static str,
        body: Value,
        timeout: Duration,
    ) -> Result<Value, Error> {
        loop {
            let resp = self
                .http
                .post(format!("{}/{method}", self.bot))
                .json(&body)
                .timeout(timeout)
                .send()
                .await
                .map_err(Error::http)?;
            let mut reply: Value = resp.json().await.map_err(Error::http)?;
            if reply["ok"].as_bool() == Some(true) && !reply["result"].is_null() {
                return Ok(reply["result"].take());
            }
            // Retry flood-controlled calls after `retry_after` so no reply part is lost.
            if let Some(secs) = reply["parameters"]["retry_after"].as_u64() {
                tokio::time::sleep(Duration::from_secs(secs)).await;
                continue;
            }
            return Err(Error::Refused {
                method,
                description: reply["description"].as_str().unwrap_or_default().to_owned(),
            });
        }
    }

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

    async fn fetch(&self, file_id: &str) -> Result<Fetched, Error> {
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

    async fn store(&self, spool: &Spool) -> Result<(), Error> {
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
        let to = transfer_address(&self.config.core, &upload.url)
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

    async fn parts(&self, inbound: &Inbound) -> Result<Vec<Value>, Error> {
        let mut parts = Vec::new();
        if let Some(words) = &inbound.words {
            parts.push(match &inbound.forwarded {
                Some(Origin { from, date }) => {
                    let mut part = json!({"type": "forwarded", "text": words, "from": from});
                    if let Some(date) = date {
                        part["date"] = json!(date);
                    }
                    part
                }
                None => json!({"type": "text", "text": words}),
            });
        }
        if let Some(file) = &inbound.attachment {
            let Fetched { path, body } = self.fetch(&file.file_id).await?;
            parts.push(match body {
                Body::Inline(bytes) => file.inline_part(&path, &bytes),
                Body::Spooled(spool) => {
                    self.store(&spool).await?;
                    file.stored_part(&path, &spool)
                }
            });
        }
        Ok(parts)
    }

    async fn replies(&self, inbound: &Inbound) -> Result<Vec<String>, Error> {
        self.talk(&self.parts(inbound).await?).await
    }

    fn core_post(&self, route: &str) -> reqwest::RequestBuilder {
        self.http
            .post(format!("{}/{route}", self.config.core))
            .header("x-lina-token", &self.app_token)
            .header("x-lina-client", "telegram")
    }

    fn core_get(&self, route: &str) -> reqwest::RequestBuilder {
        self.http
            .get(format!("{}/{route}", self.config.core))
            .header("x-lina-token", &self.app_token)
            .header("x-lina-client", "telegram")
    }

    /// Reads only rows already released by the core's single outgoing dispatcher (`state = 'sent'`),
    /// so Telegram obeys the same notification switch and pacing as every other delivery.
    /// Tracks and persists `(sent_at_rfc3339, id)` at microsecond precision after each delivery.
    /// Asks the core again before every message, because the person may have turned notifications off, or seen or
    /// answered the item, while the one before it was on its way.
    async fn deliver_released(&self, cursor: &mut ReleasedCursor) -> Result<usize, Error> {
        let mut delivered = 0;
        while let Some(item) = self.next_released(cursor).await? {
            if !item.text.is_empty() {
                for part in split(&item.text) {
                    let mut msg = json!({"chat_id": self.config.owner, "text": part});
                    if item.silent {
                        msg["disable_notification"] = json!(true);
                    }
                    self.bot_api("sendMessage", msg, Duration::from_secs(30))
                        .await?;
                }
                delivered += 1;
            }
            let Some(pos) = item.cursor else { break };
            cursor.advance(pos.after, pos.after_id)?;
        }
        Ok(delivered)
    }

    async fn next_released(
        &self,
        cursor: &ReleasedCursor,
    ) -> Result<Option<OutgoingDelivery>, Error> {
        let mut req = self.core_get("outgoing/released").query(&[
            ("agent", self.config.agent.as_str()),
            ("after", cursor.pos.after.as_str()),
        ]);
        if let Some(id) = cursor.pos.after_id.as_deref() {
            req = req.query(&[("after_id", id)]);
        }
        let resp = req.send().await.map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(refusal(resp).await);
        }
        let payload: Value = resp.json().await.map_err(Error::http)?;
        Ok(payload["released"]
            .as_array()
            .and_then(|rows| build_outgoing_deliveries(rows).into_iter().next()))
    }

    async fn talk(&self, parts: &[Value]) -> Result<Vec<String>, Error> {
        let resp = self
            .core_post(&format!("agents/{}/talk", self.config.agent))
            .json(&json!({"parts": parts}))
            .send()
            .await
            .map_err(Error::http)?;
        if !resp.status().is_success() {
            return Err(refusal(resp).await);
        }
        Ok(answers(&resp.text().await.map_err(Error::http)?))
    }

    async fn take(&self, receipts: &mut Receipts, update: &Value) -> Result<(), Error> {
        let Some(id) = update["update_id"].as_i64() else {
            return Ok(());
        };
        let msg = &update["message"];
        if msg["from"]["id"].as_i64() != Some(self.config.owner) {
            return Ok(());
        }
        let Some(inbound) = Inbound::from_message(msg) else {
            return Ok(());
        };
        if !receipts.take(id)? {
            return Ok(());
        }
        let replies = self
            .replies(&inbound)
            .await
            .unwrap_or_else(|e| vec![e.to_string()]);
        for reply in replies {
            for part in split(&reply) {
                let body = json!({"chat_id": inbound.chat, "text": part});
                self.bot_api("sendMessage", body, Duration::from_secs(30))
                    .await?;
            }
        }
        Ok(())
    }
}

async fn refusal(resp: reqwest::Response) -> Error {
    let body: Value = resp.json().await.unwrap_or_default();
    let msg = body["error"]["message"]
        .as_str()
        .unwrap_or("no reason given");
    Error::Core(msg.to_owned())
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

fn answers(body: &str) -> Vec<String> {
    body.split("\n\n")
        .filter_map(|block| {
            let field = |name: &str| block.lines().find_map(|l| l.strip_prefix(name));
            let key = match field("event: ")? {
                "assistant.completed" => "content",
                "error" => "message",
                _ => return None,
            };
            let data: Value = serde_json::from_str(field("data: ")?).unwrap_or_default();
            data[key]
                .as_str()
                .filter(|t| !t.trim().is_empty())
                .map(str::to_owned)
        })
        .collect()
}

fn split(text: &str) -> Vec<&str> {
    let (mut parts, mut start, mut units) = (Vec::new(), 0, 0);
    for (idx, ch) in text.char_indices() {
        if units + ch.len_utf16() > MAX_MESSAGE_UTF16 {
            parts.push(&text[start..idx]);
            (start, units) = (idx, 0);
        }
        units += ch.len_utf16();
    }
    parts.push(&text[start..]);
    parts
}

async fn run(config: Config) -> Result<Infallible, Error> {
    let bot_token = required("TELEGRAM_BOT_TOKEN")?;
    let api = config.bot_api.trim_end_matches('/').to_owned();
    let client = Client {
        http: lina_core::http_client::builder()
            .build()
            .map_err(Error::http)?,
        bot: format!("{api}/bot{bot_token}"),
        files: format!("{api}/file/bot{bot_token}"),
        app_token: required("LINA_APP_TOKEN")?,
        config,
    };
    let mut receipts = Receipts::load(&client.config.receipts)?;
    let mut released_cursor = ReleasedCursor::load_or_init(&client.config.receipts)?;
    eprintln!("lina-telegram: polling");
    let mut offset = None;
    loop {
        if let Err(error) = client.deliver_released(&mut released_cursor).await {
            eprintln!("lina-telegram: outgoing sync failed: {error}");
        }
        let poll = json!({
            "offset": offset, "timeout": POLL_SECONDS, "allowed_updates": ["message"],
        });
        let timeout = Duration::from_secs(POLL_SECONDS + 10);
        let updates = match client.bot_api("getUpdates", poll, timeout).await {
            Ok(Value::Array(list)) => list,
            Ok(_) => Vec::new(),
            Err(error) => {
                eprintln!("lina-telegram: {error}");
                tokio::time::sleep(RETRY).await;
                continue;
            }
        };
        for update in &updates {
            if let Some(id) = update["update_id"].as_i64() {
                offset = Some(id + 1);
            }
            match client.take(&mut receipts, update).await {
                // Next poll would confirm an update that ran no turn, so stop before polling again.
                Err(error @ Error::Receipts(_)) => return Err(error),
                Err(error) => eprintln!("lina-telegram: {error}"),
                Ok(()) => {}
            }
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args == ["--version"] {
        println!("lina-telegram {}", lina_core::VERSION);
        return ExitCode::SUCCESS;
    }
    let err = match parse_config(&args) {
        Ok(cfg) => {
            let Err(err) = run(cfg).await;
            err
        }
        Err(error) => error,
    };
    eprintln!("lina-telegram: {err}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn released_cursor_persists_across_restarts() {
        let dir = env::temp_dir().join(format!("lina-tg-cursor-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let receipts = dir.join("receipts.json");
        let cursor_file = ReleasedCursor::path_for(&receipts);
        let _ = fs::remove_file(&cursor_file);

        let mut c1 = ReleasedCursor::load_or_init(&receipts).unwrap();
        c1.advance(
            "2026-12-14T10:00:00.123456Z".to_owned(),
            Some("11111111-1111-1111-1111-111111111111".to_owned()),
        )
        .unwrap();

        let c2 = ReleasedCursor::load_or_init(&receipts).unwrap();
        assert_eq!(c2.pos.after, "2026-12-14T10:00:00.123456Z");
        assert_eq!(
            c2.pos.after_id.as_deref(),
            Some("11111111-1111-1111-1111-111111111111")
        );

        let _ = fs::remove_file(&cursor_file);
        let _ = fs::remove_dir(&dir);
    }

    /// Runs one delivery against a core and a Bot API that both answer at one address, and returns the texts sent. The
    /// core releases two notifications; with `turned_off`, the person turns notifications off during the first message.
    async fn delivered(name: &str, turned_off: bool) -> Vec<String> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let taken = std::sync::Arc::clone(&sent);
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let (head, body) = loop {
                    let mut chunk = [0; 4096];
                    let read = socket.read(&mut chunk).await.unwrap();
                    assert!(read > 0, "the request ended early");
                    request.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8(request.clone()).unwrap();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .map_or(0, |n| n.parse().unwrap());
                    if body.len() == length {
                        break (head.to_owned(), body.to_owned());
                    }
                };
                let reply = if head.starts_with("POST /bottest/sendMessage") {
                    let message: Value = serde_json::from_str(&body).unwrap();
                    let text = message["text"].as_str().unwrap().to_owned();
                    taken.lock().unwrap().push(text);
                    json!({"ok": true, "result": {}})
                } else {
                    let row = |n: u8| {
                        json!({"id": format!("id-{n}"), "title": format!("Alert {n}"), "body": "",
                            "delivery_kind": "single", "sent_at_rfc3339": "2026-12-14T12:00:00.000000Z"})
                    };
                    let off = turned_off && !taken.lock().unwrap().is_empty();
                    let rows = match (off, head.lines().next().unwrap()) {
                        (true, _) => vec![],
                        (_, line) if line.contains("after_id=id-2") => vec![],
                        (_, line) if line.contains("after_id=id-1") => vec![row(2)],
                        _ => vec![row(1), row(2)],
                    };
                    json!({ "released": rows })
                }
                .to_string();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                socket.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        let dir = env::temp_dir().join(format!("lina-tg-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let client = Client {
            http: lina_core::http_client::new(),
            bot: format!("{origin}/bottest"),
            files: String::new(),
            app_token: "test".to_owned(),
            config: Config {
                agent: "alpha".to_owned(),
                bot_api: origin.clone(),
                core: origin,
                owner: 1,
                receipts: dir.join("receipts.json"),
            },
        };
        let mut cursor = ReleasedCursor::load_or_init(&client.config.receipts).unwrap();
        let count = client.deliver_released(&mut cursor).await.unwrap();
        server.abort();
        fs::remove_dir_all(&dir).unwrap();
        let sent = sent.lock().unwrap().clone();
        assert_eq!(sent.len(), count);
        sent
    }

    #[tokio::test]
    async fn notifications_turned_off_between_two_messages_stop_the_second() {
        assert_eq!(delivered("on", false).await, ["Alert 1", "Alert 2"]);
        assert_eq!(delivered("off", true).await, ["Alert 1"]);
    }

    #[test]
    fn build_outgoing_deliveries_groups_each_digest_silently() {
        let rows = vec![
            json!({
                "id": "id-1",
                "agent": "alpha",
                "title": "Earlier item 1",
                "body": "Long body that must not be bombed",
                "delivery_kind": "later_digest",
                "delivery_tag": "later-digest:100",
                "sent_at_rfc3339": "2026-12-14T11:00:00.000000Z"
            }),
            json!({
                "id": "id-2",
                "agent": "beta",
                "title": "Earlier item 2",
                "body": "Another body",
                "delivery_kind": "later_digest",
                "delivery_tag": "later-digest:100",
                "sent_at_rfc3339": "2026-12-14T11:00:00.000000Z"
            }),
            json!({
                "id": "id-3",
                "agent": "alpha",
                "title": "Daily digest 1",
                "body": "Detailed report body",
                "delivery_kind": "later_digest",
                "delivery_tag": "later-digest:200",
                "sent_at_rfc3339": "2026-12-14T12:00:00.000000Z"
            }),
            json!({
                "id": "id-4",
                "agent": "beta",
                "title": "Daily digest 2",
                "body": "Detailed report body 2",
                "delivery_kind": "later_digest",
                "delivery_tag": "later-digest:200",
                "sent_at_rfc3339": "2026-12-14T12:00:00.000000Z"
            }),
            json!({
                "id": "id-5",
                "agent": "alpha",
                "title": "Disk full",
                "body": "95 percent used",
                "delivery_kind": "single",
                "sent_at_rfc3339": "2026-12-14T12:05:00.000000Z"
            }),
        ];

        let deliveries = build_outgoing_deliveries(&rows);
        assert_eq!(deliveries.len(), 3);

        assert_eq!(
            deliveries[0].text,
            "Waiting items\n- alpha - Earlier item 1\n- beta - Earlier item 2"
        );
        assert!(deliveries[0].silent);
        assert_eq!(
            deliveries[0]
                .cursor
                .as_ref()
                .and_then(|c| c.after_id.as_deref()),
            Some("id-2")
        );

        assert_eq!(
            deliveries[1].text,
            "Waiting items\n- alpha - Daily digest 1\n- beta - Daily digest 2"
        );
        assert!(deliveries[1].silent);
        assert_eq!(
            deliveries[1]
                .cursor
                .as_ref()
                .and_then(|c| c.after_id.as_deref()),
            Some("id-4")
        );

        assert_eq!(deliveries[2].text, "Disk full\n95 percent used");
        assert!(!deliveries[2].silent);
        assert_eq!(
            deliveries[2]
                .cursor
                .as_ref()
                .and_then(|c| c.after_id.as_deref()),
            Some("id-5")
        );
    }
}
