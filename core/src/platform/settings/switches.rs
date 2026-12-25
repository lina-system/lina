//! Reading and accept modes switched off after a backup was made (lina#2225): what may be read and what starts work by
//! itself is kept beside the backups, and a restored store that allows more is held to it. Nothing is switched on.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio_postgres::Client;
use tokio_postgres::types::Json;

use super::{EVENT, INSERT, SettingsRevision, changes, intake_config, merge, newest};
use crate::events;
use crate::intake::{AcceptMode, Source};
use crate::store::{StoreError, Transaction};

/// Without the functions of [`super::NEWEST`], which an older store lacks.
const NEWEST_AT: &str =
    "SELECT extract(epoch FROM at)::float8 FROM public.settings ORDER BY rev DESC LIMIT 1";

/// What the newest settings of a store allow.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Switches {
    /// The time of that revision, in seconds since the epoch. 0 for a store without one, where the defaults hold.
    at: f64,
    /// The messengers, mailbox and calendar that are read, each with the digest of the vault item, its field and
    /// the account in use.
    reading: BTreeMap<String, String>,
    accept: BTreeMap<String, AcceptMode>,
}

fn reading(settings: &Value) -> BTreeMap<String, String> {
    let channels = settings["channels"].as_object().into_iter().flatten();
    channels
        .filter(|(_, on)| **on == Value::Bool(true))
        .map(|(name, _)| {
            let reader = &settings["channel_readers"][name];
            let from = json!([reader["item"], reader["field"], reader["account"]]).to_string();
            (
                name.clone(),
                base16ct::lower::encode_string(&Sha256::digest(from)),
            )
        })
        .collect()
}

/// Of the store, or of the list `earlier` when that is newer: a store restored by hand has the settings of before.
pub(crate) async fn switches(
    tx: &Transaction<'_>,
    earlier: Option<Switches>,
) -> Result<Switches, StoreError> {
    let current = newest(tx).await?;
    let config = intake_config(tx).await?;
    let accept = [("agent", Source::Agent), ("outside", Source::Outside)];
    let now = Switches {
        at: current.at.unwrap_or(0.0),
        reading: reading(&current.settings),
        accept: accept
            .map(|(name, source)| (name.to_owned(), config.accept_mode_for(source)))
            .into(),
    };
    Ok(match earlier {
        Some(earlier) if earlier.at > now.at => earlier,
        _ => now,
    })
}

/// A value that differs whenever the settings changed.
pub(crate) async fn mark(tx: &Transaction<'_>) -> Result<i32, StoreError> {
    Ok(newest(tx).await?.rev)
}

/// When the newest settings of a store were written, in seconds since the epoch, or 0 without any. A restore asks before
/// it migrates the store, because a migration can write a revision, which has the time of the restore.
pub async fn settings_at(client: &Client) -> Result<f64, StoreError> {
    let kept = "SELECT to_regclass('public.settings') IS NOT NULL";
    if !client.query_one(kept, &[]).await?.get::<_, bool>(0) {
        return Ok(0.0);
    }
    let row = client.query_opt(NEWEST_AT, &[]).await?;
    Ok(row.map_or(0.0, |row| row.get(0)))
}

/// Answers how many were on. Settings of the store that are as new stay; `held_at` is their time in the backup. The rest
/// of the document is not checked, so an older one that this program would refuse does not stop the restore.
pub(crate) async fn switch_off_again(
    tx: &Transaction<'_>,
    known: &Switches,
    held_at: f64,
) -> Result<u64, StoreError> {
    if held_at >= known.at {
        return Ok(0);
    }
    let held = switches(tx, None).await?;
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
    write_again(tx, &patch).await?;
    Ok(off)
}

/// Writes `patch` over the settings of a restored store without checking the rest of the document.
pub(crate) async fn write_again(tx: &Transaction<'_>, patch: &Value) -> Result<(), StoreError> {
    tx.execute(events::LOCK, &[]).await?;
    let current = newest(tx).await?;
    let mut settings = current.settings.clone();
    merge(&mut settings, patch);
    let changed = Json(changes(&current.settings, &settings));
    let (by, none) = (
        json!({"kind": "cli", "principal": "owner", "device": "local"}),
        None::<i32>,
    );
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::reading;

    #[test]
    fn a_reader_that_reads_another_secret_or_account_has_another_digest() {
        let mail = |item: &str, field: &str, account: &str| {
            let reader = json!({"item": item, "field": field, "account": account});
            reading(&json!({"channels": {"mail": true}, "channel_readers": {"mail": reader}}))
        };
        let one = mail("Mail", "token", "a");
        assert_eq!(one, mail("Mail", "token", "a"));
        for other in [
            mail("Other", "token", "a"),
            mail("Mail", "other", "a"),
            mail("Mail", "token", "b"),
        ] {
            assert_ne!(one, other);
        }
    }
}
