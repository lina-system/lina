//! Allowances and limits lowered after a backup was made (lina#2225): the newest of each is kept beside the backups, and a
//! restored store that allows more is lowered to it before anyone reads it. None is raised.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use tokio_postgres::types::Json;

use super::Caps;
use crate::settings;
use crate::settings::switches::write_again;
use crate::store::{StoreError, Transaction};
use crate::world;

/// The newest approved allowance of each service of the store and of the list `$1`, and the newest limits of the list,
/// which have no service: a store restored by hand has those of before.
const NEWEST: &str = "SELECT DISTINCT ON (service) to_jsonb(a) FROM (
        SELECT service, amount, day_cap, month_cap, margin, answered_at FROM goals.spend_cards
        WHERE approved AND kind = 'standing'
        UNION ALL
        SELECT * FROM jsonb_to_recordset($1) AS w(service text, amount bigint, day_cap bigint, month_cap bigint,
            margin integer, answered_at timestamptz)) AS a
    ORDER BY service, answered_at DESC";
const MARK: &str = "SELECT concat_ws(' ', count(*), max(answered_at)) FROM goals.spend_cards
    WHERE approved AND kind = 'standing'";
/// When the limits in force were set: the first revision after the last one that had others. The ones a migration (author
/// `$1`) moved from an approved card into the settings are as old as that approval, since a restore migrates too.
const LIMITS_SINCE: &str = "SELECT to_jsonb(CASE WHEN by = $1 THEN coalesce((SELECT max(answered_at)
            FROM goals.spend_cards WHERE kind = 'caps' AND approved), at) ELSE at END)
    FROM public.settings WHERE rev > coalesce((SELECT max(rev) FROM public.settings
        WHERE settings->'spending' IS DISTINCT FROM (SELECT settings->'spending' FROM public.settings
            ORDER BY rev DESC LIMIT 1)), 0)
        AND EXISTS (SELECT FROM public.settings WHERE settings ? 'spending')
    ORDER BY rev LIMIT 1";
/// Adds a newer approval with the lower amount, unless the store has one as new or none is lower. The core ends its
/// to-do, so nobody reads it as an answer.
const LOWER: &str = "WITH held AS (
        SELECT DISTINCT ON (service) service, amount, answered_at FROM goals.spend_cards
        WHERE approved AND kind = 'standing' ORDER BY service, answered_at DESC, todo_id DESC
    ), low AS (
        SELECT w.* FROM jsonb_to_record($1) AS w(service text, amount bigint, answered_at timestamptz)
        JOIN held AS h USING (service) WHERE h.answered_at < w.answered_at AND w.amount < h.amount
    ), kept AS (
        INSERT INTO goals.todos (todo_id, keeper, what, opened_by, state, ended_by)
        SELECT gen_random_uuid(), $2, 'Keep the lower spending limit after a restore', 'agent', 'done', 'core' FROM low
        RETURNING todo_id
    )
    INSERT INTO goals.spend_cards (todo_id, kind, service, amount, approved, answered_at)
    SELECT todo_id, 'standing', service, amount, true, answered_at FROM kept, low";

/// The limits in force and when they were set, as an entry of the list. None while no revision ever had any: a revision
/// about something else, which a restore can write too, does not make the defaults the person's newest choice.
async fn limits(tx: &Transaction<'_>) -> Result<Option<Value>, StoreError> {
    let since = tx.query_opt(LIMITS_SINCE, &[&settings::upgrade()]).await?;
    let Some(since) = since else { return Ok(None) };
    let caps = super::caps(tx).await?;
    Ok(Some(json!({
        "service": null, "amount": 0, "day_cap": caps.day, "month_cap": caps.month, "margin": caps.margin_percent,
        "answered_at": since.get::<_, Value>(0),
    })))
}

pub(crate) async fn newest(
    tx: &Transaction<'_>,
    mut earlier: Vec<Value>,
) -> Result<Vec<Value>, StoreError> {
    earlier.extend(limits(tx).await?);
    let rows = tx.query(NEWEST, &[&Json(earlier)]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// A value that differs whenever an allowance was approved. That of the settings covers the limits.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    Ok(tx.query_one(MARK, &[]).await?.get(0))
}

/// Answers how many were higher. A store without an agent keeps no card, because each needs a keeper.
pub(crate) async fn lower_again(tx: &Transaction<'_>, newest: &[Value]) -> Result<u64, StoreError> {
    let (known, allowances): (Vec<_>, Vec<_>) =
        newest.iter().partition(|one| one["service"].is_null());
    let mut lowered = 0;
    for one in known {
        lowered += u64::from(lower_limits(tx, one).await?);
    }
    let Some(keeper) = world::read::agents(tx).await?.into_iter().next() else {
        return Ok(lowered);
    };
    for one in allowances {
        lowered += tx.execute(LOWER, &[&Json(one), &keeper.id]).await?;
    }
    Ok(lowered)
}

/// Writes the lower of each value into the settings, unless the store's limits are as new or none is higher.
async fn lower_limits(tx: &Transaction<'_>, known: &Value) -> Result<bool, StoreError> {
    let at = |one: &Value| {
        one["answered_at"]
            .as_str()
            .and_then(|at| at.parse::<DateTime<Utc>>().ok())
    };
    if limits(tx).await?.is_some_and(|held| at(&held) >= at(known)) {
        return Ok(false);
    }
    let held = super::caps(tx).await?;
    let least = |name: &str, held: i64| known[name].as_i64().map_or(held, |k| k.min(held));
    let low = Caps {
        day: least("day_cap", held.day),
        month: least("month_cap", held.month),
        margin_percent: known["margin"]
            .as_i64()
            .and_then(|k| i32::try_from(k).ok())
            .map_or(held.margin_percent, |k| k.min(held.margin_percent)),
    };
    if !low.can_be_saved() {
        return Err(StoreError::InvalidSpending(known.to_string()));
    }
    if low == held {
        return Ok(false);
    }
    write_again(tx, &json!({ "spending": low })).await?;
    Ok(true)
}
