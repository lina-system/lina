//! `PATCH /agents/{agent}` of docs/api/board-client.yaml: the plain settings of one agent, written with the owner's
//! connection and the checks `lina-core agent set` makes.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::routing::patch;
use axum::{Json, Router};
use serde_json::{Map, Value};

use super::gate::Device;
use super::{App, Refusal};
use crate::agent::{self, Apply, Fault, Levels, SetError, Settings};
use crate::store::AgentId;
use crate::work;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/agents/{agent}", patch(change))
}

fn invalid(message: String) -> Refusal {
    Refusal::new(StatusCode::BAD_REQUEST, "invalid_agent", message)
}

fn settings(body: &Map<String, Value>) -> Result<Settings<'_>, Refusal> {
    let mut settings = Settings::default();
    for (key, value) in body {
        let column = match key.as_str() {
            "display_name" => &mut settings.display_name,
            "color" => &mut settings.color,
            "specialty" => &mut settings.specialty,
            "model" => &mut settings.model,
            "reasoning_effort" => &mut settings.reasoning_effort,
            "timezone" => &mut settings.timezone,
            _ => return Err(invalid(format!("{key} is not a setting this writes"))),
        };
        let text = value
            .as_str()
            .ok_or_else(|| invalid(format!("{key} must be a string")))?;
        *column = Some(text);
    }
    Ok(settings)
}

async fn change(
    State(app): State<Arc<App>>,
    Path(agent): Path<String>,
    _device: Device,
    body: Bytes,
) -> Result<Response, Refusal> {
    let Json(body) = Json::<Map<String, Value>>::from_bytes(&body)
        .map_err(|_| invalid("the body must be a JSON object".to_owned()))?;
    let settings = settings(&body)?;
    let levels = if settings.sets_model_or_effort() {
        app.services
            .model
            .read("/models")
            .await
            .map_or_else(|_| Levels::default(), |listing| Levels::read(&listing))
    } else {
        Levels::default()
    };
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    match agent::set(&mut client, &agent, &settings, &levels, Apply::Existing).await {
        Ok(committed) => {
            if committed.event {
                app.services.store.notify();
            }
        }
        Err(SetError::Fault(Fault::Missing)) => {
            return Err(Refusal::unknown_agent(&AgentId::new(agent)));
        }
        Err(SetError::Fault(fault)) => {
            return Err(invalid(format!("{}: {fault}", fault.field())));
        }
        Err(SetError::Postgres(error)) => return Err(Refusal::store(error.into())),
    }
    let id = AgentId::new(agent);
    let agents = app
        .services
        .store
        .shared(async |transaction| work::agents(transaction).await)
        .await
        .map_err(Refusal::store)?;
    let written = agents
        .into_iter()
        .find(|written| written.id == id.as_str())
        .ok_or_else(|| Refusal::unknown_agent(&id))?;
    Ok(Json(written).into_response())
}
