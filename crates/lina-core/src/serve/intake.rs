//! Unified intake HTTP endpoints (`POST /api/lina/intake`, `GET /api/lina/intake/decisions`) (lina#58).

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::Uri;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};

use super::{App, AppState, JsonRes, Refusal, query};
use crate::intake::{self, IntakeDecision, IntakeError, IntakeRequest};
use crate::store::AgentId;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/intake", post(submit))
        .route("/intake/decisions", get(list))
}

pub(super) fn refusal(err: IntakeError) -> Refusal {
    match err {
        IntakeError::Invalid(msg) => Refusal::bad_request("invalid_intake", msg),
        IntakeError::UnknownAgent(agent) => {
            Refusal::not_found("unknown_agent", format!("unknown agent {agent}"))
        }
        IntakeError::GroundsInvalid(msg) => Refusal::conflict("grounds_invalid", msg),
        IntakeError::Store(e) => Refusal::store(e),
    }
}

async fn submit(
    State(app): AppState,
    body: Result<Json<IntakeRequest>, JsonRejection>,
) -> JsonRes<IntakeDecision> {
    let Json(request) = body.map_err(|_| {
        Refusal::bad_request("invalid_intake_body", "intake request body is invalid")
    })?;
    let config = app.shared(async |tx| intake::load_config(tx).await).await?;
    let model = config.model_enabled.then_some(&app.services.model);
    let received = intake::receive_for_http(&app.services.store, &request, &config, model)
        .await
        .map_err(refusal)?;
    if let Some(turn) = received.queued_turn {
        let mut waiting = app.waiting.lock().await;
        super::talk::push_quiet(&app, &mut waiting, turn);
    }
    Ok(Json(received.decision))
}

async fn list(State(app): AppState, uri: Uri) -> JsonRes<Value> {
    let limit = match query(&uri, "limit") {
        None => 50,
        Some(text) => match text.parse::<i64>() {
            Ok(limit) if (1..=200).contains(&limit) => limit,
            _ => {
                return Err(Refusal::bad_request(
                    "invalid_limit",
                    "limit must be between 1 and 200",
                ));
            }
        },
    };
    let agent = query(&uri, "agent")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(AgentId::new);
    let decisions = app
        .shared(async |tx| intake::list_decisions(tx, agent.as_ref(), limit).await)
        .await?;
    Ok(Json(json!({ "decisions": decisions })))
}
