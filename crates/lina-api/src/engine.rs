// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One agent's conversation, goals and approval cards on top of the domains.
//! The journal is written first and memory follows it, so a restart that reads
//! the journal arrives at the same state.

use std::collections::{HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_goals::sdk::{Evidence, Goal, GoalStatus, Outputs, Step, StepId, StepKind, StepState};
use lina_identity::sdk::{Actor, AgentId, PersonId};
use lina_permissions::sdk as permit;
use lina_talk::sdk::{Thread, TurnId, TurnState};

use crate::backend::*;
use crate::channels::Messengers;
use crate::commands::Commands;
use crate::digest::sha256;
use crate::feed::Feed;
use crate::nodes::Job;
use crate::telegram::{Alert, Note, Origin, Source};
use crate::{Delivery, LinaCoreService, Review, Work};

const RETRY: Duration = Duration::from_secs(1);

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
    /// Off: replies, approvals and reports stay in the conversation and are not sent to Telegram.
    pub telegram_alerts: bool,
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
            telegram_alerts: true,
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
    pub(crate) failure: Option<Fault>,
    pub(crate) telegram: Option<i64>,
    id: TurnId,
    started: bool,
    /// Nothing runs for it any more.
    pub(crate) over: bool,
}

pub(crate) struct GoalRow {
    pub(crate) id: Uuid,
    pub(crate) work: Work,
    turn: usize,
    pub(crate) title: String,
    sends: Vec<SendDraft>,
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

pub(crate) struct Card {
    pub(crate) id: Uuid,
    pub(crate) goal: usize,
    pub(crate) step: StepId,
    pub(crate) act: permit::OutwardAct,
    pub(crate) body: String,
    pub(crate) state: CardState,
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
    /// As the journal has it, so that what came up while alerts were off stays muted.
    pub(crate) alerts_on: bool,
    alert_switches: u64,
    /// The Telegram messages whose command changed the exclusions.
    pub(crate) commanded: HashSet<Uuid>,
    /// The one run of this conversation, which can belong to a replaced turn.
    pub(crate) running: Option<(usize, Stop)>,
    pub(crate) feed: Feed,
    pub(crate) closing: bool,
    changed: Arc<Condvar>,
}

pub(crate) struct Engine {
    core: Mutex<Core>,
    changed: Arc<Condvar>,
    runtime: Box<dyn RuntimeBackend>,
    pub(crate) messengers: Messengers,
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

impl Card {
    pub(crate) fn target(&self) -> String {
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
            alerts_on: true,
            alert_switches: 0,
            commanded: HashSet::new(),
            running: None,
            feed: Feed::new(Uuid::random()?),
            closing: false,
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
        if let Some((_, stop)) = &self.running {
            stop.fire();
        }
        self.changed.notify_all();
    }

    fn append(&mut self, key: LogKey, entry: &Entry) -> Result<(), Fault> {
        let fault = match self.store.append(key, entry) {
            Ok(Appended::New) => return Ok(()),
            Ok(Appended::Exists) => Fault::new(
                FaultKind::DependencyDown,
                "the journal has an entry this core did not write",
            ),
            Err(fault) => fault,
        };
        if fault.kind != FaultKind::Transient {
            self.fail(fault.clone());
        }
        Err(fault)
    }

    /// For an entry that cannot be handed back to a caller to try again.
    fn append_or_stop(&mut self, key: LogKey, entry: &Entry) -> Result<(), Fault> {
        let mut result = self.append(key, entry);
        for _ in 0..2 {
            if !matches!(&result, Err(fault) if fault.kind == FaultKind::Transient) {
                return result;
            }
            std::thread::sleep(Duration::from_millis(20));
            result = self.append(key, entry);
        }
        if let Err(fault) = &result {
            self.fail(fault.clone());
        }
        result
    }

    fn apply(&mut self, key: LogKey, entry: Entry) -> Result<(), &'static str> {
        match entry {
            Entry::Asked {
                text,
                corrects,
                at,
                deadline,
                telegram,
            } => {
                self.apply_asked(key.request_id, text, corrects, at, deadline)?;
                self.turns.last_mut().expect("the new turn").telegram = telegram;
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
            Entry::TelegramAlerts { on, .. } => {
                self.alert_switches += 1;
                self.switch_alerts(on);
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
                self.apply_ended(turn, outcome, at)
            }
            Entry::Decided { approve, at } => {
                let card = self.card(key.request_id).ok_or("no such card")?;
                self.apply_decided(card, approve, at)
            }
            Entry::Sent { result, at } => {
                let card = self.card(key.request_id).ok_or("no such card")?;
                self.apply_sent(card, result, at)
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
                self.withdraw_goals(old, at);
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
            failure: None,
            telegram: None,
            id,
            started: false,
            over: false,
        });
        self.talk_changed(at);
        Ok(())
    }

