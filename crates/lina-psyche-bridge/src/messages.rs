// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Messenger messages in PostgreSQL. Every change is written there first and shown after that.
//! Reads come from a copy in memory, which applies the exclusions.
//!
//! Each message has a source of its own, so the owner can withdraw one without the others.

use std::cell::{RefCell, RefMut};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_channels::sdk::*;
use lina_contract::backend::{ChannelStore, Fault, FaultKind};
use serde_json::{Value, json};
use tokio_postgres::{Error, IsolationLevel, Row, Transaction};

use crate::codec::Unreadable;
use crate::database::{Database, SourceState, down, failed, message_source};
use crate::writer::{Failure, Lock, Writer};

/// Cursors and exclusions belong to no message and are never withdrawn.
const STATE: &str = "lina:channels/v1";
const GRACE: Duration = Duration::from_millis(500);
/// How often a change is tried when a message was withdrawn meanwhile or the connection ended.
const ATTEMPTS: usize = 3;

/// The [`ChannelStore`] of the owner's messages. Only one can be open at a time.
///
/// It answers only while it holds the write lock. Otherwise another LINA may have changed the
/// messages or the exclusions, so it takes the lock back and reads everything again, or fails.
pub struct MessageStore(RefCell<State>);

struct State {
    writer: Writer,
    shown: MemoryChannelStore,
    /// Whether `shown` is what the database has. If not, it is read again before anything else.
    current: bool,
    /// The cursor that each account's next batch starts from, as this store last gave it out or
    /// stored it.
    given: HashMap<SourceId, Option<String>>,
}

/// How a pass over an account went.
struct Pass {
    source: SourceId,
    cursor: Option<String>,
    status: PassStatus,
}

/// PostgreSQL keeps microseconds.
fn micros(at: SystemTime) -> SystemTime {
    let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
    UNIX_EPOCH + Duration::from_micros(since.as_micros() as u64)
}

impl MessageStore {
    /// Takes the write lock and reads everything back.
    pub fn open(database: Arc<Database>) -> Result<Self, Fault> {
        let mut state = State {
            writer: Writer::new(database, Lock::Messages),
            shown: MemoryChannelStore::new(Holder::Owner),
            current: false,
            given: HashMap::new(),
        };
        state.read()?;
        Ok(Self(RefCell::new(state)))
    }

    /// Removes a message for good. It is not stored again when it is collected again.
    pub fn withdraw(&mut self, message: &MessageUid) -> Result<(), Fault> {
        let state = self.0.get_mut();
        state.ready()?;
        if !state.writer.confirm() {
            // Another LINA that took over would go on showing it.
            state.ready()?;
        }
        // Whatever comes of it, what is shown may still have the message.
        state.current = false;
        state.writer.database.withdraw(&message_source(message))?;
        state.read()
    }

    fn state(&self) -> Result<RefMut<'_, State>, Fault> {
        let mut state = self.0.borrow_mut();
        state.ready()?;
        Ok(state)
    }
}

impl State {
    fn read(&mut self) -> Result<(), Fault> {
        self.current = false;
        self.writer.open(GRACE)?;
        if self.writer.database.register(STATE)? != SourceState::Live {
            return Err(down("the source of the messenger state was withdrawn"));
        }
        let rows = self
            .writer
            .run(IsolationLevel::RepeatableRead, load)
            .map_err(|failure| fault("reading the messages", failure))?;
        self.shown = restore(rows)
            .map_err(|reason| down(format!("the messages cannot be read: {reason}")))?;
        self.current = true;
        Ok(())
    }

    fn ready(&mut self) -> Result<(), Fault> {
        if self.current && self.writer.holds() {
            return Ok(());
        }
        self.read()
    }

    /// Whether to do the same change once more. After the connection ended nobody knows whether
    /// it was stored, but doing it twice is the same as doing it once.
    fn again(&mut self, what: &str, failure: Failure, attempt: usize) -> Result<(), Fault> {
        if matches!(failure, Failure::Rejected(_)) {
            return Err(fault(what, failure));
        }
        self.current = false;
        if attempt == ATTEMPTS {
            return Err(fault(what, failure));
        }
        self.read()
    }

    /// Another LINA may have collected the account while this one did not hold the lock. The
    /// cursor of an older batch would take it back.
    fn is_next(&self, pass: &Pass) -> bool {
        let Ok(cursor) = self.shown.cursor(&pass.source);
        let given = self.given.get(&pass.source);
        // Without a cursor it takes nothing back. The last case is this very batch, stored by a
        // commit whose answer was lost.
        pass.cursor.is_none() || given.is_none_or(|given| *given == cursor) || cursor == pass.cursor
    }

