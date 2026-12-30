// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One agent's conversation, goals and approval cards on top of the domains.
//! The journal is written first and memory follows it, so a restart that reads
//! the journal arrives at the same state.

use std::collections::{HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use lina_goals::sdk::{Goal, GoalStatus, Outputs, StepKind, StepState};
use lina_identity::sdk::{Actor, AgentId, PersonId};
use lina_permissions::sdk as permit;
use lina_talk::sdk::{Thread, TurnId, TurnState};

use crate::backend::*;
use crate::channels::Messengers;
use crate::commands::Commands;
use crate::digest::{hex, sha256};
use crate::feed::Feed;
use crate::mask::Secrets;
use crate::nodes::Job;
use crate::telegram::{Alert, Note, Origin, Source, cut};
use crate::{Delivery, LinaCoreService, Review, Work};

const RETRY: Duration = Duration::from_secs(1);
/// A check that keeps failing is asked for this often in the end.
const SELDOM: Duration = Duration::from_secs(300);
/// How many reports of finished work the next reply sees.
const REPORTS: usize = 10;

/// A joined node. Its token opens the node routes and nothing else.
#[derive(Clone)]
pub struct NodeAccess {
    pub id: String,
    pub token: String,
}

impl std::fmt::Debug for NodeAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "NodeAccess({})", self.id)
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub agent: AgentId,
    pub agent_name: String,
    pub owner: PersonId,
    /// How long one reply may take.
    pub reply_limit: Duration,
    pub nodes: Vec<NodeAccess>,
    /// How long a node may be silent before its work is given out again.
    pub node_lease: Duration,
    /// How long after a send with an unknown outcome the core first looks for it. Each pause
    /// after that is twice as long, up to five minutes.
    pub lookup_pause: Duration,
    /// How long after the send began the core gives up and asks the owner.
    pub lookup_limit: Duration,
    /// What no answer may show. The core adds its own tokens.
    pub secrets: Secrets,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            agent: AgentId::new("lina").expect("valid agent id"),
            agent_name: "Lina".into(),
            owner: PersonId::new("owner").expect("valid person id"),
            reply_limit: Duration::from_secs(600),
            nodes: vec![],
            node_lease: Duration::from_secs(15),
            lookup_pause: Duration::from_secs(5),
            lookup_limit: Duration::from_secs(600),
            secrets: Secrets::default(),
        }
    }
}

