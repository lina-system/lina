//! Automations routes (`contracts/openapi/platform.yaml`), per-conversation queues, routines, and goal driver.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::json;
use tokio::process::Command;
use tokio::sync::broadcast;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::time::Instant;
use uuid::Uuid;

use super::gate::Device;
use super::{App, AppState, JsonRes, Refusal, Res};
use crate::goals;
use crate::goals::drive;
use crate::nodes;
use crate::panics;
use crate::scheduler::{self, Automation, Job, Move, RoutineId, tick};
use crate::store::{AgentId, StoreError};
use crate::talk::awaiting::Owed;
use crate::talk::failure::{Cause, Failure};
use crate::talk::frames::Frame;
use crate::talk::queued_edit::{self, DispatchState};
use crate::talk::steer::{Candidate, Stops};
use crate::talk::{self, Admission, Opener, Said, Turn};
use crate::upkeep::backfill;

/// Room for the `input::MAX_CHARS` characters of the text, names and targets of a message with every character escaped
/// as a surrogate pair, 12 bytes each; the route adds `input::MAX_BYTES` for the images and files.
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
pub(crate) const STOPS: usize = 16;
const TICK: Duration = Duration::from_secs(10);
/// The goals' rules look at the store at most this often, as the events socket sends its batches.
const GAP: Duration = Duration::from_millis(300);

type Waiting = (Turn, UnboundedSender<Frame>, Stops);
pub(crate) type Queues = HashMap<Uuid, VecDeque<Waiting>>;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/agents/{agent}/automations", get(automations))
        .route(
            "/agents/{agent}/automations/{id}",
            delete(automation_remove),
        )
        .route(
            "/agents/{agent}/automations/{id}/pause",
            post(automation_pause),
        )
        .route(
            "/agents/{agent}/automations/{id}/resume",
            post(automation_resume),
        )
        .route("/agents/{agent}/automations/{id}/run", post(automation_run))
        .route(
            "/agents/{agent}/automations/{id}/mail-count",
            axum::routing::put(super::mail_period::put).delete(super::mail_period::delete),
        )
}

/// Each conversation keeps its stop sender through handoff. Only inputs already subscribed
/// when the opening message matches hear the stop, including the after-this queue.
#[derive(Default)]
pub(crate) struct Replies(std::sync::Mutex<HashMap<Uuid, Reply>>);

struct Reply {
    opening: Option<(AgentId, String)>,
    /// The opener a stop consumed and when, until the next reply begins: a repeated stop can still be stored, but
    /// reaches no turn queued after the first.
    stopped: Option<((AgentId, String), std::time::Instant)>,
    stops: broadcast::Sender<()>,
}

impl Replies {
    pub(crate) fn subscribe(&self, conversation: Uuid) -> broadcast::Receiver<()> {
        self.0
            .lock()
            .unwrap()
            .entry(conversation)
            .or_insert_with(|| Reply {
                opening: None,
                stopped: None,
                stops: broadcast::Sender::new(1),
            })
            .stops
            .subscribe()
    }

    pub(crate) fn begin(&self, turn: &Turn, stops: &Stops) {
        let mut replies = self.0.lock().unwrap();
        let reply = replies.get_mut(&turn.conversation).unwrap();
        if stops.conversation.is_empty() {
            let visible = turn.reset_for.as_ref().unwrap_or(&turn.message);
            reply.opening = Some((turn.agent.clone(), visible.clone()));
            reply.stopped = None;
        }
    }

    pub(crate) fn end(&self, conversation: Uuid) {
        let mut replies = self.0.lock().unwrap();
        replies.get_mut(&conversation).unwrap().opening = None;
    }

    /// Signals the conversation whose pending reply `message` opened, and returns it with the time of the signal. A
    /// repeated stop signals nothing and returns the first time.
    pub(crate) fn stop(&self, agent: &str, message: &str) -> Option<(Uuid, std::time::Instant)> {
        let named = |(a, id): &(AgentId, String)| a.as_str() == agent && id == message;
        // Compare, consume and notify under the same lock as the change of opener.
        for (conversation, reply) in self.0.lock().unwrap().iter_mut() {
            if let Some(opening) = reply.opening.take_if(|opening| named(opening)) {
                reply.stopped = Some((opening, std::time::Instant::now()));
                let _ = reply.stops.send(());
            }
            if let Some((opening, at)) = &reply.stopped
                && named(opening)
            {
                return Some((*conversation, *at));
            }
        }
        None
    }
}