    fn write(
        &mut self,
        mut messages: Vec<ChannelMessage>,
        received_at: SystemTime,
        mut pass: Option<Pass>,
    ) -> Result<IngestReport, Fault> {
        self.ready()?;
        let received_at = micros(received_at);
        let seat = self.writer.database.seat();
        let mut withdrawn = 0;
        let mut first = None;
        let mut attempt = 0;
        let (changes, report) = loop {
            attempt += 1;
            if let Some(pass) = &mut pass {
                if !self.is_next(pass) {
                    return Err(Fault::new(
                        FaultKind::Transient,
                        "another LINA collected this account meanwhile; collect it again",
                    ));
                }
                let Ok(policy) = self.shown.exclusions();
                pass.cursor = pass
                    .cursor
                    .take()
                    .filter(|_| policy.allows_source(&pass.source));
            }
            let (changes, _) = self.shown.changes(messages.clone());
            let mut gone = HashSet::new();
            for uid in changes.iter().map(ChannelMessage::uid) {
                // A stored message has a source already, unless an attempt just failed.
                if attempt == 1 && self.shown.contains(&uid) {
                    continue;
                }
                if self.writer.database.register(&message_source(&uid))? != SourceState::Live {
                    gone.insert(uid);
                }
            }
            // The owner does not want them, as if their room was excluded.
            let before = messages.len();
            messages.retain(|message| !gone.contains(&message.uid()));
            withdrawn += (before - messages.len()) as u64;
            if gone.iter().any(|uid| self.shown.contains(uid)) {
                self.read()?;
            }
            let (changes, report) = self.shown.changes(messages.clone());
            // What a lost commit stored is no duplicate for the caller, unless it was withdrawn since.
            let report = first.take().filter(|_| gone.is_empty()).unwrap_or(report);
            let done = self.writer.run(IsolationLevel::ReadCommitted, async |tx| {
                for message in &changes {
                    store_message(tx, seat, message, received_at).await?;
                }
                if let Some(pass) = &pass {
                    store_pass(tx, seat, pass, received_at).await?;
                }
                Ok(())
            });
            match done {
                Ok(()) => break (changes, report),
                // One was withdrawn since. Asking for each again finds out which.
                Err(failure) if failure.no_source() && attempt < ATTEMPTS => {}
                Err(failure) => {
                    self.again("storing messages", failure, attempt)?;
                    first = Some(report);
                }
            }
        };
        if let Some(pass) = &pass
            && pass.cursor.is_some()
        {
            self.given.insert(pass.source.clone(), pass.cursor.clone());
        }
        let Ok(_) = match pass {
            None => self.shown.ingest(changes, received_at),
            Some(pass) => {
                let batch = PluginBatch {
                    source: pass.source,
                    messages: changes,
                    status: pass.status,
                    cursor: pass.cursor,
                    has_more: None,
                    rejected: 0,
                    excluded: 0,
                };
                self.shown.store_batch(batch, received_at)
            }
        };
        Ok(IngestReport {
            excluded: report.excluded + withdrawn,
            ..report
        })
    }

    fn change(&mut self, exclusion: Exclusion, exclude: bool) -> Result<bool, Fault> {
        self.ready()?;
        let (instance, room) = match &exclusion {
            Exclusion::Source(source) => (source.as_str(), None),
            Exclusion::Room(key) => (key.source.as_str(), Some(key.room.as_str())),
        };
        let seat = self.writer.database.seat();
        let Ok(before) = self.shown.exclusions();
        let changed = before.exclusions().any(|known| known == exclusion) != exclude;
        for attempt in 1.. {
            let done = self.writer.run(IsolationLevel::ReadCommitted, async |tx| {
                let sql = if exclude {
                    "INSERT INTO product_lina_channels.exclusions
                             (seat, source, instance, room_id)
                         SELECT $1::bigint, $2::text, $3::text, $4::text
                         WHERE NOT EXISTS (SELECT FROM product_lina_channels.exclusions
                                           WHERE instance = $3::text
                                             AND room_id IS NOT DISTINCT FROM $4::text)"
                } else {
                    "DELETE FROM product_lina_channels.exclusions
                         WHERE seat = $1 AND source = $2 AND instance = $3
                           AND room_id IS NOT DISTINCT FROM $4::text"
                };
                tx.execute(sql, &[&seat, &STATE, &instance, &room]).await
            });
            match done {
                Ok(_) => break,
                Err(failure) => self.again("storing an exclusion", failure, attempt)?,
            }
        }
        let Ok(_) = if exclude {
            self.shown.exclude(exclusion)
        } else {
            self.shown.include(&exclusion)
        };
        Ok(changed)
    }
}

