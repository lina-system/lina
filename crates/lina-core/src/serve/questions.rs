//! The app's answers to the questions the core asks the person (crate::ask): the pending approvals, the decision on
//! one, and the answer to a clarify question.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{App, Refusal};
use crate::ask::Undecided;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    decision: Choice,
    content_version: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Choice {
    Approve,
    Reject,
}

#[derive(Deserialize)]
struct Answer {
    answer: String,
}

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/approvals", get(approvals))
        .route("/approvals/{request_id}", post(decide))
        .route("/clarify/{request_id}", post(answer))
}

async fn approvals(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({"approvals": app.services.questions.approvals(), "biometric": false}))
}

/// Answers a pending approval when the person saw the request as it stands.
async fn decide(
    State(app): State<Arc<App>>,
    Path(request_id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, Refusal> {
    let Ok(Json(Decision {
        decision,
        content_version,
    })) = Json::from_bytes(&body)
    else {
        return Err(Refusal::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_decision",
            r#"the body must be {"decision": "approve" or "reject", "content_version": "<hex>"}"#,
        ));
    };
    let approved = matches!(decision, Choice::Approve);
    let run_id = app
        .services
        .questions
        .decide(&request_id, &content_version, approved)
        .map_err(|undecided| match undecided {
            Undecided::NotPending => Refusal::new(
                StatusCode::NOT_FOUND,
                "approval_not_pending",
                "no approval with this id is pending",
            ),
            Undecided::Changed => Refusal::new(
                StatusCode::CONFLICT,
                "approval_request_changed",
                "the pending request is not the one this decision was made on",
            ),
        })?;
    let choice = if approved { "once" } else { "deny" };
    Ok(Json(
        json!({"request_id": request_id, "run_id": run_id, "choice": choice, "resolved": 1}),
    ))
}

/// Answers a pending clarify question.
async fn answer(
    State(app): State<Arc<App>>,
    Path(request_id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, Refusal> {
    let Ok(Json(Answer { answer })) = Json::from_bytes(&body) else {
        return Err(Refusal::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_answer",
            r#"the body must be {"answer": "<text>"}"#,
        ));
    };
    if !app.services.questions.answer(&request_id, answer) {
        return Err(Refusal::new(
            StatusCode::NOT_FOUND,
            "clarify_not_pending",
            "no clarify question with this id is pending",
        ));
    }
    Ok(Json(json!({"request_id": request_id, "resolved": 1})))
}
