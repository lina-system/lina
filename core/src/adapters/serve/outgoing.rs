//! Outgoing notification HTTP routes: `GET /outgoing/released`, `GET /outgoing/badge`, `POST /outgoing/seen`.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::Uri;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{App, AppState, JsonRes, Refusal, query};
use crate::outgoing::{self, clock::parse_rfc3339};

const DEFAULT_RELEASED_LIMIT: i64 = 100;
const MAX_RELEASED_LIMIT: i64 = 500;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/outgoing/released", get(released))
        .route("/outgoing/badge", get(badge))
        .route("/outgoing/seen", post(seen))
}

async fn released(State(app): AppState, uri: Uri) -> JsonRes {
    let after = match query(&uri, "after") {
        None => None,
        Some(raw) => Some(parse_rfc3339(&raw).ok_or_else(|| {
            Refusal::bad_request("invalid_after", "after must be an RFC 3339 timestamp")
        })?),
    };
    let after_id = match query(&uri, "after_id") {
        None => None,
        Some(raw) => Some(Uuid::parse_str(&raw).map_err(|_| {
            Refusal::bad_request("invalid_after_id", "after_id must be a valid UUID")
        })?),
    };
    let agent = query(&uri, "agent").filter(|a| !a.trim().is_empty());
    let limit = match query(&uri, "limit") {
        None => DEFAULT_RELEASED_LIMIT,
        Some(raw) => match raw.parse::<i64>() {
            Ok(n) if (1..=MAX_RELEASED_LIMIT).contains(&n) => n,
            _ => {
                return Err(Refusal::bad_request(
                    "invalid_limit",
                    "limit must be a whole number from 1 to 500",
                ));
            }
        },
    };
    let rows = app
        .shared(async |tx| {
            outgoing::released_since(tx, after, after_id, agent.as_deref(), limit).await
        })
        .await?;
    Ok(Json(json!({ "released": rows })))
}

async fn badge(State(app): AppState) -> JsonRes {
    let count = app
        .shared(async |tx| outgoing::open_now_badge_count(tx).await)
        .await?;
    Ok(Json(json!({ "count": count })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SeenRequest {
    item_kind: String,
    item_id: String,
}

async fn seen(State(app): AppState, body: Bytes) -> JsonRes {
    let Json(req) = Json::<SeenRequest>::from_bytes(&body).map_err(|_| {
        Refusal::bad_request("invalid_seen", "the body must have item_kind and item_id")
    })?;
    if req.item_kind.trim().is_empty() || req.item_id.trim().is_empty() {
        return Err(Refusal::bad_request(
            "invalid_seen",
            "item_kind and item_id must not be empty",
        ));
    }
    let dropped = app
        .shared(async |tx| outgoing::seen_for_items(tx, &req.item_kind, &[&req.item_id]).await)
        .await?;
    if dropped > 0 {
        app.services.store.notify();
    }
    Ok(Json(json!({ "ok": true, "dropped": dropped })))
}