/// Why a request was not done, as the API answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) status: u16,
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl Refusal {
    pub(crate) fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

impl From<Fault> for Refusal {
    fn from(fault: Fault) -> Self {
        let status = match fault.kind {
            FaultKind::Refused => 422,
            FaultKind::Transient | FaultKind::DependencyDown => 503,
            FaultKind::OutcomeUnknown => 409,
        };
        Self::new(status, fault.kind.code(), fault.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    Starting(Option<Fault>),
    Ready,
    /// Only a restart, which reads the journal again, leads out of this.
    Down(Fault),
}

pub(crate) struct Turn {
    pub(crate) request: Uuid,
    pub(crate) text: String,
    corrects: Option<Uuid>,
    pub(crate) at: u64,
    pub(crate) ended_at: u64,
    pub(crate) deltas: Vec<String>,
    pub(crate) answer: Option<String>,
    /// What a reply had written when the person stopped it.
    kept: Option<String>,
    pub(crate) failure: Option<Fault>,
    pub(crate) telegram: Option<i64>,
    /// The owner withdrew the message, and the texts here only stand for what was there.
    pub(crate) withdrawn: bool,
    id: TurnId,
    started: bool,
    /// Nothing runs for it any more.
    pub(crate) over: bool,
    /// It was stopped or replaced, but the runtime could not tell whether everything has ended.
    unsure: Option<Fault>,
}

pub(crate) struct GoalRow {
    pub(crate) id: Uuid,
    pub(crate) work: Work,
    /// The message that asked for it, or the latest correction of that message.
    pub(crate) turn: usize,
    /// The request was corrected. Nothing goes on until a reply brings the new plan.
    pub(crate) held: bool,
    pub(crate) title: String,
    /// The message whose reply brought the current plan.
    pub(crate) origin: Uuid,
    /// The owner withdrew that message, so the plan has no content any more.
    withdrawn: bool,
    sends: Vec<MailDraft>,
    /// What the reply with the current plan had looked up.
    research: Option<Research>,
    next_seq: u64,
    pub(crate) at: u64,
    pub(crate) changed: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CardState {
    Open,
    Rejected,
    /// A correction replaced the request before the owner answered.
    Withdrawn,
    Sending,
    Unknown,
    Sent,
    NotSent,
}

/// How far the core got with a send whose outcome is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lookup {
    Going,
    /// The owner has the question.
    Asked,
    /// The owner could not confirm it. They are not asked again.
    Unconfirmed,
    /// The receiver has it with other content.
    Altered,
}

pub(crate) struct Card {
    pub(crate) id: Uuid,
    pub(crate) goal: usize,
    pub(crate) step: StepId,
    pub(crate) act: permit::OutwardAct,
    pub(crate) mail: MailDraft,
    /// The message whose reply asked for the send.
    origin: Uuid,
    /// The owner withdrew that message. Only `dispatch` still tells what went out.
    pub(crate) withdrawn: bool,
    dispatch: Option<Dispatch>,
    /// All that the owner reads before they approve: the subject, the files and the body.
    pub(crate) body: String,
    pub(crate) state: CardState,
    pub(crate) lookup: Lookup,
    started_at: u64,
    /// When the owner was asked whether it went out.
    pub(crate) asked_at: Option<u64>,
    /// The owner said that it went out.
    pub(crate) confirmed: bool,
    pub(crate) at: u64,
    pub(crate) changed: u64,
    delivery: Option<Delivery>,
    next_seq: u64,
}

pub(crate) struct Core {
    pub(crate) phase: Phase,
    pub(crate) config: Config,
    pub(crate) session: Uuid,
    store: Box<dyn StoreBackend>,
    service: LinaCoreService,
    pub(crate) thread: Thread,
    pub(crate) turns: Vec<Turn>,
    by_request: HashMap<Uuid, usize>,
    pub(crate) goals: Vec<GoalRow>,
    pub(crate) cards: Vec<Card>,
    pub(crate) jobs: Vec<Job>,
    /// The last poll of each node that found no work, with the tools it offered.
    pub(crate) empty_polls: HashMap<String, (Uuid, Vec<String>)>,
    pub(crate) notes: Vec<Note>,
    pub(crate) alerts: Vec<Alert>,
    /// The Telegram messages whose command changed the exclusions.
    pub(crate) commanded: HashSet<Uuid>,
    /// The one run of this conversation, which can belong to a replaced turn.
    pub(crate) running: Option<(usize, Stop)>,
    /// The goal whose result is being checked or judged.
    reviewing: Option<(usize, Stop)>,
    pub(crate) feed: Feed,
    pub(crate) closing: bool,
    /// The owner withdrew a request, so everything is built again from the journal.
    reread: bool,
    changed: Arc<Condvar>,
}

pub(crate) struct Engine {
    core: Mutex<Core>,
    changed: Arc<Condvar>,
    runtime: Box<dyn RuntimeBackend>,
    pub(crate) messengers: Messengers,
    pub(crate) secrets: Secrets,
    /// What each Telegram bot listed last.
    pub(crate) commands: Mutex<HashMap<i64, Commands>>,
}

/// What a stream of one reply still has to tell.
pub(crate) struct Progress {
    pub(crate) started: bool,
    pub(crate) deltas: Vec<String>,
    pub(crate) end: Option<End>,
}

pub(crate) enum End {
    Answered(String),
    Cancelled,
    Failed(&'static str, Fault),
}

pub(crate) struct Accepted {
    pub(crate) turn: usize,
    pub(crate) request: Uuid,
    pub(crate) duplicate: bool,
    pub(crate) queued: bool,
}

/// The account of a card was checked before its approval was written.
struct Checked<'a>(&'a permit::AccountId);

impl permit::Accounts for Checked<'_> {
    fn controller(&self, account: &permit::AccountId) -> Option<permit::Controller> {
        (account == self.0).then_some(permit::Controller::Owner)
    }
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// The act as the content of `mail` makes it now.
fn act_of(work: &Work, mail: &MailDraft) -> permit::OutwardAct {
    permit::OutwardAct {
        kind: permit::ActKind::Send,
        task: permit::TaskId::new(work.task()).expect("validated task id"),
        agent: permit::AgentId::new(work.goal.agent()).expect("validated agent id"),
        voice: permit::Voice::Owner,
        account: mail.send.account.clone(),
        target: mail.send.target.clone(),
        recipients: [mail.send.recipient.clone()].into(),
        subject: mail.subject.clone(),
        body: permit::ContentDigest(sha256(mail.send.body.as_bytes())),
        attachments: mail.attachments.iter().map(MailFile::approved).collect(),
        material: None,
    }
}

/// What the journal keeps of a send for good.
fn dispatch_of(goal: Uuid, act: &permit::OutwardAct, attempt: u32) -> Dispatch {
    // The lengths keep two different acts from reading alike.
    fn hash<'a>(parts: impl IntoIterator<Item = &'a [u8]>) -> [u8; 32] {
        let mut text = vec![];
        for part in parts {
            text.extend((part.len() as u64).to_be_bytes());
            text.extend(part);
        }
        sha256(&text)
    }
    let goal = goal.bytes();
    let to = hash(act.recipients.iter().map(|one| one.as_str().as_bytes()));
    let files = act.attachments.iter().flat_map(|file| {
        [
            file.name.as_bytes(),
            file.mime.as_bytes(),
            &file.digest.0[..],
        ]
    });
    let files = hash(files);
    Dispatch {
        act: hash([
            &goal[..],
            act.account.as_str().as_bytes(),
            act.target.as_str().as_bytes(),
            &to,
            act.subject.as_bytes(),
            &act.body.0,
            &files,
        ]),
        receiver: hash([&goal[..], act.target.as_str().as_bytes(), &to]),
        attempt,
    }
}

/// A plain message shows only its body.
fn shown(mail: &MailDraft, act: &permit::OutwardAct) -> String {
    let mut head = String::new();
    if !mail.subject.is_empty() {
        head.push_str(&format!("Subject: {}\n", mail.subject));
    }
    for (file, approved) in mail.attachments.iter().zip(&act.attachments) {
        head.push_str(&format!(
            "Attachment: {} ({}, {} bytes, SHA-256 {})\n",
            file.name,
            file.mime,
            file.bytes.len(),
            hex(&approved.digest.0)
        ));
    }
    if !head.is_empty() {
        head.push('\n');
    }
    head + &mail.send.body
}

impl Card {
    /// The item that asks the owner whether an unknown send went out. It has its own id, so
    /// a late press on the approval cannot answer it.
    pub(crate) fn question(&self) -> Uuid {
        Uuid::derived("outcome", self.id, 0)
    }

    /// The report that something else arrived than what the owner approved.
    fn altered(&self) -> Uuid {
        Uuid::derived("altered", self.id, 0)
    }

    pub(crate) fn target(&self) -> String {
        if self.withdrawn {
            return "a receiver that you withdrew".into();
        }
        let recipients: Vec<_> = self
            .act
            .recipients
            .iter()
            .map(ToString::to_string)
            .collect();
        format!("{}: {}", self.act.target, recipients.join(", "))
    }
}

impl Core {
    fn new(
        config: Config,
        store: Box<dyn StoreBackend>,
        changed: Arc<Condvar>,
    ) -> io::Result<Self> {
        let mut service = LinaCoreService::default();
        service
            .agents
            .add(&Actor::Owner, config.agent.clone(), &config.agent_name, "")
            .map_err(io::Error::other)?;
        Ok(Self {
            phase: Phase::Starting(None),
            session: Uuid::derived(config.agent.as_str(), Uuid::NIL, 0),
            config,
            store,
            service,
            thread: Thread::new(0),
            turns: vec![],
            by_request: HashMap::new(),
            goals: vec![],
            cards: vec![],
            jobs: vec![],
            empty_polls: HashMap::new(),
            notes: vec![],
            alerts: vec![],
            commanded: HashSet::new(),
            running: None,
            reviewing: None,
            feed: Feed::new(Uuid::random()?),
            closing: false,
            reread: false,
            changed,
        })
    }

    pub(crate) fn ready(&self) -> Result<(), Refusal> {
        match &self.phase {
            Phase::Ready => Ok(()),
            Phase::Starting(None) => Err(Refusal::new(503, "not_ready", "the core is starting")),
            Phase::Starting(Some(fault)) => Err(Refusal::new(503, "not_ready", fault.to_string())),
            Phase::Down(fault) => Err(Refusal::new(503, "dependency_down", fault.to_string())),
        }
    }

    /// Nothing can be recorded any more: end the open reply and tell its readers.
    fn fail(&mut self, fault: Fault) {
        self.phase = Phase::Down(fault);
        self.stop_runtime();
        self.changed.notify_all();
    }

    fn stop_runtime(&self) {
        for (_, stop) in self.running.iter().chain(&self.reviewing) {
            stop.fire();
        }
    }

    /// The message that the content of an entry comes from.
    fn origin(&self, key: LogKey, entry: &Entry) -> Uuid {
        let id = key.request_id;
        let origin = match entry {
            Entry::Decided { .. }
            | Entry::Sent { .. }
            | Entry::OutcomeAsked { .. }
            | Entry::OutcomeAnswered { .. } => self.card(id).map(|card| self.cards[card].origin),
            Entry::Job { .. } => {
                let job = self.jobs.iter().find(|job| job.id == id);
                job.map(|job| job.origin)
            }
            Entry::Checked { .. } | Entry::Judged { .. } | Entry::Dropped { .. } => {
                let goal = self.goals.iter().find(|row| row.id == id);
                goal.map(|row| row.origin)
            }
            Entry::Asked { .. }
            | Entry::Kept { .. }
            | Entry::Delta(_)
            | Entry::Ended { .. }
            | Entry::Alerted { .. }
            | Entry::Commanded { .. } => None,
        };
        origin.unwrap_or(id)
    }

    fn append(&mut self, key: LogKey, entry: &Entry) -> Result<(), Fault> {
        let origin = self.origin(key, entry);
        let fault = match self.store.append(key, origin, entry) {
            Ok(Appended::New) => return Ok(()),
            Ok(Appended::Exists) => Fault::new(
                FaultKind::DependencyDown,
                "the journal has an entry this core did not write",
            ),
            Err(fault) => fault,
        };
        if !matches!(fault.kind, FaultKind::Transient | FaultKind::Refused) {
            self.fail(fault.clone());
        }
        Err(fault)
    }

    /// For an entry that cannot be handed back to a caller to try again.
    fn append_or_stop(&mut self, key: LogKey, entry: &Entry) -> Result<(), Fault> {
        let mut result = self.append(key, entry);
        for _ in 0..2 {
            if !matches!(&result, Err(fault) if fault.kind == FaultKind::Transient) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            result = self.append(key, entry);
        }
        if let Err(fault) = &result {
            self.fail(fault.clone());
        }
        result
    }

    /// `withdrawn` is only true for what the journal has left of an entry.
    fn apply(&mut self, key: LogKey, entry: Entry, withdrawn: bool) -> Result<(), &'static str> {
        match entry {
            Entry::Asked {
                text,
                corrects,
                at,
                deadline,
                telegram,
            } => {
                self.apply_asked(key.request_id, text, corrects, at, deadline)?;
                let turn = self.turns.last_mut().expect("the new turn");
                turn.telegram = telegram;
                turn.withdrawn = withdrawn;
                Ok(())
            }
            Entry::Kept {
                text,
                forwarded_from,
                bot,
                at,
            } => {
                let origin = Origin::Telegram {
                    bot,
                    forwarded_from,
                };
                self.push_note(key.request_id, text, origin, at);
                Ok(())
            }
            Entry::Commanded { .. } => {
                self.commanded.insert(key.request_id);
                Ok(())
            }
            Entry::Alerted { step, .. } => self.apply_alerted(key.request_id, step),
            Entry::Job { step, at } => self.apply_job(key.request_id, step, at),
            Entry::Delta(text) => {
                let turn = *self.by_request.get(&key.request_id).ok_or("no such turn")?;
                self.turns[turn].deltas.push(text);
                Ok(())
            }
            Entry::Ended { outcome, at } => {
                let turn = *self.by_request.get(&key.request_id).ok_or("no such turn")?;
                self.apply_ended(turn, outcome, at, withdrawn)
            }
            Entry::Checked { proof, at } => {
                self.apply_review(key.request_id, Review::Core(proof), at)
            }
            Entry::Judged { accepted, at } => {
                let agent = self.config.agent.clone();
                self.apply_review(key.request_id, Review::Agent(&agent, accepted), at)
            }
            Entry::Dropped { at } => self.apply_dropped(key.request_id, at),
            Entry::Decided { send, at } => {
                let card = self.card(key.request_id).ok_or("no such card")?;
                self.apply_decided(card, send, at)
            }
            Entry::Sent { result, at } => {
                let card = self.card(key.request_id).ok_or("no such card")?;
                self.apply_sent(card, result, at)
            }
            Entry::OutcomeAsked { at } => {
                let card = self.card(key.request_id).ok_or("no such card")?;
                self.apply_outcome_asked(card, at)
            }
            Entry::OutcomeAnswered { sent, at } => {
                let card = self.card(key.request_id).ok_or("no such card")?;
                self.apply_outcome_answered(card, sent, at)
            }
        }
    }

    fn apply_asked(
        &mut self,
        request: Uuid,
        text: String,
        corrects: Option<Uuid>,
        at: u64,
        deadline: u64,
    ) -> Result<(), &'static str> {
        let id = match corrects {
            None => self.thread.start(&text, deadline),
            Some(old) => {
                let old = *self.by_request.get(&old).ok_or("no such turn to correct")?;
                let id = self
                    .thread
                    .correct(self.turns[old].id, &text, deadline)
                    .ok_or("only the latest turn can be corrected")?;
                self.turns[old].kept = None;
                self.hold_goals(old, at);
                id
            }
        };
        if let Some(last) = self.turns.len().checked_sub(1) {
            match &self.running {
                Some((running, stop)) if *running == last => stop.fire(),
                _ => self.turns[last].over = true,
            }
        }
        self.by_request.insert(request, self.turns.len());
        self.turns.push(Turn {
            request,
            text,
            corrects,
            at,
            ended_at: at,
            deltas: vec![],
            answer: None,
            kept: None,
            failure: None,
            telegram: None,
            withdrawn: false,
            id,
            started: false,
            unsure: None,
            over: false,
        });
        self.talk_changed(at);
        Ok(())
    }

    /// The request of `turn` no longer holds as it was, so nothing more is done or sent for it.
    /// Its goal waits for the reply to the message that is about to come.
    fn hold_goals(&mut self, turn: usize, at: u64) {
        for index in 0..self.goals.len() {
            let row = &mut self.goals[index];
            if row.turn != turn || row.work.goal.status() != GoalStatus::Open {
                continue;
            }
            let steps = row.work.goal.runs().iter().map(|run| run.step);
            if steps
                .into_iter()
                .any(|step| row.work.goal.state(step) == StepState::Unknown)
            {
                // Nobody knows what it did, so its plan cannot be replaced.
                self.stop_goal(index, at);
                continue;
            }
            row.held = true;
            row.turn = self.turns.len();
            self.end_goal_work(index, at);
        }
    }

    fn stop_goal(&mut self, goal: usize, at: u64) {
        let row = &mut self.goals[goal];
        row.held = false;
        row.work.goal.stop();
        self.end_goal_work(goal, at);
    }

    fn apply_dropped(&mut self, id: Uuid, at: u64) -> Result<(), &'static str> {
        let goal = self.goals.iter().position(|row| row.id == id);
        let goal = goal.ok_or("no such goal")?;
        self.goals[goal].next_seq += 1;
        self.stop_goal(goal, at);
        Ok(())
    }

    fn end_goal_work(&mut self, goal: usize, at: u64) {
        self.stop_jobs(goal);
        if let Some((reviewed, stop)) = &self.reviewing
            && *reviewed == goal
        {
            stop.fire();
        }
        for card in &mut self.cards {
            if card.goal == goal && card.state == CardState::Open {
                card.state = CardState::Withdrawn;
                card.changed = at;
                self.feed.push("goals", "item", card.id.to_string(), at);
            }
        }
        self.goal_changed(goal, at);
    }

    /// The goal whose request the message `turn` corrects.
    fn corrected_by(&self, turn: usize) -> Option<usize> {
        self.goals
            .iter()
            .position(|row| row.held && row.turn == turn)
    }

    /// The goal that gets the plan of a reply to `turn`. `None` opens one.
    fn target(&self, turn: usize, revises: Option<Uuid>) -> Result<Option<usize>, &'static str> {
        let named = revises
            .map(|id| {
                let held = |row: &GoalRow| row.held && row.id == id;
                let goal = self.goals.iter().position(held);
                goal.ok_or("the goal does not wait for a plan")
            })
            .transpose()?;
        match (self.corrected_by(turn), named) {
            (Some(own), Some(named)) if own != named => {
                Err("the reply is about the goal of another message")
            }
            (own, named) => Ok(own.or(named)),
        }
    }

    fn apply_ended(
        &mut self,
        turn: usize,
        outcome: Outcome,
        at: u64,
        withdrawn: bool,
    ) -> Result<(), &'static str> {
        const LATE: &str = "the turn had ended";
        let id = self.turns[turn].id;
        // Ahead of the approvals that the reply speaks of.
        if self.turns[turn].telegram.is_some() && outcome != Outcome::Stopped {
            self.push_alert(self.turns[turn].request, Source::Reply(turn));
        }
        match outcome {
            Outcome::Reply(reply) => {
                let text = reply.text().to_owned();
                match reply.into_plan() {
                    None => {
                        if !self.thread.answer(id, at, &text) {
                            return Err(LATE);
                        }
                        // The corrected request asks for no work any more.
                        if let Some(goal) = self.corrected_by(turn) {
                            self.stop_goal(goal, at);
                        }
                    }
                    Some(plan) => match self.target(turn, plan.revises)? {
                        None => self.open_goal(turn, plan, at, withdrawn)?,
                        Some(goal) => self.revise_goal(goal, turn, plan, at, withdrawn)?,
                    },
                }
                self.turns[turn].answer = Some(text);
            }
            Outcome::TimedOut => {
                if !self.pending(turn) || !self.thread.expire(at) {
                    return Err(LATE);
                }
            }
            Outcome::Stopped | Outcome::Interrupted | Outcome::Failed(_) => {
                if !self.pending(turn) || !self.thread.interrupt() {
                    return Err(LATE);
                }
                match outcome {
                    Outcome::Failed(fault) => self.turns[turn].failure = Some(fault),
                    Outcome::Stopped => {
                        let written = self.turns[turn].deltas.concat();
                        self.turns[turn].kept =
                            Some(written).filter(|text| !text.trim().is_empty());
                    }
                    _ => {}
                }
            }
        }
        // What a stopped reply has started can still run.
        self.turns[turn].over = !matches!(&self.running, Some((running, _)) if *running == turn);
        self.turns[turn].ended_at = at;
        self.talk_changed(at);
        Ok(())
    }

    fn open_goal(
        &mut self,
        turn: usize,
        plan: Plan,
        at: u64,
        withdrawn: bool,
    ) -> Result<(), &'static str> {
        let work = self
            .service
            .open_goal(
                &mut self.thread,
                self.turns[turn].id,
                at,
                &self.config.owner,
                &self.config.agent,
                plan.steps,
            )
            .map_err(|_| "the goal cannot be opened")?;
        let id = Uuid::derived("goal", self.turns[turn].request, 0);
        self.goals.push(GoalRow {
            id,
            work,
            turn,
            held: false,
            title: self.turns[turn].text.clone(),
            origin: self.turns[turn].request,
            withdrawn,
            sends: plan.sends,
            research: None,
            next_seq: 0,
            at,
            changed: at,
        });
        for job in plan.jobs {
            self.push_job(self.goals.len() - 1, job);
        }
        self.report_research(self.goals.len() - 1, plan.research)?;
        self.offer_cards(self.goals.len() - 1, at);
        self.feed.push("goals", "item", id.to_string(), at);
        Ok(())
    }

    /// The corrected request goes on in the same goal, under a new plan.
    fn revise_goal(
        &mut self,
        goal: usize,
        turn: usize,
        mut plan: Plan,
        at: u64,
        withdrawn: bool,
    ) -> Result<(), &'static str> {
        const BROKEN: &str = "the goal cannot take the plan";
        let row = &mut self.goals[goal];
        renumber(&row.work.goal, &mut plan).ok_or(BROKEN)?;
        // Another message can bring the plan after a correction that got no reply of its own.
        let request = &self.turns[row.turn].text;
        row.work
            .goal
            .correct_request(request, plan.steps)
            .map_err(|_| BROKEN)?;
        if !self.thread.answer(self.turns[turn].id, at, row.work.task()) {
            return Err("the turn had ended");
        }
        row.title.clone_from(request);
        row.turn = turn;
        row.held = false;
        row.origin = self.turns[turn].request;
        row.withdrawn = withdrawn;
        row.sends = plan.sends;
        for job in plan.jobs {
            self.push_job(goal, job);
        }
        self.report_research(goal, plan.research)?;
        self.offer_cards(goal, at);
        self.goal_changed(goal, at);
        Ok(())
    }

    /// The step of the research is over with the reply. Nothing says yet that its result holds.
    fn report_research(
        &mut self,
        goal: usize,
        research: Option<Research>,
    ) -> Result<(), &'static str> {
        const BROKEN: &str = "the goal cannot take the research";
        let row = &mut self.goals[goal];
        if let Some(research) = &research {
            let run = row.work.goal.start(research.step).map_err(|_| BROKEN)?;
            let reported = row.work.goal.report(run, Outputs::new());
            reported.map_err(|_| BROKEN)?;
        }
        row.research = research;
        Ok(())
    }

    /// A send gets a card when its step is ready, and a new one after an attempt
    /// that did not go out. A rejected step gets none.
    pub(crate) fn offer_cards(&mut self, goal: usize, at: u64) {
        let row = &self.goals[goal];
        if row.held || row.work.goal.status() != GoalStatus::Open {
            return;
        }
        let mut offered = vec![];
        for mail in &row.sends {
            let draft = &mail.send;
            let earlier = self
                .cards
                .iter()
                .filter(|card| card.goal == goal && card.step == draft.step);
            let latest = earlier.clone().next_back().map(|card| &card.state);
            if !matches!(row.work.goal.state(draft.step), StepState::Queued(_))
                || !matches!(latest, None | Some(CardState::NotSent))
            {
                continue;
            }
            let attempt = earlier.count() as u64;
            let id = Uuid::derived(&format!("card/{}", draft.step), row.id, attempt);
            let mut act = act_of(&row.work, mail);
            if row.withdrawn {
                // The contents that told the sends apart are gone. Alike, they would block each other.
                let receiver = format!("{WITHDRAWN} {id}");
                act.recipients = [permit::RecipientId::new(receiver).expect("valid id")].into();
            }
            self.cards.push(Card {
                id,
                goal,
                step: draft.step,
                body: shown(mail, &act),
                act,
                mail: mail.clone(),
                origin: row.origin,
                withdrawn: row.withdrawn,
                dispatch: None,
                state: CardState::Open,
                lookup: Lookup::Going,
                started_at: 0,
                asked_at: None,
                confirmed: false,
                at,
                changed: at,
                delivery: None,
                next_seq: 0,
            });
            offered.push((id, self.cards.len() - 1));
        }
        for (id, card) in offered {
            self.push_alert(id, Source::Card(card));
            self.feed.push("goals", "item", id.to_string(), at);
        }
    }

    fn apply_decided(
        &mut self,
        card: usize,
        send: Option<Dispatch>,
        at: u64,
    ) -> Result<(), &'static str> {
        let row = &mut self.cards[card];
        if row.state != CardState::Open {
            return Err("the card was closed");
        }
        if let Some(send) = send {
            let goal = self.goals[row.goal].id;
            if !row.withdrawn && dispatch_of(goal, &row.act, send.attempt) != send {
                return Err("another send was approved");
            }
            row.dispatch = Some(send);
            let work = &mut self.goals[row.goal].work;
            let run = work
                .goal
                .start(row.step)
                .map_err(|_| "the step was not ready")?;
            let approval = permit::ApprovalId::new(row.id.to_string()).expect("validated card id");
            self.service
                .outbox
                .approve(&permit::Asker::OwnerCard, approval.clone(), row.act.clone())
                .map_err(|_| "the approval was taken")?;
            let delivery = self
                .service
                .begin_send(
                    work,
                    run,
                    &row.act,
                    Some(&approval),
                    &Checked(&row.act.account),
                )
                .map_err(|_| "the send was blocked")?;
            row.delivery = Some(delivery);
            row.state = CardState::Sending;
            row.started_at = at;
        } else {
            row.state = CardState::Rejected;
        }
        self.card_changed(card, at);
        Ok(())
    }

    fn apply_sent(&mut self, card: usize, result: SendResult, at: u64) -> Result<(), &'static str> {
        const CLOSED: &str = "the send was settled";
        let row = &mut self.cards[card];
        let goal = row.goal;
        let work = &mut self.goals[goal].work;
        let delivery = row.delivery.as_ref().ok_or("nothing was sent")?;
        match row.state {
            CardState::Sending => {
                let report = match result {
                    SendResult::Accepted(_) => permit::Report::Done,
                    SendResult::NotSent => permit::Report::NotDone,
                    SendResult::Unknown => permit::Report::Unclear,
                    SendResult::Altered => return Err("a send cannot report this of itself"),
                };
                self.service
                    .report_send(work, delivery, report, Outputs::new())
                    .map_err(|_| CLOSED)?;
            }
            CardState::Unknown => {
                let finding = match result {
                    SendResult::Accepted(_) => permit::Finding::Accepted,
                    SendResult::NotSent => permit::Finding::NotAccepted,
                    SendResult::Unknown => permit::Finding::Inconclusive,
                    SendResult::Altered => permit::Finding::Altered,
                };
                let attempt = self
                    .service
                    .outbox
                    .receipt(&permit::ActKey::of(&row.act))
                    .ok_or(CLOSED)?
                    .latest()
                    .number;
                let check = permit::ReceiverCheck {
                    attempt,
                    account: row.act.account.clone(),
                    finding,
                };
                self.service
                    .reconcile(work, delivery, &check, Outputs::new())
                    .map_err(|_| CLOSED)?;
            }
            _ => return Err(CLOSED),
        }
        row.state = match &result {
            SendResult::Accepted(_) => CardState::Sent,
            SendResult::NotSent => CardState::NotSent,
            SendResult::Unknown | SendResult::Altered => CardState::Unknown,
        };
        match result {
            SendResult::Accepted(reference) => self.prove_send(goal, reference, at),
            SendResult::Altered => {
                row.lookup = Lookup::Altered;
                let id = row.altered();
                let text = format!(
                    "What arrived at {} is not what you approved. I will not send it again, and the goal is not done.",
                    row.target()
                );
                self.push_note(id, text, Origin::Report, at);
            }
            SendResult::NotSent | SendResult::Unknown => {}
        }
        self.card_changed(card, at);
        self.offer_cards(goal, at);
        Ok(())
    }

    fn prove_send(&mut self, goal: usize, reference: String, at: u64) {
        let GoalRow { work, research, .. } = &mut self.goals[goal];
        // What a node did or a worker read needs a check of its own.
        if research.is_none() && !self.jobs.iter().any(|job| job.is_planned(goal, &work.goal)) {
            let version = work.goal.plan_versions().len();
            // The receipt proves the plan only once its last step has reported.
            let _ = self.service.review(
                work,
                version,
                Review::Core(Evidence::Verified(reference)),
                UNIX_EPOCH + Duration::from_millis(at),
            );
        }
    }

    fn apply_outcome_asked(&mut self, card: usize, at: u64) -> Result<(), &'static str> {
        let row = &mut self.cards[card];
        if (&row.state, row.lookup) != (&CardState::Unknown, Lookup::Going) {
            return Err("the outcome was not open");
        }
        row.lookup = Lookup::Asked;
        row.asked_at = Some(at);
        let text = if row.withdrawn {
            "I could not find out whether a message that you approved went out. You withdrew the request behind it, so I no longer know whom it was for. Look at what you sent, then answer the question in your list. I will not send it again by myself.".into()
        } else {
            format!(
                "I could not find out whether the message to {} went out. Look there, then answer the question in your list. I will not send it again by myself.",
                row.target()
            )
        };
        let question = row.question();
        self.push_note(question, text, Origin::Report, at);
        self.card_changed(card, at);
        Ok(())
    }

    fn apply_outcome_answered(
        &mut self,
        card: usize,
        sent: bool,
        at: u64,
    ) -> Result<(), &'static str> {
        let row = &mut self.cards[card];
        if (&row.state, row.lookup) != (&CardState::Unknown, Lookup::Asked) {
            return Err("the outcome was not asked for");
        }
        let goal = row.goal;
        if sent {
            let delivery = row.delivery.as_ref().ok_or("nothing was sent")?;
            self.service
                .confirm_send(
                    &mut self.goals[goal].work,
                    delivery,
                    &permit::Asker::OwnerCard,
                    Outputs::new(),
                )
                .map_err(|_| "the send was settled")?;
            row.state = CardState::Sent;
            row.confirmed = true;
            self.prove_send(goal, "confirmed by the owner".into(), at);
        } else {
            row.lookup = Lookup::Unconfirmed;
        }
        self.card_changed(card, at);
        self.offer_cards(goal, at);
        Ok(())
    }

    fn apply_review(&mut self, id: Uuid, review: Review, at: u64) -> Result<(), &'static str> {
        let goal = self.goals.iter().position(|row| row.id == id);
        let goal = goal.ok_or("no such goal")?;
        let row = &mut self.goals[goal];
        row.next_seq += 1;
        let version = row.work.goal.plan_versions().len();
        let time = UNIX_EPOCH + Duration::from_millis(at);
        self.service
            .review(&mut row.work, version, review, time)
            .map_err(|_| "the goal had no finished result")?;
        self.goal_changed(goal, at);
        Ok(())
    }

    /// What a goal needs before it can be done. The check comes first, and only a verified
    /// result is judged.
    fn review_due(&self, goal: usize) -> Option<Due> {
        let row = &self.goals[goal];
        let version = row.work.goal.plan_versions().last()?;
        let ended = |step: &Step| {
            matches!(
                row.work.goal.state(step.id),
                StepState::Reported(_) | StepState::Skipped(_)
            )
        };
        if row.held
            || row.work.goal.status() != GoalStatus::Open
            // An older core accepted such a plan, and its review could not be applied.
            || version.steps.is_empty()
            || !version.steps.iter().all(ended)
        {
            return None;
        }
        let record = row.work.goal.record(row.work.goal.plan_versions().len());
        match (record.verification, record.review) {
            (None, _) => Some(Due::Check),
            (Some(Evidence::Verified(_)), None) => Some(Due::Judgment),
            _ => None,
        }
    }

    fn finished(&self, goal: usize) -> Finished {
        let row = &self.goals[goal];
        let plan = row.work.goal.plan_versions().last();
        let steps = plan.into_iter().flat_map(|plan| &plan.steps);
        let results = steps.filter_map(|step| {
            let sent = |card: &&Card| {
                (card.goal, card.step) == (goal, step.id) && card.state == CardState::Sent
            };
            let research = row.research.as_ref();
            let research = research.filter(|research| research.step == step.id);
            self.job_result(goal, step.id)
                .or_else(|| research.cloned().map(StepResult::Research))
                .or_else(|| {
                    self.cards.iter().find(sent).map(|card| StepResult::Send {
                        step: step.id,
                        target: card.target(),
                        subject: card.mail.subject.clone(),
                        body: card.mail.send.body.clone(),
                        attachments: card.act.attachments.clone(),
                    })
                })
        });
        Finished {
            goal: row.id,
            request: row.title.clone(),
            results: results.collect(),
        }
    }

    fn card_changed(&mut self, card: usize, at: u64) {
        let row = &mut self.cards[card];
        row.next_seq += 1;
        row.changed = at;
        let (id, goal) = (row.id, row.goal);
        let question = (row.asked_at.is_some()).then(|| row.question());
        for id in [Some(id), question].into_iter().flatten() {
            self.feed.push("goals", "item", id.to_string(), at);
        }
        self.goal_changed(goal, at);
    }

    pub(crate) fn goal_changed(&mut self, goal: usize, at: u64) {
        let row = &mut self.goals[goal];
        row.changed = at;
        self.feed.push("goals", "item", row.id.to_string(), at);
    }

    pub(crate) fn talk_changed(&mut self, at: u64) {
        let agent = self.config.agent.as_str().to_owned();
        self.feed.push("talk", "message", agent, at);
    }

    pub(crate) fn card(&self, id: Uuid) -> Option<usize> {
        self.cards.iter().position(|card| card.id == id)
    }

    /// The card whose outcome the item `id` asks for.
    pub(crate) fn question(&self, id: Uuid) -> Option<usize> {
        let asks = |card: &Card| card.asked_at.is_some() && card.question() == id;
        self.cards.iter().position(asks)
    }

    pub(crate) fn pending(&self, turn: usize) -> bool {
        matches!(self.thread.turns()[turn].state, TurnState::Pending { .. })
    }

    pub(crate) fn message_id(&self, request: Uuid) -> String {
        format!("agent:{}:{}", self.config.agent, request.simple())
    }

    fn request_of(&self, message: &str) -> Option<Uuid> {
        let hex = message
            .strip_prefix("agent:")?
            .strip_prefix(self.config.agent.as_str())?
            .strip_prefix(':')?;
        Uuid::from_simple(hex)
    }

    fn end_turn(&mut self, turn: usize, outcome: Outcome, at: u64) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.turns[turn].request,
            log_seq: LogKey::END,
        };
        let entry = Entry::Ended { outcome, at };
        self.append_or_stop(key, &entry)?;
        self.commit(key, entry)
    }

    fn record_send(&mut self, card: usize, result: SendResult) -> Result<(), Fault> {
        self.record_card(card, Entry::Sent { result, at: now() })
    }

    fn record_card(&mut self, card: usize, entry: Entry) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.cards[card].id,
            log_seq: self.cards[card].next_seq,
        };
        self.append_or_stop(key, &entry)?;
        self.commit(key, entry)
    }

    fn is_withdrawn(&mut self, card: usize) -> Result<bool, Fault> {
        self.store.is_withdrawn(self.cards[card].origin)
    }

    /// For a request that its sender repeats after a fault.
    pub(crate) fn record(&mut self, key: LogKey, entry: Entry) -> Result<(), Fault> {
        self.append(key, &entry)?;
        self.commit(key, entry)
    }

    pub(crate) fn knows(&self, request: Uuid) -> bool {
        self.by_request.contains_key(&request)
    }

    fn commit(&mut self, key: LogKey, entry: Entry) -> Result<(), Fault> {
        self.replay(key, entry, false)
    }

    /// Memory that disagrees with the written journal must not serve anyone.
    fn replay(&mut self, key: LogKey, entry: Entry, withdrawn: bool) -> Result<(), Fault> {
        self.apply(key, entry, withdrawn).map_err(|reason| {
            let fault = Fault::new(
                FaultKind::DependencyDown,
                format!("the journal does not add up: {reason}"),
            );
            self.fail(fault.clone());
            fault
        })
    }

    /// Whether `send` could repeat one whose request was withdrawn. The outbox compares contents,
    /// which are gone there.
    fn repeats_withdrawn(&self, send: &Dispatch) -> bool {
        self.cards.iter().any(|card| {
            let Some(earlier) = card.dispatch.filter(|_| card.withdrawn) else {
                return false;
            };
            match card.state {
                CardState::Sent => earlier.act == send.act,
                CardState::Sending | CardState::Unknown => {
                    earlier.act == send.act || earlier.receiver == send.receiver
                }
                _ => false,
            }
        })
    }

    fn approved(&self, card: usize) -> ApprovedSend {
        let card = &self.cards[card];
        ApprovedSend {
            id: card.id,
            act: card.act.clone(),
            subject: card.mail.subject.clone(),
            body: card.mail.send.body.clone(),
            attachments: card.mail.attachments.clone(),
            started_at: card.started_at,
        }
    }

    /// Everything the reply to `turn` can build on, apart from messenger messages.
    fn request(&self, turn: usize) -> Ask {
        let earlier = (0..turn).map(|i| Exchange {
            request_id: self.turns[i].request,
            request: self.turns[i].text.clone(),
            answer: self.shown_answer(i).map(str::to_owned),
            stopped: self.turns[i].kept.is_some(),
        });
        let is_report = |note: &&Note| matches!(note.origin, Origin::Report);
        let mut reports: Vec<_> = self
            .notes
            .iter()
            .rev()
            .filter(is_report)
            .take(REPORTS)
            .map(|note| WorkReport {
                id: note.id,
                origin: self.reported(note.id),
                after: note.after.min(turn),
                text: cut(&note.text),
            })
            .collect();
        reports.reverse();
        let corrected = self.goals.iter().filter(|row| row.held);
        Ask {
            request_id: self.turns[turn].request,
            agent: self.config.agent.as_str().to_owned(),
            text: self.turns[turn].text.clone(),
            earlier: earlier.collect(),
            reports,
            corrected: corrected
                .map(|row| CorrectedGoal {
                    goal: row.id,
                    request: row.title.clone(),
                    steps: row
                        .work
                        .goal
                        .plan_versions()
                        .last()
                        .map(|plan| plan.steps.clone())
                        .unwrap_or_default(),
                })
                .collect(),
            found: None,
        }
    }

    /// The message whose reply asked for the work that the report `id` is about.
    fn reported(&self, id: Uuid) -> Option<Uuid> {
        let card = |card: &&Card| card.question() == id || card.altered() == id;
        let job = |job: &&Job| job.report() == id;
        let card = self.cards.iter().find(card).map(|card| card.origin);
        card.or_else(|| self.jobs.iter().find(job).map(|job| job.origin))
    }

    fn next_turn(&self) -> Option<usize> {
        let last = self.turns.len().checked_sub(1)?;
        (self.phase == Phase::Ready
            && self.running.is_none()
            && self.pending(last)
            && !self.turns[last].over)
            .then_some(last)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Due {
    Check,
    Judgment,
}

/// A saved step never changes, so the steps of a new plan get numbers the goal has not used.
/// `None` when a step names one that is not in the plan.
fn renumber(goal: &Goal, plan: &mut Plan) -> Option<()> {
    let Plan {
        steps,
        sends,
        jobs,
        research,
        ..
    } = plan;
    let saved = goal.plan_versions().iter().flat_map(|plan| &plan.steps);
    let mut last = saved.map(|step| step.id).max().unwrap_or(0);
    let mut numbers = HashMap::new();
    for step in steps.iter() {
        last = last.checked_add(1)?;
        numbers.insert(step.id, last);
    }
    let change = |id: &mut StepId| {
        *id = *numbers.get(id)?;
        Some(())
    };
    for step in steps {
        change(&mut step.id)?;
        step.after.iter_mut().try_for_each(change)?;
        if let Some(condition) = &mut step.when {
            change(&mut condition.step)?;
        }
        step.uses
            .iter_mut()
            .try_for_each(|input| change(&mut input.step))?;
    }
    sends
        .iter_mut()
        .try_for_each(|send| change(&mut send.send.step))?;
    jobs.iter_mut().try_for_each(|job| change(&mut job.step))?;
    research
        .iter_mut()
        .try_for_each(|research| change(&mut research.step))
}

/// One line without anything that starts another one or turns the text around, since the owner
/// reads it on the card and it becomes a header of the mail.
fn is_line(text: &str) -> bool {
    !text.contains(|c: char| {
        c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

/// Leaves out what the domains would not take, before the reply is written, and says so below its
/// text. Only a reply that cannot stand without its plan is refused as a whole.
fn check(core: &Core, turn: usize, mut reply: Reply) -> Result<Reply, &'static str> {
    if reply.text().trim().is_empty() {
        return Err("the reply is empty");
    }
    let left_out = leave_out(&mut reply);
    let list = left_out.join("\n- ");
    match check_plan(core, turn, &reply) {
        Ok(()) if left_out.is_empty() => Ok(reply),
        Ok(()) => Ok(reply.with_note(&format!(
            "This part of the work was left out, and the rest goes on:\n- {list}"
        ))),
        // A plain answer to a correction would stop the goal, which waits for a plan instead.
        Err(wrong) if core.corrected_by(turn).is_some() => Err(wrong),
        Err(wrong) => {
            let why = if left_out.is_empty() { wrong } else { &list };
            let note = format!("None of the work in this reply was started:\n- {why}");
            Ok(Reply::Text(reply.text().to_owned()).with_note(&note))
        }
    }
}

/// Takes out each send and job that does not fit, with the steps that wait for it. One whose step
/// already belongs to something else goes alone. Returns a line for the owner about each of them.
fn leave_out(reply: &mut Reply) -> Vec<String> {
    const TAKEN: &str = "its step belongs to something else";
    const EMPTY: &str = "it is empty or has no step of its own";
    const WAITS: &str = "it waits for something that was left out";
    let Some(plan) = reply.clone().into_plan() else {
        return vec![];
    };
    let mut lost = HashSet::new();
    let mut taken: HashSet<StepId> = plan.research.iter().map(|one| one.step).collect();
    let fits = |id: StepId| {
        plan.steps
            .iter()
            .any(|step| step.id == id && step.outputs.is_empty() && step.kind == StepKind::Worker)
    };
    let (mut sends, mut jobs) = (HashMap::new(), HashMap::new());
    let (mut second_sends, mut second_jobs) = (HashSet::new(), HashSet::new());
    for (index, send) in plan.sends.iter().enumerate() {
        let step = send.send.step;
        let named = |file: &MailFile| {
            let (name, mime) = (&file.name, &file.mime);
            !name.trim().is_empty() && !mime.trim().is_empty() && is_line(name) && is_line(mime)
        };
        if !taken.insert(step) {
            second_sends.insert(index);
            sends.insert(index, TAKEN);
        } else if !fits(step) || send.send.body.trim().is_empty() {
            lost.insert(step);
            sends.insert(index, EMPTY);
        } else if !is_line(&send.subject) || !send.attachments.iter().all(named) {
            lost.insert(step);
            sends.insert(index, "its subject or the name of a file is invalid");
        }
    }
    for (index, job) in plan.jobs.iter().enumerate() {
        if !taken.insert(job.step) {
            second_jobs.insert(index);
            jobs.insert(index, TAKEN);
        } else if !fits(job.step)
            || job.brief.trim().is_empty()
            || job.tool.trim().is_empty()
            || job.tool.contains(char::is_control)
        {
            lost.insert(job.step);
            jobs.insert(index, EMPTY);
        }
    }
    loop {
        let waits = |step: &&Step| {
            let when = step.when.iter().map(|condition| condition.step);
            let uses = step.uses.iter().map(|input| input.step);
            let mut needs = step.after.iter().copied().chain(when).chain(uses);
            !lost.contains(&step.id) && needs.any(|id| lost.contains(&id))
        };
        let more: Vec<_> = plan
            .steps
            .iter()
            .filter(waits)
            .map(|step| step.id)
            .collect();
        if more.is_empty() {
            break;
        }
        lost.extend(more);
    }
    let mut lines = vec![];
    for (index, mail) in plan.sends.iter().enumerate() {
        let waits = lost.contains(&mail.send.step).then_some(WAITS);
        if let Some(why) = sends.get(&index).copied().or(waits) {
            let about = [&mail.subject, &mail.send.body];
            let about = about.into_iter().find(|text| !text.trim().is_empty());
            let to = brief(mail.send.recipient.as_str());
            lines.push(format!("a message to {to}{}: {why}", quoted(about)));
        }
    }
    for (index, job) in plan.jobs.iter().enumerate() {
        let waits = lost.contains(&job.step).then_some(WAITS);
        if let Some(why) = jobs.get(&index).copied().or(waits) {
            let about = Some(&job.brief).filter(|text| !text.trim().is_empty());
            lines.push(format!("a job{}: {why}", quoted(about)));
        }
    }
    for step in &plan.steps {
        if lost.contains(&step.id) && !taken.contains(&step.id) {
            lines.push(format!("step {}: {WAITS}", step.id));
        }
    }
    reply.leave_out(&lost, &second_sends, &second_jobs);
    lines
}

fn quoted(about: Option<&String>) -> String {
    about.map_or_else(String::new, |text| {
        format!(" (\u{201c}{}\u{201d})", brief(text))
    })
}

/// The start of a text in one line, without anything that [`is_line`] refuses.
fn brief(text: &str) -> String {
    const MOST: usize = 80;
    let plain = text.replace(|c: char| !is_line(c.encode_utf8(&mut [0; 4])), " ");
    let mut line = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = line.char_indices().nth(MOST) {
        line.truncate(end);
        line.push('…');
    }
    line
}

/// Whether the domains take the plan as a whole.
fn check_plan(core: &Core, turn: usize, reply: &Reply) -> Result<(), &'static str> {
    let Some(mut plan) = reply.clone().into_plan() else {
        return Ok(());
    };
    let steps = &plan.steps;
    if steps.is_empty() {
        return Err("the plan has no steps");
    }
    Goal::new(0, "owner", "agent", "request", steps.clone()).map_err(|_| "the plan is invalid")?;
    if let Some(research) = &plan.research {
        // It has reported before the plan begins, so nothing can come before it.
        let is_first = steps.contains(&Step::new(research.step));
        if !is_first || research.brief.trim().is_empty() {
            return Err("the research does not fit the plan");
        }
    }
    if let Some(goal) = core.target(turn, plan.revises)? {
        let goal = &core.goals[goal].work.goal;
        renumber(goal, &mut plan).ok_or("the plan is invalid")?;
    }
    Ok(())
}

impl Engine {
    pub(crate) fn new(
        config: Config,
        store: Box<dyn StoreBackend>,
        channels: Channels,
        runtime: Box<dyn RuntimeBackend>,
    ) -> io::Result<Self> {
        let changed = Arc::new(Condvar::new());
        Ok(Self {
            secrets: config.secrets.clone(),
            core: Mutex::new(Core::new(config, store, changed.clone())?),
            changed,
            runtime,
            messengers: Messengers::new(channels),
            commands: Mutex::default(),
        })
    }

    pub(crate) fn core(&self) -> MutexGuard<'_, Core> {
        self.core.lock().expect("core state")
    }

    /// Waits for any change, at most `limit`.
    pub(crate) fn wait<'a>(
        &self,
        core: MutexGuard<'a, Core>,
        limit: Duration,
    ) -> MutexGuard<'a, Core> {
        self.changed
            .wait_timeout(core, limit)
            .expect("core state")
            .0
    }

    pub(crate) fn notify(&self) {
        self.changed.notify_all();
    }

    pub(crate) fn close(&self) {
        let mut core = self.core();
        core.closing = true;
        core.stop_runtime();
        drop(core);
        self.changed.notify_all();
    }

    /// Starts up and then runs one reply at a time until the core closes. This
    /// one thread is why a conversation never has two runs.
    pub(crate) fn run(&self) {
        while self.start_up() && self.converse() {}
    }

    /// Whether the core is ready and not already closing.
    fn start_up(&self) -> bool {
        while let Err(fault) = self.start() {
            let mut core = self.core();
            let retry = fault.kind == FaultKind::Transient;
            core.phase = if retry {
                Phase::Starting(Some(fault))
            } else {
                Phase::Down(fault)
            };
            self.changed.notify_all();
            if !retry || core.closing {
                return false;
            }
            if self.wait(core, RETRY).closing {
                return false;
            }
        }
        self.changed.notify_all();
        true
    }

    /// Runs replies until the core closes. Returns whether the journal has to be read again first.
    fn converse(&self) -> bool {
        let mut core = self.core();
        while !core.closing {
            if core.reread {
                return true;
            }
            let Some(turn) = core.next_turn() else {
                core = self.changed.wait(core).expect("core state");
                continue;
            };
            let TurnState::Pending { deadline } = core.thread.turns()[turn].state else {
                unreachable!("the next turn is pending")
            };
            let stop = Stop::new(Duration::from_millis(deadline.saturating_sub(now())));
            core.turns[turn].started = true;
            core.running = Some((turn, stop.clone()));
            let mut ask = core.request(turn);
            drop(core);
            self.changed.notify_all();
            let write = |seq, delta: &str| self.write(turn, &stop, seq, delta);
            let result = guarded(|| {
                if let Some(query) = self.runtime.search(&ask, &stop)? {
                    ask.found = Some(self.messengers.find(query));
                }
                self.runtime.reply(&ask, &ReplyLog(&write), &stop)
            });
            core = self.core();
            core.running = None;
            core.turns[turn].over = true;
            // Written nowhere on shutdown: the next start closes the turn as interrupted.
            if !core.closing && core.phase == Phase::Ready && core.pending(turn) {
                let at = now();
                let unsure = |fault: &Fault| fault.kind == FaultKind::OutcomeUnknown;
                // Being out of time says nothing about what may still run.
                let outcome = if at >= deadline && !result.as_ref().is_err_and(unsure) {
                    Outcome::TimedOut
                } else {
                    result
                        .and_then(|reply| match check(&core, turn, reply) {
                            Ok(reply) => Ok(Outcome::Reply(reply)),
                            Err(reason) => Err(Fault::new(FaultKind::Refused, reason)),
                        })
                        .unwrap_or_else(Outcome::Failed)
                };
                // A failure is kept in the phase, which every reader sees.
                let _ = core.end_turn(turn, outcome, at);
            } else {
                // Stopped or replaced before. Only now has everything under it ended, if the
                // runtime can tell.
                core.turns[turn].unsure = result
                    .err()
                    .filter(|fault| fault.kind == FaultKind::OutcomeUnknown);
                core.talk_changed(now());
            }
            self.changed.notify_all();
        }
        false
    }

    /// Removes what a request brought in and everything made from it, also from memory. A reply
    /// that runs is ended, because it may build on the text. Returns once nothing has it any more.
    pub(crate) fn withdraw(&self, request: Uuid) -> Result<(), Fault> {
        let mut core = self.core();
        let busy = |why: &str| Err(Fault::new(FaultKind::Transient, why));
        if core.phase != Phase::Ready || core.closing {
            return busy("the core is not ready");
        }
        if core
            .cards
            .iter()
            .any(|card| card.state == CardState::Sending)
        {
            return busy("an approved message is going out; try it again in a moment");
        }
        core.store.withdraw(request)?;
        core.stop_runtime();
        core.phase = Phase::Starting(None);
        core.reread = true;
        self.changed.notify_all();
        loop {
            match &core.phase {
                Phase::Ready => return Ok(()),
                Phase::Down(fault) => return Err(fault.clone()),
                Phase::Starting(_) if core.closing => return busy("the core is shutting down"),
                Phase::Starting(_) => core = self.changed.wait(core).expect("core state"),
            }
        }
    }

    /// What goes on beside the conversation until the core closes. A slow check of a result
    /// must not hold up the lookup of a send, or the other way round.
    pub(crate) fn review(&self) {
        std::thread::scope(|scope| {
            scope.spawn(|| self.look_up_sends());
            self.review_goals();
        });
    }

    /// Looks for the sends whose outcome is unknown, at growing intervals. What cannot be
    /// settled in time goes to the owner, once.
    fn look_up_sends(&self) {
        let mut waits: HashMap<Uuid, (Instant, Duration)> = HashMap::new();
        let mut core = self.core();
        while !core.closing {
            let first = core.config.lookup_pause;
            let open = |card: &Card| {
                card.state == CardState::Unknown && card.lookup == Lookup::Going && !card.withdrawn
            };
            let ready = core.phase == Phase::Ready;
            let due = core
                .cards
                .iter()
                .enumerate()
                .filter(|(_, card)| ready && open(card))
                .map(|(index, card)| {
                    let start = || (Instant::now() + first, first);
                    let (at, pause) = *waits.entry(card.id).or_insert_with(start);
                    (at, index, pause)
                })
                .min();
            let Some((at, card, pause)) = due else {
                core = self.changed.wait(core).expect("core state");
                continue;
            };
            let left = at.saturating_duration_since(Instant::now());
            if !left.is_zero() {
                core = self.wait(core, left);
                continue;
            }
            let send = core.approved(card);
            let result;
            (core, result) = self.look_up(core, card, &send);
            if core.closing || core.phase != Phase::Ready {
                continue;
            }
            if core.cards[card].withdrawn {
                let _ = core.record_card(card, Entry::OutcomeAsked { at: now() });
                self.changed.notify_all();
                continue;
            }
            if !open(&core.cards[card]) {
                continue;
            }
            let limit = core.config.lookup_limit.as_millis() as u64;
            // A failure is kept in the phase, which every reader sees.
            let _ = match result {
                Some(result) => core.record_send(card, result),
                None if now() >= send.started_at.saturating_add(limit) => {
                    core.record_card(card, Entry::OutcomeAsked { at: now() })
                }
                None => {
                    let pause = (pause * 2).min(SELDOM);
                    waits.insert(send.id, (Instant::now() + pause, pause));
                    continue;
                }
            };
            self.changed.notify_all();
        }
    }

    /// Looks for a send without holding the core. `None` when the receiver's record does not tell.
    /// It stays unknown, which blocks a repeat. A card whose request was withdrawn meanwhile is
    /// marked so, and then only the owner can tell, as after a restart.
    fn look_up<'a>(
        &'a self,
        mut core: MutexGuard<'a, Core>,
        card: usize,
        send: &ApprovedSend,
    ) -> (MutexGuard<'a, Core>, Option<SendResult>) {
        let mut result = None;
        let mut withdrawn = core.is_withdrawn(card);
        if let Ok(false) = withdrawn {
            drop(core);
            result = self.find(send);
            core = self.core();
            withdrawn = core.is_withdrawn(card);
        }
        if let Ok(true) = withdrawn {
            core.cards[card].withdrawn = true;
        }
        // Without an answer from the store it is looked for again later.
        (core, result.filter(|_| matches!(withdrawn, Ok(false))))
    }

    fn find(&self, send: &ApprovedSend) -> Option<SendResult> {
        match guarded(|| self.runtime.find(send)) {
            Ok(permit::Finding::Accepted) => Some(SendResult::Accepted(
                "found in the receiver's record".into(),
            )),
            Ok(permit::Finding::NotAccepted) => Some(SendResult::NotSent),
            Ok(permit::Finding::Altered) => Some(SendResult::Altered),
            Ok(permit::Finding::Inconclusive) | Err(_) => None,
        }
    }

    /// Checks finished goals and has them judged, one at a time.
    fn review_goals(&self) {
        // For each result: a new plan does not wait for the retry of the old one.
        let mut waits: HashMap<(Uuid, usize), (Instant, Duration)> = HashMap::new();
        let mut core = self.core();
        while !core.closing {
            let due = (0..core.goals.len())
                .filter(|_| core.phase == Phase::Ready)
                .filter_map(|goal| Some((goal, core.review_due(goal)?)))
                .map(|(goal, due)| {
                    let row = &core.goals[goal];
                    let result = (row.id, row.work.goal.plan_versions().len());
                    let wait = waits.get(&result);
                    let left = wait.map(|(at, _)| at.saturating_duration_since(Instant::now()));
                    (left.unwrap_or_default(), goal, due)
                })
                .min_by_key(|(left, ..)| *left);
            let Some((left, goal, due)) = due else {
                core = self.changed.wait(core).expect("core state");
                continue;
            };
            if !left.is_zero() {
                core = self.wait(core, left);
                continue;
            }
            let work = core.finished(goal);
            let version = core.goals[goal].work.goal.plan_versions().len();
            let stop = Stop::new(core.config.reply_limit);
            core.reviewing = Some((goal, stop.clone()));
            drop(core);
            let result = guarded(|| match due {
                Due::Check => self
                    .runtime
                    .verify(&work, &stop)
                    .map(|proof| Entry::Checked {
                        proof: match proof {
                            Evidence::Verified(reference) if reference.trim().is_empty() => {
                                Evidence::Missing
                            }
                            proof => proof,
                        },
                        at: now(),
                    }),
                Due::Judgment => self
                    .runtime
                    .judge(&work, &stop)
                    .map(|accepted| Entry::Judged {
                        accepted,
                        at: now(),
                    }),
            });
            core = self.core();
            core.reviewing = None;
            // A correction may have replaced the result meanwhile.
            if core.closing
                || core.phase != Phase::Ready
                || core.review_due(goal) != Some(due)
                || core.goals[goal].work.goal.plan_versions().len() != version
            {
                continue;
            }
            let entry = match (result, due) {
                (Ok(entry), _) => entry,
                // The same question gets the same refusal, so this is the answer.
                (Err(fault), Due::Check) if fault.kind == FaultKind::Refused => Entry::Checked {
                    proof: Evidence::Unreadable,
                    at: now(),
                },
                (Err(fault), Due::Judgment) if fault.kind == FaultKind::Refused => Entry::Judged {
                    accepted: false,
                    at: now(),
                },
                (Err(_), _) => {
                    let wait = waits.get(&(work.goal, version));
                    let pause = wait.map_or(RETRY, |(_, pause)| (*pause * 2).min(SELDOM));
                    waits.insert((work.goal, version), (Instant::now() + pause, pause));
                    continue;
                }
            };
            waits.remove(&(work.goal, version));
            let key = LogKey {
                request_id: work.goal,
                log_seq: core.goals[goal].next_seq,
            };
            // A failure is kept in the phase, which every reader sees.
            let _ = core
                .append_or_stop(key, &entry)
                .and_then(|()| core.commit(key, entry));
            self.changed.notify_all();
        }
    }

    /// Lock, migrate and read the journal, start the runtime, then settle what
    /// the last run left open. Only after that are requests taken.
    fn start(&self) -> Result<(), Fault> {
        // A migration can take long. Meanwhile readiness has to answer.
        let mut store = std::mem::replace(&mut self.core().store, Box::new(MemoryStore::default()));
        let opened = store.open().and_then(|entries| {
            self.runtime.start()?;
            Ok(entries)
        });
        let mut core = self.core();
        let entries = match opened {
            Ok(entries) => entries,
            Err(fault) => {
                core.store = store;
                return Err(fault);
            }
        };
        // A start that is repeated after a transient fault builds everything again.
        let config = core.config.clone();
        let closing = core.closing;
        *core = Core::new(config, store, self.changed.clone())
            .map_err(|error| Fault::new(FaultKind::DependencyDown, error.to_string()))?;
        core.closing = closing;
        for logged in entries {
            core.replay(logged.key, logged.entry, logged.withdrawn)?;
        }
        if let Some(last) = core.turns.len().checked_sub(1)
            && core.pending(last)
        {
            let TurnState::Pending { deadline } = core.thread.turns()[last].state else {
                unreachable!("the last turn is pending")
            };
            let (request, withdrawn) = (core.turns[last].request, core.turns[last].withdrawn);
            drop(core);
            let recovered = match withdrawn {
                true => Ok(None),
                false => guarded(|| self.runtime.recover(request)),
            };
            core = self.core();
            let outcome = match recovered {
                Ok(Some(reply)) => {
                    check(&core, last, reply).map_or(Outcome::Interrupted, Outcome::Reply)
                }
                _ => Outcome::Interrupted,
            };
            // A recovered reply had ended in time. Only its entry comes late.
            let at = match outcome {
                Outcome::Reply(_) => now().min(deadline.saturating_sub(1)),
                _ => now(),
            };
            core.end_turn(last, outcome, at)?;
        }
        for card in 0..core.cards.len() {
            if core.cards[card].state == CardState::Sending {
                core.record_send(card, SendResult::Unknown)?;
            }
            if core.cards[card].state != CardState::Unknown
                || core.cards[card].lookup == Lookup::Altered
            {
                continue;
            }
            let mut result = None;
            if !core.cards[card].withdrawn {
                let send = core.approved(card);
                (core, result) = self.look_up(core, card, &send);
            }
            if let Some(result) = result {
                core.record_send(card, result)?;
            } else if core.cards[card].withdrawn && core.cards[card].lookup == Lookup::Going {
                // Nothing is left to compare the receiver's record with, so only the owner can tell.
                core.record_card(card, Entry::OutcomeAsked { at: now() })?;
            }
        }
        // Written down, so that every later start stops them at the same place in the journal.
        for goal in 0..core.goals.len() {
            let row = &core.goals[goal];
            if !row.withdrawn || row.work.goal.status() != GoalStatus::Open {
                continue;
            }
            let key = LogKey {
                request_id: row.id,
                log_seq: row.next_seq,
            };
            let entry = Entry::Dropped { at: now() };
            core.append_or_stop(key, &entry)?;
            core.commit(key, entry)?;
        }
        core.phase = Phase::Ready;
        Ok(())
    }

    fn write(&self, turn: usize, stop: &Stop, seq: u64, delta: &str) -> Result<(), Fault> {
        let mut core = self.core();
        if core.phase != Phase::Ready || stop.fired() || !core.pending(turn) {
            return Err(Fault::new(FaultKind::Refused, "the reply was stopped"));
        }
        let written = core.turns[turn].deltas.len() as u64;
        if (1..=written).contains(&seq) {
            return Ok(());
        }
        if seq != written + 1 {
            return Err(Fault::new(
                FaultKind::Refused,
                "a piece of the reply is missing",
            ));
        }
        let key = LogKey {
            request_id: core.turns[turn].request,
            log_seq: seq,
        };
        let entry = Entry::Delta(delta.to_owned());
        let result = core
            .append(key, &entry)
            .and_then(|()| core.commit(key, entry));
        drop(core);
        self.changed.notify_all();
        result
    }

    /// Takes a message once. `corrects` names the message it replaces, and `telegram`
    /// the bot it came through.
    pub(crate) fn ask(
        &self,
        id: Uuid,
        text: &str,
        corrects: Option<&str>,
        telegram: Option<i64>,
    ) -> Result<Accepted, Refusal> {
        let mut core = self.core();
        core.ready()?;
        let corrects = match corrects {
            None => None,
            Some(message) => Some(
                core.request_of(message)
                    .filter(|old| core.by_request.contains_key(old))
                    .ok_or_else(|| Refusal::new(404, "unknown_message", "no such message"))?,
            ),
        };
        if let Some(&turn) = core.by_request.get(&id) {
            let known = &core.turns[turn];
            if known.text != text || known.corrects != corrects {
                return Err(Refusal::new(
                    409,
                    "id_in_use",
                    "this id belongs to another message",
                ));
            }
            return Ok(Accepted {
                turn,
                request: id,
                duplicate: true,
                queued: false,
            });
        }
        if corrects.is_some() && corrects != core.turns.last().map(|turn| turn.request) {
            return Err(Refusal::new(
                409,
                "not_latest",
                "only the latest message can be corrected",
            ));
        }
        let at = now();
        let key = LogKey {
            request_id: id,
            log_seq: 0,
        };
        let entry = Entry::Asked {
            text: text.to_owned(),
            corrects,
            at,
            deadline: at.saturating_add(core.config.reply_limit.as_millis() as u64),
            telegram,
        };
        core.append(key, &entry)?;
        core.commit(key, entry)?;
        let accepted = Accepted {
            turn: core.turns.len() - 1,
            request: id,
            duplicate: false,
            queued: core.running.is_some(),
        };
        drop(core);
        self.changed.notify_all();
        Ok(accepted)
    }

    /// Ends the pending reply where it is and keeps what it has written. Its run shows as
    /// running until everything under it has ended. An unknown or finished message changes nothing.
    pub(crate) fn stop(&self, message: Option<&str>) -> Result<(), Refusal> {
        let mut core = self.core();
        core.ready()?;
        let Some(last) = core.turns.len().checked_sub(1) else {
            return Ok(());
        };
        let named = message.is_none_or(|id| core.request_of(id) == Some(core.turns[last].request));
        if !named || !core.pending(last) {
            return Ok(());
        }
        if let Some((running, stop)) = &core.running
            && *running == last
        {
            stop.fire();
        }
        let ended = core.end_turn(last, Outcome::Stopped, now());
        drop(core);
        self.changed.notify_all();
        Ok(ended?)
    }

    /// Answers an approval card once, or the question whether a send went out. Approving a
    /// card sends before it returns. Approving the question only confirms and sends nothing.
    pub(crate) fn decide(&self, id: Uuid, approve: bool) -> Result<(), Refusal> {
        let not_open = || Refusal::new(409, "not_open", "the approval was answered or withdrawn");
        let mut core = self.core();
        core.ready()?;
        if let Some(card) = core.question(id) {
            let row = &core.cards[card];
            if (&row.state, row.lookup) != (&CardState::Unknown, Lookup::Asked) {
                return Err(not_open());
            }
            let key = LogKey {
                request_id: row.id,
                log_seq: row.next_seq,
            };
            let entry = Entry::OutcomeAnswered {
                sent: approve,
                at: now(),
            };
            core.record(key, entry)?;
            drop(core);
            self.changed.notify_all();
            return Ok(());
        }
        let card = core
            .card(id)
            .ok_or_else(|| Refusal::new(404, "unknown_item", "no such approval"))?;
        if core.cards[card].state != CardState::Open {
            return Err(not_open());
        }
        let send = if approve {
            let act = core.cards[card].act.clone();
            drop(core);
            let controller = self.runtime.controller(&act.account);
            core = self.core();
            core.ready()?;
            if core.cards[card].state != CardState::Open {
                return Err(not_open());
            }
            if controller != Some(permit::Controller::Owner) {
                return Err(Refusal::new(
                    409,
                    "sender_not_verified",
                    "the account is not confirmed to be the owner's",
                ));
            }
            // What goes out is made from this content, so it must still be what the card showed.
            let row = &core.cards[card];
            if act_of(&core.goals[row.goal].work, &row.mail) != act {
                return Err(Refusal::new(
                    409,
                    "send_blocked",
                    "the content is not what the approval shows",
                ));
            }
            // Try it on a copy, so that a blocked act does not use up its approval.
            let mut outbox = core.service.outbox.clone();
            let trial = permit::ApprovalId::new(id.to_string()).expect("validated card id");
            outbox
                .approve(&permit::Asker::OwnerCard, trial.clone(), act.clone())
                .map_err(|_| not_open())?;
            let blocked =
                |blocked: permit::Blocked| Refusal::new(409, "send_blocked", blocked.to_string());
            let attempt = outbox
                .begin(&act, Some(&trial), &Checked(&act.account))
                .map_err(blocked)?;
            let send = dispatch_of(core.goals[row.goal].id, &act, attempt.number);
            if core.repeats_withdrawn(&send) {
                return Err(blocked(permit::Blocked::OutcomeUnknown));
            }
            Some(send)
        } else {
            None
        };
        let key = LogKey {
            request_id: id,
            log_seq: core.cards[card].next_seq,
        };
        let entry = Entry::Decided { send, at: now() };
        core.append(key, &entry)?;
        core.commit(key, entry)?;
        let send = core.approved(card);
        drop(core);
        self.changed.notify_all();
        if !approve {
            return Ok(());
        }
        let result = match catch_unwind(AssertUnwindSafe(|| self.runtime.send(&send))) {
            Ok(Ok(reference)) => SendResult::Accepted(reference),
            Ok(Err(fault)) if fault.kind != FaultKind::OutcomeUnknown => SendResult::NotSent,
            Ok(Err(_)) | Err(_) => SendResult::Unknown,
        };
        let recorded = self.core().record_send(card, result);
        self.changed.notify_all();
        recorded.map_err(|fault| {
            Refusal::new(
                409,
                "outcome_unknown",
                format!("it may have been sent, but the result was not recorded: {fault}"),
            )
        })
    }

    /// Waits until the reply has something new after `seen` pieces.
    pub(crate) fn progress(&self, turn: usize, started: bool, seen: usize) -> Progress {
        let mut core = self.core();
        loop {
            let row = &core.turns[turn];
            let end = core.end(turn);
            if row.started != started || row.deltas.len() > seen || end.is_some() {
                return Progress {
                    started: row.started,
                    deltas: row.deltas[seen..].to_vec(),
                    end,
                };
            }
            core = self.changed.wait(core).expect("core state");
        }
    }
}

