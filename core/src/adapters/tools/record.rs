//! record: writes what the person logged in this turn as one typed entry, and reads entries with their day totals
//! (docs/core/records.md).

use chrono::{DateTime, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{Ctx, Needs, Step, ToolErr, Tools, arg_str, parse_args, refuse};
use crate::goals;
use crate::memory::admission;
use crate::memory::records::{self, Days, Declared, Entry, Observation};
use crate::outgoing;
use crate::store::Transaction;
use crate::talk::{picture, queries};

/// The most bytes of one result. A longer one is cut here to whole entries, never saved to a file: a forget finds the
/// results to scrub by the entries they name.
const BUDGET: usize = 16_000;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Types {},
    Add {
        record_type: String,
        fields: Map<String, Value>,
        day: Option<String>,
        photo: Option<usize>,
    },
    List {
        record_type: String,
        day: Option<String>,
        until: Option<String>,
    },
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "record",
        "Log what the person tells or shows you about their day as one typed entry, in the turn they say it: a line or a photo of a declared type becomes one entry. action types lists the declared types and their fields. action add writes one entry from the person's message of this turn; photo attaches one of that message's photos, counted from 0 in the order sent, image files included. Give a field you cannot read or that they did not say as null, never a guess of zero, and tell the person which fields came back unknown. Never give a total: list computes each day's totals from the entries. The same add again returns the entry already written, so for two of the same thing in one message give the count in a field or tell them apart in a text field. list shows the oldest entries that fit and says in left_out how many it left out; totals always cover them all.",
        obj!({
            "action": {"type": "string", "enum": ["types", "add", "list"]},
            "record_type": {"type": "string", "description": "A type that action types lists"},
            "fields": {"type": "object", "description": "add: the values by field name, as the type declares them"},
            "day": {"type": "string", "format": "date", "description": "add: the day it belongs to when that is not the day of the message. list: the first day, today when left out"},
            "photo": {"type": "integer", "minimum": 0, "description": "add: the photo of the person's message to attach"},
            "until": {"type": "string", "format": "date", "description": "list: the last day, the first day when left out"}
        }, "action"),
        Step::Memory,
        Some(BUDGET),
        |args| {
            format!("{} {}", arg_str(args, "action"), arg_str(args, "record_type"))
                .trim()
                .to_owned()
        },
        Ctx::new(needs),
        |ctx, args, _| async move {
            let action = parse_args::<Action>("record", args)?;
            Ok(ctx.tx(async |tx| run(tx, &ctx, action).await).await)
        },
    );
}

async fn run(tx: &Transaction<'_>, ctx: &Ctx, action: Action) -> Result<Value, ToolErr> {
    match action {
        Action::Types {} => Ok(json!({"types": records::types(tx).await?})),
        Action::Add {
            record_type,
            fields,
            day,
            photo,
        } => {
            let of = declared(tx, &record_type).await?;
            add(tx, ctx, &of, &fields, date("day", day)?, photo).await
        }
        Action::List {
            record_type,
            day,
            until,
        } => {
            let of = declared(tx, &record_type).await?;
            let from = match date("day", day)? {
                Some(day) => day,
                None => person_day(tx, ctx, outgoing::now_utc()).await?,
            };
            let Some(days) = Days::new(from, date("until", until)?.unwrap_or(from)) else {
                return refuse("until must be on or after day, and at most a year later");
            };
            let entries = records::list(tx, &of.record_type, days).await?;
            listed(
                &entries,
                &json!(records::totals(tx, &of.record_type, days).await?),
            )
        }
    }
}

/// The entries that fit beside the totals, oldest first, and how many were left out.
fn listed(entries: &[Entry], totals: &Value) -> Result<Value, ToolErr> {
    let Some(mut room) = BUDGET.checked_sub(totals.to_string().len() + 60) else {
        return refuse("the totals of these days are too long to show: ask for fewer days");
    };
    let shown: Vec<Value> = entries
        .iter()
        .map(|entry| json!(entry))
        .map_while(|entry| {
            room = room.checked_sub(entry.to_string().len() + 1)?;
            Some(entry)
        })
        .collect();
    let left_out = entries.len() - shown.len();
    let mut result = json!({"entries": shown, "totals": totals});
    if left_out > 0 {
        result["left_out"] = json!(left_out);
    }
    Ok(result)
}

