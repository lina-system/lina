//! Forge reads and owner decisions. Only the core moves the target (`crate::forge::pulls`).

use std::sync::Arc;

use super::gate::Device;
use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::routing::{get, post};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::desk::{areas, desk_repo, forge, hex_commit, refused};
use super::{AppState, JsonRes, Refusal, items, parse_uuid};
use crate::goals::{
    self, ForgeFinding, IssueEdit, Item, Merge, Merged, PullRequest, PullRequestChangedTest,
    Review, Reviewer, RunCheck, RunHead,
};

pub(super) fn routes() -> Router<Arc<super::App>> {
    Router::new()
        .route("/goals/items/{id}/forge-issue", post(issue))
        .route("/forge/pulls/{id}", get(pull_request))
        .route("/forge/pulls/{id}/decision", post(decision))
        .route("/forge/repos/{repo}/branches", get(branches))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueBody {
    external_ref: Option<String>,
    milestone: Option<String>,
    labels: Option<Vec<String>>,
}

/// Gives a code task its issue number in its Forge repository, or keeps the one it has, and edits what the issue
/// carries beside the task (lina#1138).
async fn issue(
    State(app): AppState,
    Path(id): Path<String>,
    _device: Device,
    body: Bytes,
) -> JsonRes<Item> {
    let task = goals::TaskId(parse_uuid(&id, items::unknown_item)?);
    let body: IssueBody = if body.is_empty() {
        IssueBody::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| {
            Refusal::bad_request(
                "invalid_external",
                "the body holds any of external_ref, milestone and labels",
            )
        })?
    };
    let external_ref = body
        .external_ref
        .as_deref()
        .map(items::external_ref)
        .transpose()?;
    let milestone = body
        .milestone
        .as_deref()
        .map(items::milestone)
        .transpose()?;
    let labels = body.labels.as_deref().map(items::labels).transpose()?;
    let named = app
        .shared(async |tx| goals::task_repo(tx, task).await)
        .await?
        .ok_or_else(items::unknown_item)?;
    let areas = areas(&app).await?;
    let forge = forge(&app)?;
    let repo = named
        .and_then(|named| forge.repo_named(&named))
        .filter(|repo| areas.contains(repo))
        .ok_or_else(|| {
            Refusal::conflict(
                "not_on_forge",
                "the task's repository is not an area repository of the Forge",
            )
        })?;
    let edit = IssueEdit {
        external_ref: external_ref.as_deref(),
        milestone: milestone.as_deref(),
        labels: labels.as_deref(),
    };
    let item = app
        .shared(async |tx| {
            goals::forge_issue(tx, task, &repo, edit).await?;
            items::load_item(tx, task.0, app.hold).await
        })
        .await?;
    Ok(Json(item))
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Submission {
    Review {
        run: Uuid,
        head: String,
        approved: bool,
        findings: Vec<ForgeFinding>,
    },
    Documents {
        run: Uuid,
        head: String,
        base_tip: String,
        paths: Vec<String>,
    },
    Cancel {
        run: Uuid,
        head: String,
        cancel: bool,
    },
}

async fn decision(
    State(app): AppState,
    Path(id): Path<String>,
    device: Device,
    body: Bytes,
) -> JsonRes {
    let id = Uuid::parse_str(&id).map_err(|_| unknown_pull_request())?;
    let invalid = || {
        Refusal::bad_request(
            "invalid_decision",
            "expected a review, document authorization or cancellation",
        )
    };
    let Json(input) = Json::<Submission>::from_bytes(&body).map_err(|_| invalid())?;
    let (run, head, action) = match input {
        Submission::Review {
            run,
            head,
            approved,
            mut findings,
        } => {
            if findings.iter().any(|f| {
                !matches!(f.priority.as_str(), "P0" | "P1" | "P2" | "P3")
                    || f.location.trim().is_empty()
                    || f.reason.trim().is_empty()
            }) {
                return Err(invalid());
            }
            if findings.iter().any(|f| f.already_present == Some(true)) {
                let target = app
                    .shared(async |tx| {
                        goals::pull_request_target(tx, id, goals::RunId(run), &head).await
                    })
                    .await?;
                let Some((repo, base, base_tip)) = target else {
                    return Err(unknown_pull_request());
                };
                crate::forge::pulls::verify_base_evidence(
                    app.services.forge.as_deref(),
                    &repo,
                    base_tip.as_deref().unwrap_or(&base),
                    &head,
                    &mut findings,
                )
                .await;
            }
            (
                run,
                head,
                goals::ForgeDecision::Review { approved, findings },
            )
        }
        Submission::Documents {
            run,
            head,
            base_tip,
            paths,
        } => (
            run,
            head,
            goals::ForgeDecision::Documents {
                base_tip: hex_commit(Some(base_tip))?,
                paths,
            },
        ),
        Submission::Cancel {
            run,
            head,
            cancel: true,
        } => (run, head, goals::ForgeDecision::Cancel),
        Submission::Cancel { cancel: false, .. } => return Err(invalid()),
    };
    let author = device.owner_identity();
    if !app
        .shared(async |tx| goals::decide(tx, id, goals::RunId(run), &head, &author, action).await)
        .await?
    {
        return Err(unknown_pull_request());
    }
    Ok(Json(json!({"recorded":true})))
}

fn unknown_pull_request() -> Refusal {
    Refusal::not_found(
        "unknown_pull_request",
        "the core has no pull request of this id",
    )
}

fn run_json(r: &RunHead) -> Value {
    json!({"run": r.run.0, "head": r.head})
}

fn check_json(c: &RunCheck) -> Value {
    json!({"run": c.run.0, "name": c.name, "head": c.head, "base_tip": c.base_tip, "passed": c.passed, "detail": c.detail, "at": c.at})
}

fn changed_test_json(t: &PullRequestChangedTest) -> Value {
    json!({"run": t.run.0, "head": t.head, "change": t.change.as_str(), "location": t.location, "test": t.test, "reason": t.reason})
}

fn merge_json(m: &Merge) -> Value {
    let (merged, refused) = match &m.outcome {
        Merged::Into(tip) => (Some(tip), None),
        Merged::Refused(why) => (None, Some(why)),
    };
    json!({"run": m.run.0, "head": m.head, "base_tip": m.base_tip, "merged": merged, "refused": refused, "at": m.at})
}

fn review_json(r: &Review) -> Value {
    let by = match &r.by {
        Reviewer::Core => json!({"kind": "core"}),
        Reviewer::Agent(name) => json!({"kind": "agent", "name": name}),
    };
    let verdict = if r.approved { "approved" } else { "rejected" };
    json!({"run": r.run.0, "head": r.head, "by": by, "verdict": verdict, "note": r.note, "at": r.at})
}

fn pull_request_json(p: &PullRequest) -> Value {
    json!({
        "id": p.id, "repo": p.repo, "branch": p.branch, "base": p.base, "head": p.head, "opened_at": p.opened_at,
        "issue": {"task": p.task.0, "number": p.issue},
        "runs": p.runs.iter().map(run_json).collect::<Vec<_>>(),
        "checks": p.checks.iter().map(check_json).collect::<Vec<_>>(),
        "changed_tests": p.changed_tests.iter().map(changed_test_json).collect::<Vec<_>>(),
        "reviews": p.reviews.iter().map(review_json).collect::<Vec<_>>(),
        "decisions": p.decisions,
        "merges": p.merges.iter().map(merge_json).collect::<Vec<_>>(),
    })
}

/// The id is taken as text so that anything that is not the id of a pull request answers like an unknown one.
async fn pull_request(State(app): AppState, Path(id): Path<String>) -> JsonRes {
    let id = Uuid::parse_str(&id)
        .ok()
        .filter(|parsed| parsed.to_string() == id)
        .ok_or_else(unknown_pull_request)?;
    let found = app
        .shared(async |tx| goals::pull_request(tx, id).await)
        .await?;
    let found = found.ok_or_else(unknown_pull_request)?;
    Ok(Json(pull_request_json(&found)))
}

async fn branches(State(app): AppState, Path(repo): Path<String>) -> JsonRes {
    let forge = forge(&app)?;
    let repo = desk_repo(&app, Some(repo)).await?;
    let held = forge.branches(&repo).await.map_err(refused)?;
    let tips: Vec<Value> = held
        .tips
        .iter()
        .map(|(name, head)| json!({"name": name, "head": head}))
        .collect();
    Ok(Json(json!({"default": held.default, "branches": tips})))
}
