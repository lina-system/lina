// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The alerts to the owner's Telegram chat in Psyche's delivery ledger.
//!
//! Each part of an alert is one delivery. It is recorded and ended in the transaction of the
//! journal entry that says so. The right to send is taken between the two, on the connection of
//! [`BackendStore`], because the ledger wants every attempt on disk before it is made.
//!
//! Every attempt and its end are in the [`SendLedger`](crate::SendLedger) too, which a restored backup does
//! not take back. The records are brought up to it at the start and before each attempt. When it cannot be
//! read or written, nothing is sent, and everything else goes on.
//!
//! The message in the ledger is only the ID of the part. The text stays with its request, so the
//! records name nobody and outlive a withdrawal, and what may have arrived is never sent again.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};

use lina_contract::backend::*;
use psyche_system::backend::Error;
use psyche_system::backend::channel::{Outbound, Place};
use psyche_system::backend::delivery::{Deliveries, Delivery, Found, Receipt, Sent, State};
use psyche_system::backend::store::{Change, Row, RowError, Store};
use psyche_system::outlets::BoxFuture;
use psyche_system::outlets::delivery::{Attempts, Stage, Standing};
use psyche_system::types::At;

use crate::backend_store::{BackendStore, JoinedStore};
use crate::database::down;
use crate::journal::JournalStore;

const ALERT: &str = "telegram/alert/";
/// How long an ended part is remembered. The journal keeps its end for good, so this only decides how
/// long a receipt for an attempt that was never made can still be told from a late one.
const KEPT: u64 = 7 * 24 * 60 * 60 * 1000;

fn id_of(part: AlertPart) -> String {
    format!("{ALERT}{}:{}", part.alert, part.part)
}

fn part_of(id: &str) -> Option<AlertPart> {
    let (alert, part) = id.strip_prefix(ALERT)?.split_once(':')?;
    Some(AlertPart {
        alert: Uuid::parse(alert)?,
        part: part.parse().ok()?,
    })
}

fn state_of(delivery: &Delivery) -> AlertState {
    match &delivery.state {
        State::Planned
        | State::Failed {
            retry_ms: Some(_), ..
        } => AlertState::Due,
        State::Dispatching | State::Uncertain { .. } => AlertState::Out,
        State::Delivered(_) => AlertState::Received,
        State::Failed { retry_ms: None, .. } | State::Cancelled | State::Altered { .. } => {
            AlertState::Refused
        }
    }
}

fn fault(error: Error) -> Fault {
    match error {
        // Without the ledger of attempts nothing was sent. The conversation does not need it.
        Error::Unsure(_) | Error::Conflict | Error::Ledger(_) => {
            Fault::new(FaultKind::Transient, error.to_string())
        }
        error => down(format!("the delivery ledger: {error}")),
    }
}

/// Records what became of an attempt. `None` when there was no such attempt.
async fn settle(
    store: &dyn Store,
    id: &str,
    attempt: u32,
    outcome: AlertOutcome,
    at: At,
) -> Result<Option<Delivery>, Error> {
    let ledger = Deliveries::new(store);
    let old = ledger.get(id).await?;
    let Some(old) = old.filter(|old| (1..=old.attempts).contains(&attempt)) else {
        return Ok(None);
    };
    // A restart makes an attempt unknown, and the bridge can still say what became of it.
    let unknown = matches!(old.state, State::Uncertain { .. }) && old.attempts == attempt;
    let refused = |retry_after_ms| Sent::Refused {
        reason: "Telegram did not take it".into(),
        retry_after_ms,
    };
    let sent = match outcome {
        AlertOutcome::Received => Sent::Delivered(Receipt {
            // The bridge does not pass on Telegram's own ID.
            message: format!("{id}#{attempt}"),
            at_ms: at.0,
        }),
        AlertOutcome::NotReceived { .. } | AlertOutcome::Refused if unknown => {
            let retry_ms = match outcome {
                AlertOutcome::NotReceived { retry_after_ms } => {
                    Some(at.0.saturating_add(retry_after_ms))
                }
                _ => None,
            };
            return settle_unknown(store, id, attempt, retry_ms, at)
                .await
                .map(Some);
        }
        AlertOutcome::NotReceived { retry_after_ms } => refused(Some(retry_after_ms)),
        AlertOutcome::Refused => refused(None),
        AlertOutcome::Unknown => Sent::Unknown {
            reason: "the bridge does not know whether it arrived".into(),
        },
    };
    match ledger.settle(id, attempt, sent, at).await {
        // The record has the result all the same. The ledger of attempts still says that it may have
        // arrived, so a restored backup does not send it again.
        Err(Error::Ledger(_)) => ledger.get(id).await,
        done => done.map(Some),
    }
}

