//! `lina-core storage schedule`: where, how often and for how long the core backs itself up. The app changes the same
//! settings (`backup` in `GET /api/lina/settings`), and this command needs no app.

use std::path::Path;

use lina_core::settings::{self, SettingsWrite};
use lina_core::store::Store;
use serde_json::{Map, Value, json};

use super::storage_backup::FORGET_DAYS;
use crate::{Error, parse_pairs, required};

pub async fn run(args: &[&str]) -> Result<(), Error> {
    let store = Store::connect(&required("LINA_STORE_DSN")?, 1).await?;
    let backup = match args {
        [] => return show(&store).await,
        ["off"] => Value::Null,
        [target, flags @ ..] => {
            if !Path::new(target).is_dir() {
                return Err(Error::Storage(format!(
                    "{target} is not a folder on this machine"
                )));
            }
            let mut set = Map::from_iter([("target".to_owned(), json!(target))]);
            parse_pairs(flags, |flag, value| {
                match flag {
                    "--every" => set.insert("schedule".to_owned(), json!(value)),
                    "--keep" => {
                        let days: i64 = value.parse().map_err(|_| Error::Usage)?;
                        set.insert("keep_days".to_owned(), json!(days))
                    }
                    _ => return Err(Error::Usage),
                };
                Ok(())
            })?;
            Value::Object(set)
        }
    };
    let (patch, by) = (json!({ "backup": backup }), json!({ "kind": "cli" }));
    let written = store
        .shared(async |tx| settings::settings_patch(tx, &patch, &by).await)
        .await?;
    if let SettingsWrite::Invalid(faults) = written {
        let said: Vec<_> = faults
            .iter()
            .map(|(at, why)| format!("{at} {why}"))
            .collect();
        return Err(Error::Storage(said.join("; ")));
    }
    show(&store).await
}

async fn show(store: &Store) -> Result<(), Error> {
    match store.shared(settings::backup).await? {
        None => println!("backups are off"),
        Some(plan) => println!(
            "backups go to {} every {} and are kept for {} days{}",
            plan.target.display(),
            if plan.every.num_days() == 1 {
                "day".to_owned()
            } else {
                format!("{} days", plan.every.num_days())
            },
            plan.keep_days,
            if plan.keep_days > FORGET_DAYS {
                format!(
                    ": the last {FORGET_DAYS} can be restored, older ones hold the Desk repositories only"
                )
            } else {
                String::new()
            }
        ),
    }
    Ok(())
}
