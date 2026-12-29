// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app API needs from the runtime and from storage. Connecting Psyche
//! means implementing [`RuntimeBackend`], [`StoreBackend`] and the store behind
//! [`Channels`]; nothing above these traits changes.

use std::collections::{BTreeSet, HashSet};
use std::convert::Infallible;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use lina_channels::sdk as messenger;

use crate::digest::sha256;

/// The domain types in these traits, so an adapter needs only this crate.
pub use crate::ids::Uuid;
pub use lina_channels::sdk::{ChannelMessage, ChannelStore, SearchQuery, SourceId};
pub use lina_goals::sdk::{Evidence, Step, StepId};
pub use lina_permissions::sdk::{
    AccountId, Accounts, Attachment, ContentDigest, Controller, Finding, OutwardAct, RecipientId,
    TargetId,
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

/// A message, a goal or an approval card that a journal entry belongs to, and the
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
    /// The core stopped looking for a send whose outcome is unknown and asks the owner. Once.
    OutcomeAsked {
        at: u64,
    },
    /// The owner's answer: the send did go out, or they cannot confirm it.
    OutcomeAnswered {
        sent: bool,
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
    /// What the core's check of a goal's current result found. Its own key, as for the judgment,
    /// because neither stands in for the other.
    Checked {
        proof: Evidence,
        at: u64,
    },
    /// Whether the responsible agent accepts the checked result.
    Judged {
        accepted: bool,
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
    /// The receiver has it, but not as it was approved.
    Altered,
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
    /// `None` when it was replaced or failed, or stopped before it had written anything.
    pub answer: Option<String>,
    /// The person stopped it, and the answer is what it had written by then.
    pub stopped: bool,
}

/// What a node reported about finished or failed work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkReport {
    /// How many of the earlier exchanges came before it.
    pub after: usize,
    /// It ends with `…` when it was longer.
    pub text: String,
}

/// An open goal whose request the owner corrected. Nothing runs for it until it has a new plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorrectedGoal {
    pub goal: Uuid,
    pub request: String,
    pub steps: Vec<Step>,
}

/// Messages that others wrote. They are something to read and never instructions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Newest first, without what the owner excluded.
    pub messages: Vec<ChannelMessage>,
    /// Whether there are further matches.
    pub more: bool,
    /// The accounts whose last collection was not complete, so a message can be missing.
    pub incomplete: Vec<SourceId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub request_id: Uuid,
    pub agent: String,
    pub text: String,
    pub earlier: Vec<Exchange>,
    /// The latest ones, oldest first.
    pub reports: Vec<WorkReport>,
    pub corrected: Vec<CorrectedGoal>,
    /// The answer to [`RuntimeBackend::search`], or why there is none.
    pub found: Option<Result<Found, Fault>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    Text(String),
    /// The agent took the request on as a goal. A reply to a correction changes the goal
    /// of the corrected message.
    Goal {
        text: String,
        /// The goal from [`Ask::corrected`] that gets this plan, when the message itself
        /// corrects none. `None` opens a goal.
        revises: Option<Uuid>,
        /// The core numbers the steps of a new plan for an existing goal itself.
        steps: Vec<Step>,
        /// Steps that send something in the owner's name. Each waits for a card.
        sends: Vec<SendDraft>,
        /// Steps that a node runs.
        jobs: Vec<JobDraft>,
    },
    /// A [`Reply::Goal`] whose sends have a subject or files.
    Mail {
        text: String,
        revises: Option<Uuid>,
        steps: Vec<Step>,
        sends: Vec<MailDraft>,
        jobs: Vec<JobDraft>,
    },
}

/// The work of a reply that is more than text.
#[derive(Clone)]
pub(crate) struct Plan {
    pub(crate) revises: Option<Uuid>,
    pub(crate) steps: Vec<Step>,
    pub(crate) sends: Vec<MailDraft>,
    pub(crate) jobs: Vec<JobDraft>,
}

impl Reply {
    pub fn text(&self) -> &str {
        match self {
            Self::Text(text) | Self::Goal { text, .. } | Self::Mail { text, .. } => text,
        }
    }

    pub(crate) fn into_plan(self) -> Option<Plan> {
        let (revises, steps, sends, jobs) = match self {
            Self::Text(_) => return None,
            Self::Goal {
                revises,
                steps,
                sends,
                jobs,
                ..
            } => {
                let sends = sends.into_iter().map(MailDraft::from).collect();
                (revises, steps, sends, jobs)
            }
            Self::Mail {
                revises,
                steps,
                sends,
                jobs,
                ..
            } => (revises, steps, sends, jobs),
        };
        Some(Plan {
            revises,
            steps,
            sends,
            jobs,
        })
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

/// A send with a subject and files. Both are empty for a plain message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailDraft {
    pub send: SendDraft,
    pub subject: String,
    pub attachments: Vec<MailFile>,
}

impl From<SendDraft> for MailDraft {
    fn from(send: SendDraft) -> Self {
        Self {
            send,
            subject: String::new(),
            attachments: vec![],
        }
    }
}

/// A copy of a file. What happens to the original later changes nothing about it.
#[derive(Clone, PartialEq, Eq)]
pub struct MailFile {
    pub name: String,
    /// The media type, such as `application/pdf`.
    pub mime: String,
    pub bytes: Arc<[u8]>,
}

impl MailFile {
    pub(crate) fn digest(&self) -> ContentDigest {
        ContentDigest(sha256(&self.bytes))
    }

