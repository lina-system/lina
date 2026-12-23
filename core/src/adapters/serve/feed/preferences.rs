//! Feed settings and item feedback (`crate::memory::feed::preferences`), on the owner's devices only.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::{App, AppState, JsonRes, Refusal, Res, gate::Device, parse_uuid, query};
use crate::goals;
use crate::memory::feed::preferences::{
    self as feed, Action, FeedbackChange, Follow, FollowChange, Interval, Names, Refused, Signal,
    Subject, Target,
};
use crate::store::AgentId;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/feed/settings", get(settings))
        .route("/feed/follows", post(follow))
        .route("/feed/follows/{id}", patch(edit).delete(remove))
        .route("/feed/follows/{id}/pause", post(pause))
        .route("/feed/follows/{id}/resume", post(resume))
        .route("/feed/feedback", post(feedback))
        .route("/feed/feedback/{id}/undo", post(undo))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewFollow {
    request_id: Uuid,
    kind: Subject,
    subject: String,
    agents: Vec<String>,
    check_minutes: Option<i32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowEdit {
    request_id: Uuid,
    revision: i64,
    agents: Option<Vec<String>>,
    /// Null goes back to the default; an absent one stays.
    #[serde(default, deserialize_with = "given")]
    check_minutes: Option<Option<i32>>,
}

fn given<'de, D: Deserializer<'de>>(value: D) -> Result<Option<Option<i32>>, D::Error> {
    Option::deserialize(value).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowAt {
    request_id: Uuid,
    revision: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewFeedback {
    request_id: Uuid,
    signal: Signal,
    target_kind: Target,
    target: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Undo {
    request_id: Uuid,
}

fn interval(minutes: Option<i32>) -> Interval {
    minutes.map_or(Interval::Default, Interval::Minutes)
}

fn read<T: DeserializeOwned>(body: &Bytes) -> Result<T, Refusal> {
    Json::from_bytes(body).map(|Json(v)| v).map_err(|error| {
        Refusal::bad_request("invalid_feed_change", error.body_text())
    })
}

fn unknown_follow() -> Refusal {
    Refusal::not_found("unknown_follow", Refused::UnknownFollow.to_string())
}

fn unknown_feedback() -> Refusal {
    Refusal::not_found("unknown_feedback", Refused::UnknownFeedback.to_string())
}

async fn names(app: &App) -> Result<Names, Refusal> {
    let agents = app.shared(async |tx| goals::agents(tx).await).await?;
    Ok(agents.into_iter().map(|a| (a.id, a.name)).collect())
}

fn known(names: &Names, agents: &[String]) -> Result<(), Refusal> {
    match agents.iter().find(|id| !names.contains_key(*id)) {
        Some(id) => Err(Refusal::unknown_agent(&AgentId::new(id))),
        None => Ok(()),
    }
}

fn shown(follow: &Follow, names: &Names) -> Value {
    let mut view = json!(follow);
    view["explanation"] = json!(follow.explanation(names));
    view
}

/// The 409 body also carries the follow as it is now, so the client can show it and try again.
fn conflict(code: &str, message: &str, current: &Follow, names: &Names) -> Response {
    let body = json!({"error": {"code": code, "message": message}, "current": shown(current, names)});
    (StatusCode::CONFLICT, Json(body)).into_response()
}

fn refuse(refused: &Refused, names: &Names) -> Response {
    let message = refused.to_string();
    match refused {
        Refused::Stale(now) => conflict("stale", &message, now, names),
        Refused::AlreadyFollowed(now) => conflict("already_followed", &message, now, names),
        Refused::RequestReused => Refusal::conflict("request_reused", message).into_response(),
        Refused::UnknownFollow => unknown_follow().into_response(),
        Refused::UnknownFeedback => unknown_feedback().into_response(),
        Refused::Name
        | Refused::Secret
        | Refused::Agents
        | Refused::TooOften
        | Refused::TooRare
        | Refused::WrongTarget => {
            Refusal::bad_request("invalid_feed_change", message).into_response()
        }
    }
}

fn follow_answer(done: Result<FollowChange, Refused>, names: &Names) -> Response {
    match done {
        Ok(change) => Json(json!({
            "effect": change.effect,
            "explanation": change.follow.explanation(names),
            "follow": shown(&change.follow, names),
            "settings_revision": change.settings_revision,
        }))
        .into_response(),
        Err(refused) => refuse(&refused, names),
    }
}

fn feedback_answer(done: Result<FeedbackChange, Refused>) -> Response {
    match done {
        Ok(change) => Json(json!({
            "explanation": change.explanation(),
            "feedback": change.feedback,
            "undone": change.undone,
            "repeated": change.repeated,
            "state": change.state,
            "settings_revision": change.settings_revision,
        }))
        .into_response(),
        Err(refused) => refuse(&refused, &Names::new()),
    }
}

async fn settings(State(app): AppState, _device: Device) -> JsonRes {
    let names = names(&app).await?;
    let held = app.shared(async |tx| feed::settings(tx).await).await?;
    let follows: Vec<Value> = held.follows.iter().map(|f| shown(f, &names)).collect();
    let agents: Vec<Value> = names
        .iter()
        .map(|(id, name)| json!({"id": id, "name": name}))
        .collect();
    Ok(Json(json!({
        "revision": held.revision,
        "default_check_minutes": held.default_check_minutes,
        "least_check_minutes": feed::LEAST_CHECK_MINUTES,
        "guide": feed::guide(held.default_check_minutes),
        "agents": agents,
        "follows": follows,
        "feedback": held.feedback,
    })))
}

async fn follow(State(app): AppState, _device: Device, body: Bytes) -> Res {
    let new: NewFollow = read(&body)?;
    let names = names(&app).await?;
    known(&names, &new.agents)?;
    let interval = interval(new.check_minutes);
    let done = app
        .shared(async |tx| {
            feed::follow(
                tx,
                new.request_id,
                new.kind,
                &new.subject,
                &new.agents,
                interval,
            )
            .await
        })
        .await?;
    Ok(follow_answer(done, &names))
}

async fn change(
    app: &App,
    id: &str,
    request: Uuid,
    revision: i64,
    action: Action<'_>,
    names: &Names,
) -> Res {
    let id = parse_uuid(id, unknown_follow)?;
    let done = app
        .shared(async |tx| feed::change(tx, request, id, revision, action).await)
        .await?;
    Ok(follow_answer(done, names))
}

async fn edit(
    State(app): AppState,
    _device: Device,
    Path(id): Path<String>,
    body: Bytes,
) -> Res {
    let edit: FollowEdit = read(&body)?;
    let names = names(&app).await?;
    known(&names, edit.agents.as_deref().unwrap_or_default())?;
    let action = Action::Edit {
        agents: edit.agents.as_deref(),
        interval: edit.check_minutes.map(interval),
    };
    change(&app, &id, edit.request_id, edit.revision, action, &names).await
}

async fn pause(State(app): AppState, _device: Device, Path(id): Path<String>, body: Bytes) -> Res {
    let at: FollowAt = read(&body)?;
    let names = names(&app).await?;
    change(
        &app,
        &id,
        at.request_id,
        at.revision,
        Action::Pause,
        &names,
    )
    .await
}

async fn resume(State(app): AppState, _device: Device, Path(id): Path<String>, body: Bytes) -> Res {
    let at: FollowAt = read(&body)?;
    let names = names(&app).await?;
    change(
        &app,
        &id,
        at.request_id,
        at.revision,
        Action::Resume,
        &names,
    )
    .await
}

async fn remove(State(app): AppState, _device: Device, Path(id): Path<String>, uri: Uri) -> Res {
    let invalid = || {
        Refusal::bad_request(
            "invalid_feed_change",
            "send the query parameters request_id, a UUID, and revision, a number",
        )
    };
    let request = query(&uri, "request_id").ok_or_else(invalid)?;
    let request = parse_uuid(&request, invalid)?;
    let revision = query(&uri, "revision")
        .and_then(|r| r.parse().ok())
        .ok_or_else(invalid)?;
    let names = names(&app).await?;
    change(&app, &id, request, revision, Action::Remove, &names).await
}

async fn feedback(State(app): AppState, _device: Device, body: Bytes) -> Res {
    let new: NewFeedback = read(&body)?;
    let done = app
        .shared(async |tx| {
            feed::signal(
                tx,
                new.request_id,
                new.signal,
                new.target_kind,
                &new.target,
            )
            .await
        })
        .await?;
    Ok(feedback_answer(done))
}

async fn undo(State(app): AppState, _device: Device, Path(id): Path<String>, body: Bytes) -> Res {
    let Undo { request_id } = read(&body)?;
    let id: i64 = id.parse().map_err(|_| unknown_feedback())?;
    let done = app
        .shared(async |tx| feed::undo(tx, request_id, id).await)
        .await?;
    Ok(feedback_answer(done))
}
