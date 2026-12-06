//! `lina-core keep channels <export file>`: takes a channel export of JSON lines, one message a line, into the channel
//! tables (lina#1468). A line is checked at the boundary and every string of it is masked before it is stored. The
//! whole file is one transaction, so a line that breaks a rule stores nothing of the run. The keys make a second read
//! write nothing, and a changed message updates its own row. A line of a left-out room is read and stores nothing.
//! `lina-core keep channels leave-out <channel> <account> <room>` marks a room so and forgets its messages.

use std::collections::HashMap;
use std::fs::File;
use std::hash::Hash;
use std::io::{BufRead, BufReader};

use chrono::DateTime;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_postgres::{Client, Statement, Transaction};

use super::mask;
use crate::Error;

/// One intake at a time: extract follows message ids with one mark, so a run that commits lower ids after another
/// run's higher ones would leave its live messages behind the mark. Proposing, answering and splitting take it too
/// (crate::roster), so none of them interleaves with another.
pub const LOCK: &str = "SELECT pg_advisory_xact_lock(4210019)";
/// The person's own account. The first run that writes it as own sets when LINA began to read through it.
const OWN: &str = "INSERT INTO channel.accounts (channel, key, read_since) VALUES ($1, $2, now())
     ON CONFLICT (channel, key) DO UPDATE SET read_since = COALESCE(accounts.read_since, EXCLUDED.read_since)
     RETURNING account_id";
/// A given name, phone or mail replaces the stored one; a missing one leaves it.
const ACCOUNT: &str = "INSERT INTO channel.accounts (channel, key, name, phone, mail) VALUES ($1, $2, $3, $4, $5)
     ON CONFLICT (channel, key) DO UPDATE SET name = COALESCE(EXCLUDED.name, accounts.name),
         phone = COALESCE(EXCLUDED.phone, accounts.phone), mail = COALESCE(EXCLUDED.mail, accounts.mail)
     RETURNING account_id";
/// No row for a left-out room, whose name is not written either.
const ROOM: &str = "INSERT INTO channel.rooms (account_id, key, name) VALUES ($1, $2, $3)
     ON CONFLICT (account_id, key) DO UPDATE SET name = COALESCE(EXCLUDED.name, rooms.name)
         WHERE NOT rooms.left_out
     RETURNING room_id";
/// An unchanged message writes nothing; a changed one keeps its message_id and whether it is live.
const MESSAGE: &str = "INSERT INTO channel.messages (room_id, key, sender, ts, text, attachments, live)
     VALUES ($1, $2, $3, $4::text::timestamptz, $5, $6, $4::text::timestamptz > (
         SELECT own.read_since FROM channel.rooms AS r JOIN channel.accounts AS own USING (account_id)
         WHERE r.room_id = $1))
     ON CONFLICT (room_id, key) DO UPDATE SET sender = EXCLUDED.sender, ts = EXCLUDED.ts, text = EXCLUDED.text,
         attachments = EXCLUDED.attachments
     WHERE (messages.sender, messages.ts, messages.text, messages.attachments)
         IS DISTINCT FROM (EXCLUDED.sender, EXCLUDED.ts, EXCLUDED.text, EXCLUDED.attachments)";
const LEAVE_OUT: &str = "UPDATE channel.rooms AS r SET left_out = true FROM channel.accounts AS own
     WHERE own.account_id = r.account_id AND own.channel = $1 AND own.key = $2 AND r.key = $3
     RETURNING r.room_id";
/// The lines drawn from a deleted message go with it by their source rows.
const FORGET: &str = "DELETE FROM channel.messages WHERE room_id = $1";

/// One export line. Every other field is ignored, an attachment's included.
#[derive(Deserialize)]
struct Line {
    channel: String,
    account: String,
    room: String,
    room_name: Option<String>,
    id: String,
    sender: String,
    sender_name: Option<String>,
    sender_phone: Option<String>,
    sender_mail: Option<String>,
    ts: String,
    text: String,
    attachments: Option<Vec<Attachment>>,
}

#[derive(Deserialize)]
struct Attachment {
    name: String,
    kind: String,
}

/// An account row as one line would write it: its channel and key, then its name, phone and mail.
struct Account {
    channel: String,
    key: String,
    details: Details<3>,
}

/// The values a line gives for a row's columns; a missing one leaves the stored value.
type Details<const N: usize> = [Option<String>; N];

/// A checked, masked message, ready to store.
struct Message {
    /// The person's own account the room is read through: its channel and key.
    own: (String, String),
    sender: Account,
    room: String,
    room_name: Details<1>,
    key: String,
    ts: String,
    text: String,
    attachments: Value,
}

/// One run: its transaction, its statements, and what it already wrote of each account and room, so a backlog of
/// millions of lines writes an account or a room again only when a line gives it a new value.
struct Intake<'a> {
    transaction: Transaction<'a>,
    own: Statement,
    account: Statement,
    room: Statement,
    message: Statement,
    /// Apart from `accounts`, so an account met first as a sender still gets its read_since when it is met as own.
    owns: HashMap<(String, String), i64>,
    accounts: HashMap<(String, String), (i64, Details<3>)>,
    rooms: HashMap<(i64, String), (i64, Details<1>)>,
}

pub async fn keep(client: &mut Client, path: &str) -> Result<(), Error> {
    let reader = BufReader::new(File::open(path)?);
    let transaction = client.transaction().await?;
    transaction.execute(LOCK, &[]).await?;
    let mut intake = Intake {
        own: transaction.prepare(OWN).await?,
        account: transaction.prepare(ACCOUNT).await?,
        room: transaction.prepare(ROOM).await?,
        message: transaction.prepare(MESSAGE).await?,
        transaction,
        owns: HashMap::new(),
        accounts: HashMap::new(),
        rooms: HashMap::new(),
    };
    let mut read = 0;
    let mut wrote = 0;
    for (index, line) in reader.lines().enumerate() {
        let message = checked(&line?).map_err(|rule| Error::Export {
            line: index + 1,
            rule,
        })?;
        wrote += intake.put(message).await?;
        read += 1;
    }
    intake.transaction.commit().await?;
    println!("lina-core: read {read} messages, wrote {wrote} rows");
    Ok(())
}

