//! Reading and accept modes switched off after a backup was made (lina#2225): what may be read and what starts work by
//! itself is kept beside the backups, and a restored store that allows more is held to it. Nothing is switched on.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio_postgres::types::Json;

use super::{EVENT, INSERT, SettingsRevision, changes, intake_config, merge, newest};
use crate::events;
use crate::intake::{AcceptMode, Source};
use crate::store::{StoreError, Transaction};

/// What the newest settings of a store allow.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Switches {
    /// The time of that revision, in seconds since the epoch.
    at: f64,
    /// The messengers, mailbox and calendar that are read, each with the digest of the vault item and the account in use.
    reading: BTreeMap<String, String>,
    accept: BTreeMap<String, AcceptMode>,
}

fn reading(settings: &Value) -> BTreeMap<String, String> {
    let channels = settings["channels"].as_object().into_iter().flatten();
    channels
        .filter(|(_, on)| **on == Value::Bool(true))
        .map(|(name, _)| {
            let reader = &settings["channel_readers"][name];
            let from = json!([reader["item"], reader["account"]]).to_string();
            (name.clone(), format!("{:x}", Sha256::digest(from)))
        })
        .collect()
}

/// Of the store, or of the list `earlier` when that is newer: a store restored by hand has the settings of before.
pub(crate) async fn switches(
    tx: &Transaction<'_>,
    earlier: Option<Switches>,
) -> Result<Option<Switches>, StoreError> {
    let current = newest(tx).await?;
    let config = intake_config(tx).await?;
    let accept = [("agent", Source::Agent), ("outside", Source::Outside)];
    let now = current.at.map(|at| Switches {
        at,
        reading: reading(&current.settings),
        accept: accept
            .map(|(name, source)| (name.to_owned(), config.accept_mode_for(source)))
            .into(),
    });
    Ok(match (now, earlier) {
        (Some(now), Some(earlier)) if earlier.at > now.at => Some(earlier),
        (None, earlier) => earlier,
        (now, _) => now,
    })
}

/// A value that differs whenever the settings changed.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<i32, StoreError> {
    Ok(newest(tx).await?.rev)
}

/// Answers how many were on. Settings of the store that are as new stay. The rest of the document is not checked, so an
/// older one that this program would refuse does not stop the restore.
pub(crate) async fn switch_off_again(
    tx: &Transaction<'_>,
    known: &Switches,
) -> Result<u64, StoreError> {
    let Some(held) = switches(tx, None).await? else {
        return Ok(0);
    };
    if held.at >= known.at {
        return Ok(0);
    }
    let mut off = 0;
    let mut patch = json!({});
    for (name, from) in &held.reading {
        if known.reading.get(name) != Some(from) {
            patch["channels"][name] = json!(false);
            off += 1;
        }
    }
    for (source, mode) in &held.accept {
        if let Some(allowed) = known.accept.get(source)
            && allowed < mode
        {
            patch["intake"]["accept_mode"][source] = json!(allowed);
            off += 1;
        }
    }
    if off == 0 {
        return Ok(0);
    }
    tx.execute(events::LOCK, &[]).await?;
    let current = newest(tx).await?;
    let mut settings = current.settings.clone();
    merge(&mut settings, &patch);
    let changed = Json(changes(&current.settings, &settings));
    let (by, none) = (json!({"kind": "core"}), None::<i32>);
    let row = tx
        .query_one(
            INSERT,
            &[
                &(current.rev + 1),
                &by,
                &current.rev,
                &settings,
                &changed,
                &none,
            ],
        )
        .await?;
    let rev = SettingsRevision::from_row(&row).rev;
    tx.execute(EVENT, &[&"revised", &format!("r{rev}")]).await?;
    Ok(off)
}
