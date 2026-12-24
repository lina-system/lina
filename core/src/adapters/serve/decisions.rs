//! Read, undo, and approval-check routes for Permissions (`permissions.decisions`, `permissions.call_grants`).

use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{App, AppState, JsonRes, Refusal, gate::Device, query};
use crate::goals::{self, TodoId};
use crate::permissions::ask::grant::{self, GrantCheck, GrantRefusal};
use crate::permissions::ask::todo::{APPROVE, Key, Kind, REJECT, approval_binding};
use crate::permissions::decision::{self, Unundone};
use crate::permissions::keep;
use crate::store::{self, AgentId};

const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/decisions", get(list))
        .route("/decisions/{id}", get(one))
        .route("/decisions/{id}/undo", post(undo))
        .route("/approvals/check", post(check_approval))
}

fn invalid_filter() -> Refusal {
    Refusal::bad_request(
        "invalid_filter",
        "conversation must be a uuid, kind must be a known decision kind, and limit must be 1..=200",
    )
}

async fn list(State(app): AppState, uri: Uri) -> JsonRes {
    let agent = query(&uri, "agent").map(AgentId::new);
    let conversation = query(&uri, "conversation")
        .map(|v| v.parse::<Uuid>())
        .transpose()
        .map_err(|_| invalid_filter())?;
    let kind = query(&uri, "kind");
    if let Some(k) = kind.as_deref()
        && !decision::KINDS.contains(&k)
    {
        return Err(invalid_filter());
    }
    let limit = query(&uri, "limit")
        .map(|v| v.parse::<i64>())
        .transpose()
        .map_err(|_| invalid_filter())?
        .unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(invalid_filter());
    }
    let rows = match &agent {
        Some(agent) => {
            app.scoped(agent, async |tx| {
                decision::list(tx, Some(agent), conversation, kind.as_deref(), limit).await
            })
            .await?
        }
        None => {
            app.shared(async |tx| {
                decision::list(tx, None, conversation, kind.as_deref(), limit).await
            })
            .await?
        }
    };
    Ok(Json(json!({"decisions": rows})))
}

