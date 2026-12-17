use std::time::{Duration, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::StatusCode;
use serde::Deserialize;
use uuid::Uuid;

use super::{AGENT, Machine, stale_claim};
use crate::events;
use crate::goals::requests;
use crate::model::{self, Attempt, Course, Purpose, Recorded, WorkerCall};
use crate::serve::{AppState, Refusal, Res};
use crate::store::AgentId;
use crate::wire::frame::{FailureKind, TokenField, Usage};

const HELD: &str = concat!(
    "SELECT EXISTS (SELECT FROM goals.runs r JOIN goals.tasks t USING (task_id)
    JOIN goals.goals g USING (goal_id)
    WHERE r.run_id = $1 AND r.node_id = $2 AND r.claim = $3 AND g.agent = $4
    AND r.state = 'running' AND ",
    crate::goals::runtime::started!(),
    " AND r.lease_until > clock_timestamp() AND r.tool = 'lina-engine'
    FOR UPDATE OF r)"
);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Payload {
    claim: Uuid,
    request_id: Uuid,
    model: String,
    prompt_tokens: Option<u64>,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    started_at: u64,
    duration_ms: u64,
    first_token_ms: Option<u64>,
    failed: bool,
    #[serde(default)]
    subagent: bool,
    reasoning_effort: Option<String>,
    selection: Option<String>,
    #[serde(default)]
    compaction: bool,
    measured: bool,
    provided: Vec<TokenField>,
    cost: Option<f64>,
    #[serde(default)]
    response_model: Option<String>,
    #[serde(default)]
    failure: Option<FailureKind>,
    #[serde(default)]
    status: Option<u16>,
}

/// A model id as the core keeps it: 1 to 128 bytes of letters, digits and `._:/@+-`.
pub(super) fn model_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
}

fn invalid() -> Refusal {
    Refusal::unprocessable("invalid_usage", "invalid model usage report")
}

impl Payload {
    fn choice(&self) -> Result<Option<(&str, &str)>, Refusal> {
        match (self.reasoning_effort.as_deref(), self.selection.as_deref()) {
            (None, None) => Ok(None),
            (Some(effort), Some(rule))
                if self.subagent
                    && crate::world::agent::EFFORTS.contains(&effort)
                    && matches!(
                        rule,
                        "subagent.S"
                            | "subagent.M"
                            | "subagent.L"
                            | "inherit:omitted"
                            | "inherit:unmapped:S"
                            | "inherit:unmapped:M"
                            | "inherit:unmapped:L"
                    ) =>
            {
                Ok(Some((effort, rule)))
            }
            _ => Err(invalid()),
        }
    }

    fn check(&self) -> Result<Course, Refusal> {
        if !model_id(&self.model)
            || self
                .response_model
                .as_deref()
                .is_some_and(|id| !model_id(id))
            || self.failure.is_some() && !self.failed
            || self.status.is_some() && self.failure.is_none()
            || self.status.is_some_and(|s| !(100..=599).contains(&s))
            || self.request_id.is_nil()
            || self.prompt_tokens.is_some() != self.provided.contains(&TokenField::Input)
            || self.prompt_tokens.is_some_and(|n| n > (1 << 53) - 1)
            || self.measured == self.provided.is_empty()
            || self
                .provided
                .iter()
                .enumerate()
                .any(|(i, k)| self.provided[..i].contains(k))
            || self.started_at > 253_402_300_799_999
            || self.duration_ms > i32::MAX as u64
            || self.first_token_ms.is_some_and(|ms| ms > i32::MAX as u64)
            || self
                .cost
                .is_some_and(|cost| !cost.is_finite() || cost < 0.0)
        {
            return Err(invalid());
        }
        let counts = [
            (TokenField::Input, self.input),
            (TokenField::Output, self.output),
            (TokenField::CacheRead, self.cache_read),
            (TokenField::CacheWrite, self.cache_write),
        ];
        if counts
            .iter()
            .any(|(field, n)| *n > (1 << 53) - 1 || *n != 0 && !self.provided.contains(field))
        {
            return Err(invalid());
        }
        let usage = Usage {
            prompt_tokens: self.prompt_tokens,
            model: self.model.clone(),
            measured: self.measured,
            provided: self.provided.clone(),
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            started_at: self.started_at,
            duration_ms: self.duration_ms,
            first_token_ms: self.first_token_ms,
            failed: self.failed,
            subagent: self.subagent,
            compaction: self.compaction,
            cache: None,
            request: None,
            response_model: self.response_model.as_deref().map(Into::into),
            failure: self.failure,
            status: self.status,
            reasoning_effort: self.reasoning_effort.clone(),
            selection: self.selection.clone(),
            cost: self.cost,
        };
        Ok(Course {
            started: UNIX_EPOCH + Duration::from_millis(self.started_at),
            duration: Duration::from_millis(self.duration_ms),
            first_token: self.first_token_ms.map(Duration::from_millis),
            failed: self.failed,
            usage: model::usage_object(&usage),
            texts: None,
        })
    }
}

pub(super) async fn record(
    State(app): AppState,
    Machine(machine): Machine,
    Path(run): Path<Uuid>,
    payload: Result<Json<Payload>, JsonRejection>,
) -> Res<StatusCode> {
    let Json(call) = payload.map_err(|_| invalid())?;
    let kind = match (call.subagent, call.compaction) {
        (false, false) => WorkerCall::Own,
        (false, true) => WorkerCall::Summary,
        (true, false) => WorkerCall::Subagent,
        (true, true) => {
            return Err(Refusal::conflict(
                "usage_conflict",
                "a subagent cannot report a summary",
            ));
        }
    };
    let choice = call.choice()?;
    let course = call.check()?;
    let owner = app
        .shared(async |tx| {
            Ok(tx
                .query_opt(AGENT, &[&run])
                .await?
                .map(|row| AgentId::new(row.get::<_, String>(0))))
        })
        .await?
        .ok_or_else(stale_claim)?;
    let recorded = app
        .scoped(&owner, async |tx| {
            tx.execute(events::LOCK, &[]).await?;
            if !tx
                .query_one(HELD, &[&run, &machine.0, &call.claim, &owner.as_str()])
                .await?
                .get::<_, bool>(0)
            {
                return Ok(None);
            }
            let sent_for = requests::model_of(tx, run, call.request_id).await?;
            if sent_for.is_some_and(|model| model != call.model) {
                return Ok(Some(Recorded::Differs));
            }
            let purpose = Purpose::Worker {
                agent: &owner,
                run,
                request: call.request_id,
                call: kind,
            };
            let attempt = Attempt {
                response_model: call.response_model.as_deref(),
                failure: call.failure,
                status: call.status,
            };
            let recorded =
                model::record_worker(tx, purpose, &call.model, &course, choice, attempt).await?;
            if !matches!(recorded, Recorded::Differs) {
                requests::take_off(tx, run, call.request_id).await?;
            }
            Ok(Some(recorded))
        })
        .await?;
    match recorded {
        Some(Recorded::Written | Recorded::Same) => Ok(StatusCode::NO_CONTENT),
        Some(Recorded::Differs) => Err(Refusal::conflict(
            "usage_conflict",
            "the request already has a different usage record",
        )),
        None => Err(stale_claim()),
    }
}
