// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! LINA's agent on Psyche: one conversation of `Icarus` that goes on over every restart, with
//! Moirai as its memory and without a world.
//!
//! LINA's journal decides what the owner said and got. The session only serves the model, so a
//! run that a crash cut off is ended and never continued. The session lives in files under the
//! data folder, and the memories on the seat in PostgreSQL.

mod browser;
mod calls;
mod notes;
mod partial;
mod research;
mod session;
mod taken;
mod worker;

use std::collections::{BTreeSet, HashSet};
use std::fs::DirBuilder;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use lina_channels::sdk::{
    ChannelExclusionPolicy, Exclusion, IngestReport, MessageUid, Page, PassCode, PluginBatch,
    RoomContext, RoomSummary,
};
use lina_contract::backend::*;
use psyche_system::icarus::host::private::PrivateHost;
use psyche_system::icarus::{EventKind, Stopped};
use psyche_system::ledger_pg::PostgresSeat;
use psyche_system::outlets::commit::RecordReader;
use psyche_system::outlets::model::Model;
use psyche_system::outlets::past::{By, Past, What};
use psyche_system::outlets::run::Host;
use psyche_system::outlets::thinking::{EFFORTS, Protocol};
use psyche_system::rhea::{Connection, Gateway};
use psyche_system::session_journal::{Entries, WITHDRAWN};
use psyche_system::types::{At, Cancel, Delivery, Entry, Owner, RunId, SessionKey};
use serde_json::Value;
use tokio::runtime::{Builder, Runtime};

use crate::database::{
    Database, MESSAGE, REPORT, SourceState, down, message_source, report_source, request_source,
    shown_from, shown_in, shown_source,
};
use crate::{MessageStore, PRODUCT_ID};
pub use browser::BrowserSettings;
use calls::{Mails, Question};
use partial::{Partial, Reader};
use session::Session;

/// How long a piece of a reply waits before it is stored, and a stop before it is seen.
const TICK: Duration = Duration::from_millis(100);
/// How many exchanges a question beside the conversation sees, and how much of each line.
const EXCHANGES: usize = 8;
const LINE: usize = 1_000;

/// The model that answers. It has no `Debug`, because it holds the key.
#[derive(Clone)]
pub struct ModelSettings {
    /// The root of the API, with or without a final `/v1`.
    pub url: String,
    /// `anthropic-messages`, `openai-responses` or `openai-chat`.
    pub protocol: String,
    pub name: String,
    pub key: String,
    /// `none` or one of the levels the model has.
    pub effort: String,
    /// The most tokens of one answer, with what the model thinks.
    pub max_output: u32,
    /// How many tokens the model takes in all. A longer conversation is shortened before it is
    /// sent. Without it that happens once the model refuses the length.
    pub context: Option<u64>,
}

#[derive(Clone)]
pub struct RuntimeSettings {
    /// A private folder for the conversation. It belongs to the database it is used with.
    pub folder: PathBuf,
    /// The program `psyche-worker` of [`PSYCHE_VERSION`](crate::PSYCHE_VERSION).
    pub worker: PathBuf,
    pub model: ModelSettings,
    /// The account approved mails go out from. Without one no mail is prepared.
    pub mail: Option<AccountId>,
    pub browser: BrowserSettings,
}

/// What a reply was given from messengers, for an exclusion that comes from another thread.
#[derive(Default)]
struct Shown {
    /// What each reply was given from each room, unless it is withdrawn.
    given: Vec<String>,
    /// The messages themselves that the conversation was given and still has.
    messages: HashSet<String>,
    /// The request that a reply is being made for, from the search on. It reads everything that
    /// the conversation was given.
    replying: Option<Uuid>,
    /// Something it reads was withdrawn, so the reply must not go on.
    revoked: bool,
    /// The request of the last reply that began to speak.
    spoke: Option<Uuid>,
    /// Something was withdrawn that the text of the last reply can still repeat.
    tainted: bool,
    /// A withdrawal failed half way. The conversation has to open again, which finishes it.
    unsettled: bool,
}

struct Inner {
    settings: RuntimeSettings,
    work: PathBuf,
    owner: Owner,
    key: SessionKey,
    partial: Partial,
    model: Arc<dyn Model>,
    private: Arc<PrivateHost>,
    /// Locked for a whole reply.
    session: Mutex<Option<Session>>,
    live: Mutex<Option<psyche_system::icarus::Live>>,
    shown: Mutex<Shown>,
    /// Held during a withdrawal. No reply begins or is given messages before it is complete.
    /// Whoever takes it holds no other lock but `session`, which a withdrawal never takes.
    withdrawal: Mutex<()>,
    /// The request whose message asks for a mail.
    mail: Mutex<Option<Uuid>>,
    messages: Mutex<MessageStore>,
    // Dropped in this order: what runs in the runtime, the runtime, the storage.
    runtime: Runtime,
    database: Arc<Database>,
}

