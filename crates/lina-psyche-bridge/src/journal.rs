// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The core's journal in PostgreSQL.
//!
//! Each entry has a row that names no person and quotes nobody, under a source that is never
//! withdrawn. Its content stands in further rows, under the source of the message it comes from.
//! Withdrawing that message removes them, and the first row still says what happened and when.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use lina_contract::backend::*;
use psyche_system::outlets::delivery::Attempts;
use tokio_postgres::{IsolationLevel, Row, Transaction};

use crate::backend_store::BackendStore;
use crate::codec::{self, Unreadable, bigint, place};
use crate::database::{Database, LEDGER, SourceState, down, failed, request_source};
use crate::ledger::SendLedger;
use crate::writer::{Failure, Lock, Stopped, Writer};

/// How long PostgreSQL may take to notice that the last writer is gone.
const GRACE: Duration = Duration::from_millis(500);
/// The same after this writer's own connection ended in the middle of a commit.
const SETTLE: Duration = Duration::from_secs(15);

/// The [`StoreBackend`] of one installation. Only one can be open at a time.
pub struct JournalStore {
    writer: Writer,
    /// The place of the next entry in the journal. `None` before the journal was read on the
    /// connection that holds the lock.
    next: Option<i64>,
    /// The messages whose source was registered. It takes a transaction of its own, so it happens
    /// once for each.
    sources: HashMap<Uuid, SourceState>,
    /// For the attempts at an alert, which are saved before they are made. `None` before the first
    /// [`open`](StoreBackend::open).
    backend: Option<BackendStore>,
    /// The attempts at approved sends. `None` before the first [`open`](StoreBackend::open) too.
    sends: Option<Arc<dyn Attempts>>,
    pub(crate) ledger: SendLedger,
}

/// An entry as it goes into the tables.
struct Written {
    global_seq: i64,
    /// Only this attempt to write the entry has it.
    write_id: String,
    request_id: String,
    log_seq: i64,
    origin_id: String,
    kind: &'static str,
    content: bool,
    shape: Option<String>,
    event: Option<EventRow>,
    body: Body,
}

struct EventRow {
    name: &'static str,
    at: i64,
    attempt: Option<i64>,
    act: Option<Vec<u8>>,
    receiver: Option<Vec<u8>>,
}

struct Body {
    source: String,
    text: String,
    mails: Vec<(String, Vec<MailFile>)>,
}

impl JournalStore {
    pub fn new(database: Arc<Database>, ledger: SendLedger) -> Self {
        Self {
            writer: Writer::new(database, Lock::Journal),
            next: None,
            sources: HashMap::new(),
            backend: None,
            sends: None,
            ledger,
        }
    }

    pub(crate) fn backend(&self) -> Result<(&Database, &BackendStore), Fault> {
        let store = self.backend.as_ref();
        let store = store.ok_or_else(|| down("the journal is not open"))?;
        Ok((&self.writer.database, store))
    }

    pub(crate) fn attempts_at_sends(&self) -> Result<(&Database, &dyn Attempts), Fault> {
        let sends = self.sends.as_deref();
        let sends = sends.ok_or_else(|| down("the journal is not open"))?;
        Ok((&self.writer.database, sends))
    }

    /// Whether no other core can have opened the journal since this one did.
    pub(crate) fn still_writes(&mut self) -> bool {
        let writes = self.next.is_some() && self.writer.confirm();
        if !writes {
            self.next = None;
        }
        writes
    }

    fn read(&mut self) -> Result<Vec<Logged>, Fault> {
        let rows = self.writer.run(IsolationLevel::RepeatableRead, load);
        let rows = rows.map_err(|failure| match failure {
            Failure::Rejected(error) => failed("reading the journal", &error),
            Failure::Refused(fault) => fault,
            Failure::Lost | Failure::Unsure => lost(),
        })?;
        let broken = |reason| down(format!("the journal cannot be read: {reason}"));
        let (entries, origins, last) = assemble(rows).map_err(broken)?;
        self.sources = origins;
        let next = last.checked_add(1).ok_or_else(|| broken("it is full"))?;
        self.next = Some(next);
        Ok(entries)
    }

    fn source(&mut self, request: Uuid) -> Result<SourceState, Fault> {
        if let Some(state) = self.sources.get(&request) {
            return Ok(*state);
        }
        let state = self.writer.database.register(&request_source(request))?;
        self.sources.insert(request, state);
        Ok(state)
    }