pub(crate) fn push(app: &Arc<App>, waiting: &mut Queues, turn: Waiting) {
    let conversation = turn.0.conversation;
    match waiting.entry(conversation) {
        Entry::Occupied(mut queue) => queue.get_mut().push_back(turn),
        Entry::Vacant(entry) => {
            // Register before the client can see talk.started.
            app.replies.begin(&turn.0, &turn.2);
            entry.insert(VecDeque::from([turn]));
            panics::spawn("conversation turns", work(Arc::clone(app), conversation));
        }
    }
}

/// Queues a turn that has no client reading its SSE frames.
pub(super) fn push_quiet(app: &Arc<App>, waiting: &mut Queues, turn: Turn) {
    let (frames, _) = mpsc::unbounded_channel();
    let stops = Stops {
        agent: app.stops.subscribe(),
        conversation: app.replies.subscribe(turn.conversation),
    };
    push(app, waiting, (turn, frames, stops));
}

pub(super) async fn routines(app: Arc<App>, now: impl Fn() -> SystemTime) {
    let mut interval = tokio::time::interval(TICK);
    loop {
        interval.tick().await;
        for job in tick::jobs(&app.services.store, SystemTime::now().into()).await {
            match job {
                Job::Keep => keep(&app),
                // The refine loop runs it, so no refiner runs twice at once.
                Job::Nightly => {
                    app.night.notify_one();
                    app.self_night.notify_one();
                }
            }
        }
        let mut waiting = app.waiting.lock().await;
        let batch = tick::tick(&app.services.store, now().into()).await;
        for turn in batch.turns {
            push_quiet(&app, &mut waiting, turn);
        }
        drop(waiting);
        for check in batch.checks {
            panics::spawn("routine check", run_check(Arc::clone(&app), check));
        }
        for check in batch.duties {
            panics::spawn("duty check", run_duty_check(Arc::clone(&app), check));
        }
    }
}

/// A store failure leaves the check running in the record, and the tick after its deadline settles it as unknown.
async fn run_duty_check(app: Arc<App>, check: crate::goals::DutyCheck) {
    let store = &app.services.store;
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            eprintln!("lina-core: the check of a duty did not start: {error}");
            return;
        }
    };
    let settled = match check.run(store, &app.services.home, &program).await {
        Ok(answer) => check.finish(store, answer, SystemTime::now().into()).await,
        Err(error) => Err(error),
    };
    if let Err(error) = settled {
        crate::store::report(&error);
    }
}

async fn run_check(app: Arc<App>, check: scheduler::Check) {
    let store = &app.services.store;
    let decision = match std::env::current_exe() {
        Ok(program) => check
            .run(store, &app.services.home, &program)
            .await
            .unwrap_or_else(|error| {
                crate::store::report(&error);
                scheduler::Decision::Wake
            }),
        Err(_) => scheduler::Decision::Wake,
    };
    let mut waiting = app.waiting.lock().await;
    match check.finish(store, decision).await {
        Ok(Some(turn)) => push_quiet(&app, &mut waiting, turn),
        Ok(None) => (),
        Err(error) => crate::store::report(&error),
    }
}

/// Stores what the collector wrote, then brings earlier messages of connected accounts into their rooms.
fn keep(app: &Arc<App>) {
    let app = Arc::clone(app);
    panics::spawn("keep job", async move {
        if let Some(spool) = &app.spool {
            let ended = match std::env::current_exe() {
                Ok(core) => Command::new(core).arg("keep").arg(spool).output().await,
                Err(error) => Err(error),
            };
            match ended {
                Ok(output) => {
                    eprint!("{}", String::from_utf8_lossy(&output.stdout));
                    eprint!("{}", String::from_utf8_lossy(&output.stderr));
                    if !output.status.success() {
                        eprintln!("lina-core: the keep job ended with {}", output.status);
                    }
                }
                Err(error) => eprintln!("lina-core: the keep job did not start: {error}"),
            }
        }
        // An import can outlast the time to the next job, which then leaves it alone.
        if let Ok(_one) = app.importing.try_lock() {
            match backfill::import(&app.owner_store).await {
                Ok(done) if done.wrote > 0 || done.refused > 0 => eprintln!("lina-core: {done}"),
                Ok(_) => (),
                Err(error) => eprintln!(
                    "lina-core: the import of earlier messages failed: {}",
                    error.cause()
                ),
            }
        }
        app.services.refine.notify_one();
    });
}

