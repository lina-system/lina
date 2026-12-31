// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app API needs from the runtime and from storage. Connecting Psyche
//! means implementing [`RuntimeBackend`], [`StoreBackend`] and the store behind
//! [`Channels`]; nothing above these traits changes.

use std::collections::{BTreeMap, HashSet};
use std::convert::Infallible;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

use lina_channels::sdk as messenger;

/// The domain types in these traits, so an adapter needs only this crate.
pub use crate::ids::Uuid;
pub use lina_channels::sdk::{ChannelMessage, ChannelStore, SearchQuery, SourceId};
pub use lina_contract::fault::{Fault, FaultKind};
pub use lina_contract::outward::{ApprovedSend, MailFile, ReceiverRecord};
pub use lina_goals::sdk::{
    Access, Condition, Evidence, Input, OutputType, Step, StepId, StepKind, TypedOutput,
};
pub use lina_permissions::sdk::{
    AccountId, Accounts, Attachment, ContentDigest, Controller, Finding, OutwardAct, RecipientId,
    TargetId,
};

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
        /// What goes out. `None` when the owner rejected it.
        send: Option<Dispatch>,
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
    /// The owner withdrew the request behind an open goal, so nothing goes on for it.
    Dropped {
        at: u64,
    },
}

/// Names a send without saying what it is. It outlives the withdrawal of the request, so that
/// nothing goes out twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dispatch {
    /// SHA-256 of the goal and everything the owner approved.
    pub act: [u8; 32],
    /// SHA-256 of the goal and the receiver.
    pub receiver: [u8; 32],
    /// Counts from 1 within one act.
    pub attempt: u32,
}

/// Stands where the text of a withdrawn request was.
pub const WITHDRAWN: &str = "[withdrawn]";

impl Entry {
    /// The entry without anything that a person, an agent or a receiver wrote or is named by.
    /// Its shape stays, so a journal with such entries still replays to the same goals, cards
    /// and sends.
    pub fn redacted(&self) -> Self {
        let gone = || WITHDRAWN.to_owned();
        let mut entry = self.clone();
        match &mut entry {
            Self::Asked { text, .. } => *text = gone(),
            Self::Kept {
                text,
                forwarded_from,
                ..
            } => {
                *text = gone();
                *forwarded_from = forwarded_from.as_ref().map(|_| gone());
            }
            Self::Delta(text) => text.clear(),
            Self::Ended { outcome, .. } => match outcome {
                Outcome::Reply(reply) => reply.redact(),
                Outcome::Failed(fault) => fault.message = gone(),
                Outcome::Stopped | Outcome::TimedOut | Outcome::Interrupted => {}
            },
            Self::Sent {
                result: SendResult::Accepted(reference),
                ..
            }
            | Self::Checked {
                proof: Evidence::Verified(reference),
                ..
            } => *reference = gone(),
            Self::Job {
                step: JobStep::Ended(end),
                ..
            } => {
                end.digest = [0; 32];
                end.result = end.result.as_ref().map(|_| gone());
            }
            Self::Sent { .. }
            | Self::Checked { .. }
            | Self::Job { .. }
            | Self::Decided { .. }
            | Self::OutcomeAsked { .. }
            | Self::OutcomeAnswered { .. }
            | Self::Alerted { .. }
            | Self::Judged { .. }
            | Self::Commanded { .. }
            | Self::Dropped { .. } => {}
        }
        entry
    }

    /// Whether a withdrawal takes something from the entry.
    pub fn has_content(&self) -> bool {
        self.redacted() != *self
    }

    /// Whether something goes out because of the entry. It must not once the request is withdrawn.
    pub fn starts_send(&self) -> bool {
        matches!(self, Self::Decided { send: Some(_), .. })
    }
}

