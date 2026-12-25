//! `lina-core keep channels <export file>` and `... leave-out <channel> <account> <room>` (lina#1468).

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::Hash;
use std::io::{BufRead, BufReader};
use std::time::SystemTime;

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::{Client, GenericClient, Statement, Transaction};

use super::IntakeError;
use crate::events;
use crate::memory::forget;
use crate::memory::impact::LOCK_GRAPH;
use crate::permissions::redact;

/// Serializes intake and roster ops so extract marks cannot skip lower ids committed after higher ones.
pub(crate) const LOCK: &str = "SELECT pg_advisory_xact_lock(4210019)";
const OWN: &str = "INSERT INTO channels.accounts (channel, key, read_since) VALUES ($1, $2, now())
     ON CONFLICT (channel, key) DO UPDATE SET read_since = COALESCE(accounts.read_since, EXCLUDED.read_since)
     RETURNING account_id";
const ACCOUNT: &str = "INSERT INTO channels.accounts (channel, key, name, phone, mail) VALUES ($1, $2, $3, $4, $5)
     ON CONFLICT (channel, key) DO UPDATE SET name = COALESCE(EXCLUDED.name, accounts.name),
         phone = COALESCE(EXCLUDED.phone, accounts.phone), mail = COALESCE(EXCLUDED.mail, accounts.mail)
     RETURNING account_id";
const ROOM: &str = "INSERT INTO channels.rooms (account_id, key, name) VALUES ($1, $2, $3)
     ON CONFLICT (account_id, key) DO UPDATE SET name = COALESCE(EXCLUDED.name, rooms.name)
         WHERE NOT rooms.left_out
     RETURNING room_id";
const MESSAGE: &str = "INSERT INTO channels.messages (room_id, key, sender, ts, text, attachments, live)
     VALUES ($1, $2, $3, $4::text::timestamptz, $5, $6, $4::text::timestamptz > (
         SELECT own.read_since FROM channels.rooms AS r JOIN channels.accounts AS own USING (account_id)
         WHERE r.room_id = $1))
     ON CONFLICT (room_id, key) DO UPDATE SET sender = EXCLUDED.sender, ts = EXCLUDED.ts, text = EXCLUDED.text,
         attachments = EXCLUDED.attachments
     WHERE (messages.sender, messages.ts, messages.text, messages.attachments)
         IS DISTINCT FROM (EXCLUDED.sender, EXCLUDED.ts, EXCLUDED.text, EXCLUDED.attachments)";
/// An imported message fills a missing name and never replaces what is stored: a later message told it.
const HISTORY_ACCOUNT: &str = "INSERT INTO channels.accounts (channel, key, name, phone, mail) VALUES ($1, $2, $3, $4, $5)
     ON CONFLICT (channel, key) DO UPDATE SET name = COALESCE(accounts.name, EXCLUDED.name),
         phone = COALESCE(accounts.phone, EXCLUDED.phone), mail = COALESCE(accounts.mail, EXCLUDED.mail)
     RETURNING account_id";
const HISTORY_ROOM: &str = "INSERT INTO channels.rooms (account_id, key, name) VALUES ($1, $2, $3)
     ON CONFLICT (account_id, key) DO UPDATE SET name = COALESCE(rooms.name, EXCLUDED.name)
         WHERE NOT rooms.left_out
     RETURNING room_id";
const HISTORY_MESSAGE: &str = "INSERT INTO channels.messages (room_id, key, sender, ts, text, attachments, live)
     VALUES ($1, $2, $3, $4::text::timestamptz, $5, $6, false) ON CONFLICT (room_id, key) DO NOTHING";
const LEFT_OUT: &str = "SELECT key FROM channels.rooms WHERE account_id = $1 AND left_out";
const LEAVE_OUT: &str =
    "UPDATE channels.rooms AS r SET left_out = true FROM channels.accounts AS own
     WHERE own.account_id = r.account_id AND own.channel = $1 AND own.key = $2 AND r.key = $3
     RETURNING r.room_id";
const LEFT_OUT_ROOMS: &str = "SELECT own.key, r.key FROM channels.rooms AS r
     JOIN channels.accounts AS own USING (account_id) WHERE own.channel = $1 AND r.left_out ORDER BY 1, 2";
const LOCK_ROOM: &str =
    "SELECT FROM channels.messages AS m JOIN channels.rooms AS r USING (room_id)
     JOIN channels.accounts AS own USING (account_id)
     WHERE own.channel = $1 AND own.key = $2 AND r.key = $3 ORDER BY m.message_id FOR UPDATE OF m";
