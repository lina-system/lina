mod cards;
mod judgment;
pub(crate) mod lowered;
use crate::permissions::spend as manifest;
mod settlement;

use crate::events;
use crate::goals::{self, GoalId, TodoId};
use crate::store::{Store, StoreError, Transaction};
pub use cards::{Caps, DEFAULT_BUDGET, Proposal, propose};
pub(crate) use cards::{answered, is_card};
pub use judgment::{
    JUDGMENT_PREFIX, JudgmentGate, JudgmentPrices, judgment_service, reconcile_judgment,
};
pub use manifest::Manifest;
use manifest::{Funding, Room};
use manifest::{Kind, Quote};
use serde_json::json;
pub use settlement::{Charge, Receipt, ResultLink, recover};
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

pub struct Call<'a> {
    pub id: Uuid,
    pub goal: GoalId,
    pub run: Uuid,
    pub tool: &'a str,
    pub units: i64,
    /// Digest of the pinned kit and exact inputs, stable across retries of the same operation.
    pub inputs: [u8; 32],
}

impl Call<'_> {
    fn digest(&self, quote: &Quote) -> Vec<u8> {
        Sha256::digest(
            json!([
                self.goal.0,
                self.inputs,
                quote.service,
                quote.tool,
                quote.kind,
                self.units,
                quote.estimate
            ])
            .to_string(),
        )
        .to_vec()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Waiting(TodoId),
    Refused(String),
    Busy,
    AlreadyStarted,
    Settled(i64),
    Paused(TodoId),
}

