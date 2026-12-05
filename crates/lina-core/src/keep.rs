//! `lina-core keep <spool file>`: stores each external message of the collectors' append-only spool raw, once, in
//! memory.messages. A line is checked at the boundary, its secrets are masked before anything is stored, and a
//! changed message becomes a new version beside the old one. The rows and the cursor of one run commit together, so
//! a line that fails a check stores nothing of the run. The checks, the digest and the row shape carry from
//! hermes_cli/external_messages.py and hermes_state_store.py, so a store the Python reader fed gets nothing twice.

pub mod channels;
pub mod passes;

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek};

use chrono::{DateTime, FixedOffset, Timelike};
use lina_core::redact;
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, Transaction};

use crate::Error;

/// Python's lock, so the two readers never interleave: collector uids are global, so two spools race for the same
/// unversioned uid and its head.
const LOCK: &str = "SELECT pg_advisory_xact_lock(4210018)";
const CURSOR: &str =
    "SELECT byte_offset, prefix_sha256 FROM memory.external_message_cursors WHERE spool = $1";
const SET_CURSOR: &str = "INSERT INTO memory.external_message_cursors (spool, byte_offset, prefix_sha256)
     VALUES ($1, $2, $3)
     ON CONFLICT (spool) DO UPDATE SET byte_offset = EXCLUDED.byte_offset, prefix_sha256 = EXCLUDED.prefix_sha256";
const BASE_DIGEST: &str = "SELECT native->>'payload_sha256' FROM memory.messages WHERE uid = $1";
const PUT: &str = "INSERT INTO memory.messages
         (uid, source, agent_id, scope, role, content, author, conversation_id, ts, native, content_sha256)
     VALUES ($1, 'messages', NULL, 'agents', 'user', $2, $3, $4, $5::text::timestamptz, $6, $7)
     ON CONFLICT (uid) DO NOTHING";
/// The current version the Python readers still follow. An archive replay never takes the head back from live.
const PUT_HEAD: &str = "INSERT INTO memory.external_message_heads (uid, current_uid, ingest_path) VALUES ($1, $2, $3)
     ON CONFLICT (uid) DO UPDATE SET current_uid = EXCLUDED.current_uid, ingest_path = EXCLUDED.ingest_path
     WHERE NOT (external_message_heads.ingest_path = 'archive' AND EXCLUDED.ingest_path = 'live')
       AND (external_message_heads.current_uid, external_message_heads.ingest_path)
           IS DISTINCT FROM (EXCLUDED.current_uid, EXCLUDED.ingest_path)";

const SOURCES: [&str; 6] = ["kakao", "discord", "line", "imessage", "mail", "slack"];
const INGEST_PATHS: [&str; 3] = ["archive", "live", "export"];
/// The collector fields a row keeps in native, as Python's _NATIVE_FIELDS; a missing one is null.
const NATIVE_FIELDS: [&str; 12] = [
    "account",
    "room_id",
    "room_name",
    "native_id",
    "author_id",
    "author_name",
    "reply_to_uid",
    "thread_root_uid",
    "edited_ts",
    "deleted",
    "ingest_path",
    "attachments",
];

/// One spool line as the collector writes it. Every other field of the event is ignored.
#[derive(Deserialize)]
struct Event {
    version: u64,
    event_id: String,
    messages: Vec<Message>,
}