const FORGET: &str = "DELETE FROM channels.messages WHERE room_id = $1";
/// Every room the owner left out, by the channel's own keys.
const ALL_LEFT_OUT: &str = "SELECT own.channel, own.key, r.key FROM channels.rooms AS r
     JOIN channels.accounts AS own USING (account_id) WHERE r.left_out ORDER BY 1, 2, 3";
const ROOMS: &str = "SELECT own.channel, own.key, r.key, r.room_id FROM channels.rooms AS r
     JOIN channels.accounts AS own USING (account_id) WHERE r.room_id = ANY ($1)";
const ROOM_ID: &str = "WITH own AS (
         INSERT INTO channels.accounts (channel, key) VALUES ($1, $2)
         ON CONFLICT (channel, key) DO UPDATE SET key = EXCLUDED.key RETURNING account_id)
     INSERT INTO channels.rooms (account_id, key) SELECT account_id, $3 FROM own
     ON CONFLICT (account_id, key) DO UPDATE SET key = EXCLUDED.key RETURNING room_id, left_out";
const STORED: &str = "SELECT 'chan:' || message_id FROM channels.messages
     WHERE 'chan:' || message_id = $1 OR (room_id = $2 AND key = $3)";

/// A room by the channel's own keys, which name the same room in every copy of the store.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct Room {
    pub channel: String,
    pub account: String,
    pub room: String,
}