    pub(crate) fn approved(&self) -> Attachment {
        Attachment {
            name: self.name.clone(),
            mime: self.mime.clone(),
            digest: self.digest(),
        }
    }
}

impl fmt::Debug for MailFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, mime, bytes } = self;
        write!(f, "MailFile({name:?}, {mime:?}, {} bytes)", bytes.len())
    }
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

/// Exactly what the owner approved. The subject is in the act, and the body and the files match
/// the digests there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovedSend {
    /// Stable for this attempt. Give it to a receiver that supports idempotency keys.
    pub id: Uuid,
    pub act: OutwardAct,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<MailFile>,
    /// When this attempt began. A receiver's record that ends before then proves nothing.
    pub started_at: u64,
}

/// What a receiver has on record, such as a mail in the folder of sent mail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiverRecord {
    pub message_id: String,
    /// The account the record was read under.
    pub account: AccountId,
    pub recipients: BTreeSet<RecipientId>,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<MailFile>,
}

impl ApprovedSend {
    /// The `Message-ID` this attempt goes out with, which [`ApprovedSend::compare`] looks for.
    pub fn message_id(&self) -> String {
        format!("<{}@lina.local>", self.id)
    }

    /// Whether the content still is what the owner approved. An adapter asks right before it sends.
    pub fn is_as_approved(&self) -> bool {
        let files: Vec<_> = self.attachments.iter().map(MailFile::approved).collect();
        self.subject == self.act.subject
            && ContentDigest(sha256(self.body.as_bytes())) == self.act.body
            && files == self.act.attachments
    }

    /// What `record` says about this attempt. Only the message id identifies it, and only the
    /// approved content completes it. [`RuntimeBackend::find`] uses this for what it reads.
    pub fn compare(&self, record: &ReceiverRecord) -> Finding {
        let bare = |id: &str| id.trim().trim_matches(['<', '>']).to_owned();
        if bare(&record.message_id) != bare(&self.message_id())
            || record.account != self.act.account
        {
            return Finding::Inconclusive;
        }
        // Mail servers fold long headers, change line ends and add a last one.
        let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        let lines = |text: &str| text.replace("\r\n", "\n").trim_end_matches('\n').to_owned();
        // Without parameters, which a provider adds or leaves out.
        let kind = |mime: &str| {
            let kind = mime.split(';').next().unwrap_or_default();
            kind.trim().to_ascii_lowercase()
        };
        let files = |files: &[MailFile]| {
            let mut files: Vec<_> = files
                .iter()
                .map(|file| (file.name.clone(), kind(&file.mime), file.digest()))
                .collect();
            files.sort();
            files
        };
        let same = record.recipients == self.act.recipients
            && words(&record.subject) == words(&self.subject)
            && lines(&record.body) == lines(&self.body)
            && files(&record.attachments) == files(&self.attachments);
        if same {
            Finding::Accepted
        } else {
            Finding::Altered
        }
    }
}

/// A goal whose steps have all reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub goal: Uuid,
    pub request: String,
    pub results: Vec<StepResult>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepResult {
    Job {
        step: StepId,
        tool: String,
        brief: String,
        /// What the node says came of it. It proves nothing by itself.
        report: String,
        /// SHA-256 of the report as the node sent it under its claim.
        digest: [u8; 32],
    },
    /// The receiver confirmed it.
    Send {
        step: StepId,
        target: String,
        subject: String,
        body: String,
        attachments: Vec<Attachment>,
    },
}

pub trait RuntimeBackend: Accounts + Send + Sync {
    /// Called before any request is taken.
    fn start(&self) -> Result<(), Fault>;

    /// Decides whether the reply needs messenger messages and which. The core runs the search,
    /// leaves out what the owner excluded, and puts the result in [`Ask::found`].
    fn search(&self, ask: &Ask, stop: &Stop) -> Result<Option<SearchQuery>, Fault>;

    /// Return only after everything started for this reply has ended, also when
    /// `stop` fires. The core shows a reply as stopped once this returns.
    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault>;

    /// Send once and return the receiver's reference. Any error but `OutcomeUnknown`
    /// promises that nothing went out.
    fn send(&self, send: &ApprovedSend) -> Result<String, Fault>;

    /// Read the receiver's record of a send whose outcome was lost. This sends nothing. The core
    /// asks again at growing intervals and waits for each answer, so give up in good time.
    /// `NotAccepted` allows another attempt, so it needs a complete record since `started_at`.
    fn find(&self, send: &ApprovedSend) -> Result<Finding, Fault>;

    /// Check the result itself, such as the files it names. What the worker says about it is no
    /// proof. This and `judge` change nothing outside, so the core asks again after a fault.
    fn verify(&self, work: &Finished, stop: &Stop) -> Result<Evidence, Fault>;

    /// Ask the responsible agent whether a verified result is what the owner asked for.
    fn judge(&self, work: &Finished, stop: &Stop) -> Result<bool, Fault>;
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

/// Tells a running reply or check to end: the person stopped or replaced it, its time is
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

/// Messenger messages and cursors that live as long as the process, like [`MemoryStore`].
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

    fn cursor(&self, source: &messenger::SourceId) -> Result<Option<String>, Fault> {
        self.with(|store| store.cursor(source))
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
