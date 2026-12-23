//! The person's read of what their agents proposed for the information feed (`crate::memory::feed`), and their choices
//! for it.

mod preferences;

use std::sync::Arc;

use axum::extract::State;
use axum::http::Uri;
use axum::routing::get;
use axum::{Json, Router};

use super::{App, AppState, JsonRes, Refusal, gate::Device, query};
use crate::memory::feed::{self, Listed};

const DEFAULT_LIMIT: u16 = 50;
const MAX_LIMIT: u16 = 200;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/feed/contributions", get(contributions))
        .merge(preferences::routes())
}

fn invalid_page() -> Refusal {
    Refusal::bad_request(
        "invalid_page",
        "before must be a contribution's id, and limit must be 1..=200",
    )
}

async fn contributions(State(app): AppState, _device: Device, uri: Uri) -> JsonRes<Listed> {
    let before = query(&uri, "before")
        .map(|v| v.parse::<i64>())
        .transpose()
        .map_err(|_| invalid_page())?;
    let limit = query(&uri, "limit")
        .map(|v| v.parse::<u16>())
        .transpose()
        .map_err(|_| invalid_page())?
        .unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(invalid_page());
    }
    app.shared(async |tx| feed::owner_contributions(tx, before, limit).await)
        .await
        .map(Json)
}