/// The bridge says after a restart that an attempt did not arrive. Psyche's own calls for that keep
/// neither the time of the next attempt nor that there is none. So the ledger of attempts gets the end
/// first, and the record takes it from there.
async fn settle_unknown(
    store: &dyn Store,
    id: &str,
    attempt: u32,
    retry_ms: Option<u64>,
    at: At,
) -> Result<Delivery, Error> {
    let ledger = Deliveries::new(store);
    if let Some(log) = store.attempts() {
        let logged = log.record(id, attempt, Stage::Failed { retry_ms }).await;
        if logged.is_ok() {
            match ledger.caught_up(id, at).await {
                Err(Error::Ledger(_)) => {}
                done => return done,
            }
        }
    }
    let done = match retry_ms {
        Some(_) => ledger.resolve(id, attempt, Found::Absent, at).await,
        None => ledger.give_up(id, at).await,
    };
    match done {
        // As above, the record has it.
        Err(Error::Ledger(_)) => ledger.get(id).await?.ok_or(Error::NoSuch),
        done => done,
    }
}

/// Puts the attempt of a claim whose answer was lost into the ledger of attempts, before it is handed
/// out. The claim ended between its record and this.
async fn begin(store: &dyn Store, id: &str, attempt: u32) -> Result<(), Error> {
    let Some(log) = store.attempts() else {
        return Ok(());
    };
    let begun = async {
        match log.standing(id).await? {
            Some(Standing {
                attempt: last,
                stage: Stage::Dispatching,
            }) if last == attempt => return Ok(()),
            // The record was free to go, so somebody knew that the one before it did not arrive.
            Some(Standing {
                attempt: last,
                stage: Stage::Dispatching | Stage::Uncertain,
            }) if last < attempt => log.record(id, attempt, Stage::Planned).await?,
            _ => {}
        }
        log.begin(id, attempt).await
    };
    begun.await.map_err(|error| Error::Ledger(error.0))
}

/// The end is in the journal with this transaction, so nobody has to be told of it.
async fn noted(ledger: Deliveries<'_>, id: &str) -> Result<(), Error> {
    for notice in ledger.notices().await? {
        if notice.delivery == id {
            ledger.noted(&notice).await?;
        }
    }
    Ok(())
}

/// The records in memory. The table has no index, so every read of one record looks at all of them, and
/// the ledger reads one at a time. It is the only one that reads or writes here, so every version fits.
struct Draft {
    saved: BTreeMap<String, Row>,
    rows: Mutex<BTreeMap<String, Row>>,
    attempts: Option<Arc<dyn Attempts>>,
}

impl Draft {
    async fn of(store: &BackendStore) -> Result<Self, RowError> {
        let saved: BTreeMap<_, _> = store.scan("").await?.into_iter().collect();
        let rows = Mutex::new(saved.clone());
        Ok(Self {
            saved,
            rows,
            attempts: store.ledger().cloned(),
        })
    }

    fn rows(&self) -> MutexGuard<'_, BTreeMap<String, Row>> {
        self.rows.lock().expect("the draft")
    }

    /// What became of the records, as one commit.
    fn changes(&self) -> Vec<Change> {
        let rows = self.rows();
        let keys: BTreeSet<_> = self.saved.keys().chain(rows.keys()).collect();
        let changed = keys.into_iter().filter_map(|key| {
            let (old, new) = (self.saved.get(key), rows.get(key));
            (old != new).then(|| Change {
                key: key.clone(),
                expect: old.map_or(0, |row| row.version),
                body: new.map(|row| row.body.clone()),
            })
        });
        changed.collect()
    }
}

impl Store for Draft {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Row>, RowError>> {
        Box::pin(async move { Ok(self.rows().get(key).cloned()) })
    }