fn fault(what: &str, failure: Failure) -> Fault {
    match failure {
        Failure::Rejected(error) => failed(what, &error),
        Failure::Refused(fault) => fault,
        // Every change here can be repeated, so it does not matter which of the two it was.
        Failure::Lost | Failure::Unsure => Fault::new(
            FaultKind::Transient,
            "the connection to PostgreSQL ended; try it again",
        ),
    }
}

async fn store_message(
    tx: &Transaction<'_>,
    seat: i64,
    message: &ChannelMessage,
    received_at: SystemTime,
) -> Result<(), Error> {
    let original = message.original(Holder::Owner, received_at).original;
    let files = message.attachments.iter();
    let files: Value = files
        .map(|file| json!({ "name": file.name, "kind": file.kind, "size": file.size }))
        .collect();
    let source = message_source(&message.uid());
    // Both tables have one row for each message, under its source.
    let changed = tx
        .execute(
            "UPDATE product_lina_channels.originals
             SET revision = $3, observed_at = $4, received_at = $5, masked_body = $6
             WHERE seat = $1 AND source = $2",
            &[
                &seat,
                &source,
                &original.revision,
                &original.observed_at,
                &original.received_at,
                &message.body,
            ],
        )
        .await?;
    if changed == 0 {
        tx.execute(
            "INSERT INTO product_lina_channels.originals
                 (seat, source, holder_kind, instance, native_event_id, revision, observed_at,
                  received_at, masked_body)
             VALUES ($1, $2, 'owner', $3, $4, $5, $6, $7, $8)",
            &[
                &seat,
                &source,
                &original.instance,
                &original.native_event_id,
                &original.revision,
                &original.observed_at,
                &original.received_at,
                &message.body,
            ],
        )
        .await?;
    }
    let details = if changed == 0 {
        "INSERT INTO product_lina_channels.details
             (seat, source, room_id, room_name, author_id, author_name, sent_us, edited_us,
              attachments)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"
    } else {
        "UPDATE product_lina_channels.details
         SET room_id = $3, room_name = $4, author_id = $5, author_name = $6, sent_us = $7,
             edited_us = $8, attachments = $9
         WHERE seat = $1 AND source = $2"
    };
    tx.execute(
        details,
        &[
            &seat,
            &source,
            &message.room.room.as_str(),
            &message.room_name,
            &message.author.id.as_str(),
            &message.author.name,
            &message.timestamp_us,
            &message.edited_us,
            &files,
        ],
    )
    .await?;
    Ok(())
}

