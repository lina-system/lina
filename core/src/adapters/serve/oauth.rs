use std::sync::Arc;

use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::middleware::map_response;
use axum::response::{Html, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::gate::Device;
use super::{App, AppState, JsonRes, Refusal, Res};
use crate::goals::{self, TodoId};
use crate::permissions::mcp_oauth::registration::registered;
use crate::permissions::mcp_oauth::relay::{
    CompleteFlowRequest, CompleteFlowResponse, RedirectMode, RelayError, SERVER_CALLBACK, SIGN_IN,
    StartFlowRequest, StartFlowResponse,
};
use crate::services::mcp::{self, Installation, NotEnded, Unlisted};

const DONE: &str = "/oauth/done";
const SIGNED_IN: &str = "<!doctype html><html lang=\"ko\"><meta charset=\"utf-8\">\
    <meta name=\"viewport\" content=\"width=device-width\"><title>LINA</title>\
    <p>로그인했습니다. 이 창을 닫고 LINA로 돌아가세요.</p></html>";

/// The pages the owner's browser opens during a sign-in: the link from chat, and where the provider sends it back. They
/// sit outside the token layer, because a browser sends no `X-Lina-Token`: the owner device and the flow's state admit it.
pub(super) fn page_routes() -> Router<Arc<App>> {
    Router::new()
        .route(&format!("{SIGN_IN}/{{registration_id}}"), get(sign_in))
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

/// Starts a sign-in to a connection saved in chat, for the owner device that opened its link, and sends the browser on
/// to the provider. The link works again after a refused or expired sign-in, because each visit starts a new flow.
async fn sign_in(
    State(app): AppState,
    device: Device,
    Path(registration_id): Path<String>,
) -> Res<Redirect> {
    let id = parse_id(&registration_id, "unknown_connection")?;
    let gone = || Refusal::not_found("unknown_connection", "This connection no longer exists.");
    // Row security shows a registration only to its own agent, which is the keeper of the card that approved it.
    let agent = app
        .shared(async |tx| goals::todo_keeper(tx, TodoId(id)).await)
        .await?
        .ok_or_else(gone)?;
    let key = app
        .scoped(&agent, async |tx| registered(tx, id).await)
        .await?
        .ok_or_else(gone)?;
    let req = StartFlowRequest {
        agent: key.agent,
        route: key.route,
        account: key.account,
        redirect_mode: Some(RedirectMode::Server),
    };
    let started = start(&app, &device, req).await?;
    Ok(Redirect::to(&started.authorize_url))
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

/// Runs an ending, a check or a revocation on a task of its own, so a page that is closed meanwhile does not leave a
/// route closed and its tokens on disk, or lose what came of a request.
async fn end(work: impl Future<Output = Result<Value, NotEnded>> + Send + 'static) -> JsonRes {
    tokio::spawn(work)
        .await
        .map_err(|error| {
            eprintln!("lina-core: an ending, check or revocation of MCP access failed: {error}");
            Refusal::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "access_not_ended",
                "This did not finish. Try again.",
            )
        })?
        .map(Json)
        .map_err(not_ended)
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/mcp/connections", get(connections))
        .route("/mcp/connections/impact", get(impact))
        .route("/mcp/connections/remove", post(remove))
        .route("/mcp/connections/disconnect", post(disconnect))
        .route("/mcp/ended/{id}/check", post(check))
        .route("/mcp/ended/{id}/revoke", post(revoke_ended))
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

async fn connections(State(app): AppState) -> JsonRes {
    let rt = runtime(&app)?;
    let listed = mcp::connections(rt, &app.services.store)
        .await
        .map_err(unlisted)?;
    let ended = mcp::ended(rt, &listed).map_err(unlisted)?;
    let rows: Vec<Value> = listed.into_iter().map(|one| one.row).collect();
    Ok(Json(json!({"connections": rows, "ended": ended})))
}

fn unlisted(why: Unlisted) -> Refusal {
    match why {
        Unlisted::Store(error) => Refusal::store(error),
        Unlisted::Unreadable(what) => Refusal::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "connections_unreadable",
            what,
        ),
    }
}

fn not_ended(why: NotEnded) -> Refusal {
    match why {
        NotEnded::Unknown => {
            Refusal::not_found("unknown_connection", "There is no such connection.")
        }
        NotEnded::Unlisted(why) => unlisted(why),
        NotEnded::UnknownEnding => Refusal::not_found(
            "unknown_ending",
            "There is no such ending, or the account was signed in again.",
        ),
        NotEnded::AccessGone => Refusal::conflict(
            "access_gone",
            "LINA no longer holds the old access, so it cannot use it.",
        ),
        NotEnded::SignedInAgain => Refusal::conflict(
            "signed_in_again",
            "A revocation could end another sign-in too. Nothing was sent.",
        ),
        NotEnded::NotOffered => Refusal::conflict(
            "not_offered",
            "The provider offers no revocation. End the consent on the provider's own page.",
        ),
        NotEnded::NotCleared(agents) => {
            let agents: Vec<String> = agents.into_iter().collect();
            Refusal::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "grant_not_cleared",
                format!(
                    "Access is closed, but the old tokens of these agents may still be on disk and could work after a \
                     restart: {}. Try again.",
                    agents.join(", ")
                ),
            )
        }
    }
}

async fn impact(State(app): AppState, _device: Device, uri: Uri) -> JsonRes {
    let route = super::query(&uri, "route")
        .ok_or_else(|| Refusal::bad_request("missing_route", "Name the server in `route`."))?;
    let (account, agent) = (super::query(&uri, "account"), super::query(&uri, "agent"));
    let rows = mcp::impact(
        runtime(&app)?,
        &app.services.store,
        &route,
        account.as_deref(),
        agent.as_deref(),
    )
    .await
    .map_err(not_ended)?;
    Ok(Json(json!({"connections": rows})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Removal {
    agent: String,
    route: String,
}

async fn remove(
    State(app): AppState,
    _device: Device,
    body: Result<Json<Removal>, JsonRejection>,
) -> JsonRes {
    let Json(Removal { agent, route }) = body.map_err(|_| bad_ending())?;
    let rt = Arc::clone(runtime(&app)?);
    end(async move {
        mcp::remove(
            &rt,
            &app.owner_store,
            &app.services.store,
            &agent,
            &route,
        )
        .await
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Disconnection {
    route: String,
    account: String,
}

async fn disconnect(
    State(app): AppState,
    _device: Device,
    body: Result<Json<Disconnection>, JsonRejection>,
) -> JsonRes {
    let Json(Disconnection { route, account }) = body.map_err(|_| bad_ending())?;
    let rt = Arc::clone(runtime(&app)?);
    end(async move { mcp::disconnect(&rt, &app.services.store, &route, &account).await }).await
}

async fn check(State(app): AppState, _device: Device, Path(id): Path<String>) -> JsonRes {
    let id = parse_id(&id, "unknown_ending")?;
    let rt = Arc::clone(runtime(&app)?);
    end(async move { mcp::check(&rt, id).await }).await
}

async fn revoke_ended(State(app): AppState, _device: Device, Path(id): Path<String>) -> JsonRes {
    let id = parse_id(&id, "unknown_ending")?;
    let rt = Arc::clone(runtime(&app)?);
    end(async move { mcp::revoke(&rt, id).await }).await
}

fn bad_ending() -> Refusal {
    Refusal::bad_request("invalid_connection_request", "Invalid connection request.")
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
    let started = start(&app, &device, req).await?;
    Ok(Json(serde_json::to_value(started).unwrap_or(Value::Null)))
}

async fn start(
    app: &App,
    device: &Device,
    req: StartFlowRequest,
) -> Result<StartFlowResponse, Refusal> {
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
    runtime(app)?
        .relay
        .start(&device.owner_identity(), req)
        .await
        .map_err(relay_err)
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
