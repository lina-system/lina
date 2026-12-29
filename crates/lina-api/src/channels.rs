// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The messenger routes. The store applies the exclusions to every read and every
//! batch, under one lock, so an exclusion holds for whatever comes after its answer.
//!
//! The collectors run plugins on a schedule and write to the same store.

use std::collections::HashSet;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lina_channels::sdk::*;

use crate::backend::{Channels, Fault, Found};
use crate::engine::Refusal;
use crate::http::Request;
use crate::json::Json;

const SEARCH: usize = 100;
const AROUND: usize = 50;
const EXCLUSION_BODY: usize = 64 * 1024;
/// A plugin whose cursor moves for ever must not run for ever.
const PASS_BATCHES: u32 = 100;

fn micros(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as i64)
}

pub(crate) struct Messengers(Mutex<Channels>);

fn invalid(message: impl Into<String>) -> Refusal {
    Refusal::new(400, "invalid_query", message)
}

/// The query names `name` with an id, or not at all.
fn id<T>(
    request: &Request,
    name: &str,
    new: fn(String) -> Result<T, InvalidId>,
) -> Result<Option<T>, Refusal> {
    let given = request.query(name).map(|text| new(text.to_owned()));
    given
        .transpose()
        .map_err(|error| invalid(format!("{name}: {error}")))
}

fn number(request: &Request, name: &str, default: usize, most: usize) -> Result<usize, Refusal> {
    match request.query(name) {
        None => Ok(default),
        Some(text) => text
            .parse()
            .ok()
            .filter(|number| *number <= most)
            .ok_or_else(|| invalid(format!("{name} is a number up to {most}"))),
    }
}

fn time(request: &Request, name: &str) -> Result<Option<i64>, Refusal> {
    let given = request.query(name).map(str::parse);
    given
        .transpose()
        .map_err(|_| invalid(format!("{name} is a number of microseconds")))
}

