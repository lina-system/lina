// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app API needs from the runtime and from storage. Connecting Psyche
//! means implementing [`RuntimeBackend`], [`StoreBackend`] and the store behind
//! [`Channels`]; nothing above these traits changes.

use std::collections::HashSet;
use std::convert::Infallible;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use lina_channels::sdk as messenger;

/// The domain types in these traits, so an adapter needs only this crate.
pub use crate::ids::Uuid;
pub use lina_channels::sdk::ChannelStore;
pub use lina_goals::sdk::{Step, StepId};
pub use lina_permissions::sdk::{
    AccountId, Accounts, Controller, Finding, OutwardAct, RecipientId, TargetId,
};

/// The four ways a backend call can go wrong. Each asks for another reaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// Understood and declined. The same request is declined again.
    Refused,
    /// Nothing happened. The same request can work later.
    Transient,
    /// A part the core cannot work without has stopped.
    DependencyDown,
    /// It may have happened. Nobody repeats it to find out.
    OutcomeUnknown,
}

impl FaultKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::Transient => "transient",
            Self::DependencyDown => "dependency_down",
            Self::OutcomeUnknown => "outcome_unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub kind: FaultKind,
    pub message: String,
}

impl Fault {
    pub fn new(kind: FaultKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.code(), self.message)
    }
}

impl std::error::Error for Fault {}

/// A message, or the approval card, that a journal entry belongs to, and the
/// entry's place in its log. No key is ever written twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LogKey {
    pub request_id: Uuid,
    pub log_seq: u64,
}

impl LogKey {
    /// The one place for how a reply ended, so a message cannot get two answers.
    pub const END: u64 = u64::MAX;
}

/// All times are Unix milliseconds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Asked {
        text: String,
        corrects: Option<Uuid>,
        at: u64,
        deadline: u64,
        /// The Telegram bot it came through, which also gets the reply.
        telegram: Option<i64>,
    },
    /// A Telegram message that is not the owner's own text. Nothing acts on it.
    Kept {
        text: String,
        forwarded_from: Option<String>,
        bot: i64,
        at: u64,
    },
    Delta(String),
    Ended {
        outcome: Outcome,
        at: u64,
    },
    /// Written before anything is sent. It uses up the approval and starts the attempt.
    Decided {
        approve: bool,
        at: u64,
    },
    Sent {
        result: SendResult,
        at: u64,
    },
    /// Alerts to Telegram were turned on or off. A journal without it has them on.
    TelegramAlerts {
        on: bool,
        at: u64,
    },
    Alerted {
        step: AlertStep,
        at: u64,
    },
    Job {
        step: JobStep,
        at: u64,
    },
    /// A Telegram command that changes the exclusions was carried out. A repeat of its
    /// message must not undo what the owner decided since.
    Commanded {
        at: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Reply(Reply),
    /// The person stopped it, and its run has ended.
    Stopped,
    TimedOut,
    /// The core restarted before the reply ended.
    Interrupted,
    Failed(Fault),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendResult {
    /// The receiver's own reference for what it took.
    Accepted(String),
    NotSent,
    Unknown,
}

/// What became of one alert to the owner's Telegram chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertStep {
    /// Written before the bridge gets it. Until a receipt says otherwise, it may have arrived.
    Attempted {
        /// No part of the text follows.
        last: bool,
    },
    Received,
    /// It can be tried again.
    NotReceived,
    /// Telegram will never take it.
    Refused,
}