/// The [`RuntimeBackend`] on Psyche without the mail account, which the program adds. Clones share
/// the conversation.
#[derive(Clone)]
pub struct PsycheRuntime(Arc<Inner>);

struct Wall;

impl psyche_system::rhea::Clock for Wall {
    fn now(&self) -> At {
        At(millis())
    }
}

fn millis() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_millis() as u64
}

fn seconds() -> i64 {
    (millis() / 1000) as i64
}

fn stopped() -> Fault {
    Fault::new(FaultKind::Refused, "the reply was stopped")
}

fn not_stopped(stop: &Stop) -> Result<(), Fault> {
    if stop.is_set() {
        return Err(stopped());
    }
    Ok(())
}

fn revoked() -> Fault {
    Fault::new(
        FaultKind::Refused,
        "messages that this reply was reading were taken away; ask again without them",
    )
}

fn private_folder(path: &Path) -> Result<PathBuf, Fault> {
    // Without the path, because errors must not show where the owner keeps things.
    let named = |error| down(format!("cannot use the data folder: {error}"));
    let mut folder = DirBuilder::new();
    folder.recursive(true).mode(0o700);
    folder.create(path).map_err(named)?;
    path.canonicalize().map_err(named)
}

impl ModelSettings {
    fn protocol(&self) -> Result<Protocol, Fault> {
        Protocol::parse(&self.protocol)
            .ok_or_else(|| down(format!("the model protocol {} is unknown", self.protocol)))
    }

    /// Every message of LINA is about the same person, so one cache serves them.
    fn connect(&self) -> Result<Gateway, Fault> {
        if self.effort != "none" && !EFFORTS.contains(&self.effort.as_str()) {
            return Err(down(format!("the model effort {} is unknown", self.effort)));
        }
        let connection = Connection {
            protocol: self.protocol()?,
            url: self.url.clone(),
            key: self.key.clone(),
            account: PRODUCT_ID.into(),
        };
        Gateway::open_connection(&connection, PRODUCT_ID.into(), Arc::new(Wall), |_| {})
            .map_err(|error| down(format!("the model settings cannot be used: {error:?}")))
    }
}

impl PsycheRuntime {
    /// Checks the worker and the settings of the model, and opens the messenger messages. It asks
    /// the model nothing. The conversation opens with [`RuntimeBackend::start`], once the core
    /// holds its journal.
    pub fn open(database: Arc<Database>, settings: RuntimeSettings) -> Result<Self, Fault> {
        let private = private_folder(&settings.folder)?;
        let work = private_folder(&settings.folder.join("work"))?;
        let sessions = private_folder(&private.join("sessions"))?;
        worker::check(&settings.worker, &work, &sessions)?;
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("lina-psyche")
            .enable_all()
            .build()
            .map_err(|error| down(error.to_string()))?;
        let model: Arc<dyn Model> = Arc::new(settings.model.connect()?);
        let host = PrivateHost::new(model.clone(), settings.model.max_output);
        let owner = Owner::new(PRODUCT_ID, "owner", "lina").expect("a valid owner");
        Ok(Self(Arc::new(Inner {
            key: SessionKey {
                owner: owner.clone(),
                name: "conversation".into(),
            },
            owner,
            work,
            partial: Partial::default(),
            model,
            private: Arc::new(host),
            session: Mutex::default(),
            live: Mutex::default(),
            shown: Mutex::default(),
            withdrawal: Mutex::default(),
            mail: Mutex::default(),
            messages: Mutex::new(MessageStore::open(database.clone())?),
            runtime,
            database,
            settings,
        })))
    }

    /// The messenger messages for the server and the collectors. An exclusion through it also
    /// takes back what the agent was given from the room.
    pub fn messages(&self) -> Messages {
        Messages(self.clone())
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        let session = self.session.get_mut();
        if let Some(session) = session.unwrap_or_else(|error| error.into_inner()).take() {
            self.runtime.block_on(session.close());
        }
    }
}