impl Core {
    /// `None` for a reply that was replaced, so an old answer never comes back.
    pub(crate) fn answer(&self, turn: usize) -> Option<&str> {
        matches!(self.thread.turns()[turn].state, TurnState::Answered(_))
            .then_some(self.turns[turn].answer.as_deref())
            .flatten()
    }

    /// The answer, or what a stopped reply had written.
    pub(crate) fn shown_answer(&self, turn: usize) -> Option<&str> {
        self.answer(turn).or(self.turns[turn].kept.as_deref())
    }

    fn end(&self, turn: usize) -> Option<End> {
        if let Phase::Down(fault) = &self.phase {
            return Some(End::Failed("store", fault.clone()));
        }
        if self.closing {
            let fault = Fault::new(FaultKind::Transient, "the core is shutting down");
            return Some(End::Failed("ended_early", fault));
        }
        if !self.turns[turn].over {
            return None;
        }
        Some(match &self.thread.turns()[turn].state {
            TurnState::Answered(_) => End::Answered(self.answer(turn)?.to_owned()),
            TurnState::TimedOut => End::Failed(
                "ended_early",
                Fault::new(FaultKind::Transient, "the reply took too long"),
            ),
            _ => match self.turns[turn]
                .failure
                .as_ref()
                .or(self.turns[turn].unsure.as_ref())
            {
                Some(fault) => End::Failed(cause(fault.kind), fault.clone()),
                None => End::Cancelled,
            },
        })
    }
}

