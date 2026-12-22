//! Spending gate for optional directly billed core judgments (`docs/core/spend.md`).
//!
//! Uses existing `goals.spend_cards` standing allowances keyed by `core.judge.<point>` and shared
//! day/month caps, keeping worker-tool allowances and `goals.goal_spend` strictly separate.

use std::collections::HashMap;
use std::time::SystemTime;

use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::events;
use crate::goals;
use crate::judge::{CallScope, Fallback, GateFuture, Point, Settlement, SpendGate};
use crate::store::{Store, StoreError};

/// Prefix reserving standing allowance service names for core judgments.
pub const JUDGMENT_PREFIX: &str = "core.judge.";

const RESERVE_SQL: &str = "WITH periods AS (
        SELECT $2::timestamptz AS day, $3::timestamptz AS month
    ), charges AS (
        SELECT coalesce(actual, estimate) AS cost, started_at, actual, standing, service, day
        FROM goals.paid_calls, periods
        WHERE started_at >= month OR actual IS NULL
    )
    SELECT (SELECT amount FROM goals.spend_cards
            WHERE kind = 'standing' AND service = $1 AND approved
            ORDER BY answered_at DESC, todo_id DESC LIMIT 1)::bigint,
           coalesce(sum(cost) FILTER (WHERE started_at >= day OR actual IS NULL), 0)::bigint,
           coalesce(sum(cost), 0)::bigint,
           coalesce(sum(cost) FILTER (WHERE standing AND service = $1), 0)::bigint
    FROM charges";

const INSERT_SQL: &str = "INSERT INTO goals.paid_calls
        (call_id, goal_id, run_id, request, service, tool, units, estimate, standing, deadline)
    VALUES ($1, $2, $3, $4, $5, $6, 1, $7, true, $8)";

const SETTLE_CONFIRMED_SQL: &str = "UPDATE goals.paid_calls
    SET actual = $2
    WHERE call_id = $1 AND actual IS NULL AND left(service, 11) = 'core.judge.'";

const SETTLE_NOT_SENT_SQL: &str = "UPDATE goals.paid_calls
    SET actual = 0,
        stop_requested_at = coalesce(stop_requested_at, clock_timestamp()),
        stopped_at = coalesce(stopped_at, clock_timestamp())
    WHERE call_id = $1 AND actual IS NULL AND left(service, 11) = 'core.judge.'";

const MARK_INTERRUPTED_SQL: &str = "UPDATE goals.paid_calls
    SET stop_requested_at = coalesce(stop_requested_at, clock_timestamp()),
        stopped_at = coalesce(stopped_at, clock_timestamp())
    WHERE call_id = $1 AND actual IS NULL AND left(service, 11) = 'core.judge.'";

/// Returns the standing-allowance service name for a decision point.
pub fn judgment_service(point: &str) -> String {
    format!("{JUDGMENT_PREFIX}{point}")
}

/// Per-point price quotes in millionths of a currency unit.
/// Any point absent or mapped to `None` has an unknown price and skips the paid call.
#[derive(Clone, Debug, Default)]
pub struct JudgmentPrices {
    prices: HashMap<Point, Option<i64>>,
}

impl JudgmentPrices {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_price(mut self, point: Point, micros: i64) -> Self {
        self.prices.insert(point, (micros >= 0).then_some(micros));
        self
    }

    pub fn with_unknown_price(mut self, point: Point) -> Self {
        self.prices.insert(point, None);
        self
    }

    pub fn get(&self, point: Point) -> Option<i64> {
        self.prices.get(&point).copied().flatten()
    }
}

/// Enforces owner-approved per-point standing allowances and shared day/month caps before
/// [`crate::judge::Judge`] sends a directly billed request.
pub struct JudgmentGate {
    store: Store,
    prices: JudgmentPrices,
}

impl JudgmentGate {
    pub fn new(store: Store, prices: JudgmentPrices) -> Self {
        Self { store, prices }
    }
}