/// Whether the source names something from what `exclusion` covers.
fn covers(exclusion: &Exclusion, source: &str) -> bool {
    source.starts_with(&match exclusion {
        Exclusion::Source(account) => shown_from(account),
        Exclusion::Room(room) => shown_in(room),
    })
}

impl Inner {
    fn shown(&self) -> MutexGuard<'_, Shown> {
        self.shown.lock().expect("shown messages")
    }

    fn messages(&self) -> MutexGuard<'_, MessageStore> {
        self.messages.lock().expect("messenger messages")
    }

    /// The open conversation. A run that failed for good, such as when the model was gone, closes
    /// it, and then it opens again.
    fn ready<'a>(&self, session: &'a mut Option<Session>) -> Result<&'a mut Session, Fault> {
        let unsettled = std::mem::take(&mut self.shown().unsettled);
        if session
            .as_ref()
            .is_some_and(|session| unsettled || !session.is_open())
        {
            self.live.lock().expect("live session").take();
            let session = session.take().expect("a session");
            self.runtime.block_on(session.close());
        }
        if session.is_none() {
            *session = Some(Session::open(self)?);
            let given = self.messages_given();
            let mut shown = self.shown();
            // Without the list a withdrawal could miss a reply, so the next try opens again.
            shown.unsettled |= given.is_err();
            shown.messages = given?;
        }
        Ok(session.as_mut().expect("a session"))
    }

    /// The messages in the notes that the conversation still has.
    fn messages_given(&self) -> Result<HashSet<String>, Fault> {
        let entries = session::read(self)?.ok_or_else(session::broken)?;
        let gone = entries.items.iter().filter_map(|item| match &item.event {
            Entry::Withdrawn { source } => Some(&source.id),
            _ => None,
        });
        let gone: HashSet<_> = gone.collect();
        let notes = entries.items.iter().filter_map(|item| match &item.event {
            Entry::Note(name, note) if name == notes::NAME => Some(note),
            _ => None,
        });
        let left = notes.filter(|note| !note.from.iter().any(|from| gone.contains(&from.id)));
        let given = left.flat_map(|note| &note.from).map(|from| &from.id);
        Ok(given
            .filter(|id| id.starts_with(MESSAGE))
            .cloned()
            .collect())
    }

    /// Withdraws what was given from an excluded room. The messages stay stored, so that the owner
    /// can allow the room again.
    fn take_back(&self, exclusion: &Exclusion) -> Result<(), Fault> {
        if self.live.lock().expect("live session").is_none() {
            // The next opening reads the exclusions.
            return Ok(());
        }
        let sources: Vec<_> = {
            let mut shown = self.shown();
            let given = shown.given.iter();
            let covered: Vec<_> = given
                .filter(|source| covers(exclusion, source))
                .cloned()
                .collect();
            // A reply reads everything that the conversation was given.
            if shown.replying.is_some() && !covered.is_empty() {
                (shown.revoked, shown.tainted) = (true, true);
            }
            covered
        };
        if sources.is_empty() {
            return Ok(());
        }
        let is_gone = |source: &str| sources.iter().any(|gone| gone == source);
        // The mark of a withdrawn source says that the lines are done, so they come first.
        let done = self
            .forget_lines(|_| false, is_gone)
            .and_then(|()| sources.iter().try_for_each(|source| self.forget(source)))
            .and_then(|()| self.messages_given());
        let mut shown = self.shown();
        match done {
            Ok(messages) => {
                shown.given.retain(|given| !is_gone(given));
                shown.messages = messages;
                Ok(())
            }
            Err(fault) => {
                (shown.unsettled, shown.tainted) = (true, true);
                Err(fault)
            }
        }
    }

    /// Before a conversation opens again, takes out what repeats something that was withdrawn or
    /// excluded meanwhile. The opening marks the sources, after which the lines count as done, so
    /// these are withdrawn on the seat first, and the opening removes everything together.
    fn withdraw_lines(&self, entries: &Entries, seat: &PostgresSeat) -> Result<(), Fault> {
        const BATCH: usize = 256;
        let mut lost = HashSet::new();
        let mut sources = BTreeSet::new();
        for item in &entries.items {
            match &item.event {
                Entry::Withdrawn { source } => {
                    lost.insert(source.id.clone());
                }
                Entry::Note(name, note) if name == notes::NAME => {
                    sources.extend(note.from.iter().cloned());
                }
                _ => {}
            }
        }
        let sources: Vec<_> = sources.into_iter().collect();
        for batch in sources.chunks(BATCH) {
            let fallen = self.runtime.block_on(seat.fallen(batch));
            let fallen = fallen.map_err(|error| Fault::new(FaultKind::Transient, error.0))?;
            lost.extend(fallen.into_iter().map(|source| source.id));
        }
        let policy = self.messages().exclusions()?;
        let excluded: Vec<_> = sources
            .into_iter()
            .map(|source| source.id)
            .filter(|id| policy.exclusions().any(|exclusion| covers(&exclusion, id)))
            .filter(|id| !lost.contains(id))
            .collect();
        lost.extend(excluded.iter().cloned());
        // A report has its own source, and only the person decides about it.
        let is_lost = |id: &str| !id.starts_with(REPORT) && lost.contains(id);
        let worker = |key: &SessionKey| research::worker_entries(self, key);
        for line in taken::find(&self.key, entries, |_| false, is_lost, worker)?.lines {
            self.database.withdraw(&line.id)?;
        }
        excluded
            .iter()
            .try_for_each(|id| self.database.withdraw(id))
    }

    /// Takes the lines out of the open conversation that [`taken::find`] finds.
    fn forget_lines(
        &self,
        whole: impl Fn(RunId) -> bool,
        lost: impl Fn(&str) -> bool,
    ) -> Result<(), Fault> {
        let Some(live) = self.live.lock().expect("live session").clone() else {
            return Ok(());
        };
        let Some(entries) = session::read(self)? else {
            return Ok(());
        };
        let worker = |key: &SessionKey| research::worker_entries(self, key);
        let taken = taken::find(&self.key, &entries, whole, lost, worker)?;
        {
            // It can have been stopped, and then the next message tells what the person saw of it.
            let mut shown = self.shown();
            let text = self.partial.last();
            shown.tainted |= shown
                .spoke
                .is_some_and(|request| taken.has_reply(&entries, request, &text));
        }
        for source in taken.lines {
            match self.runtime.block_on(live.forget(source)) {
                Ok(()) => {}
                Err(psyche_system::icarus::Error::Closed) => return Ok(()),
                Err(error) => return Err(session::fault(&live, &error)),
            }
        }
        Ok(())
    }

    fn forget_reply_to(&self, request: Uuid) -> Result<(), Fault> {
        let Some(entries) = session::read(self)? else {
            return Ok(());
        };
        let source = request_source(request);
        let requests = session::requests(&entries);
        let of_request = |run: RunId| requests.get(&run).is_some_and(|id| *id == source);
        self.forget_lines(of_request, |_| false)
    }

    /// First on the seat, where it holds from then on also without an open conversation.
    fn forget(&self, source: &str) -> Result<(), Fault> {
        self.database.withdraw(source)?;
        let live = self.live.lock().expect("live session").clone();
        let Some(live) = live else {
            return Ok(());
        };
        match self
            .runtime
            .block_on(live.forget(notes::source(source.to_owned())))
        {
            // The next opening takes it out of the files.
            Ok(()) | Err(psyche_system::icarus::Error::Closed) => Ok(()),
            Err(error) => Err(session::fault(&live, &error)),
        }
    }

    /// Runs `work` until it ends. It is cancelled once `check` fails, and still ends by itself.
    fn until_failed<T>(
        &self,
        work: impl Future<Output = T>,
        cancel: &Cancel,
        check: &dyn Fn() -> Result<(), Fault>,
    ) -> T {
        let mut work = pin!(work);
        loop {
            let step = async { tokio::time::timeout(TICK, &mut work).await };
            if let Ok(done) = self.runtime.block_on(step) {
                return done;
            }
            if check().is_err() {
                cancel.cancel();
            }
        }
    }

    /// Asks beside the conversation, as long as `check` allows it.
    fn ask(
        &self,
        question: Question,
        check: &dyn Fn() -> Result<(), Fault>,
    ) -> Result<Value, Fault> {
        check()?;
        let model = &self.settings.model;
        let run = question.private(self.owner.clone(), &model.name, &model.effort);
        let cancel = Cancel::default();
        let work = self.private.private(run, None, &cancel);
        let end = self.until_failed(work, &cancel, check).end;
        check()?;
        calls::answer(end)
    }

    /// The last exchanges without what was withdrawn, and without replies that could repeat it.
    fn talk(&self) -> Result<String, Fault> {
        let sessions = session::sessions(self);
        let read = async {
            let ended = sessions.ended(&self.owner).await?;
            let first = ended.len().saturating_sub(EXCHANGES);
            let ended: Vec<_> = ended[first..].iter().map(|(run, _)| run.clone()).collect();
            sessions.stretches(&self.owner, &ended).await
        };
        let stretches = self
            .runtime
            .block_on(read)
            .map_err(|error| Fault::new(FaultKind::Transient, error.0))?;
        let mut talk = String::new();
        for line in stretches.iter().flat_map(|stretch| &stretch.lines) {
            if let What::Said { by, text } = &line.what {
                let who = match by {
                    By::Person => "Person",
                    By::Agent | By::Other(_) => "Assistant",
                };
                talk.push_str(&format!("{who}: {}\n", notes::clip(text, LINE)));
            }
        }
        Ok(talk)
    }

    /// Leaves out what the owner excluded since the search, and makes the rest known as given to
    /// this reply. An exclusion after that finds it here.
    fn give(&self, request: Uuid, found: &Found) -> Result<Found, Fault> {
        // A withdrawal has either taken the message already, or finds it among the given ones.
        let _complete = self.withdrawal.lock().expect("withdrawal");
        let mut found = found.clone();
        let mut shown = self.shown();
        {
            // One that is excluded or withdrawn since is not there any more.
            let store = self.messages();
            let mut still = vec![];
            for message in std::mem::take(&mut found.messages) {
                if store.room_context(&message.uid(), 0, 0)?.is_some() {
                    still.push(message);
                }
            }
            found.messages = still;
        }
        notes::fit(&mut found);
        let mut sources = vec![];
        let mut gone = vec![];
        for message in &found.messages {
            let source = shown_source(&message.room, request);
            if sources.contains(&source) || gone.contains(&source) {
                continue;
            }
            // Withdrawn when this request was given messages before, and the room was excluded and
            // allowed again since.
            match self.database.register(&source)? {
                SourceState::Live => sources.push(source),
                SourceState::Withdrawn => gone.push(source),
            }
        }
        found
            .messages
            .retain(|message| !gone.contains(&shown_source(&message.room, request)));
        shown.given.extend(sources);
        let given = found.messages.iter();
        let given = given.map(|message| message_source(&message.uid()));
        shown.messages.extend(given);
        Ok(found)
    }

    /// Whether the reply may go on.
    fn may_go_on(&self, stop: &Stop) -> Result<(), Fault> {
        not_stopped(stop)?;
        self.not_revoked()
    }

    /// Begins the reply to the request, unless its search did.
    fn begin(&self, request: Uuid) {
        let _complete = self.withdrawal.lock().expect("withdrawal");
        let mut shown = self.shown();
        if shown.replying != Some(request) {
            (shown.replying, shown.revoked) = (Some(request), false);
        }
    }

    fn not_revoked(&self) -> Result<(), Fault> {
        if self.shown().revoked {
            return Err(revoked());
        }
        Ok(())
    }

    fn converse(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        let mut slot = self.session.lock().expect("session");
        let session = self.ready(&mut slot)?;
        let now = seconds();
        let mut added = vec![notes::arrival(ask, now)];
        {
            let shown = self.shown();
            if !shown.tainted {
                added.extend(notes::kept(ask, &shown.given));
            }
        }
        let reports = ask.reports.iter();
        let reports: Vec<_> = reports
            .filter(|report| !session.told.contains(&report_source(report.id)))
            .collect();
        for report in &reports {
            self.database.register(&report_source(report.id))?;
            added.push(notes::report(report.id, report.origin, &report.text));
        }
        let found = match &ask.found {
            None => None,
            Some(Ok(found)) => Some(self.give(ask.request_id, found)?),
            Some(Err(fault)) => {
                let text = format!("The search in the person's messengers failed: {fault}");
                added.push(notes::plan(ask.request_id, text));
                None
            }
        };
        if let Some(found) = &found {
            added.extend(notes::found(ask.request_id, found));
        }
        let wants_mail = self.mail.lock().expect("mail").take() == Some(ask.request_id);
        let mut mails = None;
        if let Some(account) = self.settings.mail.as_ref().filter(|_| wants_mail) {
            let question = calls::mails(
                ask,
                &self.talk()?,
                &session::prepared(self)?,
                found.as_ref(),
                now,
            );
            let read = match self.ask(question, &|| self.may_go_on(stop)) {
                Ok(answer) => calls::read_mails(&answer, ask, account),
                // The reply goes on without the mails and says so, unless it was stopped or revoked.
                Err(fault) if self.may_go_on(stop).is_ok() => {
                    Mails::nothing(&format!("They could not be written: {}.", fault.message))
                }
                Err(fault) => return Err(fault),
            };
            added.push(notes::mail(ask.request_id, &read.told));
            mails = Some(read).filter(|mails| !mails.drafts.is_empty());
        }
        not_stopped(stop)?;
        {
            let mut shown = self.shown();
            if shown.revoked {
                return Err(revoked());
            }
            // From here on the last reply is this one.
            shown.tainted = false;
            shown.spoke = Some(ask.request_id);
        }
        session.notes.set(added);
        let text = self.say(session, &ask.text, log, stop)?;
        let entries = session::read(self)?.ok_or_else(session::broken)?;
        let source = request_source(ask.request_id);
        let (text, research) = match session::last_answer(&entries, &source) {
            Some((run, _)) => research::of_run(self, &entries, run, text)?,
            None => (text, None),
        };
        let told = reports.iter().map(|report| report_source(report.id));
        session.told.extend(told);
        Ok(match (mails, research) {
            (None, None) => Reply::Text(text),
            (mails, Some(research)) => researched(text, mails, research),
            (Some(mails), None) => Reply::Mail {
                text,
                revises: mails.revises,
                steps: mails
                    .drafts
                    .iter()
                    .map(|mail| Step::new(mail.send.step))
                    .collect(),
                sends: mails.drafts,
                jobs: vec![],
            },
        })
    }

    /// Says one thing and writes the reply down while it comes.
    fn say(
        &self,
        session: &mut Session,
        text: &str,
        log: &ReplyLog<'_>,
        stop: &Stop,
    ) -> Result<String, Fault> {
        self.partial.clear();
        let live = session.live.clone();
        let before = self.runtime.block_on(session.catch_up());
        let mut reader = Reader::new(&self.partial);
        let mut written = 0;
        let mut write = |reader: &mut Reader| match reader.next() {
            None => Ok(()),
            Some(piece) => {
                written += 1;
                log.write(written, &piece)
            }
        };
        let speak = || {
            let said = live.say(text.to_owned(), Delivery::Immediate);
            self.runtime.block_on(said)
        };
        let said = match speak() {
            // An earlier stop did not end everything.
            Err(psyche_system::icarus::Error::Busy) => {
                self.halt(session)?;
                speak()
            }
            said => said,
        };
        said.map_err(|error| session::fault(&live, &error))?;
        let mut failure = None;
        loop {
            let event = async { tokio::time::timeout(TICK, session.events.recv()).await };
            match self.runtime.block_on(event) {
                // A stopped run can report its end late.
                Ok(Some(event)) if Some(event.run) <= before => {}
                Ok(Some(event)) => match event.kind {
                    EventKind::Ended { answer, why } => {
                        session.wake();
                        self.not_revoked()?;
                        let Some(answer) = answer else {
                            return Err(failure.unwrap_or_else(|| session::ended(&why)));
                        };
                        // The reply counts as it ended, also if its last piece was not stored.
                        let _ = write(&mut reader);
                        // Psyche takes a short answer such as "Yes." for a copy of a withdrawn one.
                        let whole = self.partial.last();
                        let is_copy = answer.contains(WITHDRAWN) && !whole.is_empty();
                        return Ok(if is_copy { whole } else { answer });
                    }
                    EventKind::Failure(_) => {
                        failure = Some(session::gone(&live));
                    }
                    EventKind::Question { id, call, .. } => {
                        let may = if browser::is_browser(&call.tool) {
                            let entries = session::read(self)?.ok_or_else(session::broken)?;
                            browser::may_repeat(&entries, event.run, &call.args)
                        } else {
                            session.web.may_repeat(&call)
                        };
                        let answer = live.answer(id, may);
                        self.runtime
                            .block_on(answer)
                            .map_err(|error| session::fault(&live, &error))?;
                    }
                    _ => {}
                },
                Ok(None) => return Err(failure.unwrap_or_else(|| session::gone(&live))),
                Err(_) => {}
            }
            let result = self.may_go_on(stop).and_then(|()| write(&mut reader));
            if let Err(fault) = result {
                self.halt(session)?;
                return Err(fault);
            }
        }
    }

    /// Ends the run and everything under it. What may still run is no stopped reply.
    fn halt(&self, session: &mut Session) -> Result<(), Fault> {
        let ended = self.runtime.block_on(session.live.stop());
        session.wake();
        match ended {
            Ok(Stopped::Stopped) => Ok(()),
            Ok(Stopped::StillRunning(_)) => Err(session::survivors()),
            Err(error) => Err(session::fault(&session.live, &error)),
        }
    }
}

