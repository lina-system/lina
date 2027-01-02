// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app API needs from the runtime and from storage. Connecting Psyche
//! means implementing [`RuntimeBackend`], [`StoreBackend`] and the store behind
//! [`Channels`]; nothing above these traits changes.

use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The domain types in these traits, so an adapter needs only this module.
pub use crate::channels::{ChannelMessage, ChannelStore, SearchQuery, SourceId};
pub use crate::fault::{Fault, FaultKind};
pub use crate::goals::{
    Access, Condition, Evidence, Input, OutputType, Step, StepId, StepKind, TodoContent,
    TypedOutput,
};
pub use crate::outward::id::{AccountId, RecipientId, TargetId};
pub use crate::outward::{
    Accounts, ApprovedSend, Attachment, ContentDigest, Controller, Finding, MailFile, OutwardAct,
    ReceiverRecord,
};
pub use crate::uuid::Uuid;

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
        arrival: Arrival,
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
    /// What happened to a message before its reply ended.
    Turn {
        step: TurnStep,
        at: u64,
    },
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
    /// The owner took their rejection of an approval back, so it waits for an answer again.
    Reconsidered {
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
    /// What the owner did to a goal by hand.
    Goal {
        step: GoalStep,
        at: u64,
    },
    /// A to-do of the owner.
    Todo {
        step: TodoStep,
        at: u64,
    },
    /// A Telegram command that changes the exclusions was carried out. A repeat of its
    /// message must not undo what the owner decided since.
    Commanded {
        at: u64,
    },
    /// The owner read these reports of the core.
    NoticesRead {
        notices: Vec<Uuid>,
        at: u64,
    },
    /// The owner changed the settings of the app.
    Settings {
        /// All settings after the change, as the text of a JSON object.
        document: String,
        /// The kind of client that it came from.
        device: String,
        /// It brought back the version before the last one.
        rolled_back: bool,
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
    /// Counts from 1 within one act, as the [`SendLedger`] does. 0 when this approval sends nothing,
    /// because the ledger has an earlier attempt or cannot give the card's ID to this act.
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
            Self::Turn {
                step: TurnStep::Edited { text, .. },
                ..
            } => *text = gone(),
            Self::Ended { outcome, .. } => match outcome {
                Outcome::Reply(reply) => reply.redact(),
                Outcome::Failed(fault) => fault.message = gone(),
                Outcome::Stopped | Outcome::TimedOut | Outcome::Interrupted => {}
            },
            // A blank one stays, because it proves nothing and any text in its place would.
            Self::Sent {
                result: SendResult::Accepted(reference),
                ..
            }
            | Self::Checked {
                proof: Evidence::Verified(reference),
                ..
            } if !reference.trim().is_empty() => *reference = gone(),
            Self::Job {
                step: JobStep::Ended(end),
                ..
            } => {
                end.digest = [0; 32];
                end.result = end.result.as_ref().map(|_| gone());
            }
            Self::Goal {
                step: GoalStep::Renamed(text) | GoalStep::Filed(text),
                ..
            } => *text = gone(),
            Self::Todo { step, .. } => match step {
                // The order of the deliveries and the state in the tracker decide how it replays.
                TodoStep::Written(content) => {
                    **content = TodoContent {
                        text: gone(),
                        revision: content.revision,
                        closed: content.closed,
                        ..TodoContent::default()
                    }
                }
                TodoStep::Answered(text) if !text.is_empty() => *text = gone(),
                TodoStep::Answered(_) | TodoStep::Reopened => {}
            },
            Self::Settings { document, .. } => *document = "{}".into(),
            Self::Sent { .. }
            | Self::Turn { .. }
            | Self::Goal { .. }
            | Self::Reconsidered { .. }
            | Self::Checked { .. }
            | Self::Job { .. }
            | Self::Decided { .. }
            | Self::OutcomeAsked { .. }
            | Self::OutcomeAnswered { .. }
            | Self::Alerted { .. }
            | Self::Judged { .. }
            | Self::Commanded { .. }
            | Self::NoticesRead { .. }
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

/// What a new message means for the one before it, if that still waits for its reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrival {
    /// It took its place, and its own reply began at once. Only in journals from before messages
    /// were collected.
    Replaced,
    /// It gets a reply of its own after it.
    Queued,
    /// The same, and it never joins what came before it, because the owner said so.
    Apart,
    /// One reply answers it together with this message.
    Joined(Uuid),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TurnStep {
    /// The reply to `opener` answers it too. A reply that had begun starts over.
    Joined {
        opener: Uuid,
    },
    /// The message entered a request to the model, with what joined it. It can begin again.
    Begun {
        deadline: u64,
        /// Had joined it, and was withdrawn before.
        without: Vec<Uuid>,
    },
    /// The owner edits it, so its reply does not begin.
    Held {
        edit: String,
    },
    /// Ends the hold with the new text.
    Edited {
        edit: String,
        text: String,
    },
    EditCancelled {
        edit: String,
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

/// What became of a job on the owner's machines, one step after another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobStep {
    /// A machine holds it and may have begun.
    Started {
        node: String,
    },
    /// Nobody holds it for now. The machine was silent for too long or gave it back, and another
    /// one may start it again.
    Lost,
    Ended(JobEnd),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalStep {
    Renamed(String),
    /// The area it belongs to.
    Filed(String),
    /// The owner accepts the result as it is.
    MarkedDone,
    /// They took that back.
    Undone,
    /// They opened it after it had ended.
    Seen,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TodoStep {
    /// The first one opens the to-do, and a later one is a newer revision of it.
    Written(Box<TodoContent>),
    /// The owner ended it. Without words they only ticked it off.
    Answered(String),
    Reopened,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobEnd {
    /// SHA-256 of the report as the machine sent it.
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

    /// The ledger of approved sends, which a restored backup of the journal leaves as it is.
    fn sends(&mut self) -> &mut dyn SendLedger;
}

/// What an approved send is known by in the [`SendLedger`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendKeys {
    /// [`Dispatch::act`]. The same content keeps it on another card.
    pub act: [u8; 32],
    /// The card, whose ID the receiver sees. After a restored backup it can show other content.
    pub card: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendState {
    /// It was begun, and may have arrived.
    Out,
    Arrived {
        /// There is a receipt that is not blank, or the owner's word.
        proven: bool,
    },
    /// It certainly did not go out.
    NotSent,
}

/// The number and the state of the attempt that arrived, or else of the newest one.
pub type SendStanding = Option<(u32, SendState)>;

/// The attempts at each approved send, outside of what a backup brings back. It names nobody, so a
/// withdrawal leaves it as it is. After any fault nothing may be sent, and the core goes on.
pub trait SendLedger {
    /// Of the act and of the card.
    fn standing(&mut self, keys: SendKeys) -> Result<(SendStanding, SendStanding), Fault>;

    /// Records the attempt under both keys before it is made. Refuses when an earlier one of either
    /// may have gone out.
    fn begin(&mut self, keys: SendKeys, attempt: u32) -> Result<(), Fault>;

    /// Records what became of an attempt, also of one that was never begun here. Saying it again
    /// changes nothing, and what arrived stays so.
    fn note(&mut self, keys: SendKeys, attempt: u32, state: SendState) -> Result<(), Fault>;
}

/// Work for one of the owner's machines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkOrder {
    /// Never given to other work, also not after this has ended.
    pub id: Uuid,
    /// Only a machine that offers this tool gets it.
    pub tool: String,
    pub brief: String,
}

/// Takes what became of the work.
pub trait WorkInbox: Sync {
    /// `number` rises with each piece of news about one order, and the same news always has the
    /// same number. News comes again until this has succeeded once, so a number that was taken
    /// before changes nothing and is a success.
    fn accept(&self, order: Uuid, number: u64, step: JobStep) -> Result<(), Fault>;
}

/// Gives work to the owner's machines. The core says what it wants done, not what to do about it.
pub trait WorkerBackend: Send + Sync {
    /// All the work that is wanted now. What is missing in it is stopped wherever it runs, and its
    /// text is then forgotten. Does not wait for any of that.
    fn keep(&self, wanted: Vec<WorkOrder>);

    /// Brings the machines in line with the last [`keep`](Self::keep) and hands over the news,
    /// until [`close`](Self::close). Before the first one it does neither.
    fn run(&self, inbox: &dyn WorkInbox);

    /// Ends [`run`](Self::run). Work that runs on a machine goes on.
    fn close(&self);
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
    NotReceived {
        /// How long Telegram asked to wait before that. 0 when it did not.
        retry_after_ms: u64,
    },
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
    /// have arrived. Returns every part that has not ended, and those whose end the journal lacks.
    /// Hand each of these to [`settle`](Self::settle) once more, which writes the entry.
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
    /// by then. `None` when it may not be sent now, and [`attempts`](Self::attempts) says why. Only
    /// for a part of which the caller was given no attempt that is still open.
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

    /// How many attempts were made at a part, and its state. An ended part may be forgotten after a
    /// while.
    fn attempts(&mut self, part: AlertPart) -> Result<Option<(u32, AlertState)>, Fault>;

    /// Why nothing may be sent until the owner has done something about it. Everything else goes on.
    fn stopped(&self) -> Option<String> {
        None
    }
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
    /// All messages that this reply answers, in the order they came.
    pub text: String,
    /// A reply to the same request was broken off, because a message joined it.
    pub again: bool,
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

/// A web page that a worker read, as the record of its call has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebPage {
    pub url: String,
    pub text: String,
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

    /// Whether `message`, which came while the reply to `running` is being made, is about the same
    /// request. Then that reply is broken off and begins again with both. Otherwise the message
    /// waits for a reply of its own, as it also does after a fault. This can run beside
    /// [`RuntimeBackend::reply`] and changes nothing.
    fn is_about(&self, running: &Ask, message: &str, stop: &Stop) -> Result<bool, Fault>;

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

    /// The pages among [`Research::sources`] that the records of its workers still have, in the
    /// order they were read. It reads the records and not the web.
    fn pages(&self, _research: &Research) -> Result<Vec<WebPage>, Fault> {
        Ok(vec![])
    }

    /// The folder that the agent works in, if it has one.
    fn work_folder(&self) -> Option<PathBuf> {
        None
    }
}

/// Where a running reply writes its text. The numbers start at 1 without gaps.
pub struct ReplyLog<'a>(&'a Write<'a>);

type Write<'a> = dyn Fn(u64, &str) -> Result<(), Fault> + 'a;

impl<'a> ReplyLog<'a> {
    pub fn new(write: &'a Write<'a>) -> Self {
        Self(write)
    }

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
    /// Ends by itself after `limit`.
    pub fn new(limit: Duration) -> Self {
        Self {
            state: Arc::default(),
            until: Instant::now() + limit,
        }
    }

    pub fn fire(&self) {
        *self.state.0.lock().expect("stop flag") = true;
        self.state.1.notify_all();
    }

    /// Whether someone stopped it. Time that ran out does not count.
    pub fn fired(&self) -> bool {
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

/// Where messenger messages and the owner's exclusions are kept. An exclusion has to
/// outlive a restart, or the next pass collects what the owner excluded.
pub type Channels = Box<dyn ChannelStore<Error = Fault> + Send>;