    /// Finds out what became of a commit whose answer was lost. The lock is only free once the old
    /// connection has ended, so nothing of it can still be written after that.
    fn settle(&mut self, written: &Written) -> Result<Appended, Fault> {
        let unknown = |_| {
            Fault::new(
                FaultKind::OutcomeUnknown,
                "the connection to PostgreSQL ended while an entry was written",
            )
        };
        self.writer.open(SETTLE).map_err(unknown)?;
        let found = self
            .writer
            .run(IsolationLevel::ReadCommitted, async |tx| {
                tx.query_opt(
                    "SELECT write_id::text FROM product_lina_talk.journal
                     WHERE request_id = $1::text::uuid AND log_seq = $2",
                    &[&written.request_id, &written.log_seq],
                )
                .await
            })
            .map_err(|_| unknown(lost()))?;
        match found.map(|row| row.get::<_, String>(0)) {
            Some(id) if id == written.write_id => Ok(Appended::New),
            Some(_) => Ok(Appended::Exists),
            None => Err(lost()),
        }
    }
}

fn lost() -> Fault {
    Fault::new(
        FaultKind::Transient,
        "the connection to PostgreSQL ended, and nothing was written",
    )
}

/// Another core may have taken over since, found that nothing went out and offered the send again.
/// Even if the approval was stored, only a core that reads the journal can know whether to go on.
fn taken_over() -> Fault {
    down("the connection to PostgreSQL ended while the approval was stored; nothing was sent")
}

impl StoreBackend for JournalStore {
    fn is_withdrawn(&mut self, request: Uuid) -> Result<bool, Fault> {
        let state = self.writer.database.register(&request_source(request))?;
        self.sources.insert(request, state);
        Ok(state == SourceState::Withdrawn)
    }

    fn withdraw(&mut self, request: Uuid) -> Result<(), Fault> {
        self.sources.remove(&request);
        self.writer.database.withdraw_request(request)
    }

    fn open(&mut self) -> Result<Vec<Logged>, Fault> {
        self.next = None;
        self.writer.open(GRACE)?;
        if self.writer.database.register(LEDGER)? != SourceState::Live {
            return Err(down("the source of the ledger was withdrawn"));
        }
        let database = self.writer.database.clone();
        let mut backend = match self.backend.take() {
            Some(backend) => backend,
            None => BackendStore::open(database.clone())?,
        };
        let [alerts, sends] = database.runtime.block_on(self.ledger.open(&backend))?;
        backend.keep_attempts(alerts);
        self.sends = Some(sends);
        self.backend = Some(backend);
        self.read()
    }

