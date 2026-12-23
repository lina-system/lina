//! `lina-core keep channels <export file>` and `... leave-out <channel> <account> <room>` (lina#1468).

use std::collections::HashMap;
use std::fs::File;
use std::hash::Hash;
use std::io::{BufRead, BufReader};

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_postgres::{Client, Statement, Transaction};

use super::KeepError;
use crate::permissions::redact;

/// Serializes intake and roster ops so extract marks cannot skip lower ids committed after higher ones.
pub(in crate::memory) const LOCK: &str = "SELECT pg_advisory_xact_lock(4210019)";
const OWN: &str = "INSERT INTO memory.channel_accounts (channel, key, read_since) VALUES ($1, $2, now())
     ON CONFLICT (channel, key) DO UPDATE SET read_since = COALESCE(channel_accounts.read_since, EXCLUDED.read_since)
     RETURNING account_id";
const ACCOUNT: &str = "INSERT INTO memory.channel_accounts (channel, key, name, phone, mail) VALUES ($1, $2, $3, $4, $5)
     ON CONFLICT (channel, key) DO UPDATE SET name = COALESCE(EXCLUDED.name, channel_accounts.name),
         phone = COALESCE(EXCLUDED.phone, channel_accounts.phone), mail = COALESCE(EXCLUDED.mail, channel_accounts.mail)
     RETURNING account_id";
const ROOM: &str = "INSERT INTO memory.channel_rooms (account_id, key, name) VALUES ($1, $2, $3)
     ON CONFLICT (account_id, key) DO UPDATE SET name = COALESCE(EXCLUDED.name, channel_rooms.name)
         WHERE NOT channel_rooms.left_out
     RETURNING room_id";
const MESSAGE: &str = "INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, attachments, live)
     VALUES ($1, $2, $3, $4::text::timestamptz, $5, $6, $4::text::timestamptz > (
         SELECT own.read_since FROM memory.channel_rooms AS r JOIN memory.channel_accounts AS own USING (account_id)
         WHERE r.room_id = $1))
     ON CONFLICT (room_id, key) DO UPDATE SET sender = EXCLUDED.sender, ts = EXCLUDED.ts, text = EXCLUDED.text,
         attachments = EXCLUDED.attachments
     WHERE (channel_messages.sender, channel_messages.ts, channel_messages.text, channel_messages.attachments)
         IS DISTINCT FROM (EXCLUDED.sender, EXCLUDED.ts, EXCLUDED.text, EXCLUDED.attachments)";
const LEAVE_OUT: &str =
    "UPDATE memory.channel_rooms AS r SET left_out = true FROM memory.channel_accounts AS own
     WHERE own.account_id = r.account_id AND own.channel = $1 AND own.key = $2 AND r.key = $3
     RETURNING r.room_id";
const FORGET: &str = "DELETE FROM memory.channel_messages WHERE room_id = $1";
const LEFT_OUT: &str = "SELECT own.channel, own.key, r.key FROM memory.channel_rooms AS r
     JOIN memory.channel_accounts AS own USING (account_id) WHERE r.left_out ORDER BY 1, 2, 3";
const ROOM_ID: &str = "WITH own AS (
         INSERT INTO memory.channel_accounts (channel, key) VALUES ($1, $2)
         ON CONFLICT (channel, key) DO UPDATE SET key = EXCLUDED.key RETURNING account_id)
     INSERT INTO memory.channel_rooms (account_id, key) SELECT account_id, $3 FROM own
     ON CONFLICT (account_id, key) DO UPDATE SET key = EXCLUDED.key RETURNING room_id, left_out";

/// A room by the channel's own keys, which name the same room in every copy of the store.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
pub struct Room {
    pub channel: String,
    pub account: String,
    pub room: String,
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

struct Intake<'a> {
    tx: Transaction<'a>,
    own: Statement,
    account: Statement,
    room: Statement,
    message: Statement,
    /// Separate from `accounts` so an account seen first as a sender still gets `read_since` when seen as own.
    owns: HashMap<(String, String), i64>,
    accounts: HashMap<(String, String), (i64, Details<3>)>,
    rooms: HashMap<(i64, String), (i64, Details<1>)>,
}

