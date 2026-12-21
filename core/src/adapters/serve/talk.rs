//! Talk and automations: agent/item talk SSE, stop path, per-conversation queues, routines, and goal driver.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::response::sse::{KeepAlive, Sse};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use futures_util::stream;
use serde::Deserialize;
use serde_json::json;
use tokio::process::Command;
use tokio::sync::broadcast;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio::time::Instant;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::gate::Device;
use super::large_files::{self, Ask, check_or_upload, store_for};
use super::{App, AppState, Caller, JsonRes, Refusal, Res, etag_hash, items, query, tagged_bytes};
use crate::events::{Revocation, wait_revoked};
use crate::goals;
use crate::goals::drive;
use crate::intake::{self, IntakeRequest, Route, Source};
use crate::large_files::{Bucket, For, POINTER_LIMIT, UsingGuard};
use crate::scheduler::{self, Automation, Job, Move, RoutineId, tick};
use crate::store::{AgentId, StoreError};
use crate::talk::failure::{Cause, Failure};
use crate::talk::frames::{Delivery, Envelope, Frame};
use crate::talk::history::{History, Window};
use crate::talk::input::{self, Client, Input, Refused, Sent};
use crate::talk::queued_edit::{self, DispatchState};
use crate::talk::references::{self, Scope};
use crate::talk::steer::{Candidate, Outcome, Pending, Steer, Stops};
use crate::talk::{self, Admission, Opener, Said, Seen, Target, Turn};

/// Room for the `input::MAX_CHARS` characters of the text, names and targets of a message with every character escaped
/// as a surrogate pair, 12 bytes each; the route adds `input::MAX_BYTES` for the images and files.
pub(super) const MAX_BODY_BYTES: usize = 64 * 1024;
const KEEPALIVE: Duration = Duration::from_secs(10);
pub(super) const STOPS: usize = 16;
const TICK: Duration = Duration::from_secs(10);
/// The goals' rules look at the store at most this often, as the events socket sends its batches.
const GAP: Duration = Duration::from_millis(300);

const PLACE: &str = "SELECT coalesce(g.agent, i.agent), g.conversation_id, w.once_key,
           CASE WHEN g.goal_id = i.item_id THEN g.state END
    FROM goals.items i LEFT JOIN goals.goals g ON g.conversation_id = i.conversation_id
    LEFT JOIN goals.todos w ON w.todo_id = i.item_id WHERE i.item_id = $1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TalkRequest {
    expected_agent: Option<String>,
    source_quote: Option<String>,
    #[serde(default)]
    parts: Vec<Sent>,
    goal_source: Option<super::goal_sources::Selection>,
    #[serde(default)]
    after_this: bool,
    id: Option<Uuid>,
    /// The client id of an earlier message of this conversation this one tries again (lina#827).
    retry_of: Option<Uuid>,
    /// The history id of the agent's message this one answers: a numbered reply binds to that message's list (lina#7).
    reply_to: Option<String>,
}

/// How a message asks to be taken: behind the running turn or into it, under the id the client made or a new one,
/// and as a new try of an earlier message or not.
struct Posting {
    source_quote: Option<String>,
    after_this: bool,
    id: Option<Uuid>,
    retry_of: Option<Uuid>,
    reply_to: Option<String>,
}

type Waiting = (Turn, UnboundedSender<Frame>, Stops);
pub(super) type Queues = HashMap<Uuid, VecDeque<Waiting>>;

