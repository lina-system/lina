//! Owner-authorized selective skill copy on explicit area transfer (`POST /goals/skills/transfer`).

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::gate::Device;
use super::{App, AppState, Refusal, Res};
use crate::goals::agent_skills::{self, Error as SkillError, SourceGrantCheck, TransferRequest};
use crate::views::FileRef;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/goals/skills/transfer", post(transfer_skills))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantCheckBody {
    file: FileRef,
    born: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TransferBody {
    from_agent: String,
    to_agent: String,
    area: String,
    scope: Option<String>,
    skill_ids: Vec<Uuid>,
    #[serde(default)]
    required_source_grants: Vec<GrantCheckBody>,
}

fn invalid_transfer(message: impl Into<String>) -> Refusal {
    Refusal::bad_request("invalid_skill_transfer", message)
}

async fn transfer_skills(State(app): AppState, _device: Device, body: Bytes) -> Res {
    let Json(input) = Json::<TransferBody>::from_bytes(&body).map_err(|_| {
        invalid_transfer("body must name from_agent, to_agent, area, and skill_ids")
    })?;
    let grant_checks: Vec<SourceGrantCheck> = input
        .required_source_grants
        .into_iter()
        .map(|g| SourceGrantCheck {
            file: g.file,
            born: g.born,
        })
        .collect();
    let req = TransferRequest {
        from_agent: &input.from_agent,
        to_agent: &input.to_agent,
        area: &input.area,
        scope: input.scope.as_deref(),
        selected_skill_ids: &input.skill_ids,
        required_source_grants: &grant_checks,
    };
    let mut client = app.owner_store.client().await.map_err(Refusal::store)?;
    match agent_skills::transfer_selected_skills(&mut client, &req).await {
        Ok(transferred) => {
            app.services.store.notify();
            let items: Vec<_> = transferred
                .into_iter()
                .map(|s| {
                    json!({
                        "new_skill_id": s.new_skill_id,
                        "name": s.name,
                        "source_skill_id": s.source_skill_id,
                        "source_version": s.source_version,
                        "source_content_hash": s.source_content_hash,
                    })
                })
                .collect();
            Ok(Json(json!({ "transferred": items })).into_response())
        }
        Err(err @ SkillError::SourceGrantMissing { .. }) => Err(Refusal::new(
            StatusCode::FORBIDDEN,
            "source_grant_missing",
            err.to_string(),
        )),
        Err(SkillError::Store(err)) => Err(Refusal::store(err)),
        Err(SkillError::Postgres(err)) => Err(Refusal::store(err.into())),
        Err(err) => Err(invalid_transfer(err.to_string())),
    }
}