pub(super) async fn background_wakes(app: Arc<App>) {
    let mut bg = app.services.background.subscribe();
    let mut commits = app.services.store.subscribe();
    let mut last_event: Option<i64> = None;
    let mut looked = Instant::now();
    let mut first = true;
    loop {
        let woke_by_bg = if first {
            first = false;
            true
        } else {
            let by_bg = tokio::select! {
                res = bg.changed() => if res.is_err() { return; } else { true },
                res = commits.changed() => if res.is_err() { return; } else { false },
            };
            tokio::time::sleep_until(looked + GAP).await;
            by_bg
        };
        looked = Instant::now();
        // `store.subscribe()` also fires for our own read transactions; gate commit wakes on `events.seq`.
        let last = match app.services.store.last_event().await {
            Ok(last) => last,
            Err(error) => {
                crate::store::report(&error);
                continue;
            }
        };
        if !woke_by_bg && last_event == Some(last) {
            continue;
        }
        last_event = Some(last);
        let ready = match talk::background::pending_conversations(&app.services.store).await {
            Ok(ready) => ready,
            Err(error) => {
                crate::store::report(&error);
                continue;
            }
        };
        for (agent, conversation) in ready {
            let mut waiting = app.waiting.lock().await;
            if waiting.contains_key(&conversation) {
                continue;
            }
            match talk::background::wake_turn(&app.services, &agent, conversation).await {
                Ok(Some(turn)) => push_quiet(&app, &mut waiting, turn),
                Ok(None) => {}
                Err(error) => crate::store::report(&error),
            }
        }
    }
}

pub(super) async fn goals(app: Arc<App>) {
    let store = &app.services.store;
    let mut commits = store.subscribe();
    let mut interval = tokio::time::interval(TICK);
    let mut cursor = drive::Cursor::default();
    let mut after_report = (SystemTime::UNIX_EPOCH, Uuid::nil(), Uuid::nil());
    let mut looked = Instant::now();
    let mut listening = app.started;
    let mut last_look = (SystemTime::now(), Instant::now());
    loop {
        let ticked = tokio::select! {
            _ = interval.tick() => true,
            _ = commits.changed() => false,
        };
        // The commits of one step of a turn come close together, so they are looked at once.
        tokio::time::sleep_until(looked + GAP).await;
        looked = Instant::now();
        let last = match store.last_event().await {
            Ok(last) => last,
            Err(e) => {
                crate::store::report(&e);
                continue;
            }
        };
        if !ticked && Some(last) == cursor.through {
            continue;
        }
        if ticked {
            super::node::check::recover(&app, &mut after_report).await;
        }
        if ticked && app.started.elapsed() >= app.lease {
            let mut reports = app.reports.lock().await;
            let contacts = reports.contacts();
            let revoked = drive::shared_or(store, async |tx| {
                goals::recover_with_contacts(tx, SystemTime::now(), app.hold, Some(&contacts)).await
            })
            .await;
            for id in revoked {
                reports.forget(id);
            }
            // An `Instant` stands still while the host sleeps. The core heard nobody then, so it listens anew.
            let look = (SystemTime::now(), Instant::now());
            let passed = look.0.duration_since(last_look.0).unwrap_or_default();
            if passed > look.1.duration_since(last_look.1) + TICK {
                listening = look.1;
            }
            last_look = look;
            // Its own transaction: a failure here undoes no recovery of a run.
            drive::shared_or(store, async |tx| {
                let heard = Some((&contacts, look.1.duration_since(listening)));
                nodes::record_quiet_with_contacts(tx, look.0, app.silence(), heard).await
            })
            .await;
            drop(reports);
            drive::shared_or(store, async |tx| {
                goals::runs_stall(tx, SystemTime::now(), app.stall).await
            })
            .await;
        }
        let driving = app.driving.lock().await;
        crate::upkeep::channel_notices(store, SystemTime::now().into()).await;
        drive::shared_or(store, async |tx| talk::refusals_over(tx).await).await;
        let (turns, says) = drive::pass(&app.services, &mut cursor, last).await;
        if !turns.is_empty() {
            let mut waiting = app.waiting.lock().await;
            for turn in turns {
                push_quiet(&app, &mut waiting, turn);
            }
        }
        drop(driving);
        for say in says {
            let app = Arc::clone(&app);
            panics::spawn("goal question", async move {
                drive::phrase(&app.services, say).await
            });
        }
        for owed in drive::owed(store).await {
            let app = Arc::clone(&app);
            panics::spawn("goal notice", async move {
                drive::tell(&app.services, owed).await
            });
        }
    }
}