#[derive(Deserialize)]
struct Message {
    source: String,
    room_id: String,
    native_id: String,
    uid: String,
    author_id: String,
    text: String,
    ts: String,
    ingest_path: String,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// A checked, masked message, ready to store.
struct Kept {
    /// `messages:<collector uid>`, the base uid of every version.
    uid: String,
    content: String,
    author: String,
    conversation_id: String,
    ts: String,
    native: Value,
    digest: String,
    ingest_path: String,
}

/// What one run read: the complete lines after the cursor, and where the cursor goes next.
struct Spool {
    lines: u64,
    offset: u64,
    prefix_sha256: String,
    messages: Vec<Kept>,
}

pub async fn keep(client: &mut Client, path: &str) -> Result<(), Error> {
    // Python keys the cursor by the resolved path, so both readers share one row.
    let path = fs::canonicalize(path)?;
    let spool = path.to_string_lossy().into_owned();
    // The collector appends under an exclusive lock; the shared one keeps a half-written line out.
    let file = File::open(&path)?;
    file.lock_shared()?;
    let transaction = client.transaction().await?;
    transaction.execute(LOCK, &[]).await?;
    let cursor = transaction
        .query_opt(CURSOR, &[&spool])
        .await?
        .map(|row| (row.get::<_, i64>(0), row.get::<_, String>(1)));
    let read = read(&file, cursor)?;
    let mut stored = 0;
    for message in &read.messages {
        stored += put(&transaction, message).await?;
    }
    let offset = i64::try_from(read.offset).map_err(io::Error::other)?;
    transaction
        .execute(SET_CURSOR, &[&spool, &offset, &read.prefix_sha256])
        .await?;
    transaction.commit().await?;
    println!("lina-core: read {} lines, stored {stored} rows", read.lines);
    Ok(())
}

/// The complete lines after the cursor. The cursor is only a shortcut: unless the file still starts with the bytes
/// it hashed, the read starts at byte 0, and the stored digests keep a second read from storing anything twice.
fn read(file: &File, cursor: Option<(i64, String)>) -> Result<Spool, Error> {
    let mut reader = BufReader::new(file);
    let mut prefix = Sha256::new();
    let mut offset = 0;
    if let Some((at, expected)) = cursor {
        let at = at.unsigned_abs();
        let copied = io::copy(&mut (&mut reader).take(at), &mut prefix)?;
        if copied == at && format!("{:x}", prefix.clone().finalize()) == expected {
            offset = at;
        } else {
            reader.rewind()?;
            prefix = Sha256::new();
        }
    }
    let mut lines = 0;
    let mut messages = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        // A last line with no newline is still being written; the next run reads it.
        if !line.ends_with(b"\n") {
            break;
        }
        messages.extend(parse(&line, offset)?);
        prefix.update(&line);
        offset += line.len() as u64;
        lines += 1;
    }
    Ok(Spool {
        lines,
        offset,
        prefix_sha256: format!("{:x}", prefix.finalize()),
        messages,
    })
}

/// The messages of one line. The error names the offset and the rule, never any text of the line, which may hold
/// an unmasked secret.
fn parse(line: &[u8], offset: u64) -> Result<Vec<Kept>, Error> {
    let fail = |rule| Error::Spool { offset, rule };
    let event: Event = serde_json::from_slice(line).map_err(|_| {
        fail("an event is a JSON object with version, event_id and messages, each message an object with the \
              string fields source, room_id, native_id, uid, author_id, text, ts and ingest_path")
    })?;
    if event.version != 1 {
        return Err(fail("version must be 1"));
    }
    if event.event_id.len() != 32 || !event.event_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(fail("event_id must be 32 hex characters"));
    }
    event
        .messages
        .into_iter()
        .map(|message| kept(message, &event.event_id).map_err(fail))
        .collect()
}

fn kept(message: Message, event_id: &str) -> Result<Kept, &'static str> {
    let identity = Value::from(vec![
        message.source.as_str(),
        message.room_id.as_str(),
        message.native_id.as_str(),
    ]);
    if message.uid != format!("{:x}", Sha256::digest(identity.to_string())) {
        return Err("uid must be the sha256 of [source, room_id, native_id]");
    }
    if !SOURCES.contains(&message.source.as_str()) {
        return Err("source must be kakao, discord, line, imessage, mail or slack");
    }
    if !INGEST_PATHS.contains(&message.ingest_path.as_str()) {
        return Err("ingest_path must be archive, live or export");
    }
    let ts = DateTime::parse_from_rfc3339(&message.ts)
        .map_err(|_| "ts must be an ISO 8601 time with a time zone")?;
    let mut native = Map::new();
    for key in NATIVE_FIELDS {
        native.insert(key.to_owned(), message.field(key));
    }
    let link = match message.source.as_str() {
        "mail" => Some("display_url"),
        "slack" => Some("permalink"),
        _ => None,
    };
    if let Some((key, Value::String(url))) =
        link.and_then(|key| Some((key, message.rest.get(key)?)))
    {
        native.insert(key.to_owned(), Value::String(url.clone()));
    }
    let mut native = masked(Value::Object(native));
    native["platform"] = Value::from(message.source.as_str());
    let content = mask(&message.text);
    let author = mask(&format!("{}:{}", message.source, message.author_id));
    let conversation_id = mask(&format!("messages:{}:{}", message.source, message.room_id));
    let ts = isoformat(&ts);
    let digest = digest(&content, &author, &conversation_id, &ts, &native);
    native["event_id"] = Value::from(event_id);
    native["payload_sha256"] = Value::from(digest.as_str());
    Ok(Kept {
        uid: format!("messages:{}", message.uid),
        content,
        author,
        conversation_id,
        ts,
        native,
        digest,
        ingest_path: message.ingest_path,
    })
}

impl Message {
    fn field(&self, key: &str) -> Value {
        match key {
            "room_id" => Value::from(self.room_id.as_str()),
            "native_id" => Value::from(self.native_id.as_str()),
            "author_id" => Value::from(self.author_id.as_str()),
            "ingest_path" => Value::from(self.ingest_path.as_str()),
            _ => self.rest.get(key).cloned().unwrap_or(Value::Null),
        }
    }
}

