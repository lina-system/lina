//! Unified intake HTTP endpoints (`POST /api/lina/intake`, `GET /api/lina/intake/decisions`) (lina#58).

use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Query, State};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{App, AppState, JsonRes, Refusal};
use crate::intake::{self, IntakeDecision, IntakeError, IntakeRequest};
use crate::store::AgentId;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/intake", post(submit))
        .route("/intake/decisions", get(list))
}

#[derive(Deserialize)]
struct ListQuery {
    agent: Option<String>,
    limit: Option<i64>,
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
    let decision = intake::receive_with_model(&app.services.store, &request, &config, model)
        .await
        .map_err(|err| match err {
            IntakeError::Invalid(msg) => Refusal::bad_request("invalid_intake", msg),
            IntakeError::UnknownAgent(agent) => {
                Refusal::not_found("unknown_agent", format!("unknown agent {agent}"))
            }
            IntakeError::GroundsInvalid(msg) => Refusal::conflict("grounds_invalid", msg),
            IntakeError::Store(e) => Refusal::store(e),
        })?;
    Ok(Json(decision))
}

async fn list(State(app): AppState, Query(params): Query<ListQuery>) -> JsonRes<Value> {
    let limit = params.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(Refusal::bad_request(
            "invalid_limit",
            "limit must be between 1 and 200",
        ));
    }
    let agent = params
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(AgentId::new);
    let decisions = app
        .shared(async |tx| intake::list_decisions(tx, agent.as_ref(), limit).await)
        .await?;
    Ok(Json(json!({ "decisions": decisions })))
}