    fn scan<'a>(&'a self, prefix: &'a str) -> BoxFuture<'a, Result<Vec<(String, Row)>, RowError>> {
        Box::pin(async move {
            let rows = self.rows();
            let from = rows.range(prefix.to_owned()..);
            let found = from.take_while(|(key, _)| key.starts_with(prefix));
            Ok(found.map(|(key, row)| (key.clone(), row.clone())).collect())
        })
    }

    fn commit(&self, changes: Vec<Change>) -> BoxFuture<'_, Result<(), RowError>> {
        Box::pin(async move {
            let mut rows = self.rows();
            for Change { key, expect, body } in changes {
                match body {
                    Some(body) => {
                        let version = expect + 1;
                        rows.insert(key, Row { version, body });
                    }
                    None => drop(rows.remove(&key)),
                }
            }
            Ok(())
        })
    }

    fn durable(&self) -> bool {
        false
    }

    fn attempts(&self) -> Option<&dyn Attempts> {
        self.attempts.as_deref()
    }
}

impl AlertLedger for JournalStore {
    fn recover(&mut self, at: u64) -> Result<Vec<(AlertPart, AlertState)>, Fault> {
        let (database, store) = self.backend()?;
        let known = database.runtime.block_on(async {
            let draft = Draft::of(store).await?;
            let ledger = Deliveries::new(&draft);
            ledger.recover(At(at)).await?;
            for delivery in ledger.open().await? {
                match ledger.caught_up(&delivery.id, At(at)).await {
                    Ok(_) => {}
                    // No claim succeeds without it either.
                    Err(Error::Ledger(_)) => break,
                    Err(error) => return Err(error),
                }
            }
            ledger.forget(At(at.saturating_sub(KEPT))).await?;
            let mut known = ledger.open().await?;
            // These ends are not in the journal.
            for notice in ledger.notices().await? {
                known.extend(ledger.get(&notice.delivery).await?);
            }
            store.commit(draft.changes()).await?;
            Ok(known)
        });
        let known = known.map_err(fault)?;
        let part = |delivery: &Delivery| Some((part_of(&delivery.id)?, state_of(delivery)));
        Ok(known.iter().filter_map(part).collect())
    }

