use super::{Outcome, PaidTool, caps, cards, manifest::amount};
use crate::events;
use crate::goals::GoalId;
use crate::store::{Store, StoreError, Transaction};
use serde::Serialize;
use std::time::Duration;
use uuid::Uuid;

pub enum Charge {
    Cost(i64),
    Balance {
        before: i64,
        after: i64,
    },
    /// The service ended the work and reported no cost: the reservation stays and the goal pauses for review.
    Unknown,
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
    if service.starts_with(super::JUDGMENT_PREFIX) {
        return Ok(Vec::new());
    }
    let due = store.shared(async |tx| {
        let sql = "SELECT call_id, greatest(1, ceil(extract(epoch FROM (deadline - started_at)) * 1000))::bigint
            FROM goals.paid_calls WHERE service = $1 AND left(service, 11) <> 'core.judge.' AND actual IS NULL AND deadline <= clock_timestamp()";
        Ok(tx.query(sql, &[&service]).await?)
    }).await?;
    let mut outcomes = Vec::new();
    for row in due {
        let limit = Duration::from_millis(row.get::<_, i64>(1).unsigned_abs());
        outcomes.push(finish(store, row.get(0), None, tool, limit).await?);
    }
    Ok(outcomes)
}

pub(super) async fn finish(
    store: &Store,
    id: Uuid,
    receipt: Option<Receipt>,
    tool: &impl PaidTool,
    timeout: Duration,
) -> Result<Outcome, StoreError> {
    let timed_out = receipt.is_none();
    let (charge, results, confirmed) = match receipt {
        Some(receipt) => (
            receipt.charge.values(),
            receipt
                .results
                .into_iter()
                .filter(ResultLink::safe)
                .collect::<Vec<_>>(),
            true,
        ),
        None => match tokio::time::timeout(timeout, tool.stop(id)).await {
            Ok(charge) => (charge.and_then(Charge::values), Vec::new(), true),
            Err(_) => (None, Vec::new(), false),
        },
    };
    let cost = charge.map(|c| c.0);
    let before = charge.and_then(|c| c.1);
    let after = charge.and_then(|c| c.2);
    let stopped = timed_out || cost.is_none();
    let links = serde_json::json!(results);
    store.shared(async |tx| {
        tx.execute(events::LOCK, &[]).await?;
        let sql = "SELECT goal_id, stop_requested_at IS NOT NULL FROM goals.paid_calls
            WHERE call_id = $1 AND actual IS NULL";
        let Some(row) = tx.query_opt(sql, &[&id]).await? else {
            return Ok(Outcome::AlreadyStarted);
        };
        let goal = GoalId(row.get(0));
        let previous: bool = row.get(1);
        let update = "UPDATE goals.paid_calls SET actual=$2, balance_before=$3, balance_after=$4,
            results = CASE WHEN $5::jsonb = '[]' THEN results ELSE $5 END,
            stop_requested_at = CASE WHEN $6 THEN coalesce(stop_requested_at,clock_timestamp()) END,
            stopped_at = CASE WHEN $6 AND $7 THEN coalesce(stopped_at,clock_timestamp()) ELSE stopped_at END
            WHERE call_id=$1";
        tx.execute(update, &[&id,&cost,&before,&after,&links,&stopped,&confirmed]).await?;
        super::super::event(tx, super::super::Kind::Goal, goal.0).await?;
        let message = match cost {
            None if previous => return Ok(Outcome::AlreadyStarted),
            None if !confirmed => "Stop unconfirmed. Billing may continue. Paid work must wait for confirmation. Resume the goal?".to_owned(),
            None => "Final cost unknown. Keep the reservation and resume the goal?".to_owned(),
            Some(n) if timed_out && !previous => format!("Paid run stopped without a result. Cost {}. Resume the goal?", amount(n)),
            Some(n) => match overrun(tx, goal).await? {
                Some(message) => message,
                None => return Ok(Outcome::Settled(n)),
            },
        };
        Ok(Outcome::Paused(cards::review(tx, goal, id, &message).await?))
    }).await
}

async fn overrun(tx: &Transaction<'_>, goal: GoalId) -> Result<Option<String>, StoreError> {
    let margin = caps(tx).await?.margin_percent;
    let row = tx.query_opt("SELECT sum(estimate)::bigint,sum(actual)::bigint FROM goals.paid_calls
        WHERE goal_id=$1 AND left(service, 11) <> 'core.judge.' AND actual IS NOT NULL HAVING sum(actual)*100 > sum(estimate)*(100::numeric+$2::int)", &[&goal.0,&margin]).await?;
    Ok(row.map(|r| {
        format!(
            "This goal cost {} against an estimate of {}. Resume the goal?",
            amount(r.get(1)),
            amount(r.get(0))
        )
    }))
}
