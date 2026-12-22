//! check_review: records a dated check's outcome once against a live kept source dated on or after its due date.

use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Ctx, Needs, Step, ToolErr, Tools, parse_args, refuse};
use crate::goals::{self, CheckOutcome, ReviewResult, session};
use crate::store::Transaction;

const BUDGET: usize = 1_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    check: String,
    outcome: OutcomeArg,
    evidence_source: i64,
    note: Option<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OutcomeArg {
    CameTrue,
    DidNot,
    Unclear,
}

impl OutcomeArg {
    fn into_outcome(self) -> CheckOutcome {
        match self {
            Self::CameTrue => CheckOutcome::CameTrue,
            Self::DidNot => CheckOutcome::DidNot,
            Self::Unclear => CheckOutcome::Unclear,
        }
    }
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "check_review",
        "Record a due dated check's outcome once against a live kept source you read, dated on or after the check's due date. Refuses evidence dated before the due date, unavailable sources, and any second review.",
        obj!({
            "check": {"type": "string", "description": "The dated check's id from the wake message"},
            "outcome": {"type": "string", "enum": ["came_true", "did_not", "unclear"], "description": "Whether the expected outcome held"},
            "evidence_source": {"type": "integer", "minimum": 1, "description": "The id of a live kept source you read whose date is on or after the check's due date"},
            "note": {"type": "string", "description": "Optional short note on what the evidence showed"}
        }, "check", "outcome", "evidence_source"),
        Step::Goal,
        Some(BUDGET),
        |args| {
            format!(
                "check {} {}",
                args["check"].as_str().unwrap_or_default(),
                args["outcome"].as_str().unwrap_or_default()
            )
        },
        Ctx::new(needs),
        |ctx, args, _| async move {
            let arguments = parse_args::<Arguments>("check_review", args)?;
            let check_id = Uuid::parse_str(arguments.check.trim())
                .map_err(|_| super::err("check_review needs a valid check UUID"))?;
            ensure!(
                arguments.evidence_source > 0,
                "check_review needs a positive evidence_source id"
            );
            Ok(ctx
                .tx(async |tx| review(tx, &ctx, check_id, &arguments).await)
                .await)
        },
    );
}

async fn review(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    check_id: Uuid,
    args: &Arguments,
) -> Result<Value, ToolErr> {
    let outcome = args.outcome.into_outcome();
    let goal = session::of_conversation(tx, ctx.conv).await?.map(|g| g.id);
    let owner_goal = goals::dated_check_goal(tx, check_id).await?;
    let Some(owner_goal) = owner_goal else {
        return refuse(format!("no dated check {check_id} belongs to you"));
    };
    if let Some(conv_goal) = goal
        && owner_goal != conv_goal
    {
        return refuse(format!("dated check {check_id} belongs to another goal"));
    }
    let note = args.note.as_deref().filter(|s| !s.trim().is_empty());
    match goals::dated_check_review(tx, check_id, outcome, args.evidence_source, note).await? {
        ReviewResult::Recorded { evidence_date } => Ok(json!({
            "check": check_id,
            "outcome": outcome.as_str(),
            "evidence_date": evidence_date.to_string(),
        })),
        ReviewResult::SourceUnavailable => refuse(format!(
            "evidence source {} is unavailable or does not belong to you",
            args.evidence_source
        )),
        ReviewResult::EvidenceTooEarly {
            evidence_date,
            due_date,
        } => refuse(format!(
            "evidence source {} is dated {evidence_date}, before the check's due date {due_date}",
            args.evidence_source
        )),
        ReviewResult::AlreadyReviewed => refuse(format!(
            "dated check {check_id} already has a recorded outcome"
        )),
        ReviewResult::Missing => refuse(format!("no dated check {check_id} belongs to you")),
    }
}