/// The claims of a job on a node, one after another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobStep {
    Claimed {
        node: String,
        claim_hash: [u8; 32],
    },
    Started,
    /// The node did not start it.
    Released,
    /// The node was silent for too long. Another claim may start the job again.
    Lost,
    Ended(JobEnd),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobEnd {
    /// SHA-256 of the report as the node sent it.
    pub digest: [u8; 32],
    /// The tool ended by itself, without an error and with a result.
    pub finished: bool,
    pub exit_code: Option<i64>,
    pub result: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appended {
    New,
    /// The key was taken. The entry that has it stays as it is.
    Exists,
}

/// The core's journal. It has one writer at a time.
///
/// A `Transient` error means that nothing was written. After any other error the
/// core stops taking requests until it restarts and reads the journal again.
pub trait StoreBackend: Send {
    /// Take the write lock, migrate, and return every entry in the order it was written.
    fn open(&mut self) -> Result<Vec<(LogKey, Entry)>, Fault>;
    fn append(&mut self, key: LogKey, entry: &Entry) -> Result<Appended, Fault>;
}

/// A finished request and its answer, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exchange {
    pub request: String,
    /// `None` when it was replaced, stopped or failed.
    pub answer: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub request_id: Uuid,
    pub agent: String,
    pub text: String,
    pub earlier: Vec<Exchange>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Text(String),
    /// The agent took the request on as a goal.
    Goal {
        text: String,
        steps: Vec<Step>,
        /// Steps that send something in the owner's name. Each waits for a card.
        sends: Vec<SendDraft>,
        /// Steps that a node runs.
        jobs: Vec<JobDraft>,
    },
}

impl Reply {
    pub fn text(&self) -> &str {
        match self {
            Self::Text(text) | Self::Goal { text, .. } => text,
        }
    }
}

/// The step must declare no outputs, since a send has only its receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendDraft {
    pub step: StepId,
    pub account: AccountId,
    pub target: TargetId,
    pub recipient: RecipientId,
    pub body: String,
}

/// The step must declare no outputs, since a node returns only text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobDraft {
    pub step: StepId,
    /// The name under which the node offers its tool.
    pub tool: String,
    /// What the tool reads.
    pub brief: String,
}

/// Exactly what the owner approved. The body matches the digest in the act.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedSend {
    /// Stable for this attempt. Give it to a receiver that supports idempotency keys.
    pub id: Uuid,
    pub act: OutwardAct,
    pub body: String,
}

pub trait RuntimeBackend: Accounts + Send + Sync {
    /// Called before any request is taken.
    fn start(&self) -> Result<(), Fault>;

    /// Return only after everything started for this reply has ended, also when
    /// `stop` fires. The core shows a reply as stopped once this returns.
    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault>;

    /// Send once and return the receiver's reference. Any error but `OutcomeUnknown`
    /// promises that nothing went out.
    fn send(&self, send: &ApprovedSend) -> Result<String, Fault>;

    /// Read the receiver's record of a send whose outcome was lost. This sends nothing.
    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault>;
}

type Write<'a> = dyn Fn(u64, &str) -> Result<(), Fault> + 'a;

/// Where a running reply writes its text. The numbers start at 1 without gaps.
pub struct ReplyLog<'a>(pub(crate) &'a Write<'a>);

impl ReplyLog<'_> {
    /// Repeating a number that is written changes nothing, so a runtime that lost
    /// the result can write the same piece again.
    pub fn write(&self, log_seq: u64, delta: &str) -> Result<(), Fault> {
        (self.0)(log_seq, delta)
    }
}

/// Tells a running reply to end: the person stopped or replaced it, its time is
/// over, or the core shuts down.
#[derive(Clone)]
pub struct Stop {
    state: Arc<(Mutex<bool>, Condvar)>,
    until: Instant,
}

impl Stop {
    pub(crate) fn new(limit: Duration) -> Self {
        Self {
            state: Arc::default(),
            until: Instant::now() + limit,
        }
    }

    pub(crate) fn fire(&self) {
        *self.state.0.lock().expect("stop flag") = true;
        self.state.1.notify_all();
    }

    pub(crate) fn fired(&self) -> bool {
        *self.state.0.lock().expect("stop flag")
    }

    /// Waits up to `limit` and returns whether the reply has to end.
    pub fn wait(&self, limit: Duration) -> bool {
        let left = self.until.saturating_duration_since(Instant::now());
        let flag = self.state.0.lock().expect("stop flag");
        let (flag, _) = self
            .state
            .1
            .wait_timeout_while(flag, limit.min(left), |fired| !*fired)
            .expect("stop flag");
        *flag || Instant::now() >= self.until
    }