/// The research comes first in the plan, because it is over. No mail waits for it.
fn researched(text: String, mails: Option<Mails>, research: research::Found) -> Reply {
    let (revises, sends) = mails.map_or((None, vec![]), |mails| (mails.revises, mails.drafts));
    let last = sends.iter().map(|mail| mail.send.step).max();
    let step = last.map_or(1, |last| last + 1);
    let mut steps = vec![Step::new(step)];
    steps.extend(sends.iter().map(|mail| Step::new(mail.send.step)));
    Reply::Researched {
        text,
        revises,
        steps,
        sends,
        research: research.at(step),
    }
}

impl PsycheRuntime {
    /// Whether the message needs a search or a mail. Both cost a question to the model, so it is
    /// only asked where there is something to search or send from.
    fn needs(&self, ask: &Ask, stop: &Stop) -> Result<Option<SearchQuery>, Fault> {
        let inner = &self.0;
        *inner.mail.lock().expect("mail") = None;
        let rooms = inner.messages().list_rooms()?;
        let mail = inner.settings.mail.is_some();
        if rooms.is_empty() && !mail {
            return Ok(None);
        }
        // A conversation that broke off can still have what was excluded since.
        inner.ready(&mut inner.session.lock().expect("session"))?;
        let now = seconds();
        let question = calls::needs(ask, &inner.talk()?, &rooms, mail, now);
        let answer = match inner.ask(question, &|| inner.may_go_on(stop)) {
            Ok(answer) => answer,
            // The conversation goes on without what the model could not decide.
            Err(fault) if fault.kind == FaultKind::Refused && inner.may_go_on(stop).is_ok() => {
                return Ok(None);
            }
            Err(fault) => return Err(fault),
        };
        let needs = calls::read_needs(&answer, &rooms, mail, now);
        if needs.mail {
            *inner.mail.lock().expect("mail") = Some(ask.request_id);
        }
        Ok(needs.search)
    }
}