/// Marks the room `room` of the person's account `account` on `channel` as not to be read and deletes its messages,
/// in one transaction. The keys are masked as intake masks them.
pub async fn leave_out(
    client: &mut Client,
    channel: &str,
    account: &str,
    room: &str,
) -> Result<(), Error> {
    let [channel, account, room] = [channel, account, room].map(mask);
    let transaction = client.transaction().await?;
    let Some(left) = transaction
        .query_opt(LEAVE_OUT, &[&channel, &account, &room])
        .await?
    else {
        return Err(Error::NoRoom {
            channel,
            account,
            room,
        });
    };
    let forgot = transaction
        .execute(FORGET, &[&left.get::<_, i64>(0)])
        .await?;
    transaction.commit().await?;
    println!("lina-core: left out room {room}, forgot {forgot} messages");
    Ok(())
}

/// The message of one line, or the rule it breaks. The rule holds no text of the line, which may hold an unmasked
/// secret.
fn checked(line: &str) -> Result<Message, &'static str> {
    let line: Line = serde_json::from_str(line).map_err(|_| {
        "a line is a JSON object with the string fields channel, account, room, id, sender, ts and text; \
         room_name, sender_name, sender_phone and sender_mail are strings when given, and attachments an array of \
         objects with the string fields name and kind"
    })?;
    let ts = DateTime::parse_from_rfc3339(&line.ts)
        .map_err(|_| "ts must be an RFC 3339 time with a time zone")?;
    let channel = filled(&line.channel, "channel must not be empty")?;
    let own = (
        channel.clone(),
        filled(&line.account, "account must not be empty")?,
    );
    let sender = Account {
        channel,
        key: filled(&line.sender, "sender must not be empty")?,
        details: [line.sender_name, line.sender_phone, line.sender_mail]
            .map(|value| value.as_deref().map(mask)),
    };
    let attachments = line
        .attachments
        .unwrap_or_default()
        .iter()
        .map(|attachment| json!({"name": mask(&attachment.name), "kind": mask(&attachment.kind)}))
        .collect();
    Ok(Message {
        own,
        sender,
        room: filled(&line.room, "room must not be empty")?,
        room_name: [line.room_name.as_deref().map(mask)],
        key: filled(&line.id, "id must not be empty")?,
        ts: ts.to_rfc3339(),
        text: mask(&line.text),
        attachments: Value::Array(attachments),
    })
}

/// The masked value, which a key column must hold non-empty.
fn filled(value: &str, rule: &'static str) -> Result<String, &'static str> {
    Some(mask(value))
        .filter(|value| !value.is_empty())
        .ok_or(rule)
}

impl Intake<'_> {
    /// Stores one message; 1 when its row was inserted or changed. The room comes before the sender, so a line of a
    /// left-out room writes no account.
    async fn put(&mut self, message: Message) -> Result<u64, Error> {
        let own = self.own(message.own).await?;
        let Some(room) = self.room(own, message.room, message.room_name).await? else {
            return Ok(0);
        };
        let sender = self.account(message.sender).await?;
        Ok(self
            .transaction
            .execute(
                &self.message,
                &[
                    &room,
                    &message.key,
                    &sender,
                    &message.ts,
                    &message.text,
                    &message.attachments,
                ],
            )
            .await?)
    }

    async fn own(&mut self, row: (String, String)) -> Result<i64, Error> {
        if let Some(id) = self.owns.get(&row) {
            return Ok(*id);
        }
        let id = self
            .transaction
            .query_one(&self.own, &[&row.0, &row.1])
            .await?
            .get(0);
        self.owns.insert(row, id);
        Ok(id)
    }

    async fn account(&mut self, account: Account) -> Result<i64, Error> {
        let row = (account.channel, account.key);
        if let Some((id, known)) = self.accounts.get(&row)
            && holds(known, &account.details)
        {
            return Ok(*id);
        }
        let [name, phone, mail] = &account.details;
        let id = self
            .transaction
            .query_one(&self.account, &[&row.0, &row.1, name, phone, mail])
            .await?
            .get(0);
        remember(&mut self.accounts, row, id, account.details);
        Ok(id)
    }

    /// None for a left-out room.
    async fn room(
        &mut self,
        own: i64,
        key: String,
        name: Details<1>,
    ) -> Result<Option<i64>, Error> {
        let row = (own, key);
        if let Some((id, known)) = self.rooms.get(&row)
            && holds(known, &name)
        {
            return Ok(Some(*id));
        }
        let Some(stored) = self
            .transaction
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

/// Whether a row this run wrote already holds every value a line gives.
fn holds<const N: usize>(known: &Details<N>, given: &Details<N>) -> bool {
    given
        .iter()
        .zip(known)
        .all(|(given, known)| given.is_none() || given == known)
}

/// What a row holds once a line's values are written: each given value, and the earlier one where none is given.
fn remember<K: Eq + Hash, const N: usize>(
    rows: &mut HashMap<K, (i64, Details<N>)>,
    row: K,
    id: i64,
    given: Details<N>,
) {
    let (_, known) = rows
        .entry(row)
        .or_insert_with(|| (id, std::array::from_fn(|_| None)));
    for (known, given) in known.iter_mut().zip(given) {
        if given.is_some() {
            *known = given;
        }
    }
}