pub(super) fn routes() -> Router<Arc<App>> {
    let limit = DefaultBodyLimit::max(MAX_BODY_BYTES + input::MAX_BYTES);
    Router::new()
        .route("/agents/{agent}/talk", post(talk).layer(limit).get(history))
        .route("/agents/{agent}/talk/sources", get(sources))
        .route("/agents/{agent}/talk/stop", post(stop))
        .route("/agents/{agent}/talk/references", get(references))
        .route(
            "/agents/{agent}/talk/messages/{message}/images/{position}",
            get(picture),
        )
        .route("/talk/search", post(search))
        .route("/talk/files", post(ask_file))
        .route(
            "/goals/items/{id}/talk",
            post(item_talk).layer(limit).get(item_history),
        )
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

pub(super) fn too_large() -> Refusal {
    Refusal::too_large(
        "image_too_large",
        format!(
            "the images and files are larger than {} MiB together",
            input::MAX_BYTES / 1024 / 1024
        ),
    )
}

pub(super) fn refusal(refused: Refused) -> Refusal {
    match refused {
        Refused::Empty => Refusal::bad_request("empty_message", "message is empty"),
        Refused::TooLong => Refusal::too_large(
            "message_too_long",
            format!("message is longer than {} characters", input::MAX_CHARS),
        ),
        Refused::InvalidImage => Refusal::bad_request(
            "invalid_image",
            "each image is a data URL, data:image/<type>;base64,<data>",
        ),
        Refused::TooLarge => too_large(),
        Refused::ReferencesTooLarge { limit } => Refusal::too_large(
            "references_too_large",
            format!(
                "the references and files in the message hold more than half of the model's context window, {limit} tokens"
            ),
        ),
        Refused::InvalidFile => Refusal::bad_request(
            "invalid_file",
            format!(
                "each file is its name, its media type and either its bytes in base64, at most {} MiB, or the sha256 \
                 and size of a file of more than {} MiB and at most 5 GiB that POST /talk/files took",
                POINTER_LIMIT / 1024 / 1024,
                POINTER_LIMIT / 1024 / 1024
            ),
        ),
        Refused::InvalidReference => Refusal::bad_request(
            "invalid_reference",
            "a reference to a view names it by its id, view_ and twelve hex digits",
        ),
        Refused::InvalidForwarded => Refusal::bad_request(
            "invalid_forwarded",
            "each forwarded part names where it came from, and its date, when it has one, is RFC 3339",
        ),
        Refused::FileTooLarge => Refusal::too_large(
            "file_too_large",
            format!(
                "a file sent in the message is at most {} MiB; send a larger file to the large-file store with POST \
                 /talk/files, then name it in the message by its sha256 and size",
                POINTER_LIMIT / 1024 / 1024
            ),
        ),
        Refused::FileNotUploaded => Refusal::unprocessable(
            "file_not_uploaded",
            "the large-file store does not hold this file; ask POST /talk/files for an upload address, put the bytes there, \
             and send the message again",
        ),
        Refused::SizeMismatch => large_files::size_mismatch(),
        Refused::StoreFailed => large_files::unreachable(),
    }
}

async fn ask_file(State(app): AppState, Json(ask): Json<Ask>) -> Res {
    let large_files = store_for(&app, ask.size)?;
    let _pin = large_files.using(ask.sha256).await;
    match check_or_upload(large_files, Bucket::Files, &ask, For::App, "").await? {
        Some(upload) => Ok(upload),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

async fn talk(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    client: Client,
    device: Option<Device>,
    Path(agent): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Res {
    let _ = app
        .shared(async |tx| crate::outgoing::drop_for_agent_talk(tx, &agent).await)
        .await;
    let target = Target {
        conversation: None,
        item: None,
        direct_goal: None,
        clarification: false,
    };
    said(
        &app,
        caller,
        AgentId::new(agent),
        target,
        client,
        device,
        body,
    )
    .await
}

async fn sources(State(app): AppState, Path(agent): Path<String>) -> Res {
    let agent = AgentId::new(agent);
    let pages = talk::source_quote::list(&app.services.store, &agent)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(|| Refusal::unknown_agent(&agent))?;
    Ok(([("cache-control", "no-store")], Json(pages)).into_response())
}

async fn item_talk(
    State(app): AppState,
    Extension(caller): Extension<Caller>,
    client: Client,
    device: Option<Device>,
    Path(id): Path<String>,
    body: Result<Bytes, BytesRejection>,
) -> Res {
    let (item, agent, target) = item_place(&app, &id).await?;
    let item_str = item.to_string();
    let _ = app
        .shared(async |tx| {
            crate::outgoing::drop_for_item(tx, "todo", &item_str).await?;
            crate::outgoing::drop_for_item(tx, "goal", &item_str).await?;
            Ok(())
        })
        .await;
    said(&app, caller, agent, target, client, device, body).await
}

async fn item_history(State(app): AppState, Path(id): Path<String>, uri: Uri) -> JsonRes<History> {
    let window = history_window(&uri)?;
    let (_, agent, target) = item_place(&app, &id).await?;
    let services = &app.services;
    let history = match target.conversation {
        Some(conversation) => {
            Some(talk::history::history_of_windowed(services, &agent, conversation, window).await)
        }
        None => talk::history::history_windowed(services, &agent, window)
            .await
            .transpose(),
    };
    match history {
        Some(history) => Ok(Json(history.map_err(Refusal::store)?)),
        None => Err(Refusal::unknown_agent(&agent)),
    }
}

async fn item_place(app: &App, id: &str) -> Result<(Uuid, AgentId, Target), Refusal> {
    let item = Uuid::parse_str(id).map_err(|_| items::unknown_item())?;
    let place = app
        .shared(async |tx| {
            Ok(tx.query_opt(PLACE, &[&item]).await?.map(|row| {
                (
                    AgentId::new(row.get::<_, String>(0)),
                    Target {
                        conversation: row.get(1),
                        item: Some(item),
                        direct_goal: row.get::<_, Option<&str>>(3).map(|state| {
                            goals::session::Destination {
                                id: item,
                                outcome: state == "done",
                            }
                        }),
                        clarification: row
                            .get::<_, Option<&str>>(2)
                            .is_some_and(crate::permissions::ask::todo::clarification),
                    },
                )
            }))
        })
        .await?
        .ok_or_else(items::unknown_item)?;
    Ok((item, place.0, place.1))
}

async fn said(
    app: &Arc<App>,
    caller: Caller,
    agent: AgentId,
    mut target: Target,
    client: Client,
    device: Option<Device>,
    body: Result<Bytes, BytesRejection>,
) -> Res {
    // The limit admits every message the contract allows, with its images and files at the most `input::MAX_BYTES`
    // allows, so a body over it is too large whatever its parts.
    let body = body.map_err(|_| too_large())?;
    let Json(request) = Json::<TalkRequest>::from_bytes(&body).map_err(|_| {
        Refusal::bad_request(
            "invalid_talk_body",
            "the body is {\"parts\": [...]} with an optional \"after_this\" and an optional \"id\", a UUID; each part has a \"type\" of text, image, \
             screen_capture, file or reference",
        )
    })?;
    if request.expected_agent.is_some() && target.direct_goal.is_none() {
        return Err(Refusal::bad_request(
            "invalid_talk_body",
            "expected_agent requires a goal",
        ));
    }
    // A reply to an already finished result can start a follow-up. A directed draft must still find an open goal.
    if let Some(goal) = &mut target.direct_goal {
        goal.outcome &= request.expected_agent.is_none() && request.goal_source.is_none();
    }
    let selected = request.expected_agent.map(AgentId::new);
    let moved = selected.as_ref().is_some_and(|a| a != &agent);
    let agent = selected.unwrap_or(agent);
    // A goal's session has no tool for views: a view is named to the agent it belongs to, in its own conversation.
    let names_view = |part: &Sent| matches!(part, Sent::Reference { kind, .. } if *kind == references::Kind::View);
    if target.item.is_some()
        && (!target.clarification || target.conversation.is_some())
        && request.parts.iter().any(names_view)
    {
        return Err(Refusal::bad_request(
            "view_in_item_talk",
            "a view is named in its agent's own conversation",
        ));
    }
    if let Some(selection) = &request.goal_source
        && (device.is_none()
            || request.id.is_none()
            || request.retry_of.is_some()
            || target.conversation.is_none()
            || target.item != Some(selection.goal)
            || !request
                .parts
                .iter()
                .any(|p| matches!(p, Sent::Text { text } if !text.trim().is_empty())))
    {
        return Err(super::goal_sources::unavailable());
    }
    // Before the input is taken, so the turn hears a stop sent once its request began.
    let stops = app.stops.subscribe();

    enum FastPath {
        Duplicate(Uuid),
        Pending(Uuid, Pending),
        Fresh,
    }
    // A message the core already took is answered before its parts are read: a file it names may have grown and a
    // page may be slow since, and neither changes what was taken. A new message is checked again under the lock.
    let taken = match request.id {
        Some(id) => match repeat(app, &agent, id, target.goal()).await? {
            Repeat::Owner => FastPath::Duplicate(id),
            Repeat::Pending(pending) => FastPath::Pending(id, pending),
            Repeat::Other => return Err(id_in_use()),
            Repeat::Fresh
                if target.item.is_none()
                    && intake::has_completed_non_pass_decision(
                        &app.services.store,
                        &agent,
                        &owner_chat_intake_key(&agent, id),
                    )
                    .await
                    .map_err(Refusal::store)? =>
            {
                FastPath::Duplicate(id)
            }
            Repeat::Fresh => FastPath::Fresh,
        },
        None => FastPath::Fresh,
    };
    let (receiver, envelope) = match taken {
        FastPath::Duplicate(id) => {
            let conversation =
                original(app, &agent, &target, id, request.goal_source.is_some()).await?;
            duplicate(&agent, conversation, id)
        }
        FastPath::Pending(id, pending)
            if target.direct_goal.is_some() || request.goal_source.is_some() =>
        {
            let conversation = pending.conversation;
            let outcome = checked(pending).await?;
            if request.goal_source.is_some() && matches!(outcome, Outcome::Committed) {
                super::goal_sources::check_retry(app, &agent, conversation, id).await?;
            }
            pending_frames(&agent, conversation, id, outcome)
        }
        FastPath::Pending(id, pending) => wait_pending(&agent, pending, id),
        FastPath::Fresh => {
            if moved {
                return Err(goal_unavailable());
            }
            let (workdir, window) = talk::workspace(&app.services.store, &agent)
                .await
                .map_err(Refusal::store)?
                .ok_or_else(|| Refusal::unknown_agent(&agent))?;
            let scope = Scope {
                home: &app.services.home,
                workdir,
                window,
            };
            if request.source_quote.is_some()
                && (target.item.is_some()
                    || !request
                        .parts
                        .iter()
                        .any(|p| matches!(p, Sent::Text { text } if !text.trim().is_empty()))
                    || request
                        .parts
                        .iter()
                        .any(|p| matches!(p, Sent::Forwarded { .. })))
            {
                return Err(Refusal::bad_request(
                    "invalid_source_quote",
                    "send a saved source with your own question in an agent chat",
                ));
            }
            let (mut input, pin) = Input::take(client, request.parts, &scope, &app.large_files)
                .await
                .map_err(refusal)?;
            if let Some(selection) = request.goal_source {
                input.source = Some(selection.pin(app, &agent).await?);
            }
            // A reply on a card answers that card, never a list. A new try was written when it was first taken.
            let reply_to = request.reply_to.clone();
            if (target.item.is_none() || target.direct_goal.is_some())
                && request.source_quote.is_none()
                && request.retry_of.is_none()
                && input.is_plain_text()
            {
                input.numbered =
                    talk::numbered::read(&input.typed(), request.reply_to, device.is_some());
            }
            let intake_handled = if target.item.is_none()
                && request.retry_of.is_none()
                && request.source_quote.is_none()
                && input.numbered.is_none()
                && input.is_plain_text()
            {
                input.owner_device = device.is_some();
                let typed = input.typed();
                if typed.trim().is_empty() {
                    None
                } else {
                    let intake_id = request.id.unwrap_or_else(Uuid::new_v4);
                    let intake_req = IntakeRequest {
                        request_key: owner_chat_intake_key(&agent, intake_id),
                        agent: agent.as_str().to_owned(),
                        source: Source::Owner,
                        sender: "owner".to_owned(),
                        text: typed,
                        outside: None,
                        reply_to: None,
                        thread_key: None,
                        is_bot: false,
                        kind: None,
                        size: None,
                    };
                    let config = app.shared(async |tx| intake::load_config(tx).await).await?;
                    let decision =
                        super::intake::receive_for_owner_chat(app, intake_req, config, intake_id)
                            .await?;
                    if decision.route == Route::Pass {
                        None
                    } else if decision.deduplicated {
                        let conversation = conversation(app, &agent, &target).await?;
                        Some(duplicate(&agent, conversation, intake_id))
                    } else {
                        let conversation = conversation(app, &agent, &target).await?;
                        Some(routed(&agent, conversation, intake_id))
                    }
                }
            } else {
                None
            };
            match intake_handled {
                Some(handled) => handled,
                None => {
                    let posting = Posting {
                        after_this: request.after_this || request.source_quote.is_some(),
                        source_quote: request.source_quote,
                        id: request.id,
                        retry_of: request.retry_of,
                        reply_to,
                    };
                    enqueue(app, agent, target, input, pin, posting, stops).await?
                }
            }
        }
    };
    let revoked = app.revocation(caller);
    let events = stream::unfold(
        (receiver, envelope, revoked),
        |(mut rx, mut env, mut revoked)| async move {
            if revoked.as_ref().is_some_and(Revocation::is_revoked) {
                return None;
            }
            let frame = tokio::select! {
                biased;
                () = wait_revoked(&mut revoked) => return None,
                frame = rx.recv() => frame?,
            };
            if revoked.as_ref().is_some_and(Revocation::is_revoked) {
                return None;
            }
            Some((Ok::<_, Infallible>(env.seal(frame)), (rx, env, revoked)))
        },
    );
    let keepalive = KeepAlive::new().interval(KEEPALIVE).text("keepalive");
    Ok((
        [("x-accel-buffering", "no")],
        Sse::new(events).keep_alive(keepalive),
    )
        .into_response())
}

/// Each conversation keeps its channel through handoff. Only inputs already subscribed
/// when the opening message matches hear the stop, including the after-this queue.
#[derive(Default)]
pub(super) struct Replies(std::sync::Mutex<HashMap<Uuid, Reply>>);

struct Reply {
    opening: Option<(AgentId, String)>,
    stops: broadcast::Sender<()>,
}

impl Replies {
    fn subscribe(&self, conversation: Uuid) -> broadcast::Receiver<()> {
        self.0
            .lock()
            .unwrap()
            .entry(conversation)
            .or_insert_with(|| Reply {
                opening: None,
                stops: broadcast::Sender::new(1),
            })
            .stops
            .subscribe()
    }

    fn begin(&self, turn: &Turn, stops: &Stops) {
        let mut replies = self.0.lock().unwrap();
        let reply = replies.get_mut(&turn.conversation).unwrap();
        if stops.conversation.is_empty() {
            let visible = turn.reset_for.as_ref().unwrap_or(&turn.message);
            reply.opening = Some((turn.agent.clone(), visible.clone()));
        }
    }

    fn end(&self, conversation: Uuid) {
        let mut replies = self.0.lock().unwrap();
        replies.get_mut(&conversation).unwrap().opening = None;
    }

    fn stop(&self, agent: &str, message: &str) {
        // Compare, consume and notify under the same lock as the change of opener.
        for reply in self.0.lock().unwrap().values_mut() {
            if reply
                .opening
                .as_ref()
                .is_some_and(|(a, id)| a.as_str() == agent && id == message)
            {
                reply.opening = None;
                let _ = reply.stops.send(());
                break;
            }
        }
    }
}

async fn stop(State(app): AppState, Path(agent): Path<String>, uri: Uri) -> StatusCode {
    let message = query(&uri, "message_id");
    let agent = AgentId::new(agent);
    if let Some(id) = &message {
        app.replies.stop(agent.as_str(), id);
    } else {
        let _ = app.stops.send(agent.clone());
    }
    if let Err(error) = app
        .services
        .store
        .scoped(&agent, async |tx| {
            talk::awaiting::cancel(tx, &agent, message.as_deref()).await
        })
        .await
    {
        crate::store::report(&error);
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    if let Err(error) = talk::background::cancel_for_stop(
        &app.services.store,
        &app.services.background,
        &agent,
        message.as_deref(),
    )
    .await
    {
        crate::store::report(&error);
        return StatusCode::INTERNAL_SERVER_ERROR;
    }
    StatusCode::NO_CONTENT
}

/// Steers or queues a message. The lock is held from before admission to push so queue order matches `seq`, and
/// admission runs detached so a disconnect after commit still pushes the turn. The pin of a stored file moves into
/// the detached task: a client that disconnects drops `said` before the row commits, and the pin must outlive that.
async fn enqueue(
    app: &Arc<App>,
    agent: AgentId,
    target: Target,
    mut input: Input,
    pin: Option<UsingGuard>,
    posting: Posting,
    stops: broadcast::Receiver<AgentId>,
) -> Result<(UnboundedReceiver<Frame>, Envelope), Refusal> {
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let _pin = pin;
        let mut waiting = app.waiting.lock().await;
        let conversation = conversation(&app, &agent, &target).await?;
        let session_id = conversation.to_string();
        let started = |message_id, delivery| Frame::TalkStarted {
            agent: agent.as_str().to_owned(),
            session_id: session_id.clone(),
            message_id,
            delivery,
        };
        let (frames, receiver) = mpsc::unbounded_channel();
        let id = posting.id.unwrap_or_else(Uuid::new_v4);
        if posting.id.is_some() {
            // Under the lock that orders every take, so two retries that arrive together post once.
            match repeat(&app, &agent, id, target.goal()).await? {
                Repeat::Fresh => {}
                Repeat::Owner => {
                    let conversation =
                        original(&app, &agent, &target, id, input.source.is_some()).await?;
                    return Ok(duplicate(&agent, conversation, id));
                }
                Repeat::Pending(pending) => {
                    drop(waiting);
                    if target.direct_goal.is_some() || input.source.is_some() {
                        let conversation = pending.conversation;
                        let outcome = checked(pending).await?;
                        if input.source.is_some() && matches!(outcome, Outcome::Committed) {
                            super::goal_sources::check_retry(&app, &agent, conversation, id)
                                .await?;
                        }
                        return Ok(pending_frames(&agent, conversation, id, outcome));
                    }
                    return Ok(wait_pending(&agent, pending, id));
                }
                Repeat::Other => return Err(id_in_use()),
            }
        }
        if let Some(reference) = &posting.source_quote {
            let quote = talk::source_quote::resolve(&app.services.store, &agent, reference)
                .await
                .map_err(Refusal::store)?
                .ok_or_else(|| {
                    Refusal::unprocessable(
                        "source_unavailable",
                        "select an available source for this agent",
                    )
                })?;
            input.add_quote(quote);
        }
        let alive = waiting.contains_key(&conversation);
        // A message with a stored file is never steered: its row commits here, under the pin.
        // A new try of an earlier message is never steered: its admission checks what it names. Nor is a numbered reply:
        // its admission writes it on the list it answers.
        if !posting.after_this
            && alive
            && !target.clarification
            && input.source.is_none()
            && !input.holds_stored_file()
            && input.numbered.is_none()
            && posting.retry_of.is_none()
            && posting.reply_to.is_none()
        {
            let stops = Stops {
                agent: stops,
                conversation: app.replies.subscribe(conversation),
            };
            let steer = Steer::new(agent, target, id, input, frames, stops);
            let envelope = Envelope::new(session_id, id.to_string());
            let guard = target.direct_goal.map(|_| steer.pending(conversation));
            app.services.steers.push(conversation, steer);
            drop(waiting);
            if let Some(pending) = guard {
                checked(pending).await?;
            }
            return Ok((receiver, envelope));
        }
        let admitted = talk::admit(
            &app.services.store,
            &agent,
            target,
            id,
            &input,
            posting.retry_of,
            posting.reply_to.as_deref(),
        )
        .await;
        let turn = match admitted.map_err(|error| match posting.id {
            Some(_) if clashes(&error) => id_in_use(),
            _ => Refusal::store(error),
        })? {
            Admission::Admitted(turn) => turn,
            Admission::UnknownAgent => return Err(Refusal::unknown_agent(&agent)),
            Admission::Duplicate => return Ok(duplicate(&agent, conversation, id)),
            Admission::IdInUse => return Err(id_in_use()),
            Admission::ClosedQuestion => {
                return Err(Refusal::conflict(
                    "not_open",
                    "read the original question for its outcome",
                ));
            }
            Admission::UnknownRetry => return Err(unknown_retry()),
            Admission::UnavailableGoal if input.source.is_none() => return Err(goal_unavailable()),
            Admission::UnavailableGoal => return Err(super::goal_sources::unavailable()),
        };
        talk::send(
            &frames,
            started(
                Some(turn.message.clone()),
                alive.then_some(Delivery::Queued),
            ),
        );
        let envelope = Envelope::new(session_id, id.to_string());
        let stops = Stops {
            agent: stops,
            conversation: app.replies.subscribe(conversation),
        };
        push(&app, &mut waiting, (turn, frames, stops));
        Ok((receiver, envelope))
    })
    .await
    .map_err(|error| {
        eprintln!("lina-core: talk admission failed: {error}");
        Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "talk_admission_failed",
            "talk admission failed",
        )
    })?
}

/// The conversation a message goes to: the one its target names, or the agent's own.
async fn conversation(app: &App, agent: &AgentId, target: &Target) -> Result<Uuid, Refusal> {
    match target.conversation {
        Some(conversation) => Ok(conversation),
        None => talk::conversation(&app.services.store, agent)
            .await
            .map_err(Refusal::store)?
            .ok_or_else(|| Refusal::unknown_agent(agent)),
    }
}

fn owner_chat_intake_key(agent: &AgentId, id: Uuid) -> String {
    format!("talk:{}:{id}", agent.as_str())
}

/// The answer to an ordinary owner chat message that intake routed to a target outside the main session.
fn routed(agent: &AgentId, conversation: Uuid, id: Uuid) -> (UnboundedReceiver<Frame>, Envelope) {
    let (frames, receiver) = mpsc::unbounded_channel();
    let session_id = conversation.to_string();
    let started = Frame::TalkStarted {
        agent: agent.as_str().to_owned(),
        session_id: session_id.clone(),
        message_id: Some(talk::opening(agent, id)),
        delivery: Some(Delivery::Routed),
    };
    talk::end_frames(&frames, started);
    (receiver, Envelope::new(session_id, id.to_string()))
}

/// The answer to a repeat of a message the core already took: its message id, marked duplicate, and the end.
fn duplicate(
    agent: &AgentId,
    conversation: Uuid,
    id: Uuid,
) -> (UnboundedReceiver<Frame>, Envelope) {
    let (frames, receiver) = mpsc::unbounded_channel();
    let session_id = conversation.to_string();
    let started = Frame::TalkStarted {
        agent: agent.as_str().to_owned(),
        session_id: session_id.clone(),
        message_id: Some(talk::opening(agent, id)),
        delivery: Some(Delivery::Duplicate),
    };
    talk::end_frames(&frames, started);
    (receiver, Envelope::new(session_id, id.to_string()))
}

enum Repeat {
    Fresh,
    Owner,
    Other,
    Pending(Pending),
}

async fn checked(pending: Pending) -> Result<Outcome, Refusal> {
    match settle_pending(pending).await {
        Outcome::GoalUnavailable => Err(goal_unavailable()),
        outcome => Ok(outcome),
    }
}

async fn settle_pending(mut pending: Pending) -> Outcome {
    match pending
        .outcome
        .wait_for(|outcome| !matches!(outcome, Outcome::Pending))
        .await
    {
        Ok(outcome) => outcome.clone(),
        Err(_) => Outcome::Cancelled,
    }
}

fn pending_frames(
    agent: &AgentId,
    conversation: Uuid,
    id: Uuid,
    outcome: Outcome,
) -> (UnboundedReceiver<Frame>, Envelope) {
    let (frames, receiver) = mpsc::unbounded_channel();
    let session_id = conversation.to_string();
    send_pending_outcome(&frames, agent, &session_id, id, outcome);
    (receiver, Envelope::new(session_id, id.to_string()))
}

fn send_pending_outcome(
    frames: &UnboundedSender<Frame>,
    agent: &AgentId,
    session_id: &str,
    id: Uuid,
    outcome: Outcome,
) {
    match outcome {
        Outcome::Committed => {
            let started = Frame::TalkStarted {
                agent: agent.as_str().to_owned(),
                session_id: session_id.to_owned(),
                message_id: Some(talk::opening(agent, id)),
                delivery: Some(Delivery::Duplicate),
            };
            talk::end_frames(frames, started);
        }
        Outcome::Cancelled => {
            talk::end_frames(
                frames,
                Frame::RunCancelled {
                    message_id: talk::opening(agent, id),
                },
            );
        }
        Outcome::Failed(failure) => talk::end_frames(frames, Frame::Error(failure)),
        Outcome::GoalUnavailable => unreachable!("goal status checked before streaming"),
        Outcome::Pending => unreachable!("pending outcome only sends once settled"),
    }
}

/// Waits outside the admission lock for a pending steer to commit or end, then emits the matching frames.
fn wait_pending(
    agent: &AgentId,
    pending: Pending,
    id: Uuid,
) -> (UnboundedReceiver<Frame>, Envelope) {
    let (frames, receiver) = mpsc::unbounded_channel();
    let session_id = pending.conversation.to_string();
    let envelope = Envelope::new(session_id.clone(), id.to_string());
    let agent = agent.clone();
    tokio::spawn(async move {
        let outcome = settle_pending(pending).await;
        send_pending_outcome(&frames, &agent, &session_id, id, outcome);
    });
    (receiver, envelope)
}

/// Where a client-made id stands for this agent: in memory as a pending steer, then in the store.
async fn repeat(
    app: &App,
    agent: &AgentId,
    id: Uuid,
    goal: Option<Uuid>,
) -> Result<Repeat, Refusal> {
    if let Some(pending) = app.services.steers.pending(id) {
        return Ok(if pending.agent == *agent && pending.goal == goal {
            Repeat::Pending(pending)
        } else {
            Repeat::Other
        });
    }
    match talk::seen(&app.services.store, agent, id)
        .await
        .map_err(Refusal::store)?
    {
        Seen::Fresh => Ok(Repeat::Fresh),
        Seen::Owner => Ok(Repeat::Owner),
        Seen::Other => Ok(Repeat::Other),
    }
}

fn goal_unavailable() -> Refusal {
    Refusal::conflict(
        "goal_unavailable",
        "the goal is no longer open with the selected agent",
    )
}

async fn original(
    app: &App,
    agent: &AgentId,
    target: &Target,
    id: Uuid,
    has_source: bool,
) -> Result<Uuid, Refusal> {
    let conversation = match target.goal() {
        Some(goal) => talk::accepted_goal(&app.services.store, agent, id, goal)
            .await
            .map_err(Refusal::store)?
            .ok_or_else(|| {
                if has_source {
                    super::goal_sources::unavailable()
                } else {
                    id_in_use()
                }
            })?,
        None => conversation(app, agent, target).await?,
    };
    if has_source {
        super::goal_sources::check_retry(app, agent, conversation, id).await?;
    }
    Ok(conversation)
}

fn unknown_retry() -> Refusal {
    Refusal::conflict(
        "retry_of_unknown",
        "retry_of names no message of yours in this conversation; send it without retry_of as a new message",
    )
}

fn id_in_use() -> Refusal {
    Refusal::conflict(
        "id_in_use",
        "this id already names a turn or a message of something else; make a new id for a new message",
    )
}

/// A turn of another agent holds the id, which row-level security hides from the lookup.
fn clashes(error: &StoreError) -> bool {
    matches!(error, StoreError::Postgres(error) if error.code() == Some(&SqlState::UNIQUE_VIOLATION))
}

fn push(app: &Arc<App>, waiting: &mut Queues, turn: Waiting) {
    let conversation = turn.0.conversation;
    match waiting.entry(conversation) {
        Entry::Occupied(mut queue) => queue.get_mut().push_back(turn),
        Entry::Vacant(entry) => {
            // Register before the client can see talk.started.
            app.replies.begin(&turn.0, &turn.2);
            entry.insert(VecDeque::from([turn]));
            tokio::spawn(work(Arc::clone(app), conversation));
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
                Job::Nightly => app.night.notify_one(),
            }
        }
        let mut waiting = app.waiting.lock().await;
        let batch = tick::tick(&app.services.store, now().into()).await;
        for turn in batch.turns {
            push_quiet(&app, &mut waiting, turn);
        }
        drop(waiting);
        for check in batch.checks {
            tokio::spawn(run_check(Arc::clone(&app), check));
        }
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

fn keep(app: &Arc<App>) {
    let Some(spool) = app.spool.clone() else {
        return;
    };
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let ended = match std::env::current_exe() {
            Ok(core) => Command::new(core).arg("keep").arg(&spool).output().await,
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
            drop(reports);
            drive::shared_or(store, async |tx| {
                goals::runs_stall(tx, SystemTime::now(), app.stall).await
            })
            .await;
        }
        let driving = app.driving.lock().await;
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
            tokio::spawn(async move { drive::phrase(&app.services, say).await });
        }
        for owed in drive::owed(store).await {
            let app = Arc::clone(&app);
            tokio::spawn(async move { drive::tell(&app.services, owed).await });
        }
    }
}

/// The turn that ended last. Its stream stays open until the check of what it left unanswered is done, so a client
/// that reads it to the end finds the conversation free or the extra turn already queued (lina#599).
struct Ended {
    agent: AgentId,
    turn: Uuid,
    stream: UnboundedSender<Frame>,
    owed: Option<bool>,
}

async fn work(app: Arc<App>, conversation: Uuid) {
    let mut ended: Option<Ended> = None;
    loop {
        let mut waiting = app.waiting.lock().await;
        let next = match waiting.get_mut(&conversation).and_then(VecDeque::pop_front) {
            Some(next) => next,
            None => match app.services.steers.peek_open(conversation) {
                Some(candidate) => match open(&app, conversation, candidate).await {
                    Some(next) => next,
                    None => continue,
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
                            talk::awaiting::owed(&app.services.store, &agent, conversation, turn)
                                .await;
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
                        owed: Some(true),
                    }) => match more(&app, conversation, (agent, turn)).await {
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
                    };
                    let _ = dummy
                        .scoped(&app.services.store, async |tx| {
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
    let sql = "SELECT turn_id FROM talk.turns WHERE conversation_id = $1 AND state = 'queued' ORDER BY seq LIMIT 1";
    let first = loop {
        match next
            .0
            .scoped(&app.services.store, async |tx| {
                Ok(tx.query_opt(sql, &[&conversation]).await?)
            })
            .await
        {
            Ok(Some(row)) => break row.get::<_, Uuid>(0),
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
    let sql="SELECT message_id,turn_id,agent_id,conversation_id::uuid AS conversation_id,forgotten_at IS NULL AS live
        FROM talk.messages WHERE uid=$1 AND turn_id=$2 AND agent_id=$3 AND conversation_id=$4::uuid::text
        AND source='agent' AND role='user' AND forgotten_at IS NULL FOR SHARE";
    Ok(tx
        .query_opt(
            sql,
            &[
                &turn.message,
                &turn.id,
                &turn.agent.as_str(),
                &turn.conversation,
            ],
        )
        .await?)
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
    let change = talk::words(&turn.content).starts_with(talk::transfer_show::PREFIX);
    talk::run::run(&app.services, &app.engine, turn, frames, stop, || {
        app.replies.end(conversation);
    })
    .await;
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
    ended
}

/// The turn for the person's messages the turn that just ended left without a reply (lina#599), run with no client
/// reading its frames.
async fn more(app: &App, conversation: Uuid, (agent, ended): (AgentId, Uuid)) -> Option<Waiting> {
    let turn = talk::awaiting::extra(&app.services.store, &agent, conversation, ended).await?;
    let (frames, _) = mpsc::unbounded_channel();
    let stops = Stops {
        agent: app.stops.subscribe(),
        conversation: app.replies.subscribe(conversation),
    };
    Some((turn, frames, stops))
}

async fn open(app: &App, conversation: Uuid, candidate: Candidate) -> Option<Waiting> {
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
            return Some((turn, frames, stops));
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
            return None;
        }
        Err(error) => Failure::store(error),
    };
    steer.fail(failure);
    None
}

async fn stopped(mut stops: Stops, agent: AgentId) {
    tokio::select! {
        _ = stops.conversation.recv() => {}
        () = async { while stops.agent.recv().await.is_ok_and(|stopped| stopped != agent) {} } => {}
    }
}

/// An unedited picture of a non-queued message never changes; queued or edited unversioned reads revalidate.
const PICTURE_CACHE: &str = "private, max-age=3600";
const PICTURE_REVALIDATE: &str = "private, no-cache";

async fn picture(
    State(app): AppState,
    Path((agent, message, position)): Path<(String, String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Res {
    let missing =
        || Refusal::not_found("unknown_image", "no such picture in this agent's messages");
    let position = position.parse().map_err(|_| missing())?;
    let agent = AgentId::new(agent);
    let picture = talk::picture::of(&app.services.store, &agent, &message, position)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(missing)?;
    let v = query(&uri, "v");
    let cache = match (picture.edit_version, picture.queued) {
        (Some(ver), _) if v.as_deref() == Some(ver.to_string().as_str()) => PICTURE_CACHE,
        (Some(_), _) | (None, true) => PICTURE_REVALIDATE,
        (None, false) => PICTURE_CACHE,
    };
    Ok(tagged_bytes(
        &headers,
        etag_hash(picture.bytes.as_slice()),
        picture.media,
        picture.bytes,
        Some(cache),
    ))
}

async fn references(State(app): AppState, Path(agent): Path<String>, uri: Uri) -> JsonRes {
    let agent = AgentId::new(agent);
    let (workdir, _) = talk::workspace(&app.services.store, &agent)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(|| Refusal::unknown_agent(&agent))?;
    let q = query(&uri, "q").unwrap_or_default();
    let home = app.services.home.clone();
    let files = match workdir {
        Some(workdir) => {
            tokio::task::spawn_blocking(move || references::files(&workdir, &home, &q))
                .await
                .unwrap_or_default()
        }
        None => Vec::new(),
    };
    Ok(Json(
        json!({"files": files.iter().map(|path| json!({"path": path})).collect::<Vec<_>>()}),
    ))
}

async fn search(State(app): AppState, body: Result<Bytes, BytesRejection>) -> Res {
    let invalid = || Refusal::bad_request("invalid_search", "Enter 1 to 256 characters.");
    let text = super::json_field(body, "query")
        .filter(|text| !text.trim().is_empty() && text.chars().count() <= 256)
        .ok_or_else(invalid)?;
    let query = regex::RegexBuilder::new(&regex::escape(text.trim()))
        .case_insensitive(true)
        .build()
        .map_err(|_| invalid())?;
    let matches = talk::history::search::search(&app.services.store, &query)
        .await
        .map_err(Refusal::store)?;
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"matches": matches})),
    )
        .into_response())
}

const MAX_HISTORY_LIMIT: usize = 500;

fn history_window(uri: &Uri) -> Result<Window, Refusal> {
    let invalid = || {
        Refusal::bad_request(
            "invalid_history_window",
            "limit must be an integer from 1 to 500, and before must be a non-empty message id",
        )
    };
    let limit = match query(uri, "limit") {
        Some(raw) => {
            let n: usize = raw.parse().map_err(|_| invalid())?;
            if !(1..=MAX_HISTORY_LIMIT).contains(&n) {
                return Err(invalid());
            }
            Some(n)
        }
        None => None,
    };
    let before = match query(uri, "before") {
        Some(raw) if !raw.is_empty() => Some(raw),
        Some(_) => return Err(invalid()),
        None => None,
    };
    Ok(Window { limit, before })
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

async fn history(State(app): AppState, Path(agent): Path<String>, uri: Uri) -> Res {
    let window = history_window(&uri)?;
    let agent = AgentId::new(agent);
    let history = talk::history::history_windowed(&app.services, &agent, window)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(|| Refusal::unknown_agent(&agent))?;
    Ok(([("cache-control", "no-store")], Json(history.for_client())).into_response())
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
                scheduler::routine_run(tx, &agent, id, turn_id, SystemTime::now().into()).await?;
            let Some(line) = scheduler::automation(tx, &agent, id).await? else {
                return Ok(Err(unknown_automation()));
            };
            let Some((conversation, prompt)) = run else {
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