/// No account is the owner's here. The program that adds one also sends from it.
impl Accounts for PsycheRuntime {
    fn controller(&self, _: &AccountId) -> Option<Controller> {
        None
    }
}

impl RuntimeBackend for PsycheRuntime {
    fn start(&self) -> Result<(), Fault> {
        let inner = &self.0;
        let mut slot = inner.session.lock().expect("session");
        // Opening settles what was left open and forgets what was withdrawn meanwhile.
        if let Some(session) = slot.take() {
            inner.live.lock().expect("live session").take();
            inner.runtime.block_on(session.close());
        }
        inner.ready(&mut slot).map(drop)
    }

    fn recover(&self, request: Uuid) -> Result<Option<Reply>, Fault> {
        let inner = &self.0;
        let Some((entries, run, answer)) = session::answer_to(inner, request)? else {
            return Ok(None);
        };
        let (text, research) = research::of_run(inner, &entries, run, answer)?;
        Ok(Some(match research {
            None => Reply::Text(text),
            Some(research) => researched(text, None, research),
        }))
    }

    fn search(&self, ask: &Ask, stop: &Stop) -> Result<Option<SearchQuery>, Fault> {
        self.0.begin(ask.request_id);
        let needs = self.needs(ask, stop);
        if needs.is_err() {
            self.0.shown().replying = None;
        }
        needs
    }

