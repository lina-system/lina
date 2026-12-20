//! Undo of a decision Permissions made without asking (crate::permissions::decision), from its row, by the owner.

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::routing::post;
use serde_json::json;

use super::{App, AppState, JsonRes, Refusal, gate::Device};
use crate::permissions::decision::{self, Unundone};
use crate::permissions::keep;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/decisions/{id}/undo", post(undo))
}

async fn undo(State(app): AppState, _device: Device, Path(id): Path<String>) -> JsonRes {
    let unknown = || Refusal::not_found("unknown_decision", Unundone::Unknown.why());
    let id: i64 = id.parse().map_err(|_| unknown())?;
    let kept = app.services.home.join(keep::FOLDER);
    match decision::undo(&app.services.store, &kept, id)
        .await
        .map_err(Refusal::store)?
    {
        Ok(by) => Ok(Json(json!({"decision": id, "undone_by": by}))),
        Err(Unundone::Unknown) => Err(unknown()),
        Err(why) => Err(Refusal::conflict("not_undone", why.why())),
    }
}