    /// The old request no longer holds, so nothing more is sent for it.
    fn withdraw_goals(&mut self, turn: usize, at: u64) {
        for index in 0..self.goals.len() {
            let goal = &mut self.goals[index];
            if goal.turn != turn || goal.work.goal.status() != GoalStatus::Open {
                continue;
            }
            goal.work.goal.stop();
            goal.changed = at;
            let mut changed = vec![goal.id];
            self.stop_jobs(index);
            for card in &mut self.cards {
                if card.goal == index && card.state == CardState::Open {
                    card.state = CardState::Withdrawn;
                    card.changed = at;
                    changed.push(card.id);
                }
            }
            for id in changed {
                self.feed.push("goals", "item", id.to_string(), at);
            }
        }
    }

    fn apply_ended(&mut self, turn: usize, outcome: Outcome, at: u64) -> Result<(), &'static str> {
        const LATE: &str = "the turn had ended";
        let id = self.turns[turn].id;
        // Ahead of the approvals that the reply speaks of.
        if self.turns[turn].telegram.is_some() && outcome != Outcome::Stopped {
            self.push_alert(self.turns[turn].request, Source::Reply(turn));
        }
        match outcome {
            Outcome::Reply(reply) => {
                let text = reply.text().to_owned();
                match reply {
                    Reply::Text(text) => {
                        if !self.thread.answer(id, at, &text) {
                            return Err(LATE);
                        }
                    }
                    Reply::Goal {
                        steps, sends, jobs, ..
                    } => self.open_goal(turn, steps, sends, jobs, at)?,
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
                if let Outcome::Failed(fault) = outcome {
                    self.turns[turn].failure = Some(fault);
                }
            }
        }
        self.turns[turn].over = true;
        self.turns[turn].ended_at = at;
        self.talk_changed(at);
        Ok(())
    }

    fn open_goal(
        &mut self,
        turn: usize,
        steps: Vec<Step>,
        sends: Vec<SendDraft>,
        jobs: Vec<JobDraft>,
        at: u64,
    ) -> Result<(), &'static str> {
        let work = self
            .service
            .open_goal(
                &mut self.thread,
                self.turns[turn].id,
                at,
                &self.config.owner,
                &self.config.agent,
                steps,
            )
            .map_err(|_| "the goal cannot be opened")?;
        let id = Uuid::derived("goal", self.turns[turn].request, 0);
        self.goals.push(GoalRow {
            id,
            work,
            turn,
            title: self.turns[turn].text.clone(),
            sends,
            at,
            changed: at,
        });
        for job in jobs {
            self.push_job(self.goals.len() - 1, job);
        }
        self.offer_cards(self.goals.len() - 1, at);
        self.feed.push("goals", "item", id.to_string(), at);
        Ok(())
    }

