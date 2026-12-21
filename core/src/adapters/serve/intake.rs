//! Unified intake HTTP endpoints (`POST /api/lina/intake`, `GET /api/lina/intake/decisions`) (lina#58).

use std::sync::Arc;

use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{StatusCode, Uri};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{App, AppState, JsonRes, Refusal, query};
use crate::intake::{self, IntakeConfig, IntakeDecision, IntakeError, IntakeRequest};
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

/// Runs intake classification outside `app.waiting` so slow model calls never block unrelated
/// agents, then acquires `app.waiting` only across DB admission and `push_quiet` inside a
/// detached task so queue order matches persisted `seq` and client disconnects cannot drop a turn.
async fn receive_and_schedule(
    app: &Arc<App>,
    request: IntakeRequest,
    config: IntakeConfig,
    owner_turn_id: Option<Uuid>,
    owner_device: bool,
) -> Result<IntakeDecision, Refusal> {
    let app = Arc::clone(app);
    tokio::spawn(async move {
        let model = config.model_enabled.then_some(&app.services.model);
        let prepared = match owner_turn_id {
            Some(turn_id) => {
                intake::prepare_for_owner_chat(
                    &app.services.store,
                    &request,
                    &config,
                    model,
                    turn_id,
                    owner_device,
                )
                .await
            }
            None => intake::prepare_for_http(&app.services.store, &request, &config, model).await,
        }
        .map_err(refusal)?;
        match prepared {
            intake::PreparedIntake::Done(decision) => Ok(*decision),
            intake::PreparedIntake::PendingCommit(mut pending) => {
                if let Some(change) = pending.take_standing_change() {
                    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
                    let req = crate::world::responsibilities::SetRequest {
                        area: &change.area,
                        scope: Some(&change.scope),
                        label: None,
                        keywords: None,
                        agent_id: &change.agent,
                        make_default: Some(true),
                    };
                    match crate::world::responsibilities::assign(&mut client, &req).await {
                        Ok(_) => app.services.store.notify(),
                        Err(crate::world::responsibilities::SetError::Fault(
                            crate::world::responsibilities::Fault::UnknownAgent(id),
                        )) => return Err(Refusal::unknown_agent(&AgentId::new(id))),
                        Err(crate::world::responsibilities::SetError::Fault(fault)) => {
                            return Err(Refusal::bad_request(
                                "invalid_responsibility",
                                format!("{}: {fault}", fault.field()),
                            ));
                        }
                        Err(crate::world::responsibilities::SetError::Postgres(error)) => {
                            return Err(Refusal::store(error.into()));
                        }
                    }
                }
                let mut waiting = app.waiting.lock().await;
                let received = intake::commit_prepared(&app.services.store, *pending)
                    .await
                    .map_err(refusal)?;
                if let Some(turn) = received.queued_turn {
                    super::talk::push_quiet(&app, &mut waiting, turn);
                }
                Ok(received.decision)
            }
        }
    })
    .await
    .map_err(|error| {
        eprintln!("lina-core: intake admission failed: {error}");
        Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "intake_admission_failed",
            "intake admission failed",
        )
    })?
}

pub(super) async fn receive_for_owner_chat(
    app: &Arc<App>,
    request: IntakeRequest,
    config: IntakeConfig,
    owner_turn_id: Uuid,
    owner_device: bool,
) -> Result<IntakeDecision, Refusal> {
    receive_and_schedule(app, request, config, Some(owner_turn_id), owner_device).await
}

async fn submit(
    State(app): AppState,
    body: Result<Json<IntakeRequest>, JsonRejection>,
) -> JsonRes<IntakeDecision> {
    let Json(request) = body.map_err(|_| {
        Refusal::bad_request("invalid_intake_body", "intake request body is invalid")
    })?;
    let config = app.shared(async |tx| intake::load_config(tx).await).await?;
    let decision = receive_and_schedule(&app, request, config, None, false).await?;
    Ok(Json(decision))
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
