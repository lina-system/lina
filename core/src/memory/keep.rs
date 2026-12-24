//! `lina-core keep <spool file>`: stores each external message of the collectors' append-only spool once in
//! the message store with idempotent cursors and message digests.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek};
use std::sync::LazyLock;

use chrono::{DateTime, FixedOffset, Timelike};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio_postgres::{Client, Transaction};

use crate::channels::backfill::Scan;
use crate::channels::intake::Earlier;
use crate::permissions::redact;
use crate::store::{self, StoreError};
use crate::talk::records;

#[derive(Debug, thiserror::Error)]
pub enum KeepError {
    #[error("the spool line at byte {offset} breaks a rule: {rule}")]
    Spool { offset: u64, rule: &'static str },
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Advisory lock serializing concurrent spool readers on collector UIDs and cursors.
const LOCK: &str = "SELECT pg_advisory_xact_lock(4210018)";
const CURSOR: &str =
    "SELECT byte_offset, prefix_sha256 FROM memory.external_message_cursors WHERE spool = $1";
const SET_CURSOR: &str = "INSERT INTO memory.external_message_cursors (spool, byte_offset, prefix_sha256)
     VALUES ($1, $2, $3)
     ON CONFLICT (spool) DO UPDATE SET byte_offset = EXCLUDED.byte_offset, prefix_sha256 = EXCLUDED.prefix_sha256";
/// An archive replay never takes the head back from live.
const PUT_HEAD: &str = "INSERT INTO memory.external_message_heads (uid, current_uid, ingest_path) VALUES ($1, $2, $3)
     ON CONFLICT (uid) DO UPDATE SET current_uid = EXCLUDED.current_uid, ingest_path = EXCLUDED.ingest_path
     WHERE NOT (external_message_heads.ingest_path = 'live' AND EXCLUDED.ingest_path = 'archive')
       AND (external_message_heads.current_uid, external_message_heads.ingest_path)
           IS DISTINCT FROM (EXCLUDED.current_uid, EXCLUDED.ingest_path)";

/// The current version of each stored message, unless the collector saw it deleted.
/// The head is looked up for each message: a join would read the whole history before `EARLIER` could stop at its limit.
static CURRENT: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT m.message_id, m.content, m.ts, m.native, m.native->>'platform' AS source,
            m.native->>'account' AS account
        FROM ({}) AS m
        WHERE m.uid = coalesce((SELECT h.current_uid FROM memory.external_message_heads AS h
                WHERE h.uid = split_part(m.uid, '#', 1)), split_part(m.uid, '#', 1))
            AND coalesce(m.native->>'deleted', '') NOT IN ('1', 'true')",
        records::STORED
    )
});
static EARLIER: LazyLock<String> = LazyLock::new(|| {
    format!(
        // One ordered read per name, so each stops at the limit instead of sorting the whole history.
        "SELECT e.* FROM unnest($2::text[]) AS own(name) CROSS JOIN LATERAL (
            SELECT c.message_id, c.ts, to_char(c.ts AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS sent,
            c.native->>'room_id' AS room, c.native->>'room_name' AS room_name, c.native->>'native_id' AS key,
            c.native->>'author_id' AS author,
            c.native->>'author_name' AS author_name, coalesce(c.content, '') AS body, c.native->'attachments' AS files
        FROM ({}) AS c
        WHERE c.source = $1 AND c.account = own.name AND c.ts <= $3 AND c.message_id > $4 AND c.message_id <= $5
            AND ($6::timestamptz IS NULL OR (c.ts, c.message_id) < ($6, $7::bigint))
        ORDER BY c.ts DESC, c.message_id DESC LIMIT $8) AS e
        ORDER BY e.ts DESC, e.message_id DESC LIMIT $8",
        *CURRENT
    )
});
static UNCLAIMED: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT c.source, c.account, count(*) FROM ({}) AS c
        WHERE c.source = ANY ($1) AND NOT EXISTS (
            SELECT FROM unnest($1::text[], $2::text[]) AS own(source, account)
            WHERE own.source = c.source AND own.account = c.account)
        GROUP BY c.source, c.account ORDER BY c.source, c.account",
        *CURRENT
    )
});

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
    // Key the cursor by canonical path so callers opening the same spool share one row.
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

/// The collector's name for an outside channel: the Mac's Messages are `imessage` there and `messages` in LINA Helper.
fn source_of(channel: &str) -> &str {
    match channel {
        "messages" => "imessage",
        other => other,
    }
}

/// The newest stored id. Waits for a running `keep`, whose rows have lower ids than some already seen.
pub(crate) async fn newest_stored(tx: &store::Transaction<'_>) -> Result<i64, StoreError> {
    tx.execute(LOCK, &[]).await?;
    Ok(tx.query_one(records::NEWEST_ID, &[]).await?.get(0))
}