    fn is_about(&self, running: &Ask, message: &str, stop: &Stop) -> Result<bool, Fault> {
        let question = calls::about(running, message);
        let answer = self.0.ask(question, &|| not_stopped(stop))?;
        Ok(answer["same"] == true)
    }

    fn reply(&self, ask: &Ask, log: &ReplyLog<'_>, stop: &Stop) -> Result<Reply, Fault> {
        self.0.begin(ask.request_id);
        let reply = self.0.converse(ask, log, stop);
        // Until here an exclusion has to stop the reply. After it, forgetting is enough.
        self.0.shown().replying = None;
        if reply.is_err()
            && let Ok(messages) = self.0.messages_given()
        {
            // It can have ended before the conversation was told what the search found.
            self.0.shown().messages = messages;
        }
        if let Err(revoked) = self.0.not_revoked() {
            // It can have ended just before, with a text that nobody gets.
            self.0.forget_reply_to(ask.request_id)?;
            // What may still run counts more than why.
            return Err(match reply {
                Err(fault) if fault.kind == FaultKind::OutcomeUnknown => fault,
                _ => revoked,
            });
        }
        reply
    }

    fn send(&self, _: &ApprovedSend) -> Result<String, Fault> {
        Err(Fault::new(FaultKind::Refused, "there is no such account"))
    }