/// Adapters use the same call id at the service. Stopping must also release any rental and work after restart.
pub trait PaidTool {
    fn manifest(&self) -> &Manifest;
    fn start(&self, call: &Call<'_>) -> impl Future<Output = Receipt> + Send;
    fn stop(&self, id: Uuid) -> impl Future<Output = Option<Charge>> + Send;
}

pub async fn execute(
    store: &Store,
    call: &Call<'_>,
    timeout: Duration,
    tool: &impl PaidTool,
) -> Result<Outcome, StoreError> {
    let quote = match tool.manifest().quote(call.tool, call.units) {
        Ok(q) => q,
        Err(message) => return Ok(Outcome::Refused(message)),
    };
    if quote.service.starts_with(JUDGMENT_PREFIX) {
        return Ok(Outcome::Refused(
            "This service is reserved for core judgments".into(),
        ));
    }
    let Ok(ms) = i32::try_from(timeout.as_millis()) else {
        return Ok(Outcome::Refused("Invalid paid run timeout".into()));
    };
    if ms == 0 {
        return Ok(Outcome::Refused(
            "A paid run needs a positive timeout".into(),
        ));
    }
    let zone = goals::drive::person_zone(store).await?;
    if let Some(outcome) = store
        .shared(async |tx| reserve_under_shared_caps(tx, call, &quote, ms, &zone).await)
        .await?
    {
        return Ok(outcome);
    }
    let receipt = tokio::time::timeout(timeout, tool.start(call)).await.ok();
    settlement::finish(store, call.id, receipt, tool, timeout).await
}

async fn caps(tx: &Transaction<'_>) -> Result<Caps, StoreError> {
    let row = tx.query_opt("SELECT day_cap, month_cap, margin FROM goals.spend_cards WHERE kind = 'caps' AND approved ORDER BY answered_at DESC LIMIT 1", &[]).await?;
    Ok(row.map_or_else(Caps::default, |r| Caps {
        day: r.get(0),
        month: r.get(1),
        margin_percent: r.get(2),
    }))
}

async fn remaining(
    tx: &Transaction<'_>,
    goal: GoalId,
    service: &str,
    zone: &str,
) -> Result<Room, StoreError> {
    let caps = caps(tx).await?;
    let tz = crate::day::parse_zone(zone);
    let (day_start, month_start) =
        crate::settings::spend_period_starts(tx, crate::outgoing::now_utc(), tz).await?;
    let day_sys = crate::day::to_sys(day_start);
    let month_sys = crate::day::to_sys(month_start);
    let row = tx.query_one("WITH periods AS (SELECT $3::timestamptz AS day, $4::timestamptz AS month),
        charges AS (SELECT coalesce(actual,estimate) AS cost, started_at, actual, standing, service, day FROM goals.paid_calls, periods WHERE started_at >= month OR actual IS NULL)
        SELECT coalesce((SELECT budget - used - reserved FROM goals.goal_spend WHERE goal_id = $1),0)::bigint,
            ($5::bigint - coalesce(sum(cost) FILTER (WHERE started_at >= day OR actual IS NULL),0))::bigint,
            ($6::bigint - coalesce(sum(cost),0))::bigint,
            (coalesce((SELECT amount FROM goals.spend_cards WHERE kind = 'standing' AND service = $2 AND approved ORDER BY answered_at DESC LIMIT 1),0)
             - coalesce(sum(cost) FILTER (WHERE standing AND service = $2),0))::bigint FROM charges", &[&goal.0,&service,&day_sys,&month_sys,&caps.day,&caps.month]).await?;
    Ok(Room {
        goal: row.get(0),
        day: row.get(1),
        month: row.get(2),
        standing: row.get(3),
    })
}

/// The act lock serializes this check and the reservation with metered work. A checkout
/// always needs its own card, even when a standing allowance would cover the price.
pub(super) async fn checkout_fits(
    tx: &Transaction<'_>,
    goal: GoalId,
    agent: &crate::store::AgentId,
    price: i64,
) -> Result<bool, StoreError> {
    let zone = goals::drive::zone_in_tx(tx, agent).await?;
    let room = remaining(tx, goal, "checkout", &zone).await?;
    let has_budget = tx
        .query_opt(
            "SELECT FROM goals.spend_cards WHERE goal_id=$1 AND kind='budget' AND approved",
            &[&goal.0],
        )
        .await?
        .is_some();
    Ok(price <= room.day && price <= room.month && (!has_budget || price <= room.goal))
}

pub(super) async fn reserve_checkout(
    tx: &Transaction<'_>,
    goal: GoalId,
    run: goals::RunId,
    key: &str,
    price: i64,
) -> Result<(), StoreError> {
    tx.execute("INSERT INTO goals.paid_calls (call_id,goal_id,run_id,request,service,tool,units,estimate,standing,deadline)
        VALUES (gen_random_uuid(),$1,$2,decode($3,'hex'),'checkout','outward',1,$4,false,'infinity')",
        &[&goal.0,&run.0,&key,&price]).await?;
    Ok(())
}

/// A requested retry ends the attempt without establishing its cost. Keep that amount
/// reserved and exclude the stopped attempt from the next receipt for the same key.
pub(super) async fn settle_checkout(tx: &Transaction<'_>, act: Uuid) -> Result<(), StoreError> {
    let sql = concat!(
        "UPDATE goals.paid_calls p SET stopped_at=clock_timestamp(),
        actual=CASE WHEN a.state='done' THEN p.estimate WHEN ",
        super::acts::retried!("$2"),
        " THEN NULL ELSE 0 END
        FROM goals.acts a WHERE a.act_id=$1 AND a.state IN ('done','failed')
        AND p.run_id=a.run_id AND p.service='checkout' AND p.tool='outward'
        AND p.request=decode(a.key,'hex') AND p.actual IS NULL AND p.stopped_at IS NULL"
    );
    tx.execute(sql, &[&act, &super::acts::BY_PERSON_AGAIN])
        .await?;
    Ok(())
}

/// Finalizes the latest open or stopped checkout reservation for the confirmed attempt when a late receipt settles a
/// retry request (`actual` moves from NULL to `estimate`, releasing `reserved` into `used`).
pub(super) async fn settle_confirmed_checkout(
    tx: &Transaction<'_>,
    act: Uuid,
) -> Result<(), StoreError> {
    let sql = "UPDATE goals.paid_calls p
        SET stopped_at = coalesce(p.stopped_at, clock_timestamp()),
            actual = p.estimate
        WHERE p.call_id = (
            SELECT p2.call_id
            FROM goals.paid_calls p2
            JOIN goals.acts a ON a.act_id = $1
            WHERE a.state = 'done'
              AND p2.run_id = a.run_id AND p2.service = 'checkout' AND p2.tool = 'outward'
              AND p2.request = decode(a.key, 'hex') AND p2.actual IS NULL
            ORDER BY p2.started_at DESC, p2.call_id DESC
            LIMIT 1
        )";
    tx.execute(sql, &[&act]).await?;
    Ok(())
}

async fn reserve_under_shared_caps(
    tx: &Transaction<'_>,
    call: &Call<'_>,
    quote: &Quote,
    ms: i32,
    zone: &str,
) -> Result<Option<Outcome>, StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let digest = call.digest(quote);
    let changed = Some(Outcome::Refused(
        "This call id belongs to a different request".into(),
    ));
    if let Some(row) = tx
        .query_opt(
            "SELECT request FROM goals.paid_calls WHERE call_id = $1",
            &[&call.id],
        )
        .await?
    {
        return Ok(if row.get::<_, Vec<u8>>(0) == digest {
            Some(Outcome::AlreadyStarted)
        } else {
            changed
        });
    }
    let prior = tx.query_opt("SELECT todo_id,kind,request,approved FROM goals.spend_cards WHERE call_id = $1 AND kind IN ('quote','call')", &[&call.id]).await?;
    let mut revise = None;
    let mut approved = false;
    if let Some(row) = prior {
        let mut original = quote.clone();
        if row.get::<_, &str>(1) == "quote" {
            original.estimate = None;
        }
        if row.get::<_, Vec<u8>>(2) != call.digest(&original) {
            return Ok(changed);
        }
        match row.get::<_, Option<bool>>(3) {
            Some(false) => {
                return Ok(Some(Outcome::Refused(
                    "The person declined this call".into(),
                )));
            }
            Some(true) => approved = true,
            None if original.estimate != quote.estimate => revise = Some(TodoId(row.get(0))),
            None => return Ok(Some(Outcome::Waiting(TodoId(row.get(0))))),
        }
    }
    if revise.is_none()
        && let Some(todo) = cards::pending(tx, call.goal).await?
    {
        return Ok(Some(Outcome::Waiting(todo)));
    }
    if !approved && tx.query_opt("SELECT FROM goals.spend_cards c WHERE c.goal_id = $1 AND c.kind = 'call' AND c.approved
        AND NOT EXISTS (SELECT FROM goals.paid_calls p WHERE p.call_id = c.call_id)", &[&call.goal.0]).await?.is_some() {
        return Ok(Some(Outcome::Busy));
    }
    if !cards::idle(tx, call.goal).await? {
        return Ok(Some(Outcome::Busy));
    }
    let left = remaining(tx, call.goal, &quote.service, zone).await?;
    let funding = quote.funding(&left);
    let standing = !approved && matches!(funding, Funding::Standing);
    if !approved && (matches!(funding, Funding::Ask) || revise.is_some()) {
        return Ok(Some(Outcome::Waiting(
            cards::ask(tx, call, quote, &left, revise).await?,
        )));
    }
    tx.execute("INSERT INTO goals.paid_calls (call_id, goal_id, run_id, request, service, tool, units, estimate, standing, deadline)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,clock_timestamp() + $10::int * interval '1 millisecond')",
        &[&call.id,&call.goal.0,&call.run,&digest,&quote.service,&quote.tool,&call.units,&quote.estimate,&standing,&ms]).await?;
    super::event(tx, super::Kind::Goal, call.goal.0).await?;
    Ok(None)
}
