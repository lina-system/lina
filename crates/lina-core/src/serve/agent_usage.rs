use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use serde_json::json;

use super::view::{stamped, tagged};
use super::{App, Refusal};
use crate::drive::person_zone;
use crate::store::AgentId;
use crate::work;

const SUMS: &str = "WITH edge AS (
        SELECT now() AS at,
            date_trunc('day', now() AT TIME ZONE $1::text) AT TIME ZONE $1::text AS day,
            date_trunc('week', now() AT TIME ZONE $1::text) AT TIME ZONE $1::text AS week,
            date_trunc('month', now() AT TIME ZONE $1::text) AT TIME ZONE $1::text AS month
    ), counted AS (
        SELECT ended_at, greatest(0, CASE
            WHEN jsonb_typeof(usage -> 'total_tokens') = 'number'
                THEN (usage ->> 'total_tokens')::numeric::bigint
            ELSE coalesce((CASE
                    WHEN jsonb_typeof(usage -> 'prompt_tokens') = 'number' THEN usage ->> 'prompt_tokens'
                    WHEN jsonb_typeof(usage -> 'input_tokens') = 'number' THEN usage ->> 'input_tokens'
                END)::numeric::bigint, 0)
                + coalesce((CASE
                    WHEN jsonb_typeof(usage -> 'completion_tokens') = 'number' THEN usage ->> 'completion_tokens'
                    WHEN jsonb_typeof(usage -> 'output_tokens') = 'number' THEN usage ->> 'output_tokens'
                END)::numeric::bigint, 0)
            END) AS tokens
        FROM memory.turns
        WHERE state = 'complete' AND ended_at IS NOT NULL AND jsonb_typeof(usage) = 'object'
    )
    SELECT coalesce(sum(tokens) FILTER (WHERE ended_at >= day AND ended_at <= at), 0)::bigint,
        coalesce(sum(tokens) FILTER (WHERE ended_at >= week AND ended_at <= at), 0)::bigint,
        coalesce(sum(tokens) FILTER (WHERE ended_at >= month AND ended_at <= at), 0)::bigint
    FROM counted CROSS JOIN edge";

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/usage/agents", get(agents))
}

#[derive(Clone, Copy, Default)]
struct Sums {
    today: i64,
    week: i64,
    month: i64,
}

fn view(agent: Option<&str>, sums: Sums) -> serde_json::Value {
    let mut row = json!({"today": sums.today, "week": sums.week, "month": sums.month});
    if let (Some(agent), Some(row)) = (agent, row.as_object_mut()) {
        row.insert("agent".to_owned(), json!(agent));
    }
    row
}

async fn agents(State(app): State<Arc<App>>, headers: HeaderMap) -> Result<Response, Refusal> {
    let store = &app.services.store;
    let zone = person_zone(store).await.map_err(Refusal::store)?;
    let ids = store
        .shared(async |transaction| work::agents(transaction).await)
        .await
        .map_err(Refusal::store)?;
    let mut rows = Vec::with_capacity(ids.len());
    let mut total = Sums::default();
    for agent in &ids {
        let sums = store
            .scoped(&AgentId::new(agent.id.clone()), async |transaction| {
                let row = transaction.query_one(SUMS, &[&zone]).await?;
                Ok(Sums {
                    today: row.get(0),
                    week: row.get(1),
                    month: row.get(2),
                })
            })
            .await
            .map_err(Refusal::store)?;
        total.today += sums.today;
        total.week += sums.week;
        total.month += sums.month;
        rows.push(view(Some(&agent.id), sums));
    }
    Ok(tagged(
        &headers,
        &stamped(json!({
            "zone": zone,
            "refinersIncluded": false,
            "agents": rows,
            "total": view(None, total),
        })),
    ))
}
