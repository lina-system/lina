use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::middleware::map_response;
use axum::response::{Html, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use uuid::Uuid;

use super::gate::Device;
use super::{App, AppState, JsonRes, Refusal, Res};
use crate::permissions::mcp_oauth::relay::{
    CompleteFlowRequest, CompleteFlowResponse, RelayError, SERVER_CALLBACK, StartFlowRequest,
};
use crate::services::mcp::Installation;

const DONE: &str = "/oauth/done";
const SIGNED_IN: &str = "<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\">\
    <meta name=\"viewport\" content=\"width=device-width\"><title>LINA</title>\
    <p>로그인했습니다. 이 창을 닫고 LINA로 돌아가세요.</p></html>";

/// The pages a provider sends the owner's browser back to. They sit outside the token layer, because that request
/// carries no `X-Lina-Token`: the owner device and the flow's state admit it.
pub(super) fn page_routes() -> Router<Arc<App>> {
    Router::new()
        .route(SERVER_CALLBACK, get(callback))
        .route(DONE, get(async || Html(SIGNED_IN)))
        .layer(map_response(unkept))
}

/// Keeps an address that holds a code out of caches and `Referer`.
async fn unkept(mut res: Response) -> Response {
    let headers = res.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

/// Redirects to a page without a query, so the browser's history does not keep the code.
async fn callback(State(app): AppState, device: Device, uri: Uri) -> Res<Redirect> {
    let relay = Arc::clone(&runtime(&app)?.relay);
    finish(async move {
        let query = uri.query().unwrap_or_default();
        relay
            .complete_by_state(&device.owner_identity(), query)
            .await
    })
    .await?;
    Ok(Redirect::to(DONE))
}

/// Runs a completion on a task of its own. A reloaded or closed page drops its request, and the code it brought is
/// already spent: the exchange must still end the flow.
async fn finish(
    completion: impl Future<Output = Result<CompleteFlowResponse, RelayError>> + Send + 'static,
) -> Res<CompleteFlowResponse> {
    tokio::spawn(completion)
        .await
        .map_err(|error| {
            eprintln!("lina-core: MCP sign-in completion failed: {error}");
            Refusal::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "oauth_completion_failed",
                "The sign-in did not finish.",
            )
        })?
        .map_err(relay_err)
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/oauth/flows", post(start_flow))
        .route("/oauth/flows/{flow_id}", get(flow_status))
        .route("/oauth/flows/{flow_id}/complete", post(complete_flow))
        .route("/oauth/flows/{flow_id}/cancel", post(cancel_flow))
        .route("/oauth/grants/{grant_id}/revoke", post(revoke_grant))
}

fn runtime(app: &App) -> Result<&Arc<crate::permissions::mcp_oauth::McpOAuthRuntime>, Refusal> {
    app.services
        .mcp_oauth
        .as_ref()
        .ok_or_else(|| Refusal::unavailable("oauth_unavailable", "MCP OAuth runtime is not active"))
}

fn relay_err(err: RelayError) -> Refusal {
    let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_REQUEST);
    Refusal::new(status, err.code, err.message)
}

fn bad_json(_rejection: &JsonRejection) -> Refusal {
    Refusal::bad_request("invalid_oauth_request", "Invalid sign-in request.")
}

fn parse_id(raw: &str, code: &'static str) -> Result<Uuid, Refusal> {
    Uuid::parse_str(raw).map_err(|_| Refusal::not_found(code, "invalid identifier"))
}

async fn start_flow(
    State(app): AppState,
    device: Device,
    body: Result<Json<StartFlowRequest>, JsonRejection>,
) -> JsonRes {
    let Json(req) = body.map_err(|e| bad_json(&e))?;
    let rt = runtime(&app)?;
    let agent = crate::store::AgentId::new(&req.agent);
    let allowed = app
        .scoped(&agent, async |tx| {
            Ok(tx
                .query_opt(
                    "SELECT 1 FROM world.agents WHERE agent_id=$1 AND $2=ANY(mcp_servers)",
                    &[&req.agent, &req.route],
                )
                .await?
                .is_some())
        })
        .await?;
    if !allowed {
        return Err(Refusal::bad_request(
            "unknown_route",
            "This agent does not have this server.",
        ));
    }
    let started = rt
        .relay
        .start(&device.owner_identity(), req)
        .await
        .map_err(relay_err)?;
    Ok(Json(serde_json::to_value(started).unwrap_or(Value::Null)))
}

async fn flow_status(State(app): AppState, device: Device, Path(flow_id): Path<String>) -> JsonRes {
    let id = parse_id(&flow_id, "unknown_flow")?;
    let rt = runtime(&app)?;
    let status = rt
        .relay
        .status(&device.owner_identity(), id)
        .map_err(relay_err)?;
    Ok(Json(serde_json::to_value(status).unwrap_or(Value::Null)))
}

async fn complete_flow(
    State(app): AppState,
    device: Device,
    Path(flow_id): Path<String>,
    body: Result<Json<CompleteFlowRequest>, JsonRejection>,
) -> JsonRes {
    let id = parse_id(&flow_id, "unknown_flow")?;
    let Json(req) = body.map_err(|e| bad_json(&e))?;
    let relay = Arc::clone(&runtime(&app)?.relay);
    let completed =
        finish(async move { relay.complete(&device.owner_identity(), id, req).await }).await?;
    Ok(Json(serde_json::to_value(completed).unwrap_or(Value::Null)))
}

async fn cancel_flow(State(app): AppState, device: Device, Path(flow_id): Path<String>) -> JsonRes {
    let id = parse_id(&flow_id, "unknown_flow")?;
    let rt = runtime(&app)?;
    let cancelled = rt
        .relay
        .cancel(&device.owner_identity(), id)
        .map_err(relay_err)?;
    Ok(Json(serde_json::to_value(cancelled).unwrap_or(Value::Null)))
}

async fn revoke_grant(
    State(app): AppState,
    _device: Device,
    Path(grant_id): Path<String>,
) -> JsonRes {
    let id = parse_id(&grant_id, "unknown_grant")?;
    let rt = runtime(&app)?;
    let revoked = rt.proxy.revoke_grant(id).await.map_err(|e| {
        Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "grant_revoke_failed",
            e.to_string(),
        )
    })?;
    Ok(Json(json!({"grant_id": id, "revoked": revoked})))
}

pub(super) async fn install(
    app: &App,
    agent: &crate::store::AgentId,
    approval: Uuid,
    answer: i64,
    client: crate::talk::input::Client,
    data: Value,
) -> Result<Installation, Refusal> {
    let registration: crate::permissions::mcp_oauth::registration::Registration =
        serde_json::from_value(data).map_err(|_| {
            Refusal::conflict("connection_changed", "The connection request changed.")
        })?;
    let outcome = registration
        .install(
            runtime(app)?,
            &app.owner_store,
            agent,
            approval,
            answer,
            client,
        )
        .await
        .map_err(|message| Refusal::conflict("connection_not_saved", message))?;
    app.services.store.notify();
    Ok(outcome)
}
