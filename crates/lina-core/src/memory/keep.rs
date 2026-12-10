//! `lina-core keep <spool file>`: stores each external message of the collectors' append-only spool once in
//! talk.messages. Checks, digest, and row shape match hermes_cli/external_messages.py so Python-fed stores duplicate nothing.

pub mod channels;
pub mod passes;

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek};

use chrono::{DateTime, FixedOffset, Timelike};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, Transaction};

use crate::permissions::redact;

#[derive(Debug, thiserror::Error)]
pub enum KeepError {
    #[error("the spool line at byte {offset} breaks a rule: {rule}")]
    Spool { offset: u64, rule: &'static str },
    #[error("line {line} of the export breaks a rule: {rule}")]
    Export { line: usize, rule: &'static str },
    #[error("no stored room {room} is read through the account {account} of channel {channel}")]
    NoRoom {
        channel: String,
        account: String,
        room: String,
    },
    #[error("{0}")]
    Pass(String),
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Python's lock, so the two readers never interleave on global collector uids and heads.
const LOCK: &str = "SELECT pg_advisory_xact_lock(4210018)";
const CURSOR: &str =
    "SELECT byte_offset, prefix_sha256 FROM memory.external_message_cursors WHERE spool = $1";
const SET_CURSOR: &str = "INSERT INTO memory.external_message_cursors (spool, byte_offset, prefix_sha256)
     VALUES ($1, $2, $3)
     ON CONFLICT (spool) DO UPDATE SET byte_offset = EXCLUDED.byte_offset, prefix_sha256 = EXCLUDED.prefix_sha256";
const BASE_DIGEST: &str = "SELECT native->>'payload_sha256' FROM talk.messages WHERE uid = $1";
const PUT: &str = "INSERT INTO talk.messages
         (uid, source, agent_id, scope, role, content, author, conversation_id, ts, native, content_sha256)
     VALUES ($1, 'messages', NULL, 'agents', 'user', $2, $3, $4, $5::text::timestamptz, $6, $7)
     ON CONFLICT (uid) DO NOTHING";
/// An archive replay never takes the head back from live.
const PUT_HEAD: &str = "INSERT INTO memory.external_message_heads (uid, current_uid, ingest_path) VALUES ($1, $2, $3)
     ON CONFLICT (uid) DO UPDATE SET current_uid = EXCLUDED.current_uid, ingest_path = EXCLUDED.ingest_path
     WHERE NOT (external_message_heads.ingest_path = 'live' AND EXCLUDED.ingest_path = 'archive')
       AND (external_message_heads.current_uid, external_message_heads.ingest_path)
           IS DISTINCT FROM (EXCLUDED.current_uid, EXCLUDED.ingest_path)";

const SOURCES: [&str; 6] = ["kakao", "discord", "line", "imessage", "mail", "slack"];
const INGEST_PATHS: [&str; 3] = ["archive", "live", "export"];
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

struct Kept {
    uid: String,
    content: String,
    author: String,
    conversation_id: String,
    ts: String,
    native: Value,
    digest: String,
    ingest_path: String,
}

struct Spool {
    lines: u64,
    offset: u64,
    prefix_sha256: String,
    messages: Vec<Kept>,
}

pub async fn keep(client: &mut Client, path: &str) -> Result<(), KeepError> {
    // Python keys the cursor by canonical path, so both readers share one row.
    let path = fs::canonicalize(path)?;
    let spool = path.to_string_lossy().into_owned();
    // Shared lock avoids reading a half-written line while the collector appends.
    let file = File::open(&path)?;
    file.lock_shared()?;
    let transaction = client.transaction().await?;
    transaction.execute(LOCK, &[]).await?;
    let cursor = transaction
        .query_opt(CURSOR, &[&spool])
        .await?
        .map(|r| (r.get::<_, i64>(0), r.get::<_, String>(1)));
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

/// Complete lines after the cursor; rewinds to 0 if the prefix no longer matches.
fn read(file: &File, cursor: Option<(i64, String)>) -> Result<Spool, KeepError> {
    let mut reader = BufReader::new(file);
    let (mut prefix, mut offset) = (Sha256::new(), 0);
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
    let (mut lines, mut messages, mut line) = (0, Vec::new(), Vec::new());
    loop {
        line.clear();
        reader.read_until(b'\n', &mut line)?;
        // Incomplete trailing line is still being written; leave it for the next run.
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

/// Parses one spool line; errors name only offset and rule, never unmasked line text.
fn parse(line: &[u8], offset: u64) -> Result<Vec<Kept>, KeepError> {
    let fail = |rule| KeepError::Spool { offset, rule };
    let event: Event = serde_json::from_slice(line).map_err(|_| {
        fail("an event is a JSON object with version, event_id and messages, each message an object with the \
              string fields source, room_id, native_id, uid, author_id, text, ts and ingest_path")
    })?;
    if event.version != 1 {
        return Err(fail("version must be 1"));
    }
    if event.event_id.len() != 32 || !event.event_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(fail("event_id must be 32 hex characters"));
    }
    event
        .messages
        .into_iter()
        .map(|m| kept(m, &event.event_id).map_err(fail))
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
        let val = match key {
            "room_id" => Value::from(message.room_id.as_str()),
            "native_id" => Value::from(message.native_id.as_str()),
            "author_id" => Value::from(message.author_id.as_str()),
            "ingest_path" => Value::from(message.ingest_path.as_str()),
            _ => message.rest.get(key).cloned().unwrap_or(Value::Null),
        };
        native.insert(key.to_owned(), val);
    }
    let link = match message.source.as_str() {
        "mail" => Some("display_url"),
        "slack" => Some("permalink"),
        _ => None,
    };
    if let Some((key, Value::String(url))) = link.and_then(|k| Some((k, message.rest.get(k)?))) {
        native.insert(key.to_owned(), Value::String(url.clone()));
    }
    let mut native = masked(Value::Object(native));
    native["platform"] = Value::from(message.source.as_str());
    let (content, author, conversation_id, ts) = (
        mask(&message.text),
        mask(&format!("{}:{}", message.source, message.author_id)),
        mask(&format!("messages:{}:{}", message.source, message.room_id)),
        isoformat(&ts),
    );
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

/// Masks key blocks, file secrets, and URL credentials in Python-intake order; strips NUL for Postgres text.
pub(super) fn mask(text: &str) -> String {
    redact::url_credentials(&redact::file_content(&redact::key_blocks(text), true))
        .replace('\0', "")
}

/// Masks every string and key; drops `raw` at every depth (platform's whole payload).
fn masked(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(mask(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(masked).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(k, _)| k != "raw")
                .map(|(k, v)| (mask(&k), masked(v)))
                .collect(),
        ),
        other => other,
    }
}

/// Python `datetime.isoformat()` format: microseconds only when nonzero, offset as `+HH:MM`.
fn isoformat(ts: &DateTime<FixedOffset>) -> String {
    let micros = ts.nanosecond() / 1_000;
    let fraction = if micros != 0 {
        format!(".{micros:06}")
    } else {
        String::new()
    };
    let offset = ts.offset().local_minus_utc();
    let sign = if offset < 0 { '-' } else { '+' };
    let mins = offset.unsigned_abs() / 60;
    format!(
        "{}{fraction}{sign}{:02}:{:02}",
        ts.format("%Y-%m-%dT%H:%M:%S"),
        mins / 60,
        mins % 60
    )
}

/// Python-identical sha256 of compact JSON `[content, author, conversation_id, ts, native]` with sorted keys.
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

async fn put(transaction: &Transaction<'_>, m: &Kept) -> Result<u64, KeepError> {
    let base: Option<Option<String>> = transaction
        .query_opt(BASE_DIGEST, &[&m.uid])
        .await?
        .map(|r| r.get(0));
    let uid = match base {
        Some(d) if d.as_deref() != Some(&m.digest) => format!("{}#{}", m.uid, &m.digest[..16]),
        _ => m.uid.clone(),
    };
    let content_sha256 = format!("{:x}", Sha256::digest(&m.content));
    let written = transaction
        .execute(
            PUT,
            &[
                &uid,
                &m.content,
                &m.author,
                &m.conversation_id,
                &m.ts,
                &m.native,
                &content_sha256,
            ],
        )
        .await?;
    transaction
        .execute(PUT_HEAD, &[&m.uid, &uid, &m.ingest_path])
        .await?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::parse;

    /// Matches Python's `_message` digest in hermes_cli/external_messages.py.
    #[test]
    fn the_digest_is_pythons_byte_for_byte() {
        let line = r#"{"version":1,"event_id":"0000000000000000000000000000002a","ingested_at":"2026-03-04T05:06:08Z","messages":[{"source":"kakao","room_id":"room-7","native_id":"42","uid":"07551170f1cb57b1f3086cae7ec84d3fe6140cf5a924187b370aed7300a6d24f","account":"synthetic-account","room_name":"봄 소풍","author_id":"sora","author_name":"Sora Vale","ts":"2026-03-04T05:06:07.25+09:00","edited_ts":null,"deleted":0,"reply_to_uid":null,"thread_root_uid":null,"text":"내일 세 시에 \"회의실 B\"에서 봬요\n늦으면 연락할게요","attachments":[{"name":"plan.png","size":2048}],"raw":{"private":"never kept"},"ingest_path":"live","privacy_class":"private"}]}"#;
        let kept = parse(line.as_bytes(), 0).unwrap();
        assert_eq!(kept[0].digest, DIGEST);
    }

    const DIGEST: &str = "df6b808466fdcc81c8e8bff586691f78d565cb637dfe5cf1a3d1c1f9bd4b4bcf";
}
