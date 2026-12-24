//! Prompt-cache breaks of a local day (`/usage/cache-breaks`, lina#20), and the optional daily alert on their cost.

use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use super::super::{AppState, Refusal, Res, query, tagged_stamped};
use crate::goals;
use crate::model::cache::{self, Break, Day, Ledger, Picodollars, zone};
use crate::outgoing::{self, NewOutgoing};
use crate::settings;
use crate::store::{AgentId, Store, StoreError};

/// The item kind of the daily alert, whose item is the day.
const ITEM_KIND: &str = "cache_breaks";

/// Every agent's breaks of the turns with a request on `day`, each read in that agent's own scope.
async fn owner_day(
    store: &Store,
    zone: Tz,
    day_start_hour: u8,
    day: NaiveDate,
) -> Result<Ledger, StoreError> {
    let agents = store.shared(async |tx| goals::agents(tx).await).await?;
    let mut all = Ledger::default();
    for agent in agents {
        let one = store
            .scoped(&AgentId::new(agent.id), async |tx| {
                cache::day_of(tx, zone, day_start_hour, day).await
            })
            .await?;
        all.breaks.extend(one.breaks);
        all.insufficient.extend(one.insufficient);
    }
    all.breaks
        .sort_by(|a, b| (a.at, &a.agent, &a.conversation).cmp(&(b.at, &b.agent, &b.conversation)));
    Ok(all)
}

fn stamp(at: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(at)
        .expect("a stored time is in range")
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn micro(cost: Option<Picodollars>) -> Value {
    cost.map_or(Value::Null, |c| {
        serde_json::from_str(&c.micro_text()).expect("a decimal is a JSON number")
    })
}

fn view(b: &Break) -> Value {
    json!({
        "agent": b.agent,
        "conversation": b.conversation,
        "turn": b.turn,
        "purpose": b.purpose,
        "at": stamp(b.at),
        "cause": b.cause.name(),
        "detail": b.cause.detail(),
        "calls": b.charges.iter().map(|c| c.call.parse::<i64>().expect("a call id is a number")).collect::<Vec<_>>(),
        "rewriteTokens": b.tokens(),
        "rewriteMicroUsd": micro(b.cost()),
    })
}

pub(super) async fn cache_breaks(State(app): AppState, uri: Uri, headers: HeaderMap) -> Res {
    let store = &app.services.store;
    let zone = zone(store).await.map_err(Refusal::store)?;
    let start_hour = store
        .shared(async |tx| settings::day_start_hour(tx).await)
        .await
        .map_err(Refusal::store)?;
    let date = cache::asked_day(zone, start_hour, query(&uri, "date").as_deref())
        .map_err(|e| Refusal::bad_request("invalid_date", e))?;
    let day = Day::of(
        date,
        owner_day(store, zone, start_hour, date)
            .await
            .map_err(Refusal::store)?,
    );
    Ok(tagged_stamped(
        &headers,
        json!({
            "date": date.to_string(),
            "zone": zone.name(),
            "breaks": day.breaks.iter().map(view).collect::<Vec<_>>(),
            "knownMicroUsd": micro(Some(day.known())),
            "unpricedBreaks": day.unpriced(),
            "insufficientCalls": day.insufficient,
        }),
    ))
}

fn dollars(micro: u64) -> String {
    let text = format!("{}.{:06}", micro / 1_000_000, micro % 1_000_000);
    let trimmed = text.trim_end_matches('0');
    let cents = trimmed.split_once('.').map_or(0, |(_, f)| f.len());
    if cents < 2 {
        format!("{}.{:02}", micro / 1_000_000, (micro % 1_000_000) / 10_000)
    } else {
        trimmed.to_owned()
    }
}

/// Sends the day's one alert when it is on and the known rewrite cost of the person's local day has passed the
/// threshold. The `once_key` holds it to one a day whatever runs it: a replay, a restart, two checks at once. Nobody
/// answers the alert and no screen opens it, so the icon stops counting it when its day is over.
pub(in crate::adapters::serve) async fn alert(store: &Store) -> Result<bool, StoreError> {
    let (wanted, start_hour) = store
        .shared(async |tx| {
            Ok((
                settings::cache_break_alert(tx).await?,
                settings::day_start_hour(tx).await?,
            ))
        })
        .await?;
    let zone = zone(store).await?;
    let now = outgoing::now_utc();
    let day = cache::local_day(zone, start_hour, now.timestamp_millis());
    let over = store
        .shared(async |tx| outgoing::end_others(tx, ITEM_KIND, &day.to_string()).await)
        .await?;
    if over > 0 {
        store.notify();
    }
    if !wanted.enabled {
        return Ok(false);
    }
    let once_key = format!("cache-break:owner:{day}");
    let sent = store
        .shared(async |tx| {
            Ok(tx
                .query_opt(
                    "SELECT FROM public.outgoing WHERE once_key = $1",
                    &[&once_key],
                )
                .await?
                .is_some())
        })
        .await?;
    if sent {
        return Ok(false);
    }
    let ledger = owner_day(store, zone, start_hour, day).await?;
    let threshold = Picodollars::of_micro(wanted.threshold_micro_usd);
    let Some(crossed) = cache::crossing(&ledger.breaks, zone, start_hour, day, threshold) else {
        return Ok(false);
    };
    let at = ledger
        .breaks
        .iter()
        .find(|b| b.charges.iter().any(|c| c.call == crossed.call))
        .expect("the crossing call is one of the day's breaks");
    let title = format!(
        "Prompt cache rewrites today cost more than ${}",
        dollars(wanted.threshold_micro_usd)
    );
    let body = format!(
        "{} cache breaks so far on {day}. Open usage for each conversation, time and cause.",
        ledger.breaks.iter().filter(|b| b.day == day).count()
    );
    let day_text = day.to_string();
    let written = store
        .shared(async |tx| {
            match outgoing::record(
                tx,
                NewOutgoing {
                    agent: &at.agent,
                    kind: outgoing::Kind::Monitor,
                    purpose: Some(outgoing::Purpose::Answer),
                    item_kind: Some(ITEM_KIND),
                    item_id: Some(&day_text),
                    title: &title,
                    body: &body,
                    attention: None,
                    due_at: None,
                    deliver_after: None,
                    once_key: Some(&once_key),
                    blocking: false,
                    irreversible_loss_on_wait: false,
                    monitor_exceeded: true,
                    failed_or_stopped_run: false,
                },
                now,
                zone.name(),
            )
            .await
            {
                Ok(id) => Ok(id.is_some()),
                Err(outgoing::OutgoingError::Store(error)) => Err(error),
                Err(error) => {
                    eprintln!("lina-core: the cache-break alert is not recorded: {error}");
                    Ok(false)
                }
            }
        })
        .await?;
    if written {
        store.notify();
    }
    Ok(written)
}