/// The runtime is replaceable code. Its panic must not end a thread of the core.
fn guarded<T>(call: impl FnOnce() -> Result<T, Fault>) -> Result<T, Fault> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or_else(|_| {
        Err(Fault::new(
            FaultKind::OutcomeUnknown,
            "the runtime broke off",
        ))
    })
}

/// The word the contract has for a failed reply.
pub(crate) fn cause(kind: FaultKind) -> &'static str {
    match kind {
        FaultKind::Refused => "refused",
        FaultKind::Transient | FaultKind::DependencyDown => "unreachable",
        FaultKind::OutcomeUnknown => "ended_early",
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Clone, Default)]
    struct Sends(Arc<AtomicUsize>);

    impl permit::Accounts for Sends {
        fn controller(&self, _: &AccountId) -> Option<Controller> {
            Some(Controller::Owner)
        }
    }

    impl RuntimeBackend for Sends {
        fn start(&self) -> Result<(), Fault> {
            Ok(())
        }
        fn search(&self, _: &Ask, _: &Stop) -> Result<Option<SearchQuery>, Fault> {
            Ok(None)
        }
        fn reply(&self, _: &Ask, _: &ReplyLog<'_>, _: &Stop) -> Result<Reply, Fault> {
            unreachable!("the test gives the reply")
        }
        fn send(&self, _: &ApprovedSend) -> Result<String, Fault> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("receipt".into())
        }
        fn find(&self, _: &ApprovedSend) -> Result<Finding, Fault> {
            Ok(Finding::Inconclusive)
        }
        fn verify(&self, _: &Finished, _: &Stop) -> Result<Evidence, Fault> {
            Ok(Evidence::Missing)
        }
        fn judge(&self, _: &Finished, _: &Stop) -> Result<bool, Fault> {
            Ok(false)
        }
    }

    #[test]
    fn content_that_differs_from_the_approved_card_is_not_sent() {
        let mail = MailDraft {
            send: SendDraft {
                step: 1,
                account: AccountId::new("owner@").unwrap(),
                target: TargetId::new("mail").unwrap(),
                recipient: RecipientId::new("team").unwrap(),
                body: "Here it is.".into(),
            },
            subject: "The guide".into(),
            attachments: vec![MailFile {
                name: "guide.pdf".into(),
                mime: "application/pdf".into(),
                bytes: (*b"abc").into(),
            }],
        };
        type Change = fn(&mut MailDraft);
        let changes: [(&str, Change); 7] = [
            ("recipient", |mail| {
                mail.send.recipient = RecipientId::new("rival").unwrap()
            }),
            ("subject", |mail| mail.subject.push('!')),
            ("body", |mail| mail.send.body.push('!')),
            ("file name", |mail| mail.attachments[0].name.push('!')),
            ("file type", |mail| mail.attachments[0].mime.push('!')),
            ("file bytes", |mail| {
                mail.attachments[0].bytes = (*b"abd").into()
            }),
            ("no file", |mail| mail.attachments.clear()),
        ];
        for (what, change) in changes {
            let sends = Sends::default();
            let engine = Engine::new(
                Config::default(),
                Box::new(MemoryStore::default()),
                Box::new(MemoryChannels::default()),
                Box::new(sends.clone()),
            )
            .unwrap();
            engine.start().unwrap();
            engine.ask(Uuid::NIL, "mail it", None, None).unwrap();
            let id = {
                let mut core = engine.core();
                let reply = Reply::Mail {
                    text: "I need your approval.".into(),
                    revises: None,
                    steps: vec![Step::new(1)],
                    sends: vec![mail.clone()],
                    jobs: vec![],
                };
                core.end_turn(0, Outcome::Reply(reply), now()).unwrap();
                change(&mut core.cards[0].mail);
                core.cards[0].id
            };
            let refused = engine.decide(id, true).unwrap_err();
            assert_eq!(refused.code, "send_blocked", "{what}");
            assert_eq!(sends.0.load(Ordering::SeqCst), 0, "{what}");
            // The refusal used nothing up: what the card showed can still go out.
            engine.core().cards[0].mail = mail.clone();
            engine.decide(id, true).unwrap();
            assert_eq!(sends.0.load(Ordering::SeqCst), 1, "{what}");
        }
    }
}