/// An entry as the journal still has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Logged {
    pub key: LogKey,
    pub entry: Entry,
    /// The request was withdrawn, and `entry` is what [`Entry::redacted`] leaves of it.
    pub withdrawn: bool,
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
    /// The next part is in the [`AlertLedger`], which knows its attempts from here on.
    Queued {
        /// No part of the text follows.
        last: bool,
    },
    /// Only in journals from before the ledger, and written before the bridge got it. Until a
    /// receipt says otherwise, it may have arrived.
    Attempted {
        /// No part of the text follows.
        last: bool,
    },
    Received,
    /// It can be tried again. Only for an [`Attempted`](Self::Attempted) part.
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
/// A `Transient` or `Refused` error means that nothing was written. After any other error the
/// core stops taking requests until it restarts and reads the journal again.
pub trait StoreBackend: Send {
    /// Take the write lock, migrate, and return every entry in the order it was written.
    fn open(&mut self) -> Result<Vec<Logged>, Fault>;

    /// `request` is the message the content comes from. When the owner withdrew it, only
    /// [`Entry::redacted`] is written, and an entry that [starts a send](Entry::starts_send) is
    /// refused. A store that cannot tell whether such an entry was stored, or that another writer
    /// may have replaced since, returns `DependencyDown`, so nothing goes out.
    fn append(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<Appended, Fault>;

    /// Whether the owner withdrew the request, also since the journal was read.
    fn is_withdrawn(&mut self, request: Uuid) -> Result<bool, Fault>;

    /// Removes for good what came from the request. The core reads the journal again after it.
    fn withdraw(&mut self, request: Uuid) -> Result<(), Fault>;

    /// The ledger that commits together with this journal.
    fn alerts(&mut self) -> &mut dyn AlertLedger;
}

/// One message of an alert to the owner's Telegram chat. A long alert has several.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct AlertPart {
    pub alert: Uuid,
    pub part: usize,
}

/// What the bridge says became of an attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertOutcome {
    Received,
    /// It certainly did not arrive and can be tried again.
    NotReceived,
    /// It did not arrive, and Telegram will never take it.
    Refused,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertState {
    /// It can be claimed.
    Due,
    /// It may have arrived, so nobody sends it again before a receipt says otherwise.
    Out,
    Received,
    Refused,
}

impl AlertState {
    /// Whether the part has ended.
    pub fn ended(self) -> bool {
        matches!(self, Self::Received | Self::Refused)
    }
}

/// The attempts at each part of an alert and what became of them. It holds references and never
/// the text. Faults mean the same as those of [`StoreBackend`], whose writer it shares.
pub trait AlertLedger {
    /// Call once after [`StoreBackend::open`] and before any claim. What was handed out before may
    /// have arrived. Returns every part that has not ended.
    fn recover(&mut self, at: u64) -> Result<Vec<(AlertPart, AlertState)>, Fault>;

    /// Records a part that is due to `bot`, together with its journal entry or not at all.
    fn enqueue(
        &mut self,
        part: AlertPart,
        bot: i64,
        at: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<(), Fault>;

    /// Takes the right to send a part once and returns the number of the attempt, which is saved
    /// by then. `None` when it may not be sent now. Only for a part of which the caller was given
    /// no attempt that is still open.
    fn claim(&mut self, part: AlertPart, at: u64) -> Result<Option<u32>, Fault>;

    /// Records what became of an attempt and returns the state after it. When the part has ended,
    /// the journal entry is saved together with that. Proof of arrival counts for every attempt,
    /// anything else only for the latest. `None` when there was no such attempt.
    fn settle(
        &mut self,
        part: AlertPart,
        attempt: u32,
        outcome: AlertOutcome,
        at: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<Option<AlertState>, Fault>;

    /// How many attempts were made at a part. An ended part may be forgotten after a while.
    fn attempts(&mut self, part: AlertPart) -> Result<Option<u32>, Fault>;
}

/// The key of an entry was taken, although the journal has only one writer.
pub fn taken_key() -> Fault {
    Fault::new(
        FaultKind::DependencyDown,
        "the journal has an entry this core did not write",
    )
}

/// A finished request and its answer, oldest first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exchange {
    pub request_id: Uuid,
    pub request: String,
    /// `None` when it was replaced or failed, or stopped before it had written anything.
    pub answer: Option<String>,
    /// The person stopped it, and the answer is what it had written by then.
    pub stopped: bool,
}

/// What a node reported about finished or failed work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkReport {
    /// Stays the same each time the report is part of an [`Ask`].
    pub id: Uuid,
    /// The message whose work it is about. A withdrawal of that message takes the report with it.
    pub origin: Option<Uuid>,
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
    /// The agent looked something up while it wrote the reply. It opens a goal like
    /// [`Reply::Mail`], in which the step of the research has already reported. The goal is only
    /// done once [`RuntimeBackend::verify`] confirms the sources.
    Researched {
        text: String,
        revises: Option<Uuid>,
        steps: Vec<Step>,
        sends: Vec<MailDraft>,
        research: Research,
    },
}

