// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! One agent's conversation, goals and approval cards on top of the domains.
//! The journal is written first and memory follows it, so a restart that reads
//! the journal arrives at the same state.

use std::collections::{HashMap, HashSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_identity::sdk::{Actor, AgentId, PersonId};
use lina_talk::sdk::Thread;

use crate::backend::*;
use crate::channels::Messengers;
use crate::commands::Commands;
use crate::feed::Feed;
use crate::jobs::Job;
use crate::telegram::{Alert, Note, Origin};
use crate::{LinaCoreService, Review};

mod actions;
mod goals;
mod notices;
mod outbox;
mod plan;
mod reports;
mod settings;
mod turns;
mod waiting;

pub(crate) use actions::TodoRow;
pub(crate) use goals::GoalRow;
pub(crate) use notices::unknown_notice;
pub(crate) use outbox::{Card, CardState, Decision, Lookup};
pub(crate) use reports::ReportVersion;
pub(crate) use settings::{Edit, Refused, Revision};
pub(crate) use turns::{Accepted, End, Turn, cause};
pub(crate) use waiting::{EditState, Edited};

const RETRY: Duration = Duration::from_secs(1);

/// A check that keeps failing is asked for this often in the end.
const SELDOM: Duration = Duration::from_secs(300);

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
    /// A reply begins once no further message has come for this long, so that one reply answers
    /// what belongs together.
    pub quiet: Duration,
    /// It begins this long after the first of them at the latest.
    pub quiet_limit: Duration,
    pub nodes: Vec<NodeAccess>,
    /// How long a node may be silent before its work is given out again.
    pub node_lease: Duration,
    /// How long after a send with an unknown outcome the core first looks for it. Each pause
    /// after that is twice as long, up to five minutes.
    pub lookup_pause: Duration,
    /// How long after the send began the core gives up and asks the owner.
    pub lookup_limit: Duration,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            agent: AgentId::new("lina").expect("valid agent id"),
            agent_name: "Lina".into(),
            owner: PersonId::new("owner").expect("valid person id"),
            reply_limit: Duration::from_secs(600),
            quiet: Duration::from_secs(2),
            quiet_limit: Duration::from_secs(10),
            nodes: vec![],
            node_lease: Duration::from_secs(15),
            lookup_pause: Duration::from_secs(5),
            lookup_limit: Duration::from_secs(600),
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

pub(crate) struct Core {
    pub(crate) phase: Phase,
    pub(crate) config: Config,
    pub(crate) session: Uuid,
    pub(crate) store: Box<dyn StoreBackend>,
    service: LinaCoreService,
    pub(crate) thread: Thread,
    pub(crate) turns: Vec<Turn>,
    by_request: HashMap<Uuid, usize>,
    pub(crate) goals: Vec<GoalRow>,
    pub(crate) cards: Vec<Card>,
    pub(crate) todos: Vec<TodoRow>,
    /// Every answer of the owner to a card, in the order of the journal.
    pub(crate) decisions: Vec<Decision>,
    pub(crate) jobs: Vec<Job>,
    /// The last poll of each node that found no work, with the tools it offered.
    pub(crate) empty_polls: HashMap<String, (Uuid, Vec<String>)>,
    pub(crate) notes: Vec<Note>,
    pub(crate) alerts: Vec<Alert>,
    /// The reports that the owner has read.
    pub(crate) read_notices: HashSet<Uuid>,
    /// How many entries of the journal say so.
    notices_log: u64,
    /// Every version of the settings, oldest first.
    pub(crate) settings: Vec<Revision>,
    /// The Telegram messages whose command changed the exclusions.
    pub(crate) commanded: HashSet<Uuid>,
    /// The one run of this conversation, which can belong to a replaced turn.
    pub(crate) running: Option<(usize, Stop)>,
    /// The goal whose result is being checked or judged.
    reviewing: Option<(usize, Stop)>,
    /// The question whether a message is about the running request.
    sorting: Option<Stop>,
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
    /// What each Telegram bot listed last.
    pub(crate) commands: Mutex<HashMap<i64, Commands>>,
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
            todos: vec![],
            decisions: vec![],
            jobs: vec![],
            empty_polls: HashMap::new(),
            notes: vec![],
            alerts: vec![],
            read_notices: HashSet::new(),
            notices_log: 0,
            settings: vec![],
            commanded: HashSet::new(),
            running: None,
            reviewing: None,
            sorting: None,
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
        let stops = self.running.iter().chain(&self.reviewing);
        for stop in stops.map(|(_, stop)| stop).chain(&self.sorting) {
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
            | Entry::OutcomeAnswered { .. }
            | Entry::Reconsidered { .. } => self.card(id).map(|card| self.cards[card].origin),
            Entry::Job { .. } => {
                let job = self.jobs.iter().find(|job| job.id == id);
                job.map(|job| job.origin)
            }
            Entry::Checked { .. } | Entry::Judged { .. } | Entry::Dropped { .. } => {
                let goal = self.goals.iter().find(|row| row.id == id);
                goal.map(|row| row.origin)
            }
            Entry::Goal { .. } => {
                let goal = self.goals.iter().find(|row| row.id == id);
                // A name given after the withdrawal is not taken from what was withdrawn.
                goal.filter(|row| !row.withdrawn).map(|row| row.origin)
            }
            Entry::Asked { .. }
            | Entry::Todo { .. }
            | Entry::Kept { .. }
            | Entry::Delta(_)
            | Entry::Turn { .. }
            | Entry::Ended { .. }
            | Entry::Alerted { .. }
            | Entry::NoticesRead { .. }
            | Entry::Settings { .. }
            | Entry::Commanded { .. } => None,
        };
        origin.unwrap_or(id)
    }

    fn append(&mut self, key: LogKey, entry: &Entry) -> Result<(), Fault> {
        let origin = self.origin(key, entry);
        let result = match self.store.append(key, origin, entry) {
            Ok(Appended::New) => Ok(()),
            Ok(Appended::Exists) => Err(taken_key()),
            Err(fault) => Err(fault),
        };
        self.stored(result)
    }

    /// Stops the core after a fault that leaves open what the store has.
    pub(crate) fn stored<T>(&mut self, result: Result<T, Fault>) -> Result<T, Fault> {
        if let Err(fault) = &result
            && !matches!(fault.kind, FaultKind::Transient | FaultKind::Refused)
        {
            self.fail(fault.clone());
        }
        result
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
                arrival,
                at,
                deadline,
                telegram,
            } => {
                self.apply_asked(key.request_id, text, corrects, arrival, at, deadline)?;
                let turn = self.turns.last_mut().expect("the new turn");
                turn.telegram = telegram.or(turn.telegram);
                turn.withdrawn = withdrawn;
                match arrival {
                    Arrival::Joined(opener) => self.join(self.turns.len() - 1, opener, at),
                    _ => Ok(()),
                }
            }
            Entry::Turn { step, at } => {
                let turn = self.took(key)?;
                self.apply_turn(turn, step, at)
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
            Entry::NoticesRead { notices, at } => {
                self.apply_notices_read(notices, at);
                Ok(())
            }
            Entry::Settings {
                document,
                device,
                rolled_back,
                at,
            } => self.apply_settings(&document, device, rolled_back, at),
            Entry::Alerted { step, .. } => self.apply_alerted(key.request_id, step),
            Entry::Job { step, at } => self.apply_job(key.request_id, step, at),
            Entry::Delta(text) => {
                let turn = self.took(key)?;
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
            Entry::Goal { step, at } => self.apply_goal_step(key.request_id, step, at, withdrawn),
            Entry::Todo { step, at } => self.apply_todo_step(key.request_id, step, at),
            Entry::Reconsidered { at } => {
                let card = self.card(key.request_id).ok_or("no such card")?;
                self.apply_reconsidered(card, at)
            }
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

    /// For a request that its sender repeats after a fault.
    pub(crate) fn record(&mut self, key: LogKey, entry: Entry) -> Result<(), Fault> {
        self.append(key, &entry)?;
        self.commit(key, entry)
    }

    /// For an entry that nobody sends again. A write that fails stops the core.
    fn record_or_stop(&mut self, key: LogKey, entry: Entry) -> Result<(), Fault> {
        self.append_or_stop(key, &entry)?;
        self.commit(key, entry)
    }

    pub(crate) fn commit(&mut self, key: LogKey, entry: Entry) -> Result<(), Fault> {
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
        // The replies that covered the message can repeat it. They go with the message that each
        // is the reply to.
        let replies = core.by_request.get(&request);
        let replies = replies.map(|turn| core.repeated_by(*turn));
        let replies = replies.unwrap_or_default();
        // The message itself comes last, so a repeat after a fault finds the same replies.
        let mut gone = replies.into_iter().chain([request]);
        let mut count = 0;
        let result = gone.try_for_each(|request| {
            core.store.withdraw(request)?;
            count += 1;
            Ok(())
        });
        if count == 0 {
            return result;
        }
        core.stop_runtime();
        core.phase = Phase::Starting(None);
        core.reread = true;
        self.changed.notify_all();
        loop {
            match &core.phase {
                Phase::Ready => return result,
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
            scope.spawn(|| self.sort_messages());
            self.review_goals();
        });
    }

    /// Lock, migrate and read the journal, start the runtime, then settle what
    /// the last run left open. Only after that are requests taken.
    pub(crate) fn start(&self) -> Result<(), Fault> {
        // A migration can take long. Meanwhile readiness has to answer.
        let mut store = std::mem::replace(&mut self.core().store, Box::new(MemoryStore::default()));
        let opened = store.open().and_then(|entries| {
            let alerts = store.alerts().recover(now())?;
            self.runtime.start()?;
            Ok((entries, alerts))
        });
        let mut core = self.core();
        let (entries, alerts) = match opened {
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
        let left = core.left_behind();
        if !left.is_empty() {
            for request in left {
                core.store.withdraw(request)?;
            }
            drop(core);
            return self.start();
        }
        core.restore_alerts(alerts);
        core = self.recover_turns(core)?;
        core = self.settle_open_sends(core)?;
        core.drop_withdrawn_goals()?;
        core.phase = Phase::Ready;
        Ok(())
    }
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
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

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Clone, Default)]
    pub(crate) struct Sends(pub(crate) Arc<AtomicUsize>);

    impl Accounts for Sends {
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
        fn is_about(&self, _: &Ask, _: &str, _: &Stop) -> Result<bool, Fault> {
            Ok(false)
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
}
