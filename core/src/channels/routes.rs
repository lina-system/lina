//! HTTP routes owned by `channels` (`contracts/openapi/channels.yaml`): owner read progress and helper intake.

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::DateTime;
use serde::Deserialize;
use serde_json::json;

use super::{
    IntakeError,
    intake::{ExportLine, keep_batch},
    passes,
    readers::ReaderState,
};
use crate::memory::people::{self, PeopleError};
use crate::serve::gate::Device;
use crate::serve::{App, AppState, JsonRes, Refusal, Res};

pub(crate) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/channels/intake", post(intake))
        .route("/channels/coverage", get(coverage))
}

async fn coverage(State(app): AppState, _device: Device) -> Res {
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

fn map_intake_error(error: IntakeError) -> Refusal {
    match error {
        IntakeError::Export { line, rule } => bad(format!("message {line}: {rule}")),
        IntakeError::Pass(message) => bad(message),
        IntakeError::Postgres(err) => Refusal::store(err.into()),
        IntakeError::Io(err) => {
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
            if passes::is_held(&client, &channel, &machine)
                .await
                .map_err(map_intake_error)?
            {
                return Err(Refusal::conflict(
                    "channel_held",
                    format!("{channel} on {machine} is on hold until the person lifts it"),
                ));
            }
            let count = i32::try_from(messages.len())
                .map_err(|_| bad("too many messages in one intake batch"))?;
            let kept = keep_batch(&mut client, &messages)
                .await
                .map_err(map_intake_error)?;
            if kept.wrote > 0 {
                people::propose(&mut client)
                    .await
                    .map_err(map_people_error)?;
            }
            passes::record_good(&client, &channel, &machine, &at, count)
                .await
                .map_err(map_intake_error)?;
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
            if passes::is_held(&client, &channel, &machine)
                .await
                .map_err(map_intake_error)?
            {
                return Err(Refusal::conflict(
                    "channel_held",
                    format!("{channel} on {machine} is on hold until the person lifts it"),
                ));
            }
            passes::record_failed(&client, &channel, &machine, &at, &code)
                .await
                .map_err(map_intake_error)?;
            Ok(Json(json!({
                "channel": channel,
                "machine": machine,
                "status": "failed",
                "code": code,
            })))
        }
    }
}