/// What workers of the agent found out for one reply. They change nothing outside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Research {
    pub step: StepId,
    /// The names under which the runtime keeps the records of the workers.
    pub workers: Vec<String>,
    /// What they were asked.
    pub brief: String,
    /// What they say came of it, and what could not be reached. It proves nothing by itself.
    pub report: String,
    /// The addresses that they read, from the records and not from the report. It is empty when
    /// none of them read one.
    pub sources: Vec<String>,
}

/// The work of a reply that is more than text.
#[derive(Clone)]
pub(crate) struct Plan {
    pub(crate) revises: Option<Uuid>,
    pub(crate) steps: Vec<Step>,
    pub(crate) sends: Vec<MailDraft>,
    pub(crate) jobs: Vec<JobDraft>,
    pub(crate) research: Option<Research>,
}

impl Reply {
    pub fn text(&self) -> &str {
        match self {
            Self::Text(text)
            | Self::Goal { text, .. }
            | Self::Mail { text, .. }
            | Self::Researched { text, .. } => text,
        }
    }

    pub(crate) fn with_note(mut self, note: &str) -> Self {
        let (Self::Text(text)
        | Self::Goal { text, .. }
        | Self::Mail { text, .. }
        | Self::Researched { text, .. }) = &mut self;
        *text = format!("{}\n\n{note}", text.trim_end());
        self
    }

    /// Takes these steps out of the plan, with what they send or have a node do, and the sends and
    /// jobs at these places.
    pub(crate) fn leave_out(
        &mut self,
        lost: &HashSet<StepId>,
        sends_at: &HashSet<usize>,
        jobs_at: &HashSet<usize>,
    ) {
        fn keep<T>(
            all: &mut Vec<T>,
            at: &HashSet<usize>,
            lost: &HashSet<StepId>,
            step: fn(&T) -> StepId,
        ) {
            let mut index = 0..;
            all.retain(|one| {
                let here = index.next().is_some_and(|index| at.contains(&index));
                !here && !lost.contains(&step(one))
            });
        }
        let steps = match self {
            Self::Text(_) => return,
            Self::Goal {
                steps, sends, jobs, ..
            } => {
                keep(sends, sends_at, lost, |send| send.step);
                keep(jobs, jobs_at, lost, |job| job.step);
                steps
            }
            Self::Mail {
                steps, sends, jobs, ..
            } => {
                keep(sends, sends_at, lost, |mail| mail.send.step);
                keep(jobs, jobs_at, lost, |job| job.step);
                steps
            }
            Self::Researched { steps, sends, .. } => {
                keep(sends, sends_at, lost, |mail| mail.send.step);
                steps
            }
        };
        steps.retain(|step| !lost.contains(&step.id));
    }

