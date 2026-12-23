//! HTTP routes owned by `talk` (`contracts/openapi/talk.yaml`): agent/item talk SSE, stop, references,
//! pictures, search, large-file asks, and notices.

use std::convert::Infallible;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use axum::response::sse::{KeepAlive, Sse};
use axum::routing::{get, post, put};
use axum::{Extension, Json, Router};
use futures_util::stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use crate::events::{Revocation, wait_revoked};
use crate::goals;
use crate::intake::{self, IntakeRequest, Route, Source};
use crate::large_files::{Bucket, For, POINTER_LIMIT, UsingGuard};
use crate::serve::gate::Device;
use crate::serve::large_files::{self, Ask, check_or_upload, store_for};
use crate::serve::settings::check_choice;
use crate::serve::talk::{MAX_BODY_BYTES, push};
use crate::serve::{
    App, AppState, Caller, JsonRes, Refusal, Res, etag_hash, goal_sources, intake as serve_intake,
    items, json_field, parse_uuid, query, tagged_bytes,
};
use crate::settings::ModelChoice;
use crate::store::{AgentId, StoreError};
use crate::talk::frames::{Delivery, Envelope, Frame};
use crate::talk::history::{History, Window};
use crate::talk::input::{self, Client, Input, Refused, Sent};
use crate::talk::notice::{self, NoticeId, NoticeRead};
use crate::talk::pin::{self, Switched};
use crate::talk::references::{self, Scope};
use crate::talk::steer::{Outcome, Pending, Steer, Stops};
use crate::talk::{self, Admission, Target};

const KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(10);
const NEWEST_NOTICES: i64 = 100;
/// An unedited picture of a non-queued message never changes; queued or edited unversioned reads revalidate.
const PICTURE_CACHE: &str = "private, max-age=3600";
const PICTURE_REVALIDATE: &str = "private, no-cache";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TalkRequest {
    expected_agent: Option<String>,
    source_quote: Option<String>,
    #[serde(default)]
    parts: Vec<Sent>,
    goal_source: Option<goal_sources::Selection>,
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
pub(crate) struct Posting {
    pub(crate) source_quote: Option<String>,
    pub(crate) after_this: bool,
    pub(crate) id: Option<Uuid>,
    pub(crate) retry_of: Option<Uuid>,
    pub(crate) reply_to: Option<String>,
}

pub(crate) fn routes() -> Router<Arc<App>> {
    let limit = DefaultBodyLimit::max(MAX_BODY_BYTES + input::MAX_BYTES);
    Router::new()
        .route("/agents/{agent}/talk", post(talk).layer(limit).get(history))
        .route("/agents/{agent}/talk/sources", get(sources))
        .route("/agents/{agent}/talk/stop", post(stop))
        .route("/agents/{agent}/talk/model", put(switch_model))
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
        .route("/notices", get(notices))
        .route("/notices/read", post(notices_read_through))
        .route("/notices/{id}/read", post(notice_read))
}

pub(crate) fn too_large() -> Refusal {
    Refusal::too_large(
        "image_too_large",
        format!(
            "the images and files are larger than {} MiB together",
            input::MAX_BYTES / 1024 / 1024
        ),
    )
}

pub(crate) fn refusal(refused: Refused) -> Refusal {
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
        .shared(async |tx| goals::session::item_place(tx, item).await)
        .await?
        .ok_or_else(items::unknown_item)?;
    Ok((
        item,
        place.agent,
        Target {
            conversation: place.conversation,
            item: Some(item),
            direct_goal: place.goal_state.map(|state| goals::session::Destination {
                id: item,
                outcome: state == "done",
            }),
            clarification: place
                .once_key
                .as_deref()
                .is_some_and(crate::permissions::ask::todo::clarification),
        },
    ))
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
        return Err(goal_sources::unavailable());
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
                goal_sources::check_retry(app, &agent, conversation, id).await?;
            }
            pending_frames(&agent, conversation, id, outcome)
        }
        FastPath::Pending(id, pending) => wait_pending(&agent, pending, id),
        FastPath::Fresh => {
            if moved {
                return Err(goal_unavailable());
            }
            let kind = match target.conversation {
                Some(_) => talk::Kind::Goal,
                None => talk::Kind::App,
            };
            let (workdir, window) = talk::workspace(&app.services.store, &agent, kind)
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
                    let decision = serve_intake::receive_for_owner_chat(
                        app,
                        intake_req,
                        config,
                        intake_id,
                        device.is_some(),
                    )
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

async fn switch_model(
    State(app): AppState,
    Path(agent): Path<String>,
    device: Device,
    body: Bytes,
) -> JsonRes<Switched> {
    let choice = Json::<ModelChoice>::from_bytes(&body)
        .ok()
        .map(|Json(choice)| choice)
        .filter(|choice| !choice.model.trim().is_empty())
        .ok_or_else(|| {
            Refusal::bad_request("invalid_model", "send a model and a reasoning_effort")
        })?;
    check_choice(&app, &choice).await?;
    let agent = AgentId::new(agent);
    app.scoped(&agent, async |tx| {
        pin::switch(tx, &agent, choice, &device.by()).await
    })
    .await?
    .map(Json)
    .ok_or_else(|| Refusal::unknown_agent(&agent))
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
                            goal_sources::check_retry(&app, &agent, conversation, id).await?;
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
            Admission::UnavailableGoal => return Err(goal_sources::unavailable()),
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
        talk::Seen::Fresh => Ok(Repeat::Fresh),
        talk::Seen::Owner => Ok(Repeat::Owner),
        talk::Seen::Other => Ok(Repeat::Other),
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
                    goal_sources::unavailable()
                } else {
                    id_in_use()
                }
            })?,
        None => conversation(app, agent, target).await?,
    };
    if has_source {
        goal_sources::check_retry(app, agent, conversation, id).await?;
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
    let (workdir, _) = talk::workspace(&app.services.store, &agent, talk::Kind::App)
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
    let text = json_field(body, "query")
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

async fn history(State(app): AppState, Path(agent): Path<String>, uri: Uri) -> Res {
    let window = history_window(&uri)?;
    let agent = AgentId::new(agent);
    let history = talk::history::history_windowed(&app.services, &agent, window)
        .await
        .map_err(Refusal::store)?
        .ok_or_else(|| Refusal::unknown_agent(&agent))?;
    Ok(([("cache-control", "no-store")], Json(history.for_client())).into_response())
}

fn unknown_notice() -> Refusal {
    Refusal::not_found("unknown_notice", "no notice has this id")
}

async fn with_sentence(app: &App, mut notice: Value) -> Result<Value, Refusal> {
    let Some(speech) = notice
        .get("kind")
        .and_then(Value::as_str)
        .and_then(talk::speech::speech)
    else {
        return Ok(notice);
    };
    if notice.get("sentence").and_then(Value::as_str) != Some("") {
        return Ok(notice);
    }
    let agent = AgentId::new(notice.get("agent").and_then(Value::as_str).unwrap_or(""));
    let item = notice
        .get("item_id")
        .and_then(Value::as_str)
        .and_then(|id| Uuid::parse_str(id).ok());
    let id = agent.clone();
    let reference = app
        .scoped(&agent, async |tx| {
            talk::notice_reference(tx, item, &id).await
        })
        .await?;
    notice["sentence"] = json!((speech.sentence)(
        notice.get("data").unwrap_or(&Value::Null),
        &reference
    ));
    Ok(notice)
}

async fn notices(State(app): AppState, uri: Uri) -> JsonRes {
    let before = query(&uri, "before")
        .map(|v| parse_uuid(&v, unknown_notice))
        .transpose()?;
    let (notices, unread) = app
        .shared(async |tx| {
            let Some(notices) = notice::notices_list(tx, before, NEWEST_NOTICES).await? else {
                return Ok(None);
            };
            Ok(Some((notices, notice::notices_unread(tx).await?)))
        })
        .await?
        .ok_or_else(unknown_notice)?;
    let mut spoken = Vec::with_capacity(notices.len());
    for notice in notices {
        spoken.push(with_sentence(&app, notice).await?);
    }
    Ok(Json(json!({"notices": spoken, "unread": unread})))
}

async fn notices_read_through(State(app): AppState, body: Bytes) -> JsonRes {
    let through = json_field(Ok(body), "through")
        .and_then(|s| Uuid::parse_str(&s).ok())
        .ok_or_else(unknown_notice)?;
    let unread = app
        .shared(async |tx| {
            if notice::notices_read_through(tx, NoticeId(through)).await? == NoticeRead::Unknown {
                return Ok(None);
            }
            Ok(Some(notice::notices_unread(tx).await?))
        })
        .await?
        .ok_or_else(unknown_notice)?;
    Ok(Json(json!({"unread": unread})))
}

async fn notice_read(State(app): AppState, Path(id): Path<String>) -> JsonRes {
    let id = parse_uuid(&id, unknown_notice)?;
    let notice = app
        .shared(async |tx| {
            if notice::notice_read(tx, NoticeId(id)).await? == NoticeRead::Unknown {
                return Ok(None);
            }
            notice::notice_one(tx, id).await
        })
        .await?
        .ok_or_else(unknown_notice)?;
    Ok(Json(with_sentence(&app, notice).await?))
}
