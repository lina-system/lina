//! The work view's reads: the agents, the list of items and one item. Each answers with an ETag, so a view that reads
//! again on every event gets a 304 when nothing it shows changed.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::num::NonZeroU32;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{App, Refusal, query};
use crate::store::AgentId;
use crate::work::{self, Filter};

/// How many finished items a list holds when it names no `limit`.
const FINISHED: i64 = 50;

pub(super) async fn agents(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let agents = app
        .store
        .shared(async |transaction| work::agents(transaction).await)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &json!({"agents": agents})))
}

pub(super) async fn list(
    State(app): State<Arc<App>>,
    uri: Uri,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let agent = query(&uri, "agent").map(AgentId::new);
    let conversation = query(&uri, "conversation")
        .map(|value| value.parse::<Uuid>())
        .transpose()
        .map_err(|_| Refusal::InvalidFilter)?;
    // A limit below 1 is refused here, not by the store as an error.
    let limit = query(&uri, "limit")
        .map(|value| value.parse::<NonZeroU32>())
        .transpose()
        .map_err(|_| Refusal::InvalidFilter)?
        .map_or(FINISHED, |limit| i64::from(limit.get()));
    let filter = Filter {
        on_person: query(&uri, "on_person").as_deref() == Some("true"),
        agent: agent.as_ref(),
        conversation,
        finished: (query(&uri, "final").as_deref() == Some("true")).then_some(limit),
    };
    let items = app
        .store
        .shared(async |transaction| work::items(transaction, &filter).await)
        .await
        .map_err(Refusal::store)?;
    Ok(tagged(&headers, &json!({"items": items})))
}

pub(super) async fn one(
    State(app): State<Arc<App>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let id = Uuid::parse_str(&id).map_err(|_| Refusal::UnknownItem)?;
    let item = app
        .store
        .shared(async |transaction| work::item(transaction, id).await)
        .await
        .map_err(Refusal::store)?
        .ok_or(Refusal::UnknownItem)?;
    Ok(tagged(&headers, &json!(item)))
}

/// The body with its ETag, or 304 with no body when the request already holds that ETag.
fn tagged(headers: &HeaderMap, body: &Value) -> Response {
    let body = body.to_string();
    let mut hasher = DefaultHasher::new();
    body.hash(&mut hasher);
    let etag = format!("\"{:016x}\"", hasher.finish());
    if headers
        .get(header::IF_NONE_MATCH)
        .is_some_and(|held| held.as_bytes() == etag.as_bytes())
    {
        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag)]).into_response();
    }
    (
        [
            (header::CONTENT_TYPE, "application/json".to_owned()),
            (header::ETAG, etag),
        ],
        body,
    )
        .into_response()
}