fn room(room: &RoomKey) -> [(&'static str, Json); 2] {
    [
        ("source", room.source.as_str().into()),
        ("room", room.room.as_str().into()),
    ]
}

fn message(stored: &StoredMessage) -> Json {
    let message = &stored.message;
    let attachments: Vec<_> = message
        .attachments
        .iter()
        .map(|file| {
            Json::object([
                ("name", file.name.as_str().into()),
                ("kind", file.kind.clone().into()),
                (
                    "size",
                    file.size.and_then(|size| i64::try_from(size).ok()).into(),
                ),
            ])
        })
        .collect();
    let [source, place] = room(&message.room);
    Json::object([
        ("id", message.uid().to_string().into()),
        source,
        place,
        ("room_name", message.room_name.clone().into()),
        (
            "author",
            Json::object([
                ("id", message.author.id.as_str().into()),
                ("name", message.author.name.clone().into()),
            ]),
        ),
        ("timestamp_us", message.timestamp_us.into()),
        ("edited_us", message.edited_us.into()),
        ("text", message.body.as_str().into()),
        ("attachments", attachments.into()),
    ])
}

fn messages(stored: &[StoredMessage]) -> Json {
    stored.iter().map(message).collect::<Vec<_>>().into()
}

fn count(number: u64) -> Json {
    Json::Int(number as i64)
}

/// Without it, a collector that stopped would look like a room where nobody writes.
fn incomplete(store: &Channels) -> Result<Json, Refusal> {
    let sources = store.incomplete()?.into_iter().map(|(source, code)| {
        Json::object([
            ("source", source.as_str().into()),
            ("code", code.as_str().into()),
        ])
    });
    Ok(sources.collect::<Vec<_>>().into())
}

impl Messengers {
    pub(crate) fn new(store: Channels) -> Self {
        Self(Mutex::new(store))
    }

    fn store(&self) -> MutexGuard<'_, Channels> {
        self.0.lock().expect("messengers")
    }

    /// For the runtime, under the same exclusions as every other read.
    pub(crate) fn find(&self, query: SearchQuery) -> Result<Found, Fault> {
        let store = self.store();
        let page = store.search(&SearchQuery {
            limit: query.limit.min(SEARCH),
            ..query
        })?;
        let incomplete = store.incomplete()?.into_iter();
        Ok(Found {
            messages: page.messages.into_iter().map(|m| m.message).collect(),
            more: page.more,
            incomplete: incomplete.map(|(source, _)| source).collect(),
        })
    }

    /// `body` reads the body up to a limit. `None` when there is no such route.
    pub(crate) fn answer(
        &self,
        request: &Request,
        path: &[&str],
        body: impl FnOnce(usize) -> Result<Vec<u8>, Refusal>,
    ) -> Option<Result<Json, Refusal>> {
        let (method, answer): (_, &dyn Fn() -> _) = match path {
            ["rooms"] => ("GET", &|| self.rooms()),
            ["messages"] => ("GET", &|| self.search(request)),
            ["context"] => ("GET", &|| self.context(request)),
            ["exclusions"] => ("GET", &|| self.exclusions()),
            ["batches" | "exclude" | "allow"] => {
                return Some(request.expect("POST").and_then(|()| match path {
                    ["batches"] => self.batch(request, body),
                    _ => self.change(path == ["exclude"], &body(EXCLUSION_BODY)?),
                }));
            }
            _ => return None,
        };
        Some(request.expect(method).and_then(|()| answer()))
    }

    fn batch(
        &self,
        request: &Request,
        body: impl FnOnce(usize) -> Result<Vec<u8>, Refusal>,
    ) -> Result<Json, Refusal> {
        let source = id(request, "source", SourceId::new)?;
        let source = source.ok_or_else(|| invalid("source is required"))?;
        let format = request.query("format").unwrap_or("plugin");
        if !["plugin", "discord", "imessage"].contains(&format) {
            return Err(invalid("format is plugin, discord or imessage"));
        }
        let body = body(MAX_BATCH_BYTES)?;
        let received = SystemTime::now();
        let now = micros(received);
        // Reading a large batch takes a while, so it does not hold the lock.
        // The store asks the policy again, which can have changed meanwhile.
        let policy = self.store().exclusions()?;
        let mut batch = match format {
            "discord" => read_discord_jsonl(&*body, &source, &policy, now),
            "imessage" => read_imessage_jsonl(&*body, &source, &policy, now),
            _ => read_plugin_batch(&*body, &source, &policy, now),
        };
        let (status, code) = match batch.status {
            PassStatus::Complete => ("complete", None),
            PassStatus::Partial(code) => ("partial", Some(code)),
            PassStatus::Failed(code) => ("failed", Some(code)),
        };
        // Whoever pushes a batch did not start from the stored cursor, so taking this one
        // could make a collector skip messages. The answer gives it back to the sender.
        let (cursor, excluded, rejected) = (batch.cursor.take(), batch.excluded, batch.rejected);
        let report = self.store().store_batch(batch, received)?;
        Ok(Json::object([
            ("source", source.as_str().into()),
            ("status", status.into()),
            ("code", code.map(PassCode::as_str).into()),
            ("cursor", cursor.into()),
            ("stored", count(report.stored)),
            ("revised", count(report.revised)),
            ("duplicate", count(report.duplicate)),
            ("excluded", count(excluded + report.excluded)),
            ("rejected", count(rejected)),
        ]))
    }

    fn rooms(&self) -> Result<Json, Refusal> {
        let store = self.store();
        let rooms: Vec<_> = store
            .list_rooms()?
            .into_iter()
            .map(|summary| {
                let [source, place] = room(&summary.key);
                Json::object([
                    source,
                    place,
                    ("name", summary.name.into()),
                    ("messages", count(summary.messages)),
                    ("latest_us", summary.latest_us.into()),
                ])
            })
            .collect();
        Ok(Json::object([
            ("rooms", rooms.into()),
            ("incomplete", incomplete(&store)?),
        ]))
    }

    fn search(&self, request: &Request) -> Result<Json, Refusal> {
        let source = id(request, "source", SourceId::new)?;
        let room = match (id(request, "room", RoomId::new)?, &source) {
            (None, _) => None,
            (Some(room), Some(source)) => Some(RoomKey::new(source.clone(), room)),
            (Some(_), None) => return Err(invalid("a room needs its source")),
        };
        let query = SearchQuery {
            text: request.query("text").unwrap_or_default().to_owned(),
            source,
            room,
            author: request.query("author").map(str::to_owned),
            since_us: time(request, "since_us")?,
            until_us: time(request, "until_us")?,
            limit: number(request, "limit", SearchQuery::default().limit, SEARCH)?,
        };
        let store = self.store();
        let page = store.search(&query)?;
        Ok(Json::object([
            ("messages", messages(&page.messages)),
            ("more", page.more.into()),
            ("incomplete", incomplete(&store)?),
        ]))
    }

    fn context(&self, request: &Request) -> Result<Json, Refusal> {
        let uid = request.query("message").unwrap_or_default();
        let uid = uid
            .parse::<MessageUid>()
            .map_err(|_| invalid("message is the id of a message"))?;
        let before = number(request, "before", 5, AROUND)?;
        let after = number(request, "after", 5, AROUND)?;
        let context = self.store().room_context(&uid, before, after)?;
        // An excluded message is not told apart from one that was never there.
        let context =
            context.ok_or_else(|| Refusal::new(404, "unknown_message", "no such message"))?;
        Ok(Json::object([
            ("before", messages(&context.before)),
            ("message", message(&context.message)),
            ("after", messages(&context.after)),
        ]))
    }

    fn exclusions(&self) -> Result<Json, Refusal> {
        let policy = self.store().exclusions()?;
        let exclusions: Vec<_> = policy
            .exclusions()
            .map(|exclusion| match exclusion {
                Exclusion::Source(source) => {
                    Json::object([("source", source.as_str().into()), ("room", Json::Null)])
                }
                Exclusion::Room(key) => Json::object(room(&key)),
            })
            .collect();
        Ok(Json::object([("exclusions", exclusions.into())]))
    }

    fn change(&self, exclude: bool, body: &[u8]) -> Result<Json, Refusal> {
        let bad = |message: &str| Refusal::new(400, "invalid_exclusion", message);
        let body = std::str::from_utf8(body).ok().and_then(Json::parse);
        let Some(Json::Object(fields)) = &body else {
            return Err(bad("a JSON object is required"));
        };
        // A misspelt room would exclude, or allow, the whole source.
        let (mut source, mut place) = (None, None);
        for (name, value) in fields {
            match (name.as_str(), value) {
                ("source", Json::Text(text)) => source = SourceId::new(text.as_str()).ok(),
                ("room", Json::Text(text)) => {
                    let room = RoomId::new(text.as_str());
                    place = Some(room.map_err(|error| bad(&error.to_string()))?);
                }
                ("room", Json::Null) => {}
                _ => return Err(bad("only a source and a room are taken")),
            }
        }
        let source = source.ok_or_else(|| bad("source is required"))?;
        let exclusion = match place {
            Some(room) => Exclusion::Room(RoomKey::new(source, room)),
            None => Exclusion::Source(source),
        };
        let mut store = self.store();
        let changed = if exclude {
            store.exclude(exclusion.clone())?
        } else {
            store.include(&exclusion)?
        };
        let policy = store.exclusions()?;
        let excluded = !match &exclusion {
            Exclusion::Source(source) => policy.allows_source(source),
            Exclusion::Room(room) => policy.allows(room),
        };
        Ok(Json::object([
            ("changed", changed.into()),
            ("excluded", excluded.into()),
        ]))
    }
}