    /// Every step keeps its number and its place.
    fn redact(&mut self) {
        let step = |step: &mut Step| {
            *step = Step {
                kind: match step.kind {
                    StepKind::Worker => StepKind::Worker,
                    StepKind::Delegated(_) => StepKind::Delegated(WITHDRAWN.into()),
                },
                replaces: step.replaces,
                after: std::mem::take(&mut step.after),
                ..Step::new(step.id)
            }
        };
        let send = |send: &mut SendDraft| {
            *send = SendDraft {
                step: send.step,
                account: AccountId::new(WITHDRAWN).expect("valid id"),
                target: TargetId::new(WITHDRAWN).expect("valid id"),
                recipient: RecipientId::new(WITHDRAWN).expect("valid id"),
                body: WITHDRAWN.into(),
            }
        };
        let mail = |mail: &mut MailDraft| {
            send(&mut mail.send);
            mail.subject.clear();
            mail.attachments.clear();
        };
        let (text, steps, jobs) = match self {
            Self::Text(text) => {
                *text = WITHDRAWN.into();
                return;
            }
            Self::Goal {
                text,
                steps,
                sends,
                jobs,
                ..
            } => {
                sends.iter_mut().for_each(send);
                (text, steps, jobs)
            }
            Self::Mail {
                text,
                steps,
                sends,
                jobs,
                ..
            } => {
                sends.iter_mut().for_each(mail);
                (text, steps, jobs)
            }
            Self::Researched {
                text,
                steps,
                sends,
                research,
                ..
            } => {
                sends.iter_mut().for_each(mail);
                *research = Research {
                    step: research.step,
                    workers: vec![],
                    brief: WITHDRAWN.into(),
                    report: WITHDRAWN.into(),
                    sources: vec![],
                };
                (text, steps, &mut vec![])
            }
        };
        *text = WITHDRAWN.into();
        steps.iter_mut().for_each(step);
        for job in jobs {
            job.tool = WITHDRAWN.into();
            job.brief = WITHDRAWN.into();
        }
    }