/// The next stored messages of the scan's account from before it was connected, newest first.
pub(crate) async fn earlier(
    tx: &store::Transaction<'_>,
    scan: &Scan,
    take: i64,
) -> Result<Vec<Earlier>, StoreError> {
    let (at, id) = scan.place.unzip();
    let rows = tx
        .query(
            EARLIER.as_str(),
            &[
                &source_of(&scan.channel),
                &scan.names,
                &scan.read_since,
                &scan.through,
                &scan.upto,
                &at,
                &id,
                &take,
            ],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|r| Earlier {
            id: r.get(0),
            at: r.get(1),
            ts: r.get(2),
            room: r.get(3),
            room_name: r.get(4),
            key: r.get(5),
            sender: r.get(6),
            sender_name: r.get(7),
            text: r.get(8),
            attachments: r.get(9),
        })
        .collect())
}

/// How many stored messages of connected channels name no account the owner connected, by the collector's source and the
/// account they name, if any.
pub(crate) async fn unclaimed(
    tx: &store::Transaction<'_>,
    connected: Vec<(String, String)>,
) -> Result<Vec<(String, Option<String>, i64)>, StoreError> {
    let (sources, accounts): (Vec<_>, Vec<_>) = connected
        .iter()
        .map(|(channel, name)| (source_of(channel), name.as_str()))
        .unzip();
    let rows = tx.query(UNCLAIMED.as_str(), &[&sources, &accounts]).await?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect())
}

/// Complete lines after the cursor; rewinds to 0 if the prefix no longer matches.
fn read(file: &File, cursor: Option<(i64, String)>) -> Result<Spool, KeepError> {
    let mut reader = BufReader::new(file);
    let (mut prefix, mut offset) = (Sha256::new(), 0);
    if let Some((at, expected)) = cursor {
        let at = at.unsigned_abs();
        // sha2 0.11 hashers no longer implement `io::Write`, so the prefix is fed chunk by chunk.
        let (mut head, mut copied) = ((&mut reader).take(at), 0);
        loop {
            let chunk = head.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            prefix.update(chunk);
            let n = chunk.len();
            copied += n as u64;
            head.consume(n);
        }
        if copied == at && base16ct::lower::encode_string(&prefix.clone().finalize()) == expected {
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
        prefix_sha256: base16ct::lower::encode_string(&prefix.finalize()),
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
    if message.uid != base16ct::lower::encode_string(&Sha256::digest(identity.to_string())) {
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
        redact::stored(&message.text),
        redact::stored(&format!("{}:{}", message.source, message.author_id)),
        redact::stored(&format!("messages:{}:{}", message.source, message.room_id)),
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

/// Masks every string and key; drops `raw` at every depth (platform's whole payload).
fn masked(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact::stored(&text)),
        Value::Array(items) => Value::Array(items.into_iter().map(masked).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(k, _)| k != "raw")
                .map(|(k, v)| (redact::stored(&k), masked(v)))
                .collect(),
        ),
        other => other,
    }
}

/// ISO-8601 format matching stored spool digests: microseconds only when nonzero, offset as `+HH:MM`.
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

fn digest(content: &str, author: &str, conversation_id: &str, ts: &str, native: &Value) -> String {
    let mut payload = Value::from(vec![
        Value::from(content),
        Value::from(author),
        Value::from(conversation_id),
        Value::from(ts),
        native.clone(),
    ]);
    payload.sort_all_objects();
    base16ct::lower::encode_string(&Sha256::digest(payload.to_string()))
}

async fn put(transaction: &Transaction<'_>, m: &Kept) -> Result<u64, KeepError> {
    let base: Option<Option<String>> = transaction
        .query_opt(records::BASE_DIGEST, &[&m.uid])
        .await?
        .map(|r| r.get(0));
    let uid = match base {
        Some(d) if d.as_deref() != Some(&m.digest) => format!("{}#{}", m.uid, &m.digest[..16]),
        _ => m.uid.clone(),
    };
    let content_sha256 = base16ct::lower::encode_string(&Sha256::digest(&m.content));
    let written = transaction
        .execute(
            records::PUT_KEPT,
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

    #[test]
    fn the_digest_is_pythons_byte_for_byte() {
        let line = r#"{"version":1,"event_id":"0000000000000000000000000000002a","ingested_at":"2026-03-04T05:06:08Z","messages":[{"source":"kakao","room_id":"room-7","native_id":"42","uid":"07551170f1cb57b1f3086cae7ec84d3fe6140cf5a924187b370aed7300a6d24f","account":"synthetic-account","room_name":"봄 소풍","author_id":"sora","author_name":"Sora Vale","ts":"2026-03-04T05:06:07.25+09:00","edited_ts":null,"deleted":0,"reply_to_uid":null,"thread_root_uid":null,"text":"내일 세 시에 \"회의실 B\"에서 봬요\n늦으면 연락할게요","attachments":[{"name":"plan.png","size":2048}],"raw":{"private":"never kept"},"ingest_path":"live","privacy_class":"private"}]}"#;
        let kept = parse(line.as_bytes(), 0).unwrap();
        assert_eq!(kept[0].digest, DIGEST);
    }

    const DIGEST: &str = "df6b808466fdcc81c8e8bff586691f78d565cb637dfe5cf1a3d1c1f9bd4b4bcf";
}