/// A private key block is masked as read_file masks one, each line it touches; a secret as the person refiner finds
/// one; then the credentials of a URL as the Python intake masked them, last as there; a NUL is dropped, since no text
/// column holds it.
pub fn mask(text: &str) -> String {
    redact::url_credentials(&redact::file_content(&redact::key_blocks(text), true))
        .replace('\0', "")
}

/// Every string, keys included: an attachment's caption or link can hold a credential. `raw` is dropped at every
/// depth: it is the platform's whole payload.
fn masked(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(mask(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(masked).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(key, _)| key != "raw")
                .map(|(key, item)| (mask(&key), masked(item)))
                .collect(),
        ),
        other => other,
    }
}

/// The time as Python's datetime.isoformat() writes it: microseconds only when there are any, and the offset as
/// `+HH:MM`.
fn isoformat(ts: &DateTime<FixedOffset>) -> String {
    let micros = ts.nanosecond() / 1_000;
    let fraction = if micros == 0 {
        String::new()
    } else {
        format!(".{micros:06}")
    };
    let offset = ts.offset().local_minus_utc();
    let sign = if offset < 0 { '-' } else { '+' };
    let minutes = offset.unsigned_abs() / 60;
    format!(
        "{}{fraction}{sign}{:02}:{:02}",
        ts.format("%Y-%m-%dT%H:%M:%S"),
        minutes / 60,
        minutes % 60
    )
}

/// The version digest, byte for byte Python's: sha256 of the compact JSON of [content, author, conversation id,
/// ts, native] with sorted keys and non-ASCII kept. A store Python fed then sees no new version.
fn digest(content: &str, author: &str, conversation_id: &str, ts: &str, native: &Value) -> String {
    let mut payload = Value::from(vec![
        Value::from(content),
        Value::from(author),
        Value::from(conversation_id),
        Value::from(ts),
        native.clone(),
    ]);
    payload.sort_all_objects();
    format!("{:x}", Sha256::digest(payload.to_string()))
}

/// Stores one message; 1 when a row was written. A message whose base row holds another digest is a new version
/// under `<uid>#<first 16 hex of its digest>`.
async fn put(transaction: &Transaction<'_>, message: &Kept) -> Result<u64, Error> {
    let base: Option<Option<String>> = transaction
        .query_opt(BASE_DIGEST, &[&message.uid])
        .await?
        .map(|row| row.get(0));
    let uid = match base {
        Some(digest) if digest.as_deref() != Some(&message.digest) => {
            format!("{}#{}", message.uid, &message.digest[..16])
        }
        _ => message.uid.clone(),
    };
    let content_sha256 = format!("{:x}", Sha256::digest(&message.content));
    let written = transaction
        .execute(
            PUT,
            &[
                &uid,
                &message.content,
                &message.author,
                &message.conversation_id,
                &message.ts,
                &message.native,
                &content_sha256,
            ],
        )
        .await?;
    transaction
        .execute(PUT_HEAD, &[&message.uid, &uid, &message.ingest_path])
        .await?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::parse;

    /// The constant is Python's digest of this line: python3 replayed `_message` of hermes_cli/external_messages.py
    /// with json and hashlib on the same fields (no secret, so masking changes nothing):
    /// `ts = datetime.fromisoformat(m["ts"]).isoformat()`, `native` the _NATIVE_FIELDS plus `platform`, and
    /// `sha256(json.dumps([content, author, channel, ts, native], sort_keys=True, ensure_ascii=False,
    /// separators=(",", ":")).encode()).hexdigest()`.
    #[test]
    fn the_digest_is_pythons_byte_for_byte() {
        let line = r#"{"version":1,"event_id":"0000000000000000000000000000002a","ingested_at":"2026-03-04T05:06:08Z","messages":[{"source":"kakao","room_id":"room-7","native_id":"42","uid":"07551170f1cb57b1f3086cae7ec84d3fe6140cf5a924187b370aed7300a6d24f","account":"synthetic-account","room_name":"봄 소풍","author_id":"sora","author_name":"Sora Vale","ts":"2026-03-04T05:06:07.25+09:00","edited_ts":null,"deleted":0,"reply_to_uid":null,"thread_root_uid":null,"text":"내일 세 시에 \"회의실 B\"에서 봬요\n늦으면 연락할게요","attachments":[{"name":"plan.png","size":2048}],"raw":{"private":"never kept"},"ingest_path":"live","privacy_class":"private"}]}"#;
        let kept = parse(line.as_bytes(), 0).unwrap();
        assert_eq!(kept[0].digest, DIGEST);
    }

    const DIGEST: &str = "df6b808466fdcc81c8e8bff586691f78d565cb637dfe5cf1a3d1c1f9bd4b4bcf";
}