/// The turn that ended last. Its stream stays open until the check of what it left unanswered is done, so a client
/// that reads it to the end finds the conversation free or the extra turn already queued (lina#599).
struct Ended {
    agent: AgentId,
    turn: Uuid,
    stream: UnboundedSender<Frame>,
    owed: Option<Owed>,
}

enum Open {
    Ready(Waiting),
    Empty,
    Retry,
}

async fn work(app: Arc<App>, conversation: Uuid) {
    let mut ended: Option<Ended> = None;
    loop {
        let mut waiting = app.waiting.lock().await;
        let next = match waiting.get_mut(&conversation).and_then(VecDeque::pop_front) {
            Some(next) => next,
            None => match app.services.steers.peek_open(conversation) {
                Some(candidate) => match open(&app, conversation, candidate).await {
                    Open::Ready(next) => next,
                    Open::Empty => continue,
                    Open::Retry => {
                        drop(waiting);
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                },
                None => match ended.take() {
                    // The check reads the store with every conversation's queue open; this one's entry stays, so a
                    // message that comes in meanwhile is the next turn and carries what awaits.
                    Some(Ended {
                        agent,
                        turn,
                        stream,
                        owed: None,
                    }) => {
                        drop(waiting);
                        let owed =
                            talk::awaiting::owed(&app.services, &agent, conversation, turn).await;
                        ended = Some(Ended {
                            agent,
                            turn,
                            stream,
                            owed: Some(owed),
                        });
                        continue;
                    }
                    // Nothing came in since the check: the extra turn is queued under the lock, so no message the
                    // person sends meanwhile is stored before it and left unseen by it (lina#599).
                    Some(Ended {
                        agent,
                        turn,
                        stream: _open,
                        owed: Some(owed @ (Owed::Messages | Owed::Rest)),
                    }) => match more(&app, conversation, (agent, turn), owed).await {
                        Some(next) => next,
                        None => {
                            waiting.remove(&conversation);
                            app.replies.0.lock().unwrap().remove(&conversation);
                            return;
                        }
                    },
                    rest => {
                        waiting.remove(&conversation);
                        app.replies.0.lock().unwrap().remove(&conversation);
                        drop(rest);
                        return;
                    }
                },
            },
        };
        let overlap = app.driving.try_lock().is_err()
            || waiting.get(&conversation).is_some_and(|q| !q.is_empty());
        drop(waiting);
        drop(ended.take());
        let next = if overlap {
            first_queued(&app, next).await
        } else {
            next
        };
        let (mut next_turn, next_frames, next_stops) = next;
        // Subscribe to edit_released before reading hold state; avoid store.subscribe()
        // because read-only Store::scoped() transactions also call notify() and would spin.
        let mut released = app.edit_released.subscribe();
        match queued_edit::dispatch_state(
            &app.services.store,
            &next_turn.agent,
            next_turn.id,
            &next_turn.message,
        )
        .await
        {
            Ok(DispatchState::Gone) => continue,
            Ok(DispatchState::Held) => {
                app.replies.begin(&next_turn, &next_stops);
                let hold_agent = next_turn.agent.clone();
                let hold_turn = next_turn.id;
                let hold_msg = next_turn.message.clone();
                let hold_frames = next_frames.clone();
                {
                    let mut waiting = app.waiting.lock().await;
                    let dummy_stops = Stops {
                        agent: app.stops.subscribe(),
                        conversation: app.replies.subscribe(conversation),
                    };
                    waiting.entry(conversation).or_default().push_front((
                        next_turn,
                        next_frames,
                        dummy_stops,
                    ));
                }
                let was_stopped = tokio::select! {
                    biased;
                    () = stopped(next_stops, hold_agent.clone()) => true,
                    _ = released.changed() => false,
                };
                if was_stopped {
                    let mut waiting = app.waiting.lock().await;
                    if let Some(queue) = waiting.get_mut(&conversation)
                        && let Some(pos) = queue.iter().position(|w| w.0.id == hold_turn)
                    {
                        queue.remove(pos);
                    }
                    drop(waiting);
                    app.replies.end(conversation);
                    if let Err(err) =
                        queued_edit::cancel_for_turn(&app.services.store, &hold_agent, hold_turn)
                            .await
                    {
                        crate::store::report(&err);
                    }
                    let dummy = Turn {
                        agent: hold_agent,
                        conversation,
                        id: hold_turn,
                        message: hold_msg.clone(),
                        reset_for: None,
                        content: String::new(),
                        routine: false,
                        mode: talk::Mode::App,
                    };
                    // In a transaction of its own: the next one takes the forget lock first, when something is withheld.
                    if let Err(error) = dummy
                        .scoped(&app.services.store, async |tx| {
                            talk::records::withhold_own(tx, dummy.id, false).await
                        })
                        .await
                    {
                        crate::store::report(&error);
                    }
                    let _ = dummy
                        .scoped(&app.services.store, async |tx| {
                            talk::records::lock_to_erase(tx, dummy.id).await?;
                            talk::awaiting::stopped(tx, &dummy).await?;
                            if talk::interrupted(tx, &dummy).await? {
                                crate::events::append(tx, &dummy.agent).await?;
                            }
                            Ok(())
                        })
                        .await;
                    talk::end_frames(
                        &hold_frames,
                        Frame::RunCancelled {
                            message_id: hold_msg,
                        },
                    );
                }
                continue;
            }
            Ok(DispatchState::Ready(content)) => {
                next_turn.content = content;
            }
            Err(error) => {
                crate::store::report(&error);
            }
        }
        let retry_agent = next_turn.agent.clone();
        let retry_id = next_turn.id;
        let retry_msg = next_turn.message.clone();
        let retry_routine = next_turn.routine;
        let retry_reset_for = next_turn.reset_for.clone();
        let retry_mode = next_turn.mode.clone();
        let retry_frames = next_frames.clone();
        let ran = turn(&app, (next_turn, next_frames, next_stops)).await;
        // Every non-hold exit from turn() transitions state out of 'queued', so Held or Ready here
        // means a hold raced with talk::begin() and the turn must stay at the front of the queue.
        match queued_edit::dispatch_state(&app.services.store, &retry_agent, retry_id, &retry_msg)
            .await
        {
            Ok(state @ (DispatchState::Held | DispatchState::Ready(_))) => {
                let content = match state {
                    DispatchState::Ready(content) => content,
                    _ => String::new(),
                };
                let mut waiting = app.waiting.lock().await;
                let retry_turn = Turn {
                    agent: retry_agent,
                    conversation,
                    id: retry_id,
                    message: retry_msg,
                    reset_for: retry_reset_for,
                    content,
                    routine: retry_routine,
                    mode: retry_mode,
                };
                let retry_stops = Stops {
                    agent: app.stops.subscribe(),
                    conversation: app.replies.subscribe(conversation),
                };
                waiting.entry(conversation).or_default().push_front((
                    retry_turn,
                    retry_frames,
                    retry_stops,
                ));
                continue;
            }
            Ok(DispatchState::Gone) => {}
            Err(error) => crate::store::report(&error),
        }
        ended = Some(ran);
    }
}

async fn first_queued(app: &App, next: Waiting) -> Waiting {
    let conversation = next.0.conversation;
    let first = loop {
        match next
            .0
            .scoped(&app.services.store, async |tx| {
                talk::queries::first_queued(tx, conversation).await
            })
            .await
        {
            Ok(Some(id)) => break id,
            Ok(None) => return next,
            Err(e) => {
                crate::store::report(&e);
                tokio::time::sleep(GAP).await;
            }
        }
    };
    if first == next.0.id {
        return next;
    }
    let _published = app.driving.lock().await;
    let mut waiting = app.waiting.lock().await;
    if let Some(queue) = waiting.get_mut(&conversation)
        && let Some(index) = queue.iter().position(|turn| turn.0.id == first)
        && let Some(earlier) = queue.remove(index)
    {
        queue.push_front(next);
        return earlier;
    }
    next
}

pub(super) async fn routine_message(
    tx: &crate::store::Transaction<'_>,
    turn: &Turn,
) -> Result<Option<tokio_postgres::Row>, StoreError> {
    talk::queries::routine_message(tx, turn).await
}

/// Runs one turn of the conversation.
async fn turn(app: &Arc<App>, (turn, frames, stops): Waiting) -> Ended {
    let ended = Ended {
        agent: turn.agent.clone(),
        turn: turn.id,
        stream: frames.clone(),
        owed: None,
    };
    app.replies.begin(&turn, &stops);
    let conversation = turn.conversation;
    let stop = stopped(stops, turn.agent.clone());
    if turn.routine
        && let Err(error) = super::mail_period::produce(app, &turn).await
    {
        crate::store::report(&error);
    }
    let started_content = talk::run::run(&app.services, &app.engine, turn, frames, stop, || {
        app.replies.end(conversation);
    })
    .await;
    let change = started_content
        .as_deref()
        .is_some_and(|content| talk::words(content).starts_with(talk::transfer_show::PREFIX));
    // A notification that arrived as the turn settled could not hit a tool boundary; re-check for an idle wake.
    app.services.background.notify();
    if change {
        match talk::transfer_show::dispatch(&app.services.store, &ended.agent, ended.turn).await {
            Ok(Some(next)) => {
                let mut waiting = app.waiting.lock().await;
                push_quiet(app, &mut waiting, next);
            }
            Ok(None) => {}
            Err(error) => crate::store::report(&error),
        }
    }
    // However the turn ended, its rows may make a summary due; the loop runs beside this task, never in it.
    app.services.refine.notify_one();
    app.services.inner_life.notify_one();
    ended
}

/// The turn for what the turn that just ended left owed (lina#599, lina#179), run with no client reading its frames.
async fn more(
    app: &App,
    conversation: Uuid,
    (agent, ended): (AgentId, Uuid),
    owed: Owed,
) -> Option<Waiting> {
    let turn = talk::awaiting::extra(&app.services, &agent, conversation, ended, owed).await?;
    let (frames, _) = mpsc::unbounded_channel();
    let stops = Stops {
        agent: app.stops.subscribe(),
        conversation: app.replies.subscribe(conversation),
    };
    Some((turn, frames, stops))
}

async fn open(app: &App, conversation: Uuid, candidate: Candidate) -> Open {
    if let Some(note) = candidate.note {
        let admitted = app
            .services
            .store
            .scoped(&note.agent, async |tx| {
                crate::intake::admit_note_and_retarget(tx, &note).await
            })
            .await;
        return match admitted {
            Ok(Some(turn)) => {
                let _ = app.services.steers.pop_note(conversation);
                let (frames, _) = mpsc::unbounded_channel();
                let stops = Stops {
                    agent: app.stops.subscribe(),
                    conversation: app.replies.subscribe(conversation),
                };
                app.replies.begin(&turn, &stops);
                Open::Ready((turn, frames, stops))
            }
            Ok(None) => {
                let _ = app.services.steers.pop_note(conversation);
                Open::Empty
            }
            Err(error) => {
                crate::store::report(&error);
                Open::Retry
            }
        };
    }
    let admitted = talk::admit(
        &app.services.store,
        &candidate.agent,
        candidate.target,
        candidate.id,
        &candidate.input,
        None,
        None,
    )
    .await;
    let steer = app
        .services
        .steers
        .pop(conversation)
        .expect("only the conversation's task pops its steers");
    let failure = match admitted {
        Ok(Admission::Admitted(turn)) => {
            app.replies.begin(&turn, &steer.stops);
            let (frames, stops) = steer.opened(conversation, turn.message.clone());
            return Open::Ready((turn, frames, stops));
        }
        Ok(
            Admission::Duplicate
            | Admission::IdInUse
            | Admission::ClosedQuestion
            | Admission::UnknownAgent
            | Admission::UnknownRetry,
        ) => {
            let text = format!("no agent {}", steer.agent.as_str());
            eprintln!("lina-core: {text}");
            Failure {
                cause: Cause::Store,
                text,
            }
        }
        Ok(Admission::UnavailableGoal) => {
            steer.unavailable();
            return Open::Empty;
        }
        Err(error) => Failure::store(error),
    };
    steer.fail(failure);
    Open::Empty
}

async fn stopped(mut stops: Stops, agent: AgentId) {
    tokio::select! {
        _ = stops.conversation.recv() => {}
        () = async { while stops.agent.recv().await.is_ok_and(|stopped| stopped != agent) {} } => {}
    }
}

pub(super) async fn update_queued_content(app: &App, message_uid: &str, content: &str) {
    let mut waiting = app.waiting.lock().await;
    for queue in waiting.values_mut() {
        for (turn, _, _) in queue.iter_mut() {
            if turn.message == message_uid {
                turn.content = content.to_owned();
                return;
            }
        }
    }
}

fn unknown_automation() -> Refusal {
    Refusal::not_found(
        "unknown_automation",
        "the agent has no automation with this id",
    )
}

fn routine(id: &str) -> Result<RoutineId, Refusal> {
    Uuid::parse_str(id)
        .map(RoutineId)
        .map_err(|_| unknown_automation())
}

async fn automations(State(app): AppState, Path(agent): Path<String>) -> JsonRes {
    let agent = AgentId::new(agent);
    let automations = app
        .shared(async |tx| {
            if !goals::agent_served(tx, &agent).await? {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            }
            Ok(Ok(scheduler::automations(tx, &agent).await?))
        })
        .await??;
    Ok(Json(json!({"automations": automations})))
}

async fn move_automation(app: &App, agent: String, id: &str, change: Move) -> JsonRes<Automation> {
    let (agent, id) = (AgentId::new(agent), routine(id)?);
    let line = app
        .shared(async |tx| {
            if !goals::agent_served(tx, &agent).await? {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            }
            if scheduler::automation(tx, &agent, id).await?.is_none() {
                return Ok(Err(unknown_automation()));
            }
            scheduler::routine_move(tx, &agent, id, change, SystemTime::now().into()).await?;
            Ok(scheduler::automation(tx, &agent, id)
                .await?
                .ok_or_else(unknown_automation))
        })
        .await??;
    Ok(Json(line))
}

async fn automation_pause(
    State(app): AppState,
    _device: Device,
    Path((agent, id)): Path<(String, String)>,
) -> JsonRes<Automation> {
    move_automation(&app, agent, &id, Move::Pause).await
}

async fn automation_resume(
    State(app): AppState,
    _device: Device,
    Path((agent, id)): Path<(String, String)>,
) -> JsonRes<Automation> {
    move_automation(&app, agent, &id, Move::Resume).await
}

async fn automation_remove(
    State(app): AppState,
    _device: Device,
    Path((agent, id)): Path<(String, String)>,
) -> Res<StatusCode> {
    let (agent, id) = (AgentId::new(agent), routine(&id)?);
    app.shared(async |tx| {
        if !goals::agent_served(tx, &agent).await? {
            return Ok(Err(Refusal::unknown_agent(&agent)));
        }
        let moved =
            scheduler::routine_move(tx, &agent, id, Move::Remove, SystemTime::now().into()).await?;
        Ok(moved.then_some(()).ok_or_else(unknown_automation))
    })
    .await??;
    Ok(StatusCode::NO_CONTENT)
}

async fn automation_run(
    State(app): AppState,
    _device: Device,
    Path((agent, id)): Path<(String, String)>,
) -> JsonRes<Automation> {
    let (agent, id) = (AgentId::new(agent), routine(&id)?);
    let (turn_id, mut waiting) = (Uuid::new_v4(), app.waiting.lock().await);
    let (line, turn) = app
        .scoped(&agent, async |tx| {
            let Some(row) = crate::talk::agent(tx, &agent).await? else {
                return Ok(Err(Refusal::unknown_agent(&agent)));
            };
            let run =
                scheduler::routine_run_or_report(tx, &agent, id, turn_id, SystemTime::now().into())
                    .await?;
            let Some(line) = scheduler::automation(tx, &agent, id).await? else {
                return Ok(Err(unknown_automation()));
            };
            let Some(scheduler::ManualRun::Turn(conversation, prompt)) = run else {
                return Ok(Ok((line, None)));
            };
            let turn = crate::talk::queue(
                tx,
                &agent,
                &row,
                conversation,
                turn_id,
                Said::Core(Opener::Routine, &prompt),
                Some(serde_json::json!({"manual_revision":line.revision})),
            )
            .await?;
            Ok(Ok((line, Some(turn))))
        })
        .await??;
    if let Some(turn) = turn {
        push_quiet(&app, &mut waiting, turn);
    }
    Ok(Json(line))
}
