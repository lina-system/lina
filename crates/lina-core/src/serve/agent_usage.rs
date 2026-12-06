use std::collections::BTreeMap;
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
use crate::store::{AgentId, StoreError, Transaction};
use crate::work;

/// The tokens of what one agent's transaction can see, by purpose. A call is a row of `memory.model_calls`, counted at
/// the time it started. A complete turn from before that table has no call row, so its stored usage stands in for its
/// calls, counted at the time it ended, as the turn's purpose by its conversation's kind. In a transaction of no agent
/// the turns and conversations show no row, so it counts the calls of no agent only.
const SUMS: &str = "WITH edge AS (
        SELECT now() AS at,
            date_trunc('day', now() AT TIME ZONE $1::text) AT TIME ZONE $1::text AS day,
            date_trunc('week', now() AT TIME ZONE $1::text) AT TIME ZONE $1::text AS week,
            date_trunc('month', now() AT TIME ZONE $1::text) AT TIME ZONE $1::text AS month
    ), spent AS (
        SELECT started_at AS happened, purpose, usage FROM memory.model_calls
        UNION ALL
        SELECT turns.ended_at, CASE conversations.kind WHEN 'goal' THEN 'goal_turn' ELSE 'turn' END, turns.usage
        FROM memory.turns JOIN memory.conversations USING (conversation_id)
        WHERE turns.state = 'complete' AND turns.ended_at IS NOT NULL
            AND NOT EXISTS (SELECT 1 FROM memory.model_calls WHERE model_calls.turn_id = turns.turn_id)
    ), counted AS (
        SELECT happened, purpose, greatest(0, CASE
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
        FROM spent WHERE jsonb_typeof(usage) = 'object'
    )
    SELECT purpose,
        coalesce(sum(tokens) FILTER (WHERE happened >= day AND happened <= at), 0)::bigint,
        coalesce(sum(tokens) FILTER (WHERE happened >= week AND happened <= at), 0)::bigint,
        coalesce(sum(tokens) FILTER (WHERE happened >= month AND happened <= at), 0)::bigint
    FROM counted CROSS JOIN edge GROUP BY purpose";

pub(super) fn routes() -> Router<Arc<App>> {
    Router::new().route("/usage/agents", get(agents))
}

#[derive(Clone, Copy, Default)]
struct Sums {
    today: i64,
    week: i64,
    month: i64,
}

impl Sums {
    fn add(&mut self, other: Sums) {
        self.today += other.today;
        self.week += other.week;
        self.month += other.month;
    }

    fn spent(self) -> bool {
        self.today > 0 || self.week > 0 || self.month > 0
    }
}

/// What the transaction's calls spent, by purpose.
async fn by_purpose(
    transaction: &Transaction<'_>,
    zone: &str,
) -> Result<BTreeMap<String, Sums>, StoreError> {
    Ok(transaction
        .query(SUMS, &[&zone])
        .await?
        .iter()
        .map(|row| {
            (
                row.get::<_, String>(0),
                Sums {
                    today: row.get(1),
                    week: row.get(2),
                    month: row.get(3),
                },
            )
        })
        .collect())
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
    let mut purposes: BTreeMap<String, Sums> = BTreeMap::new();
    let mut merge = |spent: BTreeMap<String, Sums>| {
        let mut sums = Sums::default();
        for (purpose, each) in spent {
            sums.add(each);
            purposes.entry(purpose).or_default().add(each);
        }
        total.add(sums);
        sums
    };
    for agent in &ids {
        let spent = store
            .scoped(&AgentId::new(agent.id.clone()), async |transaction| {
                by_purpose(transaction, &zone).await
            })
            .await
            .map_err(Refusal::store)?;
        rows.push(view(Some(&agent.id), merge(spent)));
    }
    let none = store
        .shared(async |transaction| by_purpose(transaction, &zone).await)
        .await
        .map_err(Refusal::store)?;
    let no_agent = merge(none);
    let purposes: Vec<_> = purposes
        .into_iter()
        .filter(|(_, sums)| sums.spent())
        .map(|(purpose, sums)| {
            let mut row = view(None, sums);
            row["purpose"] = json!(purpose);
            row
        })
        .collect();
    Ok(tagged(
        &headers,
        &stamped(json!({
            "zone": zone,
            "refinersIncluded": true,
            "agents": rows,
            "purposes": purposes,
            "noAgent": view(None, no_agent),
            "total": view(None, total),
        })),
    ))
}