    pub fn is_set(&self) -> bool {
        self.wait(Duration::ZERO)
    }
}

/// A journal that lives as long as the process. Clones share it, which lets a
/// test restart a core. It is not storage: an exit loses everything.
#[derive(Clone, Default)]
pub struct MemoryStore {
    journal: Arc<Mutex<Journal>>,
    writer: u64,
}

#[derive(Default)]
struct Journal {
    writer: u64,
    keys: HashSet<LogKey>,
    entries: Vec<(LogKey, Entry)>,
}

impl StoreBackend for MemoryStore {
    fn open(&mut self) -> Result<Vec<(LogKey, Entry)>, Fault> {
        let mut journal = self.journal.lock().expect("journal");
        journal.writer += 1;
        self.writer = journal.writer;
        Ok(journal.entries.clone())
    }

    fn append(&mut self, key: LogKey, entry: &Entry) -> Result<Appended, Fault> {
        let mut journal = self.journal.lock().expect("journal");
        if journal.writer != self.writer {
            return Err(Fault::new(
                FaultKind::DependencyDown,
                "another core took over the journal",
            ));
        }
        if !journal.keys.insert(key) {
            return Ok(Appended::Exists);
        }
        journal.entries.push((key, entry.clone()));
        Ok(Appended::New)
    }
}

/// Where messenger messages and the owner's exclusions are kept. An exclusion has to
/// outlive a restart, or the next pass collects what the owner excluded.
pub type Channels = Box<dyn ChannelStore<Error = Fault> + Send>;

/// Messenger messages that live as long as the process, like [`MemoryStore`].
#[derive(Clone)]
pub struct MemoryChannels(Arc<Mutex<messenger::MemoryChannelStore>>);

impl Default for MemoryChannels {
    fn default() -> Self {
        let store = messenger::MemoryChannelStore::new(messenger::Holder::Owner);
        Self(Arc::new(Mutex::new(store)))
    }
}

impl MemoryChannels {
    fn with<T>(
        &self,
        act: impl FnOnce(&mut messenger::MemoryChannelStore) -> Result<T, Infallible>,
    ) -> Result<T, Fault> {
        let Ok(result) = act(&mut self.0.lock().expect("messenger store"));
        Ok(result)
    }
}

impl ChannelStore for MemoryChannels {
    type Error = Fault;

    fn exclusions(&self) -> Result<messenger::ChannelExclusionPolicy, Fault> {
        self.with(|store| store.exclusions())
    }

    fn exclude(&mut self, exclusion: messenger::Exclusion) -> Result<bool, Fault> {
        self.with(|store| store.exclude(exclusion))
    }

    fn include(&mut self, exclusion: &messenger::Exclusion) -> Result<bool, Fault> {
        self.with(|store| store.include(exclusion))
    }

    fn ingest(
        &mut self,
        messages: Vec<messenger::ChannelMessage>,
        received_at: SystemTime,
    ) -> Result<messenger::IngestReport, Fault> {
        self.with(|store| store.ingest(messages, received_at))
    }

    fn store_batch(
        &mut self,
        batch: messenger::PluginBatch,
        received_at: SystemTime,
    ) -> Result<messenger::IngestReport, Fault> {
        self.with(|store| store.store_batch(batch, received_at))
    }

    fn incomplete(&self) -> Result<Vec<(messenger::SourceId, messenger::PassCode)>, Fault> {
        self.with(|store| store.incomplete())
    }

    fn list_rooms(&self) -> Result<Vec<messenger::RoomSummary>, Fault> {
        self.with(|store| store.list_rooms())
    }

    fn search(&self, query: &messenger::SearchQuery) -> Result<messenger::Page, Fault> {
        self.with(|store| store.search(query))
    }

    fn room_context(
        &self,
        uid: &messenger::MessageUid,
        before: usize,
        after: usize,
    ) -> Result<Option<messenger::RoomContext>, Fault> {
        self.with(|store| store.room_context(uid, before, after))
    }
}