pub async fn keep(client: &mut Client, path: &str) -> Result<(), KeepError> {
    let reader = BufReader::new(File::open(path)?);
    let mut lines = Vec::new();
    for (index, raw) in reader.lines().enumerate() {
        let parsed: ExportLine = serde_json::from_str(&raw?).map_err(|_| KeepError::Export {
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
) -> Result<KeepResult, KeepError> {
    if lines.is_empty() {
        return Ok(KeepResult { read: 0, wrote: 0 });
    }
    let mut messages = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        let message = validate_raw(line.as_raw()).map_err(|rule| KeepError::Export {
            line: index + 1,
            rule,
        })?;
        messages.push(message);
    }
    let mut intake = Intake::open(client).await?;
    let mut wrote = 0;
    for message in messages {
        wrote += intake.put(message).await?;
    }
    intake.tx.commit().await?;
    Ok(KeepResult {
        read: lines.len(),
        wrote,
    })
}

/// Atomically validates, masks, and upserts a batch of channel messages into `memory.channel_*`.
pub async fn ingest(client: &mut Client, messages: &[ChannelMessage]) -> Result<u64, KeepError> {
    if messages.is_empty() {
        return Ok(0);
    }
    let mut intake = Intake::open(client).await?;
    let mut wrote = 0;
    for (index, msg) in messages.iter().enumerate() {
        let message = validate_raw(msg.as_raw()).map_err(|rule| KeepError::Export {
            line: index + 1,
            rule,
        })?;
        wrote += intake.put(message).await?;
    }
    intake.tx.commit().await?;
    Ok(wrote)
}

/// The rooms the person left out.
pub(crate) async fn left_out(tx: &Transaction<'_>) -> Result<Vec<Room>, tokio_postgres::Error> {
    let rows = tx.query(LEFT_OUT, &[]).await?;
    Ok(rows
        .iter()
        .map(|r| Room {
            channel: r.get(0),
            account: r.get(1),
            room: r.get(2),
        })
        .collect())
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
) -> Result<(), KeepError> {
    let [channel, account, room] = [channel, account, room].map(redact::stored);
    let tx = client.transaction().await?;
    let Some(left) = tx
        .query_opt(LEAVE_OUT, &[&channel, &account, &room])
        .await?
    else {
        return Err(KeepError::NoRoom {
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

fn filled(value: &str, rule: &'static str) -> Result<String, &'static str> {
    Some(redact::stored(value))
        .filter(|v| !v.is_empty())
        .ok_or(rule)
}

impl<'a> Intake<'a> {
    async fn open(client: &'a mut Client) -> Result<Self, KeepError> {
        let tx = client.transaction().await?;
        tx.execute(LOCK, &[]).await?;
        Ok(Self {
            own: tx.prepare(OWN).await?,
            account: tx.prepare(ACCOUNT).await?,
            room: tx.prepare(ROOM).await?,
            message: tx.prepare(MESSAGE).await?,
            tx,
            owns: HashMap::new(),
            accounts: HashMap::new(),
            rooms: HashMap::new(),
        })
    }

    async fn put(&mut self, m: Message) -> Result<u64, KeepError> {
        let own = self.own(m.own).await?;
        // Room before sender so a left-out room writes no sender account.
        let Some(room) = self.room(own, m.room, m.room_name).await? else {
            return Ok(0);
        };
        let sender = self.account(m.sender).await?;
        let args: &[&(dyn tokio_postgres::types::ToSql + Sync)] =
            &[&room, &m.key, &sender, &m.ts, &m.text, &m.attachments];
        Ok(self.tx.execute(&self.message, args).await?)
    }

    async fn own(&mut self, row: (String, String)) -> Result<i64, KeepError> {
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
    ) -> Result<i64, KeepError> {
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
    ) -> Result<Option<i64>, KeepError> {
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
