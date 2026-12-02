//! Questions to the person through the app: a call that needs approval or an answer asks before it runs and waits,
//! with no time limit, until the app answers on the routes here or the wait is dropped. The pending questions of the
//! whole core live in memory, in asked order.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::frames::Frame;
use crate::redact;
use crate::tools::guard::canonical;
use crate::turn::{Turn, send};

/// The last second of the year 9999 as a Unix time: the contract requires an expiry, and the wait has no limit.
const NEVER: f64 = 253_402_300_799.0;

const WITHDRAWN: &str =
    "only its own wait withdraws a question, and an answer is sent as its question is taken";

/// The question a call puts to the person before it runs.
#[cfg_attr(
    not(feature = "test-tools"),
    expect(
        dead_code,
        reason = "no tool of the table asks yet; the probe of the tests does"
    )
)]
pub enum Question {
    /// May the call run? The answer is bound to the call's name and arguments.
    Approval { target: String, summary: String },
    /// A question in words with the choices offered; no choices for a free-form answer.
    Clarify {
        question: String,
        choices: Vec<String>,
    },
}

/// What the app is shown of a pending approval: the data of its approval.request frame and its item in the list.
#[derive(Clone, Serialize)]
pub struct Approval {
    agent: String,
    request_id: String,
    target: String,
    action_summary: String,
    content_version: String,
    expires_at: f64,
    state: &'static str,
}

/// A pending question with the sender of its answer.
enum Waiting {
    Approval {
        shown: Approval,
        run_id: String,
        answer: oneshot::Sender<bool>,
    },
    Clarify {
        answer: oneshot::Sender<String>,
    },
}

/// The pending questions of the whole core by request id, in asked order. The lock is never held across an await.
#[derive(Default)]
pub struct Questions {
    pending: Mutex<Vec<(String, Waiting)>>,
}

/// Withdraws its question when its wait ends or is dropped, so a stopped turn leaves nothing listed and a late answer
/// finds nothing.
struct Withdraw<'a> {
    questions: &'a Questions,
    request_id: String,
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        self.questions
            .pending()
            .retain(|(id, _)| *id != self.request_id);
    }
}

impl Questions {
    /// Asks the person whether the call may run and waits for the answer: true when they approved it.
    pub async fn approval(
        &self,
        turn: &Turn,
        name: &str,
        arguments: &Value,
        target: &str,
        summary: &str,
        frames: &UnboundedSender<Frame>,
    ) -> bool {
        let digest = Sha256::digest(canonical(&json!({"name": name, "args": arguments})));
        let shown = Approval {
            agent: turn.agent.as_str().to_owned(),
            request_id: Uuid::new_v4().simple().to_string(),
            target: redact::file_content(target, true),
            action_summary: redact::file_content(summary, true),
            content_version: digest.iter().map(|byte| format!("{byte:02x}")).collect(),
            expires_at: NEVER,
            state: "pending",
        };
        let (answer, answered) = oneshot::channel();
        let _withdraw = self.ask(
            shown.request_id.clone(),
            Waiting::Approval {
                shown: shown.clone(),
                run_id: turn.id.to_string(),
                answer,
            },
        );
        send(frames, Frame::ApprovalRequest(shown));
        answered.await.expect(WITHDRAWN)
    }

    /// Asks the person a question and waits for their answer.
    pub async fn clarify(
        &self,
        question: String,
        choices: Vec<String>,
        frames: &UnboundedSender<Frame>,
    ) -> String {
        let request_id = Uuid::new_v4().simple().to_string();
        let (answer, answered) = oneshot::channel();
        let _withdraw = self.ask(request_id.clone(), Waiting::Clarify { answer });
        send(
            frames,
            Frame::ClarifyRequest {
                request_id,
                question,
                choices,
            },
        );
        answered.await.expect(WITHDRAWN)
    }

    /// Lists a question until the returned guard drops.
    fn ask(&self, request_id: String, waiting: Waiting) -> Withdraw<'_> {
        self.pending().push((request_id.clone(), waiting));
        Withdraw {
            questions: self,
            request_id,
        }
    }

    fn pending(&self) -> MutexGuard<'_, Vec<(String, Waiting)>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The app's routes for the pending questions, under the prefix of the app's paths, with their state applied so they
/// merge into any router.
pub fn routes<S: Clone + Send + Sync + 'static>(questions: Arc<Questions>) -> Router<S> {
    Router::new()
        .route("/approvals", get(approvals))
        .route("/approvals/{request_id}", post(decide))
        .route("/clarify/{request_id}", post(answer))
        .with_state(questions)
}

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

async fn approvals(State(questions): State<Arc<Questions>>) -> Json<Value> {
    let approvals: Vec<Approval> = questions
        .pending()
        .iter()
        .filter_map(|(_, waiting)| match waiting {
            Waiting::Approval { shown, .. } => Some(shown.clone()),
            Waiting::Clarify { .. } => None,
        })
        .collect();
    Json(json!({"approvals": approvals, "biometric": false}))
}

/// Answers a pending approval when the person saw the request as it stands.
async fn decide(
    State(questions): State<Arc<Questions>>,
    Path(request_id): Path<String>,
    body: Bytes,
) -> Response {
    let Ok(Json(Decision {
        decision,
        content_version,
    })) = Json::from_bytes(&body)
    else {
        return refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_decision",
            r#"the body must be {"decision": "approve" or "reject", "content_version": "<hex>"}"#,
        );
    };
    let mut pending = questions.pending();
    let found = pending
        .iter()
        .enumerate()
        .find_map(|(index, (id, waiting))| match waiting {
            Waiting::Approval { shown, .. } if *id == request_id => Some((index, shown)),
            _ => None,
        });
    let Some((index, shown)) = found else {
        return refusal(
            StatusCode::NOT_FOUND,
            "approval_not_pending",
            "no approval with this id is pending",
        );
    };
    if shown.content_version != content_version {
        return refusal(
            StatusCode::CONFLICT,
            "approval_request_changed",
            "the pending request is not the one this decision was made on",
        );
    }
    let (_, Waiting::Approval { run_id, answer, .. }) = pending.remove(index) else {
        unreachable!("the question at the index is the approval just found");
    };
    let approved = matches!(decision, Choice::Approve);
    // A wait dropped while this held the lock hears nothing; its turn has ended.
    let _ = answer.send(approved);
    let choice = if approved { "once" } else { "deny" };
    Json(json!({"request_id": request_id, "run_id": run_id, "choice": choice, "resolved": 1}))
        .into_response()
}

/// Answers a pending clarify question.
async fn answer(
    State(questions): State<Arc<Questions>>,
    Path(request_id): Path<String>,
    body: Bytes,
) -> Response {
    let Ok(Json(Answer { answer: text })) = Json::from_bytes(&body) else {
        return refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_answer",
            r#"the body must be {"answer": "<text>"}"#,
        );
    };
    let mut pending = questions.pending();
    let found = pending
        .iter()
        .position(|(id, waiting)| *id == request_id && matches!(waiting, Waiting::Clarify { .. }));
    let Some(index) = found else {
        return refusal(
            StatusCode::NOT_FOUND,
            "clarify_not_pending",
            "no clarify question with this id is pending",
        );
    };
    let (_, Waiting::Clarify { answer }) = pending.remove(index) else {
        unreachable!("the question at the index is the clarify question just found");
    };
    // A wait dropped while this held the lock hears nothing; its turn has ended.
    let _ = answer.send(text);
    Json(json!({"request_id": request_id, "resolved": 1})).into_response()
}

/// An error in the core's `{"error": {"code", "message"}}` shape.
fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message}})),
    )
        .into_response()
}