    fn enqueue(
        &mut self,
        part: AlertPart,
        bot: i64,
        at: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<(), Fault> {
        let id = id_of(part);
        let place = Place {
            channel: "telegram".into(),
            room: bot.to_string(),
            topic: None,
        };
        let message = Outbound::text(place, id.as_str());
        let done = self.append_with(key, part.alert, entry, async |database, tx| {
            let store = JoinedStore::join(database, tx, None).await?;
            let ledger = Deliveries::new(&store);
            ledger.enqueue(&id, &message, At(at)).await.map_err(fault)?;
            Ok(true)
        });
        match done? {
            Appended::New => Ok(()),
            Appended::Exists => Err(taken_key()),
        }
    }

    fn claim(&mut self, part: AlertPart, at: u64) -> Result<Option<u32>, Fault> {
        let id = id_of(part);
        let (database, store) = self.backend()?;
        let number = database.runtime.block_on(async {
            let ledger = Deliveries::new(store);
            let mut claimed = ledger.claim(&id, At(at)).await;
            if let Err(Error::NotYet(due)) = claimed {
                let found = ledger.get(&id).await.map_err(fault)?;
                // The time was set by a clock that was set back since, so it says nothing.
                if found.is_some_and(|found| found.changed_ms > at) {
                    claimed = ledger.claim(&id, At(due)).await;
                }
            }
            match claimed {
                Ok(attempt) => return Ok(Some(attempt.number)),
                // Nobody was given an attempt that is still open. So this one is from a claim whose
                // answer was lost, now or the last time.
                Err(Error::InFlight | Error::Unsure(_)) => {}
                Err(Error::CheckFirst | Error::Finished | Error::NotYet(_)) => return Ok(None),
                Err(error) => return Err(fault(error)),
            }
            let found = ledger.get(&id).await.map_err(fault)?;
            match found.ok_or(Error::NoSuch).map_err(fault)? {
                found if found.state == State::Dispatching => {
                    let begun = begin(store, &id, found.attempts).await;
                    begun.map_err(fault).map(|()| Some(found.attempts))
                }
                found if state_of(&found) == AlertState::Due => Err(Fault::new(
                    FaultKind::Transient,
                    "the attempt was not saved; try it again",
                )),
                _ => Ok(None),
            }
        })?;
        // Another core may have taken over before the claim, and would hand out the same attempt.
        if number.is_some() && !self.still_writes() {
            return Err(down(
                "the connection to PostgreSQL ended while an alert was handed out; it was not sent",
            ));
        }
        Ok(number)
    }

    fn settle(
        &mut self,
        part: AlertPart,
        attempt: u32,
        outcome: AlertOutcome,
        at: u64,
        key: LogKey,
        entry: &Entry,
    ) -> Result<Option<AlertState>, Fault> {
        let id = id_of(part);
        if matches!(
            outcome,
            AlertOutcome::NotReceived { .. } | AlertOutcome::Unknown
        ) {
            // Nothing of it belongs in the journal, so it goes the way of a claim. There a lost
            // answer costs only a new connection, and not the one that holds the journal's lock.
            if !self.still_writes() {
                return Err(down(
                    "the connection to PostgreSQL ended; the journal has to be read again first",
                ));
            }
            let (database, store) = self.backend()?;
            let state = database.runtime.block_on(async {
                let mut done = settle(store, &id, attempt, outcome, At(at)).await;
                if matches!(done, Err(Error::Unsure(_))) {
                    // Doing it twice is the same as doing it once.
                    done = settle(store, &id, attempt, outcome, At(at)).await;
                }
                done
            });
            let state = state.map_err(fault)?.as_ref().map(state_of);
            if !state.is_some_and(AlertState::ended) {
                return Ok(state);
            }
        }
        let mut state = None;
        let attempts = self.backend()?.1.ledger().cloned();
        let done = self.append_with(key, part.alert, entry, async |database, tx| {
            let store = JoinedStore::join(database, tx, None).await?;
            let store = store.with_attempts(attempts.clone());
            let ledger = Deliveries::new(&store);
            let settled = settle(&store, &id, attempt, outcome, At(at)).await;
            state = settled.map_err(fault)?.as_ref().map(state_of);
            let ended = state.is_some_and(AlertState::ended);
            if ended {
                noted(ledger, &id).await.map_err(fault)?;
            }
            Ok(ended)
        });
        match done? {
            Appended::New => Ok(state),
            Appended::Exists => Err(taken_key()),
        }
    }

    fn attempts(&mut self, part: AlertPart) -> Result<Option<(u32, AlertState)>, Fault> {
        let id = id_of(part);
        let (database, store) = self.backend()?;
        let found = database.runtime.block_on(Deliveries::new(store).get(&id));
        let found = found.map_err(fault)?;
        Ok(found.map(|delivery| (delivery.attempts, state_of(&delivery))))
    }

    fn stopped(&self) -> Option<String> {
        self.ledger.stopped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An installation keeps the alerts that an earlier Psyche wrote. A name that is read as another
    /// state would send an alert twice or never.
    #[test]
    fn alerts_saved_by_the_psyche_before_psyche_system_keep_their_state() {
        let receipt = r#"{"confirmed":{"message":"7","at_ms":1}}"#;
        for (saved, wanted) in [
            (r#""pending""#, AlertState::Due),
            (r#""in_flight""#, AlertState::Out),
            (r#"{"unknown":{"reason":"?"}}"#, AlertState::Out),
            (receipt, AlertState::Received),
            (r#"{"failed":{"reason":"?","retry_ms":1}}"#, AlertState::Due),
            (
                r#"{"failed":{"reason":"?","retry_ms":null}}"#,
                AlertState::Refused,
            ),
            (r#""cancelled""#, AlertState::Refused),
            (r#"{"altered":{"reason":"?"}}"#, AlertState::Refused),
        ] {
            let row = format!(
                r#"{{"id":"a","digest":"d","message":null,"state":{saved},"attempts":1,"changed_ms":1}}"#
            );
            let delivery: Delivery = serde_json::from_str(&row).unwrap();
            assert!(state_of(&delivery) == wanted, "{saved}");
        }
    }
}
