//! request_parts: tracks explicit remaining parts of owner requests in ordinary app conversations (lina#1627).

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Ctx, Needs, Step, ToolErr, Tools, arg_str, err, parse_args, refuse};
use crate::store::Transaction;
use crate::talk::request_parts::{
    self, Add, Cancel, Complete, Hold, LinkedKind, LinkedRef, MutateOutcome, PartError, Release,
    Replace, UpdateSource,
};

const BUDGET: usize = 4_000;

#[derive(Deserialize)]
struct Arguments {
    action: String,
    key: Option<String>,
    new_key: Option<String>,
    label: Option<String>,
    scope: Option<String>,
    source_ref: Option<String>,
    expected_revision: Option<i32>,
    message_uid: Option<String>,
    origin_message_uid: Option<String>,
    hold_reason: Option<String>,
    release_when: Option<String>,
    linked_kind: Option<LinkedKind>,
    linked_id: Option<String>,
    #[serde(default)]
    include_retired: bool,
}

fn part_err(e: PartError) -> ToolErr {
    match e {
        PartError::Store(e) => ToolErr::Store(e),
        PartError::Invalid(msg)
        | PartError::UnknownMessage(msg)
        | PartError::NotOwnerMessage(msg)
        | PartError::InvalidSource(msg)
        | PartError::UnknownPart(msg)
        | PartError::KeyInUse(msg) => ToolErr::Refusal(err(msg)),
        PartError::QuotedNotRequest => ToolErr::Refusal(err(
            "quoted or external-data text creates no new request part",
        )),
        PartError::Retired { key, state } => ToolErr::Refusal(json!({
            "error": "retired",
            "key": key,
            "state": state.as_str(),
        })),
        PartError::Held { key, hold_reason } => ToolErr::Refusal(json!({
            "error": "held",
            "key": key,
            "hold_reason": hold_reason,
        })),
        PartError::StaleRevision {
            key,
            expected,
            current,
            source_ref,
            scope,
        } => ToolErr::Refusal(json!({
            "error": "stale_revision",
            "key": key,
            "expected_revision": expected,
            "current_revision": current,
            "source_ref": source_ref,
            "scope": scope,
        })),
    }
}

async fn validate_linked(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    kind: Option<LinkedKind>,
    id: Option<&str>,
) -> Result<Option<LinkedRef>, ToolErr> {
    let (kind, id) = match (kind, id.map(str::trim).filter(|s| !s.is_empty())) {
        (None, None) => return Ok(None),
        (Some(k), Some(i)) => (k, i),
        _ => return refuse("linked_kind and linked_id must be provided together"),
    };
    let exists = match kind {
        LinkedKind::Goal => {
            let Ok(goal_id) = Uuid::parse_str(id) else {
                return refuse("linked goal id must be a UUID");
            };
            crate::goals::goal_belongs(tx, goal_id, &ctx.agent).await?
        }
        LinkedKind::Todo => {
            let Ok(todo_id) = Uuid::parse_str(id) else {
                return refuse("linked todo id must be a UUID");
            };
            crate::goals::todo_belongs(tx, todo_id, &ctx.agent).await?
        }
        LinkedKind::Question => {
            if request_parts::question_call_exists(tx, ctx.conv, id).await? {
                true
            } else if let Ok(todo_id) = Uuid::parse_str(id) {
                crate::goals::question_todo_in(tx, todo_id, ctx.conv).await?
            } else {
                false
            }
        }
        LinkedKind::Decision => {
            let Ok(decision_id) = id.parse::<i64>() else {
                return refuse("linked decision id must be an integer");
            };
            crate::goals::decision_belongs(tx, decision_id, &ctx.agent).await?
        }
    };
    if !exists {
        return refuse(format!(
            "no {} record '{}' belongs to this agent and conversation",
            kind.as_str(),
            id
        ));
    }
    Ok(Some(LinkedRef {
        kind,
        id: id.to_owned(),
    }))
}