impl SpendGate for JudgmentGate {
    fn reserve<'a>(
        &'a self,
        call_id: Uuid,
        point: Point,
        scope: CallScope,
        deadline: SystemTime,
    ) -> GateFuture<'a, Result<(), Fallback>> {
        Box::pin(async move {
            let Some(estimate) = self.prices.get(point) else {
                return Err(Fallback::UnknownPrice);
            };
            let service = judgment_service(point.name());
            let zone = goals::drive::person_zone(&self.store)
                .await
                .map_err(|_| Fallback::CoverageUnknown)?;
            let reserved = self
                .store
                .shared(async |tx| {
                    tx.execute(events::LOCK, &[]).await?;
                    if let Some(goal) = scope.goal
                        && tx
                            .query_opt(
                                "SELECT FROM goals.goals WHERE goal_id = $1 AND state = 'open'",
                                &[&goal],
                            )
                            .await?
                            .is_none()
                    {
                        return Ok(Err(Fallback::Stopped));
                    }
                    if tx
                        .query_opt(
                            "SELECT FROM goals.paid_calls WHERE call_id = $1",
                            &[&call_id],
                        )
                        .await?
                        .is_some()
                    {
                        return Ok(Err(Fallback::CoverageUnknown));
                    }
                    let caps = super::caps(tx).await?;
                    let tz = crate::day::parse_zone(&zone);
                    let (day_start, month_start) =
                        crate::settings::spend_period_starts(tx, crate::outgoing::now_utc(), tz)
                            .await?;
                    let day_sys = crate::day::to_sys(day_start);
                    let month_sys = crate::day::to_sys(month_start);
                    let row = tx
                        .query_one(RESERVE_SQL, &[&service, &day_sys, &month_sys])
                        .await?;
                    let approved: Option<i64> = row.get(0);
                    let Some(allowance) = approved.filter(|&amount| amount > 0) else {
                        return Ok(Err(Fallback::Unapproved));
                    };
                    let day_left = i128::from(caps.day) - i128::from(row.get::<_, i64>(1));
                    let month_left = i128::from(caps.month) - i128::from(row.get::<_, i64>(2));
                    let standing_left = i128::from(allowance) - i128::from(row.get::<_, i64>(3));
                    let need = i128::from(estimate);
                    if need > standing_left || need > day_left || need > month_left {
                        return Ok(Err(Fallback::OverCap));
                    }
                    let digest = Sha256::digest(
                        json!([service, point.name(), estimate, scope.goal, scope.turn])
                            .to_string(),
                    )
                    .to_vec();
                    let run_id = scope.turn.unwrap_or(call_id);
                    tx.execute(
                        INSERT_SQL,
                        &[
                            &call_id,
                            &scope.goal,
                            &run_id,
                            &digest,
                            &service,
                            &point.name(),
                            &estimate,
                            &deadline,
                        ],
                    )
                    .await?;
                    Ok(Ok(()))
                })
                .await;
            match reserved {
                Ok(outcome) => outcome,
                Err(_) => {
                    // COMMIT acknowledgement may have been lost after inserting; clear any unsent row.
                    let store = self.store.clone();
                    tokio::spawn(async move {
                        let _ = store
                            .shared(async |tx| {
                                tx.execute(events::LOCK, &[]).await?;
                                Ok(tx.execute(SETTLE_NOT_SENT_SQL, &[&call_id]).await? > 0)
                            })
                            .await;
                    });
                    Err(Fallback::CoverageUnknown)
                }
            }
        })
    }

    fn reconcile<'a>(&'a self, call_id: Uuid, settlement: Settlement) -> GateFuture<'a, ()> {
        Box::pin(async move {
            let _ = match settlement {
                Settlement::Confirmed(cost) => reconcile_judgment(&self.store, call_id, cost).await,
                Settlement::NotSent => {
                    self.store
                        .shared(async |tx| {
                            tx.execute(events::LOCK, &[]).await?;
                            Ok(tx.execute(SETTLE_NOT_SENT_SQL, &[&call_id]).await? > 0)
                        })
                        .await
                }
                Settlement::Interrupted => {
                    self.store
                        .shared(async |tx| {
                            tx.execute(events::LOCK, &[]).await?;
                            Ok(tx.execute(MARK_INTERRUPTED_SQL, &[&call_id]).await? > 0)
                        })
                        .await
                }
                Settlement::Unconfirmed => return,
            };
        })
    }
}

/// Settles an unsettled core judgment reservation once with its confirmed cost in millionths.
/// Returns `Ok(false)` for a negative cost, an unknown call, a worker-tool row, or an already
/// reconciled reservation.
pub async fn reconcile_judgment(
    store: &Store,
    call_id: Uuid,
    actual_micros: i64,
) -> Result<bool, StoreError> {
    if actual_micros < 0 {
        return Ok(false);
    }
    store
        .shared(async |tx| {
            tx.execute(events::LOCK, &[]).await?;
            Ok(tx
                .execute(SETTLE_CONFIRMED_SQL, &[&call_id, &actual_micros])
                .await?
                > 0)
        })
        .await
}