/// A plugin that the core runs for one source.
#[derive(Clone, Debug)]
pub struct Collector {
    pub source: SourceId,
    pub command: PluginCommand,
    /// The pause between two passes.
    pub every: Duration,
    /// How long one pass may take with all its batches. The time limit of the command
    /// holds for one batch.
    pub limit: Duration,
}

/// What one pass brought in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Collected {
    pub batches: u32,
    pub report: IngestReport,
    /// Items refused as malformed or with an impossible time.
    pub rejected: u64,
    /// Complete only when every batch was.
    pub status: PassStatus,
    /// The pass reached its bounds before the plugin had handed in everything.
    pub more: bool,
}

impl Collector {
    /// Runs one pass from the stored cursor, batch after batch while the plugin has more.
    /// Each batch is stored before the next one starts. After an error the next pass
    /// starts from the last batch that was stored. An excluded source runs nothing.
    pub fn collect_once(&self, channels: &Mutex<Channels>) -> Result<Collected, Fault> {
        self.pass(channels, &AtomicBool::new(false))
    }

    fn pass(&self, channels: &Mutex<Channels>, ended: &AtomicBool) -> Result<Collected, Fault> {
        let store = || channels.lock().expect("messenger store");
        let begun = Instant::now();
        let mut pass = Collected {
            batches: 0,
            report: IngestReport::default(),
            rejected: 0,
            status: PassStatus::Complete,
            more: false,
        };
        loop {
            // The owner can exclude a room between two batches. A plugin can take
            // minutes, so it does not hold the lock.
            let (policy, cursor) = {
                let store = store();
                (store.exclusions()?, store.cursor(&self.source)?)
            };
            let request = PluginRequest::new(self.source.clone(), cursor.clone(), &policy);
            let Some(request) = request else {
                pass.more = false;
                return Ok(pass);
            };
            let mut command = self.command.clone();
            let left = self.limit.saturating_sub(begun.elapsed());
            command.timeout = command.timeout.min(left);
            let now = micros(SystemTime::now());
            let mut batch = command.collect_until(&request, &policy, now, ended);
            if ended.load(Ordering::SeqCst) {
                // The core cut it off, which says nothing about the source.
                return Ok(pass);
            }
            pass.more = goes_on(&batch, cursor.as_deref());
            // One pass has one status, or its last batch would hide what an earlier one missed.
            match batch.status {
                PassStatus::Complete => batch.status = pass.status,
                // An earlier batch was read.
                PassStatus::Failed(code) if pass.batches > 0 => {
                    pass.status = PassStatus::Partial(code);
                }
                status => pass.status = status,
            }
            let (excluded, rejected) = (batch.excluded, batch.rejected);
            let report = store().store_batch(batch, SystemTime::now())?;
            pass.batches += 1;
            pass.rejected += rejected;
            pass.report.stored += report.stored;
            pass.report.revised += report.revised;
            pass.report.duplicate += report.duplicate;
            pass.report.excluded += excluded + report.excluded;
            if !pass.more || pass.batches == PASS_BATCHES || begun.elapsed() >= self.limit {
                return Ok(pass);
            }
        }
    }
}