fn date(name: &str, given: Option<String>) -> Result<Option<NaiveDate>, ToolErr> {
    match given.map(|day| day.parse()) {
        None => Ok(None),
        Some(Ok(day)) => Ok(Some(day)),
        Some(Err(_)) => refuse(format!("{name} must be a date such as 2026-01-31")),
    }
}

async fn declared(tx: &Transaction<'_>, name: &str) -> Result<Declared, ToolErr> {
    if let Some(found) = records::type_named(tx, name).await? {
        return Ok(found);
    }
    let types = records::types(tx).await?;
    let names: Vec<&str> = types.iter().map(|t| t.record_type.as_str()).collect();
    refuse(format!(
        "no record type {name:?} is declared; the declared types are: {}",
        if names.is_empty() {
            "none".to_owned()
        } else {
            names.join(", ")
        }
    ))
}

/// The person's day at an instant, which a day start later than midnight moves (docs/core/records.md).
async fn person_day(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    at: DateTime<Utc>,
) -> Result<NaiveDate, ToolErr> {
    let zone = goals::drive::zone_in_tx(tx, &ctx.agent).await?;
    let start_hour = crate::settings::day_start_hour(tx).await?;
    Ok(crate::day::person_day_in(at, &zone, start_hour))
}

async fn add(
    tx: &Transaction<'_>,
    ctx: &Ctx,
    of: &Declared,
    given: &Map<String, Value>,
    day: Option<NaiveDate>,
    photo: Option<usize>,
) -> Result<Value, ToolErr> {
    let fields = match of.contract.accept(given) {
        Ok(fields) => fields,
        Err(refused) => return refuse(format!("{refused}. Nothing was written.")),
    };
    let Some(source) = queries::record_source_message(tx, ctx.turn).await? else {
        return refuse(
            "This turn holds no message of the person's own to record from. Nothing was written.",
        );
    };
    let photos = picture::photos(&source.parts);
    let part = match photo {
        None => None,
        Some(position) => match photos.get(position).map(|at| i32::try_from(*at)) {
            Some(Ok(part)) => Some(part),
            _ => {
                return refuse(format!(
                    "the message has no photo {position}: it has {}, counted from 0. Nothing was written.",
                    photos.len()
                ));
            }
        },
    };
    if part.is_none() && fields.values().all(Value::is_null) {
        return refuse(
            "fields holds no known value and no photo is attached. Nothing was written.",
        );
    }
    let outside = crate::talk::records::outside_texts(tx, ctx.turn).await?;
    let outside: Vec<&str> = outside.iter().map(String::as_str).collect();
    let words = crate::talk::words(&source.content);
    if let Some((name, _)) = fields.iter().find(|(_, value)| {
        let said = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        !value.is_null() && admission::borrowed_from_context(&said, words, &outside)
    }) {
        return refuse(format!(
            "{name} appears only in forwarded or pasted text, not in the person's own words. Nothing was written."
        ));
    }
    let day = match day {
        Some(day) => day,
        None => person_day(tx, ctx, source.said_at.into()).await?,
    };
    let added = records::add(
        tx,
        &Observation {
            of,
            fields,
            day,
            message_id: source.message_id,
            message_uid: &source.uid,
            photo: part,
        },
    )
    .await?;
    let mut result = json!({"entry": records::detail(tx, added.id).await?.map(|d| d.entry)});
    if result.to_string().len() > BUDGET
        && let Some(entry) = result["entry"].as_object_mut()
    {
        entry.remove("fields");
    }
    if added.replayed {
        result["known"] = json!(true);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_list_keeps_whole_entries_and_names_how_many_it_left_out() {
        let entry = Entry {
            id: uuid::Uuid::nil(),
            record_type: "walk".to_owned(),
            version: 1,
            revision: 1,
            day: "2026-12-05".to_owned(),
            observed_at: "2026-12-05T08:00:00Z".to_owned(),
            grade: "owner".to_owned(),
            fields: vec![records::Kept {
                name: "route".to_owned(),
                value: json!("x".repeat(500)),
                unit: None,
            }],
            unknown: Vec::new(),
            sources: json!([]),
            recorded_at: "2026-12-05T08:00:00Z".to_owned(),
            replaced_at: None,
        };
        let Ok(result) = listed(&vec![entry; 60], &json!([])) else {
            panic!("refused")
        };
        let shown = result["entries"].as_array().unwrap().len();
        assert!(shown > 1 && result["left_out"] == 60 - shown);
        assert!(result.to_string().len() <= BUDGET);
        assert!(listed(&[], &json!("x".repeat(BUDGET))).is_err());
    }
}