fn outcome_json(action: &str, outcome: MutateOutcome) -> Value {
    match outcome {
        MutateOutcome::Updated(part) => json!({"action": action, "part": part}),
        MutateOutcome::AlreadyExists(part) => {
            json!({"action": action, "already_exists": true, "part": part})
        }
        MutateOutcome::Unchanged(part) => {
            json!({"action": action, "unchanged": true, "part": part})
        }
    }
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "request_parts",
        "Track explicit remaining parts of the person's own request in this ordinary conversation so partial replies, steering, compaction, or restarts never drop unresolved work or revive retired work. Do NOT create parts for status questions, casual remarks, thanks, or quoted/forwarded text. When a goal, to-do, question card, or decision already represents the obligation, pass linked_kind and linked_id instead of duplicating it. Keep adding (add), replacing (replace), updating a source (update_source), holding (hold), releasing (release), completing (complete, requires expected_revision matching the current revision), cancelling (cancel or cancel_all), and inspecting (list) separate. If a target is uncertain among multiple parts, do not guess or act: ask the person.",
        obj!({
            "action": {
                "type": "string",
                "enum": ["add", "update_source", "replace", "hold", "release", "complete", "cancel", "cancel_all", "list"],
                "description": "Operation to perform on explicit request parts"
            },
            "key": {"type": "string", "description": "Short unique token for the part in this conversation (no spaces or colons)"},
            "new_key": {"type": "string", "description": "For replace: the new token that replaces key while key stays retired"},
            "label": {"type": "string", "description": "For add/replace: concise description of the explicit request part"},
            "scope": {"type": "string", "description": "What this part covers and excludes"},
            "source_ref": {"type": "string", "description": "Current source reference (defaults to msg:<owner message uid> on add/replace)"},
            "expected_revision": {"type": "integer", "description": "Required on complete; optional optimistic check on update_source/replace/hold/release/cancel"},
            "message_uid": {"type": "string", "description": "Owner message uid authorizing this change (defaults to the latest live owner message of this turn)"},
            "origin_message_uid": {"type": "string", "description": "For cancel_all: cancel active parts created from this owner message (omit to cancel all active parts in this conversation)"},
            "hold_reason": {"type": "string", "description": "For hold: why this part is explicitly held"},
            "release_when": {"type": "string", "description": "For hold: optional condition that releases the hold"},
            "linked_kind": {"type": "string", "enum": ["goal", "todo", "question", "decision"], "description": "Existing record kind when that record already owns the obligation"},
            "linked_id": {"type": "string", "description": "Id of the existing goal, todo, question card, or decision"},
            "include_retired": {"type": "boolean", "description": "For list: include complete, replaced, and cancelled parts"}
        }, "action"),
        Step::Other,
        Some(BUDGET),
        |args| {
            let action = arg_str(args, "action");
            let key = arg_str(args, "key");
            if key.is_empty() {
                action.to_owned()
            } else {
                format!("{action} {key}")
            }
        },
        Ctx::new(needs),
        |ctx, args, _| async move {
            let a = parse_args::<Arguments>("request_parts", args)?;
            Ok(ctx
                .tx(async |tx| {
                    match a.action.as_str() {
                        "add" => {
                            let key = a.key.as_deref().ok_or_else(|| err("add requires key"))?;
                            let label = a
                                .label
                                .as_deref()
                                .ok_or_else(|| err("add requires label"))?;
                            let linked = validate_linked(
                                tx,
                                &ctx,
                                a.linked_kind,
                                a.linked_id.as_deref(),
                            )
                            .await?;
                            let out = request_parts::add(
                                tx,
                                ctx.conv,
                                ctx.turn,
                                Add {
                                    key,
                                    label,
                                    scope: a.scope.as_deref().unwrap_or(""),
                                    source_ref: a.source_ref.as_deref(),
                                    message_uid: a.message_uid.as_deref(),
                                    linked: linked.as_ref(),
                                },
                            )
                            .await
                            .map_err(part_err)?;
                            Ok(outcome_json("add", out))
                        }
                        "update_source" => {
                            let key = a
                                .key
                                .as_deref()
                                .ok_or_else(|| err("update_source requires key"))?;
                            let source_ref = a
                                .source_ref
                                .as_deref()
                                .ok_or_else(|| err("update_source requires source_ref"))?;
                            let out = request_parts::update_source(
                                tx,
                                ctx.conv,
                                ctx.turn,
                                UpdateSource {
                                    key,
                                    source_ref,
                                    scope: a.scope.as_deref(),
                                    expected_revision: a.expected_revision,
                                    message_uid: a.message_uid.as_deref(),
                                },
                            )
                            .await
                            .map_err(part_err)?;
                            Ok(outcome_json("update_source", out))
                        }
                        "replace" => {
                            let key =
                                a.key.as_deref().ok_or_else(|| err("replace requires key"))?;
                            let new_key = a
                                .new_key
                                .as_deref()
                                .ok_or_else(|| err("replace requires new_key"))?;
                            let label = a
                                .label
                                .as_deref()
                                .ok_or_else(|| err("replace requires label"))?;
                            let linked = validate_linked(
                                tx,
                                &ctx,
                                a.linked_kind,
                                a.linked_id.as_deref(),
                            )
                            .await?;
                            let (replaced, created) = request_parts::replace(
                                tx,
                                ctx.conv,
                                ctx.turn,
                                Replace {
                                    key,
                                    new_key,
                                    label,
                                    scope: a.scope.as_deref().unwrap_or(""),
                                    source_ref: a.source_ref.as_deref(),
                                    expected_revision: a.expected_revision,
                                    message_uid: a.message_uid.as_deref(),
                                    linked: linked.as_ref(),
                                },
                            )
                            .await
                            .map_err(part_err)?;
                            Ok(json!({
                                "action": "replace",
                                "replaced": replaced,
                                "part": created,
                            }))
                        }
                        "hold" => {
                            let key = a.key.as_deref().ok_or_else(|| err("hold requires key"))?;
                            let hold_reason = a
                                .hold_reason
                                .as_deref()
                                .ok_or_else(|| err("hold requires hold_reason"))?;
                            let out = request_parts::hold(
                                tx,
                                ctx.conv,
                                ctx.turn,
                                Hold {
                                    key,
                                    hold_reason,
                                    release_when: a.release_when.as_deref(),
                                    expected_revision: a.expected_revision,
                                    message_uid: a.message_uid.as_deref(),
                                },
                            )
                            .await
                            .map_err(part_err)?;
                            Ok(outcome_json("hold", out))
                        }
                        "release" => {
                            let key =
                                a.key.as_deref().ok_or_else(|| err("release requires key"))?;
                            let out = request_parts::release(
                                tx,
                                ctx.conv,
                                ctx.turn,
                                Release {
                                    key,
                                    expected_revision: a.expected_revision,
                                    message_uid: a.message_uid.as_deref(),
                                },
                            )
                            .await
                            .map_err(part_err)?;
                            Ok(outcome_json("release", out))
                        }
                        "complete" => {
                            let key = a
                                .key
                                .as_deref()
                                .ok_or_else(|| err("complete requires key"))?;
                            let expected_revision = a
                                .expected_revision
                                .ok_or_else(|| err("complete requires expected_revision"))?;
                            let part = request_parts::complete(
                                tx,
                                ctx.conv,
                                ctx.turn,
                                Complete {
                                    key,
                                    expected_revision,
                                    message_uid: a.message_uid.as_deref(),
                                },
                            )
                            .await
                            .map_err(part_err)?;
                            Ok(json!({"action": "complete", "part": part}))
                        }
                        "cancel" => {
                            let key =
                                a.key.as_deref().ok_or_else(|| err("cancel requires key"))?;
                            let out = request_parts::cancel(
                                tx,
                                ctx.conv,
                                ctx.turn,
                                Cancel {
                                    key,
                                    expected_revision: a.expected_revision,
                                    message_uid: a.message_uid.as_deref(),
                                },
                            )
                            .await
                            .map_err(part_err)?;
                            Ok(outcome_json("cancel", out))
                        }
                        "cancel_all" => {
                            let cancelled = request_parts::cancel_all(
                                tx,
                                ctx.conv,
                                ctx.turn,
                                a.origin_message_uid.as_deref(),
                                a.message_uid.as_deref(),
                            )
                            .await
                            .map_err(part_err)?;
                            Ok(json!({"action": "cancel_all", "cancelled": cancelled}))
                        }
                        "list" => {
                            let parts =
                                request_parts::list(tx, ctx.conv, a.include_retired)
                                    .await?;
                            Ok(json!({"action": "list", "parts": parts}))
                        }
                        other => refuse(format!("unknown request_parts action '{other}'")),
                    }
                })
                .await)
        },
    );
}