impl Room {
    fn of(row: &tokio_postgres::Row) -> Self {
        Self {
            channel: row.get(0),
            account: row.get(1),
            room: row.get(2),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelAttachment {
    pub name: String,
    pub kind: String,
}

pub type ExportAttachment = ChannelAttachment;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelMessage {
    pub channel: String,
    pub account: String,
    pub room: String,
    pub room_name: Option<String>,
    pub id: String,
    pub sender: String,
    pub sender_name: Option<String>,
    pub sender_phone: Option<String>,
    pub sender_mail: Option<String>,
    pub ts: String,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<ChannelAttachment>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExportLine {
    pub channel: String,
    pub account: String,
    pub room: String,
    pub room_name: Option<String>,
    pub id: String,
    pub sender: String,
    pub sender_name: Option<String>,
    pub sender_phone: Option<String>,
    pub sender_mail: Option<String>,
    pub ts: String,
    pub text: String,
    pub attachments: Option<Vec<ExportAttachment>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeepResult {
    pub read: usize,
    pub wrote: u64,
}

type Details<const N: usize> = [Option<String>; N];

struct Message {
    own: (String, String),
    sender: (String, String, Details<3>),
    room: String,
    room_name: Details<1>,
    key: String,
    ts: String,
    text: String,
    attachments: Value,
}

/// A message the collector stored, already masked, from before its account was connected.
pub(crate) struct Earlier {
    pub id: i64,
    pub at: SystemTime,
    pub ts: String,
    pub room: Option<String>,
    pub room_name: Option<String>,
    pub key: Option<String>,
    pub sender: Option<String>,
    pub sender_name: Option<String>,
    pub text: String,
    pub attachments: Option<Value>,
}

pub(super) struct Intake<'a> {
    tx: &'a Transaction<'a>,
    own: Statement,
    account: Statement,
    room: Statement,
    message: Statement,
    /// Separate from `accounts` so an account seen first as a sender still gets `read_since` when seen as own.
    owns: HashMap<(String, String), i64>,
    accounts: HashMap<(String, String), (i64, Details<3>)>,
    rooms: HashMap<(i64, String), (i64, Details<1>)>,
}

pub async fn keep(client: &mut Client, path: &str) -> Result<(), IntakeError> {
    let reader = BufReader::new(File::open(path)?);
    let mut lines = Vec::new();
    for (index, raw) in reader.lines().enumerate() {
        let parsed: ExportLine = serde_json::from_str(&raw?).map_err(|_| IntakeError::Export {
            line: index + 1,
            rule: LINE_SHAPE,
        })?;
        lines.push(parsed);
    }
    let result = keep_batch(client, &lines).await?;
    println!(
        "lina-core: read {} messages, wrote {} rows",
        result.read, result.wrote
    );
    Ok(())
}

/// Validates, masks, and atomically stores a batch of channel export lines under `LOCK`.
pub async fn keep_batch(
    client: &mut Client,
    lines: &[ExportLine],
) -> Result<KeepResult, IntakeError> {
    if lines.is_empty() {
        return Ok(KeepResult { read: 0, wrote: 0 });
    }
    let mut messages = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let message = validate_raw(line.as_raw()).map_err(|rule| IntakeError::Export {
            line: index + 1,
            rule,
        })?;
        messages.push(message);
    }
    let tx = client.transaction().await?;
    tx.execute(LOCK, &[]).await?;
    let mut intake = Intake::open(&tx).await?;
    let mut wrote = 0;
    for message in messages {
        wrote += intake.put(message).await?;
    }
    tx.commit().await?;
    Ok(KeepResult {
        read: lines.len(),
        wrote,
    })
}

/// Atomically validates, masks, and upserts a batch of channel messages into `channels.*`.
pub async fn ingest(client: &mut Client, messages: &[ChannelMessage]) -> Result<u64, IntakeError> {
    if messages.is_empty() {
        return Ok(0);
    }
    let tx = client.transaction().await?;
    tx.execute(LOCK, &[]).await?;
    let mut intake = Intake::open(&tx).await?;
    let mut wrote = 0;
    for (index, msg) in messages.iter().enumerate() {
        let message = validate_raw(msg.as_raw()).map_err(|rule| IntakeError::Export {
            line: index + 1,
            rule,
        })?;
        wrote += intake.put(message).await?;
    }
    tx.commit().await?;
    Ok(wrote)
}

/// Every room the owner left out, of every account.
pub(crate) async fn all_left_out(tx: &Transaction<'_>) -> Result<Vec<Room>, tokio_postgres::Error> {
    let rows = tx.query(ALL_LEFT_OUT, &[]).await?;
    Ok(rows.iter().map(Room::of).collect())
}

/// The rooms of these ids.
pub(crate) async fn rooms(
    tx: &Transaction<'_>,
    ids: &[i64],
) -> Result<HashMap<i64, Room>, tokio_postgres::Error> {
    let rows = tx.query(ROOMS, &[&ids]).await?;
    Ok(rows.iter().map(|r| (r.get(3), Room::of(r))).collect())
}

/// The stored messages that `target`, a `chan:<id>`, or the messenger's own `key` in a room names, each as `chan:<id>`.
pub(crate) async fn stored(
    tx: &Transaction<'_>,
    target: &str,
    room: Option<i64>,
    key: &str,
) -> Result<Vec<String>, tokio_postgres::Error> {
    let rows = tx.query(STORED, &[&target, &room, &key]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

async fn room(tx: &Transaction<'_>, at: &Room) -> Result<(i64, bool), tokio_postgres::Error> {
    let row = tx
        .query_one(ROOM_ID, &[&at.channel, &at.account, &at.room])
        .await?;
    Ok((row.get(0), row.get(1)))
}

/// The id a room has in this store. A room it has not read yet gets its row now.
pub(crate) async fn room_id(tx: &Transaction<'_>, at: &Room) -> Result<i64, tokio_postgres::Error> {
    Ok(room(tx, at).await?.0)
}

/// Leaves `at` out of a restored store whose backup predates that choice, also when the store has not read the room
/// yet. Answers whether it was still read.
pub(crate) async fn leave_out_again(
    tx: &Transaction<'_>,
    at: &Room,
) -> Result<bool, tokio_postgres::Error> {
    let (id, left_out) = room(tx, at).await?;
    if !left_out {
        tx.execute(LEAVE_OUT, &[&at.channel, &at.account, &at.room])
            .await?;
        tx.execute(FORGET, &[&id]).await?;
    }
    Ok(!left_out)
}

pub async fn leave_out(
    client: &mut Client,
    channel: &str,
    account: &str,
    room: &str,
) -> Result<(), IntakeError> {
    let [channel, account, room] = [channel, account, room].map(redact::stored);
    let tx = client.transaction().await?;
    // The order of a forget: its own lock, intake, the messages, events, the graph. A message that goes can take a line along,
    // which asks for the forget lock, and the replies linked to it, whose event needs the events lock (lina#1595).
    tx.execute(forget::LOCK, &[]).await?;
    tx.execute(LOCK, &[]).await?;
    tx.execute(LOCK_ROOM, &[&channel, &account, &room]).await?;
    tx.execute(events::LOCK, &[]).await?;
    tx.execute(LOCK_GRAPH, &[]).await?;
    let Some(left) = tx
        .query_opt(LEAVE_OUT, &[&channel, &account, &room])
        .await?
    else {
        return Err(IntakeError::NoRoom {
            channel,
            account,
            room,
        });
    };
    let forgot = tx.execute(FORGET, &[&left.get::<_, i64>(0)]).await?;
    tx.commit().await?;
    println!("lina-core: left out room {room}, forgot {forgot} messages");
    Ok(())
}

/// The account and key of each room of `channel` the owner left out.
pub async fn left_out_rooms(
    client: &Client,
    channel: &str,
) -> Result<Vec<(String, String)>, tokio_postgres::Error> {
    let rows = client.query(LEFT_OUT_ROOMS, &[&channel]).await?;
    Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
}

const LINE_SHAPE: &str = "a line is a JSON object with the string fields channel, account, room, id, sender, ts and text; \
     room_name, sender_name, sender_phone and sender_mail are strings when given, and attachments an array of \
     objects with the string fields name and kind";

struct RawMessage<'a> {
    channel: &'a str,
    account: &'a str,
    room: &'a str,
    room_name: Option<&'a str>,
    id: &'a str,
    sender: &'a str,
    sender_name: Option<&'a str>,
    sender_phone: Option<&'a str>,
    sender_mail: Option<&'a str>,
    ts: &'a str,
    text: &'a str,
    attachments: &'a [ChannelAttachment],
}

impl ChannelMessage {
    fn as_raw(&self) -> RawMessage<'_> {
        RawMessage {
            channel: &self.channel,
            account: &self.account,
            room: &self.room,
            room_name: self.room_name.as_deref(),
            id: &self.id,
            sender: &self.sender,
            sender_name: self.sender_name.as_deref(),
            sender_phone: self.sender_phone.as_deref(),
            sender_mail: self.sender_mail.as_deref(),
            ts: &self.ts,
            text: &self.text,
            attachments: &self.attachments,
        }
    }
}

impl ExportLine {
    fn as_raw(&self) -> RawMessage<'_> {
        RawMessage {
            channel: &self.channel,
            account: &self.account,
            room: &self.room,
            room_name: self.room_name.as_deref(),
            id: &self.id,
            sender: &self.sender,
            sender_name: self.sender_name.as_deref(),
            sender_phone: self.sender_phone.as_deref(),
            sender_mail: self.sender_mail.as_deref(),
            ts: &self.ts,
            text: &self.text,
            attachments: self.attachments.as_deref().unwrap_or_default(),
        }
    }
}

/// Validates and masks one channel message; errors carry only the rule, never unmasked text.
fn validate_raw(line: RawMessage<'_>) -> Result<Message, &'static str> {
    let ts = DateTime::parse_from_rfc3339(line.ts)
        .map_err(|_| "ts must be an RFC 3339 time with a time zone")?;
    let channel = filled(line.channel, "channel must not be empty")?;
    let own = (
        channel.clone(),
        filled(line.account, "account must not be empty")?,
    );
    let sender = (
        channel,
        filled(line.sender, "sender must not be empty")?,
        [line.sender_name, line.sender_phone, line.sender_mail].map(|v| v.map(redact::stored)),
    );
    let attachments = line
        .attachments
        .iter()
        .map(|a| json!({"name": redact::stored(&a.name), "kind": redact::stored(&a.kind)}))
        .collect();
    Ok(Message {
        own,
        sender,
        room: filled(line.room, "room must not be empty")?,
        room_name: [line.room_name.map(redact::stored)],
        key: filled(line.id, "id must not be empty")?,
        ts: ts.to_rfc3339(),
        text: redact::stored(line.text),
        attachments: Value::Array(attachments),
    })
}

/// The rooms of an account the owner left out, by key.
pub(crate) async fn left_out(
    client: &impl GenericClient,
    account: i64,
) -> Result<HashSet<String>, tokio_postgres::Error> {
    let rows = client.query(LEFT_OUT, &[&account]).await?;
    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

/// The name and kind of each attachment; a collector's other fields stay in its own record.
fn kept_attachments(stored: Option<Value>) -> Value {
    let Some(Value::Array(items)) = stored else {
        return json!([]);
    };
    let first = |item: &Value, keys: &[&str], or: &str| {
        keys.iter()
            .find_map(|k| item[k].as_str().filter(|v| !v.is_empty()))
            .unwrap_or(or)
            .to_owned()
    };
    items
        .iter()
        .map(|item| {
            json!({
                "name": first(item, &["name", "filename", "title"], "unnamed"),
                "kind": first(item, &["kind", "mime_type", "mimetype", "type"], "file"),
            })
        })
        .collect()
}

fn filled(value: &str, rule: &'static str) -> Result<String, &'static str> {
    Some(redact::stored(value))
        .filter(|v| !v.is_empty())
        .ok_or(rule)
}

impl<'a> Intake<'a> {
    async fn open(tx: &'a Transaction<'a>) -> Result<Self, IntakeError> {
        Self::with(tx, ACCOUNT, ROOM, MESSAGE).await
    }

    pub(super) async fn history(tx: &'a Transaction<'a>) -> Result<Self, IntakeError> {
        Self::with(tx, HISTORY_ACCOUNT, HISTORY_ROOM, HISTORY_MESSAGE).await
    }

    async fn with(
        tx: &'a Transaction<'a>,
        account: &str,
        room: &str,
        message: &str,
    ) -> Result<Self, IntakeError> {
        Ok(Self {
            own: tx.prepare(OWN).await?,
            account: tx.prepare(account).await?,
            room: tx.prepare(room).await?,
            message: tx.prepare(message).await?,
            tx,
            owns: HashMap::new(),
            accounts: HashMap::new(),
            rooms: HashMap::new(),
        })
    }

    async fn put(&mut self, m: Message) -> Result<u64, IntakeError> {
        let own = self.own(m.own).await?;
        self.put_in(
            own,
            m.sender,
            (m.room, m.room_name),
            (m.key, m.ts, m.text, m.attachments),
        )
        .await
    }

    /// Rows written for an earlier message of `own`, or none when a field the store requires is missing.
    pub(super) async fn earlier(
        &mut self,
        own: i64,
        channel: &str,
        m: Earlier,
    ) -> Result<Option<u64>, IntakeError> {
        let given = |value: Option<String>| value.filter(|v| !v.is_empty());
        let (Some(room), Some(key), Some(sender)) = (given(m.room), given(m.key), given(m.sender))
        else {
            return Ok(None);
        };
        let sender = (
            channel.to_owned(),
            sender,
            [given(m.sender_name), None, None],
        );
        let attachments = kept_attachments(m.attachments);
        self.put_in(
            own,
            sender,
            (room, [given(m.room_name)]),
            (key, m.ts, m.text, attachments),
        )
        .await
        .map(Some)
    }

    async fn put_in(
        &mut self,
        own: i64,
        sender: (String, String, Details<3>),
        (room, room_name): (String, Details<1>),
        (key, ts, text, attachments): (String, String, String, Value),
    ) -> Result<u64, IntakeError> {
        // Room before sender so a left-out room writes no sender account.
        let Some(room) = self.room(own, room, room_name).await? else {
            return Ok(0);
        };
        let sender = self.account(sender).await?;
        let args: &[&(dyn tokio_postgres::types::ToSql + Sync)] =
            &[&room, &key, &sender, &ts, &text, &attachments];
        Ok(self.tx.execute(&self.message, args).await?)
    }

    async fn own(&mut self, row: (String, String)) -> Result<i64, IntakeError> {
        if let Some(id) = self.owns.get(&row) {
            return Ok(*id);
        }
        let id = self
            .tx
            .query_one(&self.own, &[&row.0, &row.1])
            .await?
            .get(0);
        self.owns.insert(row, id);
        Ok(id)
    }

    async fn account(
        &mut self,
        (channel, key, details): (String, String, Details<3>),
    ) -> Result<i64, IntakeError> {
        let row = (channel, key);
        if let Some((id, known)) = self.accounts.get(&row)
            && holds(known, &details)
        {
            return Ok(*id);
        }
        let [name, phone, mail] = &details;
        let id = self
            .tx
            .query_one(&self.account, &[&row.0, &row.1, name, phone, mail])
            .await?
            .get(0);
        remember(&mut self.accounts, row, id, details);
        Ok(id)
    }

    async fn room(
        &mut self,
        own: i64,
        key: String,
        name: Details<1>,
    ) -> Result<Option<i64>, IntakeError> {
        let row = (own, key);
        if let Some((id, known)) = self.rooms.get(&row)
            && holds(known, &name)
        {
            return Ok(Some(*id));
        }
        let Some(stored) = self
            .tx
            .query_opt(&self.room, &[&row.0, &row.1, &name[0]])
            .await?
        else {
            return Ok(None);
        };
        let id = stored.get(0);
        remember(&mut self.rooms, row, id, name);
        Ok(Some(id))
    }
}

fn holds<const N: usize>(known: &Details<N>, given: &Details<N>) -> bool {
    given.iter().zip(known).all(|(g, k)| g.is_none() || g == k)
}

fn remember<K: Eq + Hash, const N: usize>(
    rows: &mut HashMap<K, (i64, Details<N>)>,
    row: K,
    id: i64,
    given: Details<N>,
) {
    let (_, known) = rows
        .entry(row)
        .or_insert_with(|| (id, std::array::from_fn(|_| None)));
    for (k, g) in known.iter_mut().zip(given) {
        if g.is_some() {
            *k = g;
        }
    }
}
