//! Allowances and limits lowered after a backup was made (lina#2225): the newest of each is kept beside the backups, and a
//! restored store that allows more is lowered to it before anyone reads it. None is raised.

use serde_json::Value;
use tokio_postgres::types::Json;

use super::Caps;
use crate::store::{StoreError, Transaction};
use crate::world;

/// The newest approved allowance of each service and the newest limits, which have no service, of the store and of the
/// list `$1`: a store restored by hand has those of before.
const NEWEST: &str = "SELECT DISTINCT ON (service) to_jsonb(a) FROM (
        SELECT service, amount, day_cap, month_cap, margin, answered_at FROM goals.spend_cards
        WHERE approved AND kind IN ('standing', 'caps')
        UNION ALL
        SELECT * FROM jsonb_to_recordset($1) AS w(service text, amount bigint, day_cap bigint, month_cap bigint,
            margin integer, answered_at timestamptz)) AS a
    ORDER BY service, answered_at DESC";
const MARK: &str = "SELECT concat_ws(' ', count(*), max(answered_at)) FROM goals.spend_cards
    WHERE approved AND kind IN ('standing', 'caps')";
/// Adds a newer approval with the lower of the two values, unless the store has one as new or none is lower. Without
/// limits in the store the defaults hold (`$2` to `$4`). The core ends its to-do, so nobody reads it as an answer.
const LOWER: &str = "WITH held AS (
        SELECT DISTINCT ON (service) service, amount, day_cap, month_cap, margin, answered_at FROM goals.spend_cards
        WHERE approved AND kind IN ('standing', 'caps') ORDER BY service, answered_at DESC, todo_id DESC
    ), low AS (
        SELECT w.service, w.answered_at, least(w.amount, h.amount) AS amount,
            CASE WHEN w.service IS NULL THEN least(w.day_cap, coalesce(h.day_cap, $2)) END AS day_cap,
            CASE WHEN w.service IS NULL THEN least(w.month_cap, coalesce(h.month_cap, $3)) END AS month_cap,
            CASE WHEN w.service IS NULL THEN least(w.margin, coalesce(h.margin, $4)) END AS margin
        FROM jsonb_to_record($1) AS w(service text, amount bigint, day_cap bigint, month_cap bigint, margin integer,
            answered_at timestamptz)
        LEFT JOIN held AS h ON h.service IS NOT DISTINCT FROM w.service
        WHERE (h.answered_at IS NULL OR h.answered_at < w.answered_at)
            AND CASE WHEN w.service IS NULL
                THEN w.day_cap < coalesce(h.day_cap, $2) OR w.month_cap < coalesce(h.month_cap, $3)
                    OR w.margin < coalesce(h.margin, $4)
                ELSE w.amount < h.amount END
    ), kept AS (
        INSERT INTO goals.todos (todo_id, keeper, what, opened_by, state, ended_by)
        SELECT gen_random_uuid(), $5, 'Keep the lower spending limit after a restore', 'agent', 'done', 'core' FROM low
        RETURNING todo_id
    )
    INSERT INTO goals.spend_cards
        (todo_id, kind, service, amount, day_cap, month_cap, margin, approved, answered_at)
    SELECT todo_id, CASE WHEN service IS NULL THEN 'caps' ELSE 'standing' END, service, amount, day_cap, month_cap,
        margin, true, answered_at
    FROM kept, low";

pub(crate) async fn newest(
    tx: &Transaction<'_>,
    earlier: Vec<Value>,
) -> Result<Vec<Value>, StoreError> {
    let rows = tx.query(NEWEST, &[&Json(earlier)]).await?;
    Ok(rows.iter().map(|r| r.get(0)).collect())
}

/// A value that differs whenever an allowance or limits were approved.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<String, StoreError> {
    Ok(tx.query_one(MARK, &[]).await?.get(0))
}

/// Answers how many were higher. A store without an agent keeps no card, because each needs a keeper.
pub(crate) async fn lower_again(tx: &Transaction<'_>, newest: &[Value]) -> Result<u64, StoreError> {
    let Some(keeper) = world::read::agents(tx).await?.into_iter().next() else {
        return Ok(0);
    };
    let usual = Caps::default();
    let mut lowered = 0;
    for one in newest {
        lowered += tx
            .execute(
                LOWER,
                &[
                    &Json(one),
                    &usual.day,
                    &usual.month,
                    &usual.margin_percent,
                    &keeper.id,
                ],
            )
            .await?;
    }
    Ok(lowered)
}
