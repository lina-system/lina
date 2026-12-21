//! Per-day, per-step, per-model, and per-agent World usage (`/usage/world`, lina#1951).
//!
//! Reads every agent's rows in that agent's own scope and keeps missing costs distinct from zero.

use std::collections::BTreeMap;
use std::time::SystemTime;

use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use super::super::{AppState, Refusal, Res, query, tagged_stamped};
use crate::day::{day_bounds, parse_zone, person_day, to_sys};
use crate::goals;
use crate::goals::drive::person_zone;
use crate::model::cache::Picodollars;
use crate::settings;
use crate::store::{AgentId, StoreError, Transaction};
use crate::world::models::WorldStep;

const WORLD_CALLS_ALL: &str = "SELECT started_at, selection, model, failed,
        CASE WHEN jsonb_typeof(usage -> 'cost') = 'number' THEN
            CASE WHEN (usage ->> 'cost')::numeric >= 0
                 THEN round((usage ->> 'cost')::numeric * 1000000000000)::text
            END
        END
    FROM public.model_calls
    WHERE selection LIKE 'world:%'";

const WORLD_CALLS_DAY: &str = "SELECT started_at, selection, model, failed,
        CASE WHEN jsonb_typeof(usage -> 'cost') = 'number' THEN
            CASE WHEN (usage ->> 'cost')::numeric >= 0
                 THEN round((usage ->> 'cost')::numeric * 1000000000000)::text
            END
        END
    FROM public.model_calls
    WHERE selection LIKE 'world:%' AND started_at >= $1 AND started_at < $2";

#[derive(Default)]
struct Tally {
    requests: i64,
    failed: i64,
    measured: i64,
    missing_cost: i64,
    cost: Picodollars,
}

impl Tally {
    fn record(&mut self, failed: bool, cost: Option<Picodollars>) {
        self.requests += 1;
        if failed {
            self.failed += 1;
        }
        match cost {
            Some(amount) => {
                self.measured += 1;
                self.cost = Picodollars(self.cost.0.saturating_add(amount.0));
            }
            None => self.missing_cost += 1,
        }
    }

    fn merge(&mut self, other: &Self) {
        self.requests += other.requests;
        self.failed += other.failed;
        self.measured += other.measured;
        self.missing_cost += other.missing_cost;
        self.cost = Picodollars(self.cost.0.saturating_add(other.cost.0));
    }

    fn measured_micro_usd(&self) -> Value {
        if self.measured == 0 {
            Value::Null
        } else {
            serde_json::from_str(&self.cost.micro_text()).expect("a decimal is a JSON number")
        }
    }
}

fn parse_date(raw: Option<String>) -> Result<Option<NaiveDate>, &'static str> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let date =
        NaiveDate::parse_from_str(&text, "%Y-%m-%d").map_err(|_| "date must be YYYY-MM-DD")?;
    if date.to_string() != text {
        return Err("date must be YYYY-MM-DD");
    }
    Ok(Some(date))
}

async fn read_agent(
    tx: &Transaction<'_>,
    agent: &str,
    zone: Tz,
    start_hour: u8,
    bounds: Option<(SystemTime, SystemTime)>,
    buckets: &mut BTreeMap<(String, String, String, String), Tally>,
) -> Result<(), StoreError> {
    let rows = match bounds {
        Some((start, end)) => tx.query(WORLD_CALLS_DAY, &[&start, &end]).await?,
        None => tx.query(WORLD_CALLS_ALL, &[]).await?,
    };
    for row in rows {
        let started_at: SystemTime = row.get(0);
        let selection: String = row.get(1);
        let Some(step) = WorldStep::from_selection(&selection) else {
            continue;
        };
        let model: String = row.get(2);
        let failed: bool = row.get(3);
        let cost = row
            .get::<_, Option<String>>(4)
            .and_then(|text| text.parse::<u128>().ok())
            .map(Picodollars);
        let day = person_day(DateTime::<Utc>::from(started_at), zone, start_hour).to_string();
        buckets
            .entry((day, step.name().to_owned(), model, agent.to_owned()))
            .or_default()
            .record(failed, cost);
    }
    Ok(())
}

pub(super) async fn world_usage(State(app): AppState, uri: Uri, headers: HeaderMap) -> Res {
    let date =
        parse_date(query(&uri, "date")).map_err(|e| Refusal::bad_request("invalid_date", e))?;
    let zone_name = person_zone(&app.services.store)
        .await
        .map_err(Refusal::store)?;
    let start_hour = app
        .shared(async |tx| settings::day_start_hour(tx).await)
        .await?;
    let zone = parse_zone(&zone_name);
    let bounds = date.map(|d| {
        let (start, end) = day_bounds(d, zone, start_hour);
        (to_sys(start), to_sys(end))
    });
    let agents = app.shared(async |tx| goals::agents(tx).await).await?;
    let mut buckets: BTreeMap<(String, String, String, String), Tally> = BTreeMap::new();
    for agent in &agents {
        let agent_id = AgentId::new(agent.id.clone());
        let mut local = BTreeMap::new();
        app.scoped(&agent_id, async |tx| {
            read_agent(tx, &agent.id, zone, start_hour, bounds, &mut local).await
        })
        .await?;
        for (key, tally) in local {
            buckets.entry(key).or_default().merge(&tally);
        }
    }
    let mut total = Tally::default();
    let rows: Vec<Value> = buckets
        .into_iter()
        .map(|((day, step, model, agent), tally)| {
            total.merge(&tally);
            json!({
                "day": day,
                "step": step,
                "model": model,
                "agent": agent,
                "requests": tally.requests,
                "failed": tally.failed,
                "measuredMicroUsd": tally.measured_micro_usd(),
                "missingCost": tally.missing_cost,
            })
        })
        .collect();
    Ok(tagged_stamped(
        &headers,
        json!({
            "zone": zone_name,
            "date": date.map(|d| d.to_string()),
            "rows": rows,
            "total": {
                "requests": total.requests,
                "failed": total.failed,
                "measuredMicroUsd": total.measured_micro_usd(),
                "missingCost": total.missing_cost,
            },
        }),
    ))
}