    fn find(&self, _: &ApprovedSend) -> Result<Finding, Fault> {
        Ok(Finding::Inconclusive)
    }

    fn verify(&self, work: &Finished, _: &Stop) -> Result<Evidence, Fault> {
        research::verify(&self.0, work)
    }

    fn pages(&self, research: &Research) -> Result<Vec<WebPage>, Fault> {
        research::pages(&self.0, research)
    }

    fn work_folder(&self) -> Option<PathBuf> {
        Some(self.0.work.clone())
    }

    fn judge(&self, work: &Finished, stop: &Stop) -> Result<bool, Fault> {
        // The proof can be older than a withdrawal, which took the records but not `work`.
        let of_web = |result: &StepResult| matches!(result, StepResult::Research(_));
        let of_web = work.results.iter().any(of_web);
        let is_gone = || Ok(of_web && research::verify(&self.0, work)? == Evidence::Missing);
        if is_gone()? {
            return Ok(false);
        }
        // The model can be asked again after a while, also with what was withdrawn meanwhile.
        let check = || {
            not_stopped(stop)?;
            if is_gone()? { Err(revoked()) } else { Ok(()) }
        };
        match self.0.ask(calls::judgment(work), &check) {
            Err(_) if is_gone()? => Ok(false),
            answer => Ok(answer?["accepted"] == true),
        }
    }
}

