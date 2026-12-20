//! day_start: sets the hour (0..=23) when the person's day begins, or resets it to midnight.

use serde::Deserialize;
use serde_json::json;

use super::{Ctx, Needs, Step, Tools, err, parse_args, store_err};
use crate::settings::{self, SettingsWrite};

#[derive(Deserialize)]
struct Arguments {
    #[serde(default)]
    hour: Option<i64>,
}

pub fn register(tools: &mut Tools, needs: &Needs) {
    tools.add(
        "day_start",
        "Set the local hour (0-23) when the person's day begins for due dates, daily limits, usage by day, and daily alerts. Omit hour or pass null to reset to midnight (0). Clock times such as routines, quiet hours, notice times, and memory dates do not move.",
        obj!({
            "hour": {"type": ["integer", "null"], "minimum": 0, "maximum": 23, "description": "Local hour (0-23) when the day begins, or null for midnight"}
        }),
        Step::Other,
        None,
        |a| match a["hour"].as_i64() {
            Some(h) => format!("day start {h:02}:00"),
            None => "day start 00:00".to_owned(),
        },
        Ctx::new(needs),
        |ctx, args, _| async move {
            let parsed = parse_args::<Arguments>("day_start", args)?;
            let hour = match parsed.hour {
                None => None,
                Some(h) if (0..=23).contains(&h) => Some(h as u8),
                Some(_) => return Err(err("hour must be a whole number from 0 to 23")),
            };
            let by = json!({"kind": "app", "principal": crate::day::OWNER_PERSON, "device": ctx.agent.as_str()});
            let written = ctx
                .store
                .shared(async |tx| settings::write_day_start_hour(tx, hour, &by).await)
                .await
                .map_err(store_err)?;
            match written {
                SettingsWrite::Written { .. } => {
                    ctx.store.notify();
                    Ok(json!({ "day_start_hour": hour.unwrap_or(crate::day::DEFAULT_DAY_START_HOUR) }))
                }
                SettingsWrite::Invalid(faults) => Err(err(faults
                    .into_iter()
                    .map(|(p, f)| if p.is_empty() { f } else { format!("{p}: {f}") })
                    .collect::<Vec<_>>()
                    .join("; "))),
                SettingsWrite::Stale { .. } => {
                    Err(err("settings changed concurrently; retry"))
                }
            }
        },
    );
}
