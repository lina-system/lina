//! Owner read progress and helper channel intake.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::DateTime;
use serde::Deserialize;
use serde_json::json;

use super::gate::Device;
use super::{App, AppState, JsonRes, Refusal, query};
use crate::memory::keep::{self, KeepError, channels::ExportLine};
use crate::memory::people::{self, PeopleError};
use crate::memory::readers::{self, ReaderState};

/// The most rooms one question may name. The API's body limit holds as well.
const MAX_ASKED_ROOMS: usize = 500;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/channels/intake", post(intake))
        .route("/channels/coverage", get(coverage))
        .route("/channels/left-out", get(left_out).post(which_left_out))
}

/// What LINA Helper has to know before it reads a messenger's store on its Mac.
async fn left_out(State(app): AppState, _device: Device, uri: Uri) -> super::Res {
    let channel = query(&uri, "channel")
        .filter(|channel| !channel.is_empty())
        .ok_or_else(|| bad("channel must not be empty"))?;
    let client = app.owner_store.client().await.map_err(Refusal::store)?;
    let rooms: Vec<_> = keep::channels::left_out_rooms(&client, &channel)
        .await
        .map_err(|error| Refusal::store(error.into()))?
        .into_iter()
        .map(|(account, room)| json!({"account": account, "room": room}))
        .collect();
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"rooms": rooms})),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AskedRooms {
    channel: String,
    rooms: Vec<String>,
}

/// Which of the rooms named are left out, each in the form given. Stored keys are masked, so only the core can match an
/// id the mask changes. No refusal and no log line may name a room.
async fn which_left_out(
    State(app): AppState,
    _device: Device,
    body: Result<Json<AskedRooms>, JsonRejection>,
) -> super::Res {
    let Json(asked) = body.map_err(|rejection| {
        // The rejection's own text can quote a room.
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Refusal::too_large(
                "too_large",
                "the body is over 64 KiB; ask about fewer rooms",
            )
        } else {
            bad("the body does not match the contract")
        }
    })?;
    if asked.channel.is_empty() {
        return Err(bad("channel must not be empty"));
    }
    if asked.channel == "mail" {
        return Err(bad(
            "a mail room is only known together with its account, which this question does not carry",
        ));
    }
    if !(1..=MAX_ASKED_ROOMS).contains(&asked.rooms.len()) {
        return Err(bad(format!("rooms must name 1 to {MAX_ASKED_ROOMS} rooms")));
    }
    let client = app.owner_store.client().await.map_err(Refusal::store)?;
    let mut rooms = Vec::new();
    for room in asked.rooms {
        if readers::left_out(&client, &asked.channel, None, &room)
            .await
            .map_err(|error| {
                eprintln!("lina-core: looking up left-out rooms: {error}");
                Refusal::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "store_error",
                    crate::store::STORE_FAILED,
                )
            })?
        {
            rooms.push(room);
        }
    }
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"rooms": rooms})),
    )
        .into_response())
}

async fn coverage(State(app): AppState, _device: Device) -> super::Res {
    let client = app.owner_store.client().await.map_err(Refusal::store)?;
    let state = ReaderState::load(&app.services.home.join("channel-readers-state.json"));
    let channels = state
        .coverage(&client, app.started)
        .await
        .map_err(|error| Refusal::store(error.into()))?;
    Ok((
        [("cache-control", "no-store")],
        Json(json!({"channels":channels})),
    )
        .into_response())
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
enum IntakeRequest {
    Ok {
        channel: String,
        machine: String,
        at: String,
        #[serde(default)]
        messages: Vec<ExportLine>,
    },
    Failed {
        channel: String,
        machine: String,
        at: String,
        code: String,
    },
}

fn bad(message: impl Into<String>) -> Refusal {
    Refusal::bad_request("invalid_intake", message)
}

fn map_keep_error(error: KeepError) -> Refusal {
    match error {
        KeepError::Export { line, rule } => bad(format!("message {line}: {rule}")),
        KeepError::Pass(message) => bad(message),
        KeepError::Postgres(err) => Refusal::store(err.into()),
        KeepError::Io(err) => {
            eprintln!("lina-core: channel intake io error: {err}");
            Refusal::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "store_error",
                crate::store::STORE_FAILED,
            )
        }
        other => bad(other.to_string()),
    }
}

fn map_people_error(error: PeopleError) -> Refusal {
    match error {
        PeopleError::Postgres(err) => Refusal::store(err.into()),
        PeopleError::Store(err) => Refusal::store(err),
        other => bad(other.to_string()),
    }
}

async fn intake(
    State(app): AppState,
    _device: Device,
    body: Result<Json<IntakeRequest>, JsonRejection>,
) -> JsonRes {
    let Json(request) = body.map_err(|rejection| bad(rejection.body_text()))?;
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    match request {
        IntakeRequest::Ok {
            channel,
            machine,
            at,
            messages,
        } => {
            if channel.is_empty() || machine.is_empty() {
                return Err(bad("channel and machine must not be empty"));
            }
            DateTime::parse_from_rfc3339(&at)
                .map_err(|_| bad("at must be an RFC 3339 time with a time zone"))?;
            for (index, message) in messages.iter().enumerate() {
                if message.channel != channel {
                    return Err(bad(format!(
                        "message {}: channel must match request channel {channel}",
                        index + 1
                    )));
                }
            }
            if keep::passes::is_held(&client, &channel, &machine)
                .await
                .map_err(map_keep_error)?
            {
                return Err(Refusal::conflict(
                    "channel_held",
                    format!("{channel} on {machine} is on hold until the person lifts it"),
                ));
            }
            let count = i32::try_from(messages.len())
                .map_err(|_| bad("too many messages in one intake batch"))?;
            let kept = keep::channels::keep_batch(&mut client, &messages)
                .await
                .map_err(map_keep_error)?;
            if kept.wrote > 0 {
                people::propose(&mut client)
                    .await
                    .map_err(map_people_error)?;
            }
            keep::passes::record_good(&client, &channel, &machine, &at, count)
                .await
                .map_err(map_keep_error)?;
            if kept.wrote > 0 {
                app.services.refine.notify_one();
            }
            Ok(Json(json!({
                "channel": channel,
                "machine": machine,
                "status": "ok",
                "read": kept.read,
                "wrote": kept.wrote,
            })))
        }
        IntakeRequest::Failed {
            channel,
            machine,
            at,
            code,
        } => {
            if channel.is_empty() || machine.is_empty() {
                return Err(bad("channel and machine must not be empty"));
            }
            if keep::passes::is_held(&client, &channel, &machine)
                .await
                .map_err(map_keep_error)?
            {
                return Err(Refusal::conflict(
                    "channel_held",
                    format!("{channel} on {machine} is on hold until the person lifts it"),
                ));
            }
            keep::passes::record_failed(&client, &channel, &machine, &at, &code)
                .await
                .map_err(map_keep_error)?;
            Ok(Json(json!({
                "channel": channel,
                "machine": machine,
                "status": "failed",
                "code": code,
            })))
        }
    }
}