/// The one [`MessageStore`] of the owner, for the server and each collector. Clones share it.
#[derive(Clone)]
pub struct Messages(PsycheRuntime);

impl Messages {
    fn store(&self) -> MutexGuard<'_, MessageStore> {
        self.0.0.messages()
    }

    /// Removes a message for good, also from the conversation it was given to.
    pub fn withdraw(&self, message: &MessageUid) -> Result<(), Fault> {
        let _alone = self.0.0.withdrawal.lock().expect("withdrawal");
        let source = message_source(message);
        {
            // Only a conversation that was given the message can build on it.
            let mut shown = self.0.0.shown();
            if shown.replying.is_some() && shown.messages.contains(&source) {
                (shown.revoked, shown.tainted) = (true, true);
            }
        }
        let done = self
            .0
            .0
            .forget_lines(|_| false, |lost| lost == source)
            .and_then(|()| self.store().withdraw(message))
            .and_then(|()| self.0.0.forget(&source));
        let mut shown = self.0.0.shown();
        match &done {
            Ok(()) => {
                shown.messages.remove(&source);
            }
            Err(_) => (shown.unsettled, shown.tainted) = (true, true),
        }
        drop(shown);
        done
    }
}

impl ChannelStore for Messages {
    type Error = Fault;

    fn exclusions(&self) -> Result<ChannelExclusionPolicy, Fault> {
        self.store().exclusions()
    }

    fn exclude(&mut self, exclusion: Exclusion) -> Result<bool, Fault> {
        // From here on no reply gets anything new from the room.
        let changed = self.store().exclude(exclusion.clone())?;
        let _alone = self.0.0.withdrawal.lock().expect("withdrawal");
        self.0.0.take_back(&exclusion)?;
        Ok(changed)
    }

    fn include(&mut self, exclusion: &Exclusion) -> Result<bool, Fault> {
        self.store().include(exclusion)
    }

    fn ingest(
        &mut self,
        messages: Vec<ChannelMessage>,
        received_at: SystemTime,
    ) -> Result<IngestReport, Fault> {
        self.store().ingest(messages, received_at)
    }

    fn cursor(&self, source: &SourceId) -> Result<Option<String>, Fault> {
        self.store().cursor(source)
    }

    fn store_batch(
        &mut self,
        batch: PluginBatch,
        received_at: SystemTime,
    ) -> Result<IngestReport, Fault> {
        self.store().store_batch(batch, received_at)
    }

    fn incomplete(&self) -> Result<Vec<(SourceId, PassCode)>, Fault> {
        self.store().incomplete()
    }

    fn list_rooms(&self) -> Result<Vec<RoomSummary>, Fault> {
        self.store().list_rooms()
    }

    fn search(&self, query: &SearchQuery) -> Result<Page, Fault> {
        self.store().search(query)
    }

    fn room_context(
        &self,
        uid: &MessageUid,
        before: usize,
        after: usize,
    ) -> Result<Option<RoomContext>, Fault> {
        self.store().room_context(uid, before, after)
    }
}
