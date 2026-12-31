// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The alerts to the owner's Telegram chat in Psyche's delivery ledger.
//!
//! Each part of an alert is one delivery. It is recorded and ended in the transaction of the
//! journal entry that says so. The right to send is taken between the two, on the connection of
//! [`BackendStore`], because the ledger wants every attempt on disk before it is made.
//!
//! The message in the ledger is only the ID of the part. The text stays with its request, so the
//! records name nobody and outlive a withdrawal, and what may have arrived is never sent again.

use lina_api::backend::*;
use psys_backend::Error;
use psys_backend::channel::{Outbound, Place};
use psys_backend::delivery::{Deliveries, Delivery, Found, Receipt, Sent, State};
use psys_types::At;

use crate::backend_store::JoinedStore;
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
        State::Pending
        | State::Failed {
            retry_ms: Some(_), ..
        } => AlertState::Due,
        State::InFlight | State::Unknown { .. } => AlertState::Out,
        State::Confirmed(_) => AlertState::Received,
        State::Failed { retry_ms: None, .. } => AlertState::Refused,
    }
}

fn fault(error: Error) -> Fault {
    match error {
        Error::Unsure(_) | Error::Conflict => Fault::new(FaultKind::Transient, error.to_string()),
        error => down(format!("the delivery ledger: {error}")),
    }
}

/// Records what became of an attempt. `None` when there was no such attempt.
async fn settle(
    ledger: Deliveries<'_>,
    id: &str,
    attempt: u32,
    outcome: AlertOutcome,
    at: At,
) -> Result<Option<Delivery>, Error> {
    let old = ledger.get(id).await?;
    let Some(old) = old.filter(|old| (1..=old.attempts).contains(&attempt)) else {
        return Ok(None);
    };
    // A restart makes an attempt unknown, and the bridge can still say what became of it.
    let unknown = matches!(old.state, State::Unknown { .. }) && old.attempts == attempt;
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
        AlertOutcome::NotReceived if unknown => {
            return ledger
                .resolve(id, attempt, Found::Absent, at)
                .await
                .map(Some);
        }
        AlertOutcome::Refused if unknown => return ledger.give_up(id, at).await.map(Some),
        AlertOutcome::NotReceived => refused(Some(0)),
        AlertOutcome::Refused => refused(None),
        AlertOutcome::Unknown => Sent::Unknown {
            reason: "the bridge does not know whether it arrived".into(),
        },
    };
    ledger.settle(id, attempt, sent, at).await.map(Some)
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

impl AlertLedger for JournalStore {
    fn recover(&mut self, at: u64) -> Result<Vec<(AlertPart, AlertState)>, Fault> {
        let (database, store) = self.backend()?;
        let open = database.runtime.block_on(async {
            let ledger = Deliveries::new(store);
            ledger.recover(At(at)).await?;
            ledger.forget(At(at.saturating_sub(KEPT))).await?;
            ledger.open().await
        });
        let open = open.map_err(fault)?;
        let part = |delivery: &Delivery| Some((part_of(&delivery.id)?, state_of(delivery)));
        Ok(open.iter().filter_map(part).collect())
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
            match ledger.claim(&id, At(at)).await {
                Ok(attempt) => return Ok(Some(attempt.number)),
                // Nobody was given an attempt that is still open. So this one is from a claim whose
                // answer was lost, now or the last time.
                Err(Error::InFlight | Error::Unsure(_)) => {}
                Err(Error::CheckFirst | Error::Finished | Error::NotYet(_)) => return Ok(None),
                Err(error) => return Err(fault(error)),
            }
            let found = ledger.get(&id).await.map_err(fault)?;
            match found.ok_or(Error::NoSuch).map_err(fault)? {
                found if found.state == State::InFlight => Ok(Some(found.attempts)),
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
        if matches!(outcome, AlertOutcome::NotReceived | AlertOutcome::Unknown) {
            // Nothing of it belongs in the journal, so it goes the way of a claim. There a lost
            // answer costs only a new connection, and not the one that holds the journal's lock.
            if !self.still_writes() {
                return Err(down(
                    "the connection to PostgreSQL ended; the journal has to be read again first",
                ));
            }
            let (database, store) = self.backend()?;
            let state = database.runtime.block_on(async {
                let ledger = Deliveries::new(store);
                let mut done = settle(ledger, &id, attempt, outcome, At(at)).await;
                if matches!(done, Err(Error::Unsure(_))) {
                    // Doing it twice is the same as doing it once.
                    done = settle(ledger, &id, attempt, outcome, At(at)).await;
                }
                done
            });
            let state = state.map_err(fault)?.as_ref().map(state_of);
            if !state.is_some_and(AlertState::ended) {
                return Ok(state);
            }
        }
        let mut state = None;
        let done = self.append_with(key, part.alert, entry, async |database, tx| {
            let store = JoinedStore::join(database, tx, None).await?;
            let ledger = Deliveries::new(&store);
            let settled = settle(ledger, &id, attempt, outcome, At(at)).await;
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

    fn attempts(&mut self, part: AlertPart) -> Result<Option<u32>, Fault> {
        let id = id_of(part);
        let (database, store) = self.backend()?;
        let found = database.runtime.block_on(Deliveries::new(store).get(&id));
        Ok(found.map_err(fault)?.map(|delivery| delivery.attempts))
    }
}