    /// A send gets a card when its step is ready, and a new one after an attempt
    /// that did not go out. A rejected step gets none.
    pub(crate) fn offer_cards(&mut self, goal: usize, at: u64) {
        let row = &self.goals[goal];
        if row.work.goal.status() != GoalStatus::Open {
            return;
        }
        let mut offered = vec![];
        for draft in &row.sends {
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
            let act = permit::OutwardAct {
                kind: permit::ActKind::Send,
                task: permit::TaskId::new(row.work.task()).expect("validated task id"),
                agent: permit::AgentId::new(row.work.goal.agent()).expect("validated agent id"),
                voice: permit::Voice::Owner,
                account: draft.account.clone(),
                target: draft.target.clone(),
                recipients: [draft.recipient.clone()].into(),
                body: permit::ContentDigest(sha256(draft.body.as_bytes())),
                attachments: vec![],
                material: None,
            };
            self.cards.push(Card {
                id,
                goal,
                step: draft.step,
                act,
                body: draft.body.clone(),
                state: CardState::Open,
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

    fn apply_decided(&mut self, card: usize, approve: bool, at: u64) -> Result<(), &'static str> {
        let row = &mut self.cards[card];
        if row.state != CardState::Open {
            return Err("the card was closed");
        }
        if approve {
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
            SendResult::Unknown => CardState::Unknown,
        };
        if let SendResult::Accepted(reference) = result {
            let version = work.goal.plan_versions().len();
            // The receipt proves the plan only once its last step has reported.
            let _ = self.service.review(
                work,
                version,
                Review::Core(Evidence::Verified(reference)),
                UNIX_EPOCH + Duration::from_millis(at),
            );
        }
        self.card_changed(card, at);
        self.offer_cards(goal, at);
        Ok(())
    }

    fn card_changed(&mut self, card: usize, at: u64) {
        let row = &mut self.cards[card];
        row.next_seq += 1;
        row.changed = at;
        let (id, goal) = (row.id, row.goal);
        self.feed.push("goals", "item", id.to_string(), at);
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
        let key = LogKey {
            request_id: self.cards[card].id,
            log_seq: self.cards[card].next_seq,
        };
        let entry = Entry::Sent { result, at: now() };
        self.append_or_stop(key, &entry)?;
        self.commit(key, entry)
    }

    /// For a request that its sender repeats after a fault.
    pub(crate) fn record(&mut self, key: LogKey, entry: Entry) -> Result<(), Fault> {
        self.append(key, &entry)?;
        self.commit(key, entry)
    }

    pub(crate) fn knows(&self, request: Uuid) -> bool {
        self.by_request.contains_key(&request)
    }

    /// Memory that disagrees with the written journal must not serve anyone.
    fn commit(&mut self, key: LogKey, entry: Entry) -> Result<(), Fault> {
        self.apply(key, entry).map_err(|reason| {
            let fault = Fault::new(
                FaultKind::DependencyDown,
                format!("the journal does not add up: {reason}"),
            );
            self.fail(fault.clone());
            fault
        })
    }

    fn approved(&self, card: usize) -> ApprovedSend {
        let card = &self.cards[card];
        ApprovedSend {
            id: card.id,
            act: card.act.clone(),
            body: card.body.clone(),
        }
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

/// A reply the domains would not take is refused before it is written.
fn check(reply: &Reply) -> Result<(), &'static str> {
    if reply.text().trim().is_empty() {
        return Err("the reply is empty");
    }
    let Reply::Goal {
        steps, sends, jobs, ..
    } = reply
    else {
        return Ok(());
    };
    Goal::new(0, "owner", "agent", "request", steps.clone()).map_err(|_| "the plan is invalid")?;
    let mut taken = HashSet::new();
    let mut fits = |id: StepId| {
        taken.insert(id)
            && steps.iter().any(|step| {
                step.id == id && step.outputs.is_empty() && step.kind == StepKind::Worker
            })
    };
    for send in sends {
        if !fits(send.step) || send.body.trim().is_empty() {
            return Err("a send does not fit the plan");
        }
    }
    for job in jobs {
        if !fits(job.step)
            || job.brief.trim().is_empty()
            || job.tool.trim().is_empty()
            || job.tool.contains(char::is_control)
        {
            return Err("a job does not fit the plan");
        }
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
        if let Some((_, stop)) = &core.running {
            stop.fire();
        }
        drop(core);
        self.changed.notify_all();
    }

    /// Starts up and then runs one reply at a time until the core closes. This
    /// one thread is why a conversation never has two runs.
    pub(crate) fn run(&self) {
        while let Err(fault) = self.start() {
            let mut core = self.core();
            let retry = fault.kind == FaultKind::Transient;
            core.phase = if retry {
                Phase::Starting(Some(fault))
            } else {
                Phase::Down(fault)
            };
            if !retry || core.closing {
                return;
            }
            if self.wait(core, RETRY).closing {
                return;
            }
        }
        self.changed.notify_all();
        let mut core = self.core();
        while !core.closing {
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
            let ask = Ask {
                request_id: core.turns[turn].request,
                agent: core.config.agent.as_str().to_owned(),
                text: core.turns[turn].text.clone(),
                earlier: (0..turn)
                    .map(|i| Exchange {
                        request: core.turns[i].text.clone(),
                        answer: core.answer(i).map(str::to_owned),
                    })
                    .collect(),
            };
            drop(core);
            self.changed.notify_all();
            let write = |seq, delta: &str| self.write(turn, &stop, seq, delta);
            // The runtime is replaceable code. Its panic must not end this thread.
            let result = catch_unwind(AssertUnwindSafe(|| {
                self.runtime.reply(&ask, &ReplyLog(&write), &stop)
            }))
            .unwrap_or_else(|_| {
                Err(Fault::new(
                    FaultKind::OutcomeUnknown,
                    "the runtime broke off",
                ))
            });
            core = self.core();
            core.running = None;
            core.turns[turn].over = true;
            // Written nowhere on shutdown: the next start closes the turn as interrupted.
            if !core.closing && core.phase == Phase::Ready && core.pending(turn) {
                let at = now();
                let outcome = if stop.fired() {
                    Outcome::Stopped
                } else if at >= deadline {
                    Outcome::TimedOut
                } else {
                    result
                        .and_then(|reply| match check(&reply) {
                            Ok(()) => Ok(Outcome::Reply(reply)),
                            Err(reason) => Err(Fault::new(FaultKind::Refused, reason)),
                        })
                        .unwrap_or_else(Outcome::Failed)
                };
                // A failure is kept in the phase, which every reader sees.
                let _ = core.end_turn(turn, outcome, at);
            }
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
        for (key, entry) in entries {
            core.commit(key, entry)?;
        }
        let on = core.config.telegram_alerts;
        if core.alerts_on != on {
            let key = LogKey {
                request_id: Uuid::derived("telegram-alerts", Uuid::NIL, 0),
                log_seq: core.alert_switches,
            };
            let entry = Entry::TelegramAlerts { on, at: now() };
            core.append_or_stop(key, &entry)?;
            core.commit(key, entry)?;
        }
        if let Some(last) = core.turns.len().checked_sub(1)
            && core.pending(last)
        {
            core.end_turn(last, Outcome::Interrupted, now())?;
        }
        for card in 0..core.cards.len() {
            if core.cards[card].state == CardState::Sending {
                core.record_send(card, SendResult::Unknown)?;
            }
            if core.cards[card].state != CardState::Unknown {
                continue;
            }
            let send = core.approved(card);
            drop(core);
            let found = self.runtime.find(&send);
            core = self.core();
            match found {
                Ok(permit::Finding::Accepted) => core.record_send(
                    card,
                    SendResult::Accepted("found in the receiver's record".into()),
                )?,
                Ok(permit::Finding::NotAccepted) => core.record_send(card, SendResult::NotSent)?,
                // It stays unknown, which blocks a repeat until someone can tell.
                Ok(permit::Finding::Inconclusive) | Err(_) => {}
            }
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

    /// Asks the pending reply to end. An unknown or finished message changes nothing.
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
        match &core.running {
            Some((running, stop)) if *running == last => stop.fire(),
            _ => core.end_turn(last, Outcome::Stopped, now())?,
        }
        drop(core);
        self.changed.notify_all();
        Ok(())
    }

    /// Answers an approval card once. Approving sends before it returns.
    pub(crate) fn decide(&self, id: Uuid, approve: bool) -> Result<(), Refusal> {
        let not_open = || Refusal::new(409, "not_open", "the approval was answered or withdrawn");
        let mut core = self.core();
        core.ready()?;
        let card = core
            .card(id)
            .ok_or_else(|| Refusal::new(404, "unknown_item", "no such approval"))?;
        if core.cards[card].state != CardState::Open {
            return Err(not_open());
        }
        if approve {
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
            // Try it on a copy, so that a blocked act does not use up its approval.
            let mut outbox = core.service.outbox.clone();
            let trial = permit::ApprovalId::new(id.to_string()).expect("validated card id");
            outbox
                .approve(&permit::Asker::OwnerCard, trial.clone(), act.clone())
                .map_err(|_| not_open())?;
            outbox
                .begin(&act, Some(&trial), &Checked(&act.account))
                .map_err(|blocked| Refusal::new(409, "send_blocked", blocked.to_string()))?;
        }
        let key = LogKey {
            request_id: id,
            log_seq: core.cards[card].next_seq,
        };
        let entry = Entry::Decided { approve, at: now() };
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
            _ => match &self.turns[turn].failure {
                Some(fault) => End::Failed(cause(fault.kind), fault.clone()),
                None => End::Cancelled,
            },
        })
    }
}

/// The word the contract has for a failed reply.
pub(crate) fn cause(kind: FaultKind) -> &'static str {
    match kind {
        FaultKind::Refused => "refused",
        FaultKind::Transient | FaultKind::DependencyDown => "unreachable",
        FaultKind::OutcomeUnknown => "ended_early",
    }
}