    fn append(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<Appended, Fault> {
        self.append_with(key, request, entry, async |_, _| Ok(true))
    }

    fn alerts(&mut self) -> &mut dyn AlertLedger {
        self
    }

    fn sends(&mut self) -> &mut dyn lina_contract::backend::SendLedger {
        self
    }
}

impl JournalStore {
    /// Does `with` in the transaction of the entry, so that both are saved or neither. The entry is
    /// written only if it returns `true`, and it may run a second time after a rollback.
    pub(crate) fn append_with(
        &mut self,
        key: LogKey,
        request: Uuid,
        entry: &Entry,
        mut with: impl AsyncFnMut(&Database, &Transaction<'_>) -> Result<bool, Stopped>,
    ) -> Result<Appended, Fault> {
        let Some(next) = self.next.filter(|_| self.writer.holds()) else {
            // Another writer may have been at work since.
            self.next = None;
            return Err(down(
                "the connection to PostgreSQL ended; the journal has to be read again first",
            ));
        };
        let written = write(next, key, request, entry)?;
        let withdrawn = || Fault::new(FaultKind::Refused, "the request was withdrawn");
        // The row under the message's source is also what makes a withdrawal at this very moment
        // wait for the approval or stop it.
        let linked = written.content || entry.starts_send();
        let database = self.writer.database.clone();
        let seat = database.seat();
        let mut live = linked && self.source(request)? == SourceState::Live;
        loop {
            if entry.starts_send() && !live {
                return Err(withdrawn());
            }
            let result = self
                .writer
                .run_or_stop(IsolationLevel::ReadCommitted, async |tx| {
                    // An entry that is not to be written leaves its key free for the next one.
                    let wanted = with(&database, tx).await?;
                    Ok(!wanted || insert(tx, seat, &written, live).await?)
                });
            let failure = match result {
                Ok(true) => {
                    if entry.starts_send() && !self.writer.confirm() {
                        self.next = None;
                        return Err(taken_over());
                    }
                    self.next = next.checked_add(1);
                    return Ok(Appended::New);
                }
                Ok(false) => return Ok(Appended::Exists),
                Err(failure) => failure,
            };
            if failure.no_source() && live {
                // It was withdrawn since. What happened is still written down.
                self.sources.insert(request, SourceState::Withdrawn);
                live = false;
                continue;
            }
            if failure.no_source() {
                return Err(down("the source of the ledger was withdrawn"));
            }
            return match failure {
                Failure::Rejected(error) => Err(failed("writing the journal", &error)),
                Failure::Refused(fault) => Err(fault),
                Failure::Lost => {
                    self.next = None;
                    Err(lost())
                }
                Failure::Unsure => {
                    self.next = None;
                    if entry.starts_send() {
                        return Err(taken_over());
                    }
                    self.settle(&written)
                }
            };
        }
    }
}

fn write(next: i64, key: LogKey, request: Uuid, entry: &Entry) -> Result<Written, Fault> {
    let event = codec::event(entry).map(|event| {
        Ok(EventRow {
            name: event.name,
            at: bigint(event.at)?,
            attempt: event.send.map(|send| send.attempt.into()),
            act: event.send.map(|send| send.act.to_vec()),
            receiver: event.send.map(|send| send.receiver.to_vec()),
        })
    });
    let event = event.transpose()?;
    // The ledger has the rest of a send, but it cannot tell a blank receipt from a withdrawn one.
    let redacted = entry.redacted();
    let in_ledger = codec::event(entry).map(|event| codec::from_event(event, None));
    let shape = match in_ledger {
        Some(Ok(stored)) if stored == redacted => None,
        _ => Some(codec::encode(&redacted)?.0),
    };
    let (text, mails) = codec::encode(entry)?;
    let mails = mails.into_iter();
    Ok(Written {
        global_seq: next,
        write_id: Uuid::random()
            .map_err(|error| down(error.to_string()))?
            .to_string(),
        request_id: key.request_id.to_string(),
        log_seq: place(key.log_seq)?,
        origin_id: request.to_string(),
        kind: codec::kind(entry),
        content: entry.has_content(),
        shape,
        event,
        body: Body {
            source: request_source(request),
            text,
            mails: mails
                .map(|mail| (codec::encode_mail(&mail), mail.attachments))
                .collect(),
        },
    })
}

/// Returns whether the key was free. The tables have no unique keys, because a product cannot
/// declare any, so this only holds under the writer's lock.
async fn insert(
    tx: &Transaction<'_>,
    seat: i64,
    row: &Written,
    live: bool,
) -> Result<bool, tokio_postgres::Error> {
    let new = tx
        .execute(
            "INSERT INTO product_lina_talk.journal
                 (seat, source, global_seq, request_id, log_seq, origin_id, kind, content, shape,
                  write_id)
             SELECT $1::bigint, $2::text, $3::bigint, $4::text::uuid, $5::bigint, $6::text::uuid,
                    $7::text, $8::boolean, $9::text, $10::text::uuid
             WHERE NOT EXISTS (SELECT FROM product_lina_talk.journal
                               WHERE request_id = $4::text::uuid AND log_seq = $5::bigint)",
            &[
                &seat,
                &LEDGER,
                &row.global_seq,
                &row.request_id,
                &row.log_seq,
                &row.origin_id,
                &row.kind,
                &row.content,
                &row.shape,
                &row.write_id,
            ],
        )
        .await?;
    if new == 0 {
        return Ok(false);
    }
    if let Some(event) = &row.event {
        tx.execute(
            "INSERT INTO product_lina_permissions.dispatches
                 (seat, source, card_id, log_seq, event, at_ms, attempt, act_hash, receiver_hash)
             VALUES ($1, $2, $3::text::uuid, $4, $5, $6, $7, $8, $9)",
            &[
                &seat,
                &LEDGER,
                &row.request_id,
                &row.log_seq,
                &event.name,
                &event.at,
                &event.attempt,
                &event.act,
                &event.receiver,
            ],
        )
        .await?;
    }
    if !live {
        return Ok(true);
    }
    let source = &row.body.source;
    tx.execute(
        "INSERT INTO product_lina_talk.contents (seat, source, request_id, log_seq, body)
         VALUES ($1, $2, $3::text::uuid, $4, $5)",
        &[&seat, source, &row.request_id, &row.log_seq, &row.body.text],
    )
    .await?;
    for (mail, (content, files)) in (0i64..).zip(&row.body.mails) {
        tx.execute(
            "INSERT INTO product_lina_permissions.mails
                 (seat, source, request_id, log_seq, position, content)
             VALUES ($1, $2, $3::text::uuid, $4, $5, $6)",
            &[&seat, source, &row.request_id, &row.log_seq, &mail, content],
        )
        .await?;
        for (position, file) in (0i64..).zip(files) {
            tx.execute(
                "INSERT INTO product_lina_permissions.mail_files
                     (seat, source, request_id, log_seq, mail, position, content)
                 VALUES ($1, $2, $3::text::uuid, $4, $5, $6, $7)",
                &[
                    &seat,
                    source,
                    &row.request_id,
                    &row.log_seq,
                    &mail,
                    &position,
                    &&file.bytes[..],
                ],
            )
            .await?;
        }
    }
    Ok(true)
}

/// The tables as they were at one moment.
struct Rows {
    journal: Vec<Row>,
    contents: Vec<Row>,
    dispatches: Vec<Row>,
    mails: Vec<Row>,
    files: Vec<Row>,
}

async fn load(tx: &Transaction<'_>) -> Result<Rows, tokio_postgres::Error> {
    Ok(Rows {
        journal: tx
            .query(
                "SELECT request_id::text, log_seq, global_seq, origin_id::text, kind, content, shape
                 FROM product_lina_talk.journal ORDER BY global_seq",
                &[],
            )
            .await?,
        contents: tx
            .query(
                "SELECT request_id::text, log_seq, body FROM product_lina_talk.contents",
                &[],
            )
            .await?,
        dispatches: tx
            .query(
                "SELECT card_id::text, log_seq, event, at_ms, attempt, act_hash, receiver_hash
                 FROM product_lina_permissions.dispatches",
                &[],
            )
            .await?,
        mails: tx
            .query(
                "SELECT request_id::text, log_seq, position, content
                 FROM product_lina_permissions.mails ORDER BY position",
                &[],
            )
            .await?,
        files: tx
            .query(
                "SELECT request_id::text, log_seq, mail, content
                 FROM product_lina_permissions.mail_files ORDER BY position",
                &[],
            )
            .await?,
    })
}

type Key = (String, i64);

fn key(row: &Row) -> Key {
    (row.get(0), row.get(1))
}

/// The entries in their order, the messages with a live source and the last place in the journal.
type Journal = (Vec<Logged>, HashMap<Uuid, SourceState>, i64);

fn assemble(rows: Rows) -> Result<Journal, Unreadable> {
    let mut files: HashMap<(Key, i64), Vec<Vec<u8>>> = HashMap::new();
    for row in &rows.files {
        let mail = files.entry((key(row), row.get(2))).or_default();
        mail.push(row.get(3));
    }
    let mut mails: HashMap<Key, Vec<MailDraft>> = HashMap::new();
    for row in &rows.mails {
        let bytes = files.remove(&(key(row), row.get(2))).unwrap_or_default();
        let mail = codec::decode_mail(row.get(3), bytes)?;
        mails.entry(key(row)).or_default().push(mail);
    }
    let bodies: HashMap<Key, &str> = rows.contents.iter().map(|r| (key(r), r.get(2))).collect();
    let events: HashMap<Key, &Row> = rows.dispatches.iter().map(|r| (key(r), r)).collect();
    let mut entries = Vec::with_capacity(rows.journal.len());
    let mut sources = HashMap::new();
    let mut last = 0;
    for row in &rows.journal {
        let key = key(row);
        let global_seq: i64 = row.get(2);
        if global_seq <= last {
            return Err("two entries have one place");
        }
        last = global_seq;
        let body = bodies.get(&key).copied();
        let content: bool = row.get(5);
        let withdrawn = content && body.is_none();
        if content {
            let origin = Uuid::parse(row.get(3)).ok_or("id")?;
            let state = if withdrawn {
                SourceState::Withdrawn
            } else {
                SourceState::Live
            };
            sources.insert(origin, state);
        }
        let kind: &str = row.get(4);
        let entry = match (kind, row.get::<_, Option<&str>>(6)) {
            ("send", shape) => codec::from_event(
                event(events.get(&key).ok_or("a missing event")?)?,
                body.or(shape),
            )?,
            (_, None) => return Err("the shape of an entry"),
            (kind, Some(shape)) => match body {
                Some(body) => {
                    codec::decode(kind, body, Some(mails.remove(&key).unwrap_or_default()))?
                }
                None => codec::decode(kind, shape, None)?.redacted(),
            },
        };
        entries.push(Logged {
            key: LogKey {
                request_id: Uuid::parse(&key.0).ok_or("id")?,
                log_seq: codec::placed(key.1)?,
            },
            entry,
            withdrawn,
        });
    }
    Ok((entries, sources, last))
}

fn event(row: &Row) -> Result<codec::Event, Unreadable> {
    let hash = |index| -> Option<[u8; 32]> {
        let bytes: Option<&[u8]> = row.get(index);
        bytes?.try_into().ok()
    };
    let attempt: Option<i64> = row.get(4);
    let send = attempt.map(|attempt| {
        Ok::<_, Unreadable>(Dispatch {
            act: hash(5).ok_or("hash")?,
            receiver: hash(6).ok_or("hash")?,
            attempt: attempt.try_into().map_err(|_| "attempt")?,
        })
    });
    Ok(codec::Event {
        name: codec::event_name(row.get(2)).ok_or("event of a send")?,
        at: u64::try_from(row.get::<_, i64>(3)).map_err(|_| "time")?,
        send: send.transpose()?,
    })
}
