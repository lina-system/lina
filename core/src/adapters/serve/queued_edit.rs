//! HTTP handlers for atomic queued-message edit holds (lina#679).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use uuid::Uuid;

use super::gate::Device;
use super::talk::MAX_BODY_BYTES;
use super::{App, AppState, JsonRes, Refusal};
use crate::permissions::redact::stored;
use crate::store::AgentId;
use crate::talk::input::{self, Client, Input, Sent};
use crate::talk::queued_edit::{self, EditError, EditOutcome, SaveCheck};
use crate::talk::references::{self, Scope};
use crate::talk::routes::{refusal, too_large};
use crate::talk::{self};

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct HoldRequest {
    edit_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    edit_id: String,
    #[serde(default)]
    parts: Vec<Sent>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelRequest {
    edit_id: String,
}

pub(super) fn routes() -> Router<Arc<App>> {
    let limit = DefaultBodyLimit::max(MAX_BODY_BYTES + input::MAX_BYTES);
    Router::new()
        .route(
            "/agents/{agent}/talk/messages/{message}/edit/hold",
            post(hold),
        )
        .route(
            "/agents/{agent}/talk/messages/{message}/edit/save",
            post(save).layer(limit),
        )
        .route(
            "/agents/{agent}/talk/messages/{message}/edit/cancel",
            post(cancel),
        )
}

fn edit_refusal(agent: &AgentId, error: EditError) -> Refusal {
    match error {
        EditError::UnknownAgent => Refusal::unknown_agent(agent),
        EditError::UnknownMessage => {
            Refusal::not_found("unknown_message", "no such message in this agent's talk")
        }
        EditError::NotQueued => Refusal::conflict(
            "turn_not_queued",
            "only a queued owner message can be edited",
        ),
        EditError::NotEditable => Refusal::conflict(
            "message_not_editable",
            "this queued message already applied an action at admission and cannot be edited",
        ),
        EditError::ActionInEdit => Refusal::conflict(
            "numbered_action_in_edit",
            "numbered list actions cannot be saved in a queued-message edit; cancel the edit and send the action as a new message",
        ),
        EditError::EditHeld => Refusal::conflict(
            "edit_held",
            "this queued message is already held by another edit session",
        ),
        EditError::EditIdInUse => Refusal::conflict(
            "edit_id_in_use",
            "this edit_id already belongs to another message",
        ),
        EditError::EditConflict => Refusal::conflict(
            "edit_conflict",
            "edit_id does not match the active edit hold for this message",
        ),
        EditError::EditCancelled => Refusal::conflict(
            "edit_cancelled",
            "this edit session was already cancelled and cannot be saved",
        ),
        EditError::EditSaved => Refusal::conflict(
            "edit_saved",
            "this edit session was already saved and cannot be modified",
        ),
        EditError::Store(err) => Refusal::store(err),
    }
}

fn invalid_body(msg: &'static str) -> Refusal {
    Refusal::bad_request("invalid_edit_body", msg)
}

fn validate_edit_id(id: &str) -> Result<(), Refusal> {
    if queued_edit::valid_edit_id(id) {
        Ok(())
    } else {
        Err(invalid_body(
            "edit_id must be 1 to 128 visible ASCII characters without spaces",
        ))
    }
}

fn redact_outcome(mut outcome: EditOutcome) -> EditOutcome {
    if let EditOutcome::Saved { content, text, .. } = &mut outcome {
        *content = stored(content);
        if let Some(t) = text {
            *t = stored(t);
        }
    }
    outcome
}

/// Runs the end of an edit detached, so a client that disconnects after the commit still releases the waiting turn.
/// A replay releases it as well: the client repeats a request when the first answer was lost.
async fn release(
    app: Arc<App>,
    agent: AgentId,
    message: String,
    end: impl Future<Output = Result<EditOutcome, EditError>> + Send + 'static,
) -> JsonRes<EditOutcome> {
    tokio::spawn(async move {
        let outcome = end.await.map_err(|err| edit_refusal(&agent, err))?;
        if let EditOutcome::Saved { content, .. } = &outcome {
            super::talk::update_queued_content(&app, &message, content).await;
        }
        app.edit_released.send_modify(|n| *n += 1);
        Ok(Json(redact_outcome(outcome)))
    })
    .await
    .map_err(|error| {
        eprintln!("lina-core: a queued edit failed: {error}");
        Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "queued_edit_failed",
            "the queued edit failed",
        )
    })?
}

async fn hold(
    State(app): AppState,
    Path((agent, message)): Path<(String, String)>,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes<EditOutcome> {
    let agent = AgentId::new(agent);
    let body = body.map_err(|_| too_large())?;
    let request: HoldRequest = if body.is_empty() {
        HoldRequest::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| invalid_body("the body is {} or {\"edit_id\": \"...\"}"))?
    };
    let edit_id = match request.edit_id {
        Some(id) => {
            validate_edit_id(&id)?;
            id
        }
        None => Uuid::new_v4().to_string(),
    };
    let outcome = queued_edit::hold(&app.services.store, &agent, &message, &edit_id)
        .await
        .map_err(|err| edit_refusal(&agent, err))?;
    Ok(Json(redact_outcome(outcome)))
}

async fn save(
    State(app): AppState,
    client: Client,
    device: Option<Device>,
    Path((agent, message)): Path<(String, String)>,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes<EditOutcome> {
    let agent = AgentId::new(agent);
    let body = body.map_err(|_| too_large())?;
    let request: SaveRequest = serde_json::from_slice(&body)
        .map_err(|_| invalid_body("the body is {\"edit_id\": \"...\", \"parts\": [...]}"))?;
    validate_edit_id(&request.edit_id)?;
    let conversation_kind =
        match queued_edit::check_save(&app.services.store, &agent, &message, &request.edit_id)
            .await
            .map_err(|err| edit_refusal(&agent, err))?
        {
            SaveCheck::Replayed(outcome) => {
                return release(app, agent, message, std::future::ready(Ok(outcome))).await;
            }
            SaveCheck::Ready { conversation_kind } => conversation_kind,
        };
    let names_view = |part: &Sent| {
        matches!(
            part,
            Sent::Reference {
                kind: references::Kind::View,
                ..
            }
        )
    };
    if conversation_kind == "goal" && request.parts.iter().any(names_view) {
        return Err(Refusal::bad_request(
            "view_in_item_talk",
            "a view is named in its agent's own conversation",
        ));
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
    let (mut input, pin) = Input::take(client, request.parts, &scope, &app.large_files)
        .await
        .map_err(refusal)?;
    input.owner_device = device.is_some();
    let (store, owner, uid) = (Arc::clone(&app), agent.clone(), message.clone());
    release(app, agent, message, async move {
        let _pin = pin;
        queued_edit::save(
            &store.services.store,
            &owner,
            &uid,
            &request.edit_id,
            &input,
        )
        .await
    })
    .await
}

async fn cancel(
    State(app): AppState,
    Path((agent, message)): Path<(String, String)>,
    body: Result<Bytes, BytesRejection>,
) -> JsonRes<EditOutcome> {
    let agent = AgentId::new(agent);
    let body = body.map_err(|_| too_large())?;
    let request: CancelRequest = serde_json::from_slice(&body)
        .map_err(|_| invalid_body("the body is {\"edit_id\": \"...\"}"))?;
    validate_edit_id(&request.edit_id)?;
    let (store, owner, uid) = (Arc::clone(&app), agent.clone(), message.clone());
    release(app, agent, message, async move {
        queued_edit::cancel(&store.services.store, &owner, &uid, &request.edit_id).await
    })
    .await
}