    pub(crate) fn into_plan(self) -> Option<Plan> {
        let (revises, steps, sends, jobs, research) = match self {
            Self::Text(_) => return None,
            Self::Goal {
                revises,
                steps,
                sends,
                jobs,
                ..
            } => {
                let sends = sends.into_iter().map(MailDraft::from).collect();
                (revises, steps, sends, jobs, None)
            }
            Self::Mail {
                revises,
                steps,
                sends,
                jobs,
                ..
            } => (revises, steps, sends, jobs, None),
            Self::Researched {
                revises,
                steps,
                sends,
                research,
                ..
            } => (revises, steps, sends, vec![], Some(research)),
        };
        Some(Plan {
            revises,
            steps,
            sends,
            jobs,
            research,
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

/// The step must declare no outputs, since a node returns only text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobDraft {
    pub step: StepId,
    /// The name under which the node offers its tool.
    pub tool: String,
    /// What the tool reads.
    pub brief: String,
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
    Research(Research),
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
    /// Called before any request is taken, and again after the owner withdrew one. The journal is
    /// open by then, so no other core is at work. End what an earlier run left open without going
    /// on with it, and forget what was withdrawn or excluded since.
    fn start(&self) -> Result<(), Fault>;

    /// The complete answer to a request whose end the journal lacks, because the core died in
    /// between. It must not ask a model. `None` closes the request as interrupted.
    fn recover(&self, _request: Uuid) -> Result<Option<Reply>, Fault> {
        Ok(None)
    }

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
    /// Each with the request it comes from.
    entries: Vec<(Uuid, Logged)>,
    withdrawn: HashSet<Uuid>,
    /// The attempts at each part of an alert, and its state.
    alerts: BTreeMap<AlertPart, (u32, AlertState)>,
}

impl MemoryStore {
    /// Forgets what came from the request, as Psyche's storage does when its source is withdrawn.
    /// A running core still has it in memory, unless [`Server::withdraw`](crate::Server::withdraw)
    /// is what asked.
    pub fn withdraw(&self, request: Uuid) {
        let mut journal = self.journal.lock().expect("journal");
        journal.withdrawn.insert(request);
        for (from, logged) in &mut journal.entries {
            if *from == request && logged.entry.has_content() {
                logged.entry = logged.entry.redacted();
                logged.withdrawn = true;
            }
        }
    }
}

impl StoreBackend for MemoryStore {
    fn is_withdrawn(&mut self, request: Uuid) -> Result<bool, Fault> {
        let journal = self.journal.lock().expect("journal");
        Ok(journal.withdrawn.contains(&request))
    }

    fn withdraw(&mut self, request: Uuid) -> Result<(), Fault> {
        Self::withdraw(self, request);
        Ok(())
    }

    fn open(&mut self) -> Result<Vec<Logged>, Fault> {
        let mut journal = self.journal.lock().expect("journal");
        journal.writer += 1;
        self.writer = journal.writer;
        Ok(journal.entries.iter().map(|(_, l)| l.clone()).collect())
    }

    fn append(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<Appended, Fault> {
        let mut journal = self.journal.lock().expect("journal");
        if journal.writer != self.writer {
            return Err(Fault::new(
                FaultKind::DependencyDown,
                "another core took over the journal",
            ));
        }
        if journal.keys.contains(&key) {
            return Ok(Appended::Exists);
        }
        let gone = journal.withdrawn.contains(&request);
        if gone && entry.starts_send() {
            return Err(Fault::new(FaultKind::Refused, "the request was withdrawn"));
        }
        let withdrawn = gone && entry.has_content();
        let entry = if withdrawn {
            entry.redacted()
        } else {
            entry.clone()
        };
        journal.keys.insert(key);
        let logged = Logged {
            key,
            entry,
            withdrawn,
        };
        journal.entries.push((request, logged));
        Ok(Appended::New)
    }

    fn alerts(&mut self) -> &mut dyn AlertLedger {
        self
    }
}

impl MemoryStore {
    fn append_new(&mut self, key: LogKey, request: Uuid, entry: &Entry) -> Result<(), Fault> {
        match self.append(key, request, entry)? {
            Appended::New => Ok(()),
            Appended::Exists => Err(taken_key()),
        }
    }
}

impl AlertLedger for MemoryStore {
    fn recover(&mut self, _: u64) -> Result<Vec<(AlertPart, AlertState)>, Fault> {
        let journal = self.journal.lock().expect("journal");
        let all = journal
            .alerts
            .iter()
            .map(|(part, (_, state))| (*part, *state));
        Ok(all.filter(|(_, state)| !state.ended()).collect())
    }

    fn enqueue(
        &mut self,
        part: AlertPart,
        _: i64,
        _: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<(), Fault> {
        self.append_new(key, part.alert, entry)?;
        let mut journal = self.journal.lock().expect("journal");
        journal.alerts.entry(part).or_insert((0, AlertState::Due));
        Ok(())
    }

    fn claim(&mut self, part: AlertPart, _: u64) -> Result<Option<u32>, Fault> {
        let mut journal = self.journal.lock().expect("journal");
        let due = journal.writer == self.writer;
        let row = journal.alerts.get_mut(&part).filter(|_| due);
        Ok(row.filter(|row| row.1 == AlertState::Due).map(|row| {
            *row = (row.0 + 1, AlertState::Out);
            row.0
        }))
    }

    fn settle(
        &mut self,
        part: AlertPart,
        attempt: u32,
        outcome: AlertOutcome,
        _: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<Option<AlertState>, Fault> {
        let row = self
            .journal
            .lock()
            .expect("journal")
            .alerts
            .get(&part)
            .copied();
        let Some((made, old)) = row.filter(|row| (1..=row.0).contains(&attempt)) else {
            return Ok(None);
        };
        let state = match outcome {
            AlertOutcome::Received => AlertState::Received,
            _ if (attempt, old) != (made, AlertState::Out) => old,
            AlertOutcome::NotReceived => AlertState::Due,
            AlertOutcome::Refused => AlertState::Refused,
            AlertOutcome::Unknown => AlertState::Out,
        };
        if state.ended() {
            self.append_new(key, part.alert, entry)?;
        }
        let mut journal = self.journal.lock().expect("journal");
        journal.alerts.insert(part, (made, state));
        Ok(Some(state))
    }

    fn attempts(&mut self, part: AlertPart) -> Result<Option<u32>, Fault> {
        let journal = self.journal.lock().expect("journal");
        Ok(journal.alerts.get(&part).map(|row| row.0))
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