/// Whether to ask the plugin again at once.
fn goes_on(batch: &PluginBatch, asked: Option<&str>) -> bool {
    let waits = matches!(
        batch.status,
        PassStatus::Failed(_)
            | PassStatus::Partial(
                PassCode::AuthExpired
                    | PassCode::CredentialMissing
                    | PassCode::GrantRefused
                    | PassCode::RateLimited
                    | PassCode::Unavailable
            )
    );
    // Some plugins give a new cursor each time, also when there was nothing to read.
    let brought = !batch.messages.is_empty() || batch.excluded + batch.rejected > 0;
    !waits
        && batch.cursor.is_some()
        && batch.cursor.as_deref() != asked
        && batch.has_more.unwrap_or(brought)
}

/// The running collectors, each on a thread of its own so that a slow one holds up no
/// other. Dropping it ends them and the plugins they run.
pub struct Collectors {
    ended: Arc<AtomicBool>,
    running: Vec<(Arc<Mutex<ChannelPass>>, JoinHandle<()>)>,
}

impl Collectors {
    /// `channels` writes to the store the server reads from. The first pass starts at once.
    pub fn start(channels: Channels, collectors: Vec<Collector>) -> io::Result<Self> {
        let invalid = |message| Err(io::Error::new(io::ErrorKind::InvalidInput, message));
        let mut sources = HashSet::new();
        for collector in &collectors {
            if !sources.insert(&collector.source) {
                return invalid("two collectors would share the cursor of one source");
            }
            if !collector.command.program.is_absolute() {
                return invalid("a collector needs the absolute path of its program");
            }
            if collector.every.is_zero() || collector.command.timeout.is_zero() {
                return invalid("a collector needs a pause and a time limit");
            }
            // The pass would end each such batch early and never get past it.
            if collector.command.timeout > collector.limit {
                return invalid("one batch may not take longer than a pass");
            }
        }
        let channels = Arc::new(Mutex::new(channels));
        let ended = Arc::new(AtomicBool::new(false));
        let running = collectors.into_iter().map(|collector| {
            let pass = ChannelPass::new(collector.source.as_str(), "core");
            let pass = Arc::new(Mutex::new(pass));
            let (channels, ended, kept) = (channels.clone(), ended.clone(), pass.clone());
            let thread = thread::spawn(move || collector.run(&channels, &ended, &kept));
            (pass, thread)
        });
        Ok(Self {
            running: running.collect(),
            ended,
        })
    }

    /// The latest good and failed pass of each source. Unlike the status in the store,
    /// it also shows that the store itself failed.
    pub fn passes(&self) -> Vec<ChannelPass> {
        let passes = self.running.iter();
        passes
            .map(|(pass, _)| pass.lock().expect("collector status").clone())
            .collect()
    }
}

impl Drop for Collectors {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::SeqCst);
        for (_, thread) in &self.running {
            thread.thread().unpark();
        }
        for (_, thread) in self.running.drain(..) {
            let _ = thread.join();
        }
    }
}

impl Collector {
    fn run(&self, channels: &Mutex<Channels>, ended: &AtomicBool, kept: &Mutex<ChannelPass>) {
        while !ended.load(Ordering::SeqCst) {
            let result = self.pass(channels, ended);
            let at = SystemTime::now();
            {
                let mut kept = kept.lock().expect("collector status");
                match result {
                    // Excluded or cut off by the end of the core.
                    Ok(pass) if pass.batches == 0 => false,
                    Ok(pass) => match pass.status {
                        PassStatus::Complete => {
                            let IngestReport {
                                stored,
                                revised,
                                duplicate,
                                ..
                            } = pass.report;
                            kept.record_good(at, ItemCount::Count(stored + revised + duplicate))
                        }
                        PassStatus::Partial(code) | PassStatus::Failed(code) => {
                            kept.record_failed(at, code.as_str())
                        }
                    },
                    Err(fault) => kept.record_failed(at, fault.kind.code()),
                };
            }
            let paused = Instant::now();
            while !ended.load(Ordering::SeqCst) {
                let left = self.every.saturating_sub(paused.elapsed());
                if left.is_zero() {
                    break;
                }
                thread::park_timeout(left);
            }
        }
    }
}
