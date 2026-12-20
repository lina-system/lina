//! cache_breaks: the prompt-cache breaks of the calling agent's conversations on one local day of the person (lina#20),
//! read in the agent's own scope from the same ledger as the owner's usage page.

use chrono::{DateTime, SecondsFormat, Utc};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Ctx, Needs, Step, Tools, err, parse_args, store_err};
use crate::model::cache::{self, Break, Day, Picodollars};

#[derive(Deserialize)]
struct Arguments {
    #[serde(default)]
    date: Option<String>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "cache_breaks",
        "Call this when the person asks whether a conversation's prompt cache broke, or what rewriting it cost. It reads the model calls recorded for your conversations on one day of the person's calendar: each break with its conversation, time, cause and rewrite cost, and how many calls lacked the counts to tell.",
        obj!({
            "date": {"type": "string", "description": "The day, written YYYY-MM-DD. Leave it out for today."}
        }),
        Step::Other,
        None,
        |a| format!("prompt-cache breaks of {}", a["date"].as_str().unwrap_or("today")),
        Ctx::new(needs),
        |ctx, args, _| async move {
            let date = parse_args::<Arguments>("cache_breaks", args)?.date;
            let zone = cache::zone(&ctx.store).await.map_err(store_err)?;
            let start_hour = ctx
                .store
                .shared(async |tx| crate::settings::day_start_hour(tx).await)
                .await
                .map_err(store_err)?;
            let date = cache::asked_day(zone, start_hour, date.as_deref()).map_err(err)?;
            Ok(ctx
                .tx(async |tx| {
                    let day = Day::of(date, cache::day_of(tx, zone, start_hour, date).await?);
                    Ok(answer(zone, &day))
                })
                .await)
        },
    );
}

fn usd(cost: Option<Picodollars>) -> Value {
    cost.map_or(Value::Null, |c| {
        serde_json::from_str(&c.usd_text()).expect("a decimal is a JSON number")
    })
}

fn answer(zone: Tz, day: &Day) -> Value {
    let mut out = json!({
        "date": day.date.to_string(),
        "zone": zone.name(),
        "breaks": day.breaks.iter().map(|b| one(zone, b)).collect::<Vec<_>>(),
        "known_rewrite_usd": usd(Some(day.known())),
        "unpriced_breaks": day.unpriced(),
        "insufficient_calls": day.insufficient,
    });
    if day.insufficient > 0 {
        out["note"] = json!(format!(
            "Calls this day that could not be assessed: {}. The gateway did not report the cache counts a break needs, \
             so they are not breaks and not proven intact either.",
            day.insufficient
        ));
    }
    out
}

fn one(zone: Tz, b: &Break) -> Value {
    let at = DateTime::<Utc>::from_timestamp_millis(b.at)
        .expect("a stored time is in range")
        .with_timezone(&zone)
        .to_rfc3339_opts(SecondsFormat::Millis, false);
    let mut out = json!({
        "conversation": b.conversation,
        "session": if b.purpose == "goal_turn" { "goal session" } else { "conversation" },
        "at": at,
        "cause": b.cause.name(),
        "rewrite_tokens": b.tokens(),
        "rewrite_usd": usd(b.cost()),
    });
    if let Some(detail) = b.cause.detail() {
        out["detail"] = json!(detail);
    }
    out
}
