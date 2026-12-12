use super::{Outcome, PaidTool, caps, cards, manifest::amount};
use crate::events;
use crate::goals::GoalId;
use crate::store::{Store, StoreError, Transaction};
use serde::Serialize;
use uuid::Uuid;

pub enum Charge {
    Cost(i64),
    Balance { before: i64, after: i64 },
}

impl Charge {
    fn values(self) -> Option<(i64, Option<i64>, Option<i64>)> {
        match self {
            Self::Cost(n) if n >= 0 => Some((n, None, None)),
            Self::Balance { before, after } if before >= after && after >= 0 => {
                Some((before - after, Some(before), Some(after)))
            }
            _ => None,
        }
    }
}

#[derive(Serialize)]
pub struct ResultLink {
    pub label: String,
    pub url: String,
}

impl ResultLink {
    fn safe(&self) -> bool {
        self.url.starts_with("https://")
            && url::Url::parse(&self.url).is_ok_and(|url| {
                url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
            && super::manifest::is_id(&self.label)
    }
}

pub struct Receipt {
    pub charge: Charge,
    pub results: Vec<ResultLink>,
}

/// On startup the adapter reclaims only its own expired calls. Stopping by call id is idempotent.
pub async fn recover(
    store: &Store,
    service: &str,
    tool: &impl PaidTool,
) -> Result<Vec<Outcome>, StoreError> {
    let due = store.shared(async |tx| Ok(tx.query("SELECT call_id FROM goals.paid_calls WHERE service = $1 AND actual IS NULL AND deadline <= clock_timestamp()", &[&service]).await?)).await?;
    let mut outcomes = Vec::new();
    for row in due {
        outcomes.push(finish(store, row.get(0), None, tool).await?);
    }
    Ok(outcomes)
}

pub(super) async fn finish(
    store: &Store,
    id: Uuid,
    receipt: Option<Receipt>,
    tool: &impl PaidTool,
) -> Result<Outcome, StoreError> {
    let (charge, results, stopped) = match receipt {
        Some(receipt) => (
            receipt.charge.values(),
            receipt
                .results
                .into_iter()
                .filter(ResultLink::safe)
                .collect::<Vec<_>>(),
            false,
        ),
        None => (
            tool.stop(id).await.and_then(Charge::values),
            Vec::new(),
            true,
        ),
    };
    store.shared(async |tx| {
        tx.execute(events::LOCK,&[]).await?;
        let Some(row) = tx.query_opt("SELECT goal_id, stopped_at IS NOT NULL FROM goals.paid_calls WHERE call_id = $1 AND actual IS NULL", &[&id]).await? else {return Ok(Outcome::AlreadyStarted)};
        let goal = GoalId(row.get(0));
        let previous: bool = row.get(1);
        let cost = charge.map(|c| c.0);
        tx.execute("UPDATE goals.paid_calls SET actual=$2,balance_before=$3,balance_after=$4,results=$5,
            stopped_at = CASE WHEN $6 THEN coalesce(stopped_at,clock_timestamp()) ELSE stopped_at END WHERE call_id=$1",
            &[&id,&cost,&charge.and_then(|c|c.1),&charge.and_then(|c|c.2),&serde_json::json!(results),&(stopped || cost.is_none())]).await?;
        super::super::event(tx, super::super::Kind::Goal, goal.0).await?;
        if previous { return Ok(cost.map_or(Outcome::AlreadyStarted,Outcome::Settled)); }
        let message = if stopped || cost.is_none() {
            let cost = cost.map_or_else(|| "unknown".into(), amount);
            Some(format!("Paid run stopped without a confirmed result. Cost {cost}. Resume the goal?"))
        } else { overrun(tx,goal).await? };
        if let Some(text) = message {return Ok(Outcome::Paused(cards::review(tx,goal,id,&text).await?));}
        Ok(Outcome::Settled(cost.expect("a missing cost pauses the goal")))
    }).await
}

async fn overrun(tx: &Transaction<'_>, goal: GoalId) -> Result<Option<String>, StoreError> {
    let margin = caps(tx).await?.margin_percent;
    let row = tx.query_opt("SELECT sum(estimate)::bigint,sum(actual)::bigint FROM goals.paid_calls
        WHERE goal_id=$1 AND actual IS NOT NULL HAVING sum(actual)*100 > sum(estimate)*(100::numeric+$2::int)", &[&goal.0,&margin]).await?;
    Ok(row.map(|r| {
        format!(
            "This goal cost {} against an estimate of {}. Resume the goal?",
            amount(r.get(1)),
            amount(r.get(0))
        )
    }))
}