async fn one(State(app): AppState, Path(id): Path<String>) -> JsonRes {
    let unknown = || Refusal::not_found("unknown_decision", Unundone::Unknown.why());
    let id: i64 = id.parse().map_err(|_| unknown())?;
    app.shared(async |tx| decision::get(tx, id).await)
        .await?
        .map(Json)
        .ok_or_else(unknown)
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckBody {
    card_id: Uuid,
    answer_id: i64,
    action: String,
    target: String,
    revision: String,
    #[serde(default)]
    decision_id: Option<i64>,
    #[serde(default)]
    consume: bool,
}

fn refuse_check(refusal: GrantRefusal) -> Refusal {
    match refusal {
        GrantRefusal::Mismatch(msg) => Refusal::conflict("approval_mismatch", msg),
        GrantRefusal::Rejected => {
            Refusal::conflict("approval_rejected", "the approval request was declined")
        }
        GrantRefusal::Unauthenticated(msg) => {
            Refusal::new(StatusCode::FORBIDDEN, "not_owner_device", msg)
        }
        GrantRefusal::Stale(msg) => Refusal::conflict("approval_stale", msg),
        GrantRefusal::Revoked(msg) => Refusal::conflict("approval_revoked", msg),
        GrantRefusal::AlreadyUsed => Refusal::conflict(
            "approval_already_used",
            "the approval has already been used",
        ),
        GrantRefusal::Expired => {
            Refusal::conflict("approval_expired", "the approval request has expired")
        }
        GrantRefusal::DecisionWithdrawn => Refusal::conflict(
            "decision_withdrawn",
            "the decision referenced by this approval is no longer standing",
        ),
    }
}

async fn check_approval(
    State(app): AppState,
    device: Option<Device>,
    body: Json<CheckBody>,
) -> JsonRes {
    let req = body.0;
    if req.consume && device.is_none() {
        return Err(Refusal::new(
            StatusCode::FORBIDDEN,
            "not_owner_device",
            "Only an owner device can use up an approval.",
        ));
    }
    let owner = &app.owner;
    let result = app
        .shared(async |tx| {
            let Some(meta) = goals::approval_card_meta(tx, TodoId(req.card_id)).await? else {
                return Ok(Err(Refusal::not_found(
                    "unknown_approval",
                    "no approval card has this id",
                )));
            };
            let Some(Key::Question {
                kind: Kind::Approval,
                conversation,
                content_version,
                ..
            }) = meta.once_key.as_deref().and_then(Key::parse)
            else {
                return Ok(Err(Refusal::conflict(
                    "not_approval",
                    "the referenced item is not a conversation approval card",
                )));
            };
            if meta.state == "open" {
                let revoked = store::within(tx, &meta.keeper, async || {
                    grant::has_card_answer(tx, req.answer_id, req.card_id).await
                })
                .await?;
                return Ok(Err(if revoked {
                    Refusal::conflict(
                        "approval_revoked",
                        "the approval card was reopened and its earlier answer is revoked",
                    )
                } else {
                    Refusal::conflict(
                        "approval_pending",
                        "the approval request is still waiting for the owner's answer",
                    )
                }));
            }
            if meta.state != "done" || meta.ended_by.as_deref() != Some("person") {
                return Ok(Err(Refusal::conflict(
                    "approval_not_approved",
                    "the approval card was not approved by the owner",
                )));
            }
            if meta.answer.as_deref() == Some(REJECT) {
                return Ok(Err(Refusal::conflict(
                    "approval_rejected",
                    "the approval request was declined",
                )));
            }
            if meta.answer.as_deref() != Some(APPROVE) {
                return Ok(Err(Refusal::conflict(
                    "approval_not_approved",
                    "the approval card was not approved",
                )));
            }
            if meta.expired {
                return Ok(Err(Refusal::conflict(
                    "approval_expired",
                    "the approval request has expired",
                )));
            }
            let Some(binding) = approval_binding(meta.approval.as_ref(), meta.once_key.as_deref())
            else {
                return Ok(Err(Refusal::conflict(
                    "approval_mismatch",
                    "the approval card has no structured request binding",
                )));
            };
            if req.action != binding.action || req.target != binding.target {
                return Ok(Err(Refusal::conflict(
                    "approval_mismatch",
                    "the action or target does not match the approval card",
                )));
            }
            if req.revision != binding.revision {
                return Ok(Err(Refusal::conflict(
                    "approval_stale",
                    "the revision does not match the approval card",
                )));
            }
            if let Some(want) = req.decision_id
                && Some(want) != binding.decision_id
            {
                return Ok(Err(Refusal::conflict(
                    "approval_mismatch",
                    "the decision does not match the approval card",
                )));
            }
            let effective_decision = req.decision_id.or(binding.decision_id);
            let check = GrantCheck {
                agent: &meta.keeper,
                conversation,
                content_version: &content_version,
                card_id: req.card_id,
                summary: &meta.what,
                answer_id: req.answer_id,
                action: &binding.action,
                target: &binding.target,
                revision: &binding.revision,
                decision_id: effective_decision,
                consume: req.consume,
            };
            let checked = store::within(tx, &meta.keeper, async || {
                grant::check_and_take(
                    tx,
                    &check,
                    |login, device| owner.admits(login, device),
                    crate::talk::approval::turn_complete,
                )
                .await
            })
            .await?;
            match checked {
                Ok(ok) => Ok(Ok(json!({
                    "allowed": true,
                    "consumed": ok.consumed,
                    "card_id": req.card_id,
                    "answer_id": req.answer_id,
                    "action": binding.action,
                    "target": binding.target,
                    "revision": binding.revision,
                    "decision_id": effective_decision,
                    "allowed_decision_id": ok.allowed_decision_id,
                }))),
                Err(refusal) => Ok(Err(refuse_check(refusal))),
            }
        })
        .await??;
    Ok(Json(result))
}