async fn store_pass(
    tx: &Transaction<'_>,
    seat: i64,
    pass: &Pass,
    at: SystemTime,
) -> Result<(), Error> {
    let source = pass.source.as_str();
    let code = match pass.status {
        PassStatus::Complete => None,
        PassStatus::Partial(code) | PassStatus::Failed(code) => Some(code.as_str()),
    };
    // As JSON, because a plugin may use any character and PostgreSQL's text takes no NUL.
    let cursor = pass.cursor.as_ref().map(|text| json!(text).to_string());
    let changed = tx
        .execute(
            "UPDATE product_lina_channels.passes
             SET cursor = coalesce($3, cursor), code = $4, stored_at = $5
             WHERE seat = $1 AND instance = $2",
            &[&seat, &source, &cursor, &code, &at],
        )
        .await?;
    if changed == 0 {
        tx.execute(
            "INSERT INTO product_lina_channels.passes
                 (seat, source, instance, cursor, code, stored_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
            &[&seat, &STATE, &source, &cursor, &code, &at],
        )
        .await?;
    }
    Ok(())
}

struct Rows {
    messages: Vec<Row>,
    passes: Vec<Row>,
    exclusions: Vec<Row>,
}

async fn load(tx: &Transaction<'_>) -> Result<Rows, Error> {
    Ok(Rows {
        messages: tx
            .query(
                "SELECT instance, room_id, room_name, native_event_id, author_id, author_name,
                        sent_us, edited_us, masked_body, attachments, received_at
                 FROM product_lina_channels.originals
                 JOIN product_lina_channels.details USING (seat, source)",
                &[],
            )
            .await?,
        passes: tx
            .query(
                "SELECT instance, cursor, code, stored_at FROM product_lina_channels.passes",
                &[],
            )
            .await?,
        exclusions: tx
            .query(
                "SELECT instance, room_id FROM product_lina_channels.exclusions",
                &[],
            )
            .await?,
    })
}

fn restore(rows: Rows) -> Result<MemoryChannelStore, Unreadable> {
    let mut shown = MemoryChannelStore::new(Holder::Owner);
    for row in &rows.messages {
        let Ok(_) = shown.ingest(vec![message(row)?], row.get(10));
    }
    for row in &rows.passes {
        let code: Option<&str> = row.get(2);
        let cursor: Option<&str> = row.get(1);
        let batch = PluginBatch {
            source: source(row)?,
            messages: vec![],
            // Partial and failed passes are told apart only while they are stored.
            status: match code {
                None => PassStatus::Complete,
                Some(code) => PassStatus::Partial(PassCode::parse(code).ok_or("code of a pass")?),
            },
            cursor: cursor
                .map(|text| serde_json::from_str(text).map_err(|_| "cursor"))
                .transpose()?,
            has_more: None,
            rejected: 0,
            excluded: 0,
        };
        let Ok(_) = shown.store_batch(batch, row.get(3));
    }
    // Last, since an excluded message is not taken any more but stays stored.
    for row in &rows.exclusions {
        let source = source(row)?;
        let exclusion = match row.get::<_, Option<&str>>(1) {
            None => Exclusion::Source(source),
            Some(room) => {
                Exclusion::Room(RoomKey::new(source, RoomId::new(room).map_err(|_| "room")?))
            }
        };
        let Ok(_) = shown.exclude(exclusion);
    }
    Ok(shown)
}

fn source(row: &Row) -> Result<SourceId, Unreadable> {
    SourceId::new(row.get::<_, &str>(0)).map_err(|_| "account")
}

fn message(row: &Row) -> Result<ChannelMessage, Unreadable> {
    let files: Value = row.get(9);
    let files = files.as_array().ok_or("files of a message")?.iter();
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let files = files.map(|file| {
        Ok::<_, Unreadable>(Attachment {
            name: text(&file["name"]).ok_or("name of a file")?,
            kind: text(&file["kind"]),
            size: file["size"].as_u64(),
        })
    });
    let draft = MessageDraft {
        room: RoomKey::new(
            source(row)?,
            RoomId::new(row.get::<_, &str>(1)).map_err(|_| "room")?,
        ),
        room_name: row.get(2),
        native_id: NativeId::new(row.get::<_, &str>(3)).map_err(|_| "id of a message")?,
        author: Author {
            id: AuthorId::new(row.get::<_, &str>(4)).map_err(|_| "author")?,
            name: row.get(5),
        },
        timestamp_us: row.get(6),
        edited_us: row.get(7),
        body: row.get(8),
        attachments: files.collect::<Result<_, _>>()?,
    };
    // Its times were checked against the clock when it came in.
    ChannelMessage::new(draft, i64::MAX).map_err(|_| "time of a message")
}

impl ChannelStore for MessageStore {
    type Error = Fault;

    fn exclusions(&self) -> Result<ChannelExclusionPolicy, Fault> {
        let Ok(policy) = self.state()?.shown.exclusions();
        Ok(policy)
    }

    fn exclude(&mut self, exclusion: Exclusion) -> Result<bool, Fault> {
        self.0.get_mut().change(exclusion, true)
    }

    fn include(&mut self, exclusion: &Exclusion) -> Result<bool, Fault> {
        self.0.get_mut().change(exclusion.clone(), false)
    }

    fn ingest(
        &mut self,
        messages: Vec<ChannelMessage>,
        received_at: SystemTime,
    ) -> Result<IngestReport, Fault> {
        self.0.get_mut().write(messages, received_at, None)
    }

    fn cursor(&self, source: &SourceId) -> Result<Option<String>, Fault> {
        let mut state = self.state()?;
        let Ok(cursor) = state.shown.cursor(source);
        state.given.insert(source.clone(), cursor.clone());
        Ok(cursor)
    }

    fn store_batch(
        &mut self,
        batch: PluginBatch,
        received_at: SystemTime,
    ) -> Result<IngestReport, Fault> {
        let pass = Pass {
            source: batch.source,
            cursor: batch.cursor,
            status: batch.status,
        };
        let state = self.0.get_mut();
        state.write(batch.messages, received_at, Some(pass))
    }

    fn incomplete(&self) -> Result<Vec<(SourceId, PassCode)>, Fault> {
        let Ok(incomplete) = self.state()?.shown.incomplete();
        Ok(incomplete)
    }

    fn list_rooms(&self) -> Result<Vec<RoomSummary>, Fault> {
        let Ok(rooms) = self.state()?.shown.list_rooms();
        Ok(rooms)
    }

    fn search(&self, query: &SearchQuery) -> Result<Page, Fault> {
        let Ok(page) = self.state()?.shown.search(query);
        Ok(page)
    }

    fn room_context(
        &self,
        uid: &MessageUid,
        before: usize,
        after: usize,
    ) -> Result<Option<RoomContext>, Fault> {
        let Ok(context) = self.state()?.shown.room_context(uid, before, after);
        Ok(context)
    }
}
