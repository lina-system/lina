// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The queue of alerts: which part of which alert is next. The [`AlertLedger`] decides whether a part may be
//! sent and what a receipt means. The queue treats what an alert is about as opaque and gets the finished
//! [`Message`] from outside.

use std::collections::BTreeMap;

use super::invalid;
use crate::backend::*;
use crate::engine::{Core, Engine, Refusal, now};
use crate::json::Json;

pub(crate) struct Alert<S> {
    id: Uuid,
    source: S,
    /// A long text goes out as several messages, each after the one before it arrived.
    part: usize,
    /// Whether the queued or attempted part is the last one.
    last: bool,
    /// The part is in the ledger.
    queued: bool,
    /// The attempts from before the ledger. Its own numbers go on after them, so that a late receipt
    /// of an old attempt never settles a new one.
    old_attempts: i64,
    /// How many of them were at the parts that arrived.
    old_arrived: i64,
    state: AlertState,
    next_seq: u64,
}

/// One part of an alert, ready to send.
pub(super) struct Message {
    pub(super) text: String,
    /// No part of the text follows.
    pub(super) last: bool,
    /// What the bridge gets besides the text.
    pub(super) fields: Vec<(&'static str, Json)>,
}

/// What the bridge says became of one attempt at one part.
struct Receipt {
    alert: Uuid,
    part: usize,
    attempt: i64,
    outcome: AlertOutcome,
}

fn unknown_send() -> Refusal {
    Refusal::new(404, "unknown_send", "no such send")
}

impl<S> Alert<S> {
    pub(super) fn new(of: Uuid, source: S) -> Self {
        Self {
            id: Uuid::derived("alert", of, 0),
            source,
            part: 0,
            last: false,
            queued: false,
            old_attempts: 0,
            old_arrived: 0,
            state: AlertState::Due,
            next_seq: 0,
        }
    }

    fn apply(&mut self, step: AlertStep) -> Result<(), &'static str> {
        let fits = match step {
            AlertStep::Queued { .. } | AlertStep::Attempted { .. } => {
                self.state == AlertState::Due && !self.queued
            }
            AlertStep::NotReceived => self.state == AlertState::Out && !self.queued,
            // The proof of an earlier attempt can come while the part is due.
            AlertStep::Received | AlertStep::Refused => {
                self.state == AlertState::Out
                    || (!self.state.ended()
                        && (self.queued || self.old_attempts > self.old_arrived))
            }
        };
        if !fits {
            return Err("the alert was settled");
        }
        match step {
            AlertStep::Queued { last } => {
                self.queued = true;
                self.last = last;
            }
            AlertStep::Attempted { last } => {
                self.old_attempts += 1;
                self.last = last;
                self.state = AlertState::Out;
            }
            AlertStep::Received if self.last => self.state = AlertState::Received,
            AlertStep::Received => {
                self.part += 1;
                self.old_arrived = self.old_attempts;
                self.queued = false;
                self.state = AlertState::Due;
            }
            AlertStep::NotReceived => self.state = AlertState::Due,
            AlertStep::Refused => self.state = AlertState::Refused,
        }
        self.next_seq += 1;
        Ok(())
    }

    fn key(&self) -> LogKey {
        LogKey {
            request_id: self.id,
            log_seq: self.next_seq,
        }
    }

    fn part(&self) -> AlertPart {
        AlertPart {
            alert: self.id,
            part: self.part,
        }
    }

    /// The step that a receipt of an attempt from before the ledger still has to make. As in the
    /// ledger, proof of arrival counts for every attempt at a part that did not end, and anything
    /// else only for the outstanding one.
    fn old_step(&self, receipt: &Receipt) -> Option<AlertStep> {
        let at_part = receipt.part == self.part && receipt.attempt > self.old_arrived;
        if !at_part || self.state.ended() {
            return None;
        }
        let outstanding = self.state == AlertState::Out && !self.queued;
        match receipt.outcome {
            AlertOutcome::Received => Some(AlertStep::Received),
            _ if !outstanding || receipt.attempt != self.old_attempts => None,
            AlertOutcome::NotReceived { .. } => Some(AlertStep::NotReceived),
            AlertOutcome::Refused => Some(AlertStep::Refused),
            AlertOutcome::Unknown => None,
        }
    }
}

impl Receipt {
    fn read(body: &Json) -> Result<Self, Refusal> {
        let outcome = match (body.text_at(&["outcome"]), body.get("error_code")) {
            (Some("received"), _) => AlertOutcome::Received,
            // Telegram will not take this message later either.
            (Some("not_received"), Some(Json::Int(400 | 403))) => AlertOutcome::Refused,
            (Some("not_received"), _) => {
                // In seconds, as Telegram says it.
                let wait = match body.get("retry_after") {
                    Some(&Json::Int(seconds)) => u64::try_from(seconds).unwrap_or_default(),
                    _ => 0,
                };
                AlertOutcome::NotReceived {
                    retry_after_ms: wait.saturating_mul(1000),
                }
            }
            (Some("outcome_unknown"), _) => AlertOutcome::Unknown,
            _ => return Err(invalid("no known outcome")),
        };
        let Some(&Json::Int(attempt)) = body.get("attempt") else {
            return Err(invalid("no attempt"));
        };
        let (alert, part) = body
            .text_at(&["key"])
            .and_then(|key| key.split_once(':'))
            .and_then(|(id, part)| Some((Uuid::parse(id)?, part.parse().ok()?)))
            .ok_or_else(unknown_send)?;
        Ok(Self {
            alert,
            part,
            attempt,
            outcome,
        })
    }
}

impl Core {
    pub(crate) fn apply_alerted(
        &mut self,
        alert: Uuid,
        step: AlertStep,
    ) -> Result<(), &'static str> {
        // A step mostly belongs to one of the last alerts, also while a journal is read again.
        let alert = self.alerts.iter_mut().rfind(|row| row.id == alert);
        alert.ok_or("no such alert")?.apply(step)
    }

    /// Takes over what the ledger has of the queued parts. One that it does not know may have
    /// arrived.
    pub(crate) fn restore_alerts(
        &mut self,
        known: Vec<(AlertPart, AlertState)>,
    ) -> Result<(), Fault> {
        let known: BTreeMap<_, _> = known.into_iter().collect();
        for index in 0..self.alerts.len() {
            let alert = &mut self.alerts[index];
            if !alert.queued || alert.state.ended() {
                continue;
            }
            let state = known.get(&alert.part()).copied();
            match state.unwrap_or(AlertState::Out) {
                state if state.ended() => self.take_state(index)?,
                state => alert.state = state,
            }
        }
        Ok(())
    }

    /// Brings a queued part in line with the ledger, which can know more than the journal: a
    /// restored backup is older than what was sent. An end is written into the journal.
    fn take_state(&mut self, alert: usize) -> Result<(), Fault> {
        let row = &self.alerts[alert];
        let (part, key, at) = (row.part(), row.key(), now());
        let known = self.store.alerts().attempts(part);
        let Some((attempt, state)) = self.stored(known)? else {
            return Ok(());
        };
        let (outcome, step) = match state {
            AlertState::Received => (AlertOutcome::Received, AlertStep::Received),
            AlertState::Refused => (AlertOutcome::Refused, AlertStep::Refused),
            state => {
                self.alerts[alert].state = state;
                return Ok(());
            }
        };
        let entry = Entry::Alerted { step, at };
        let ledger = self.store.alerts();
        let result = ledger.settle(part, attempt, outcome, at, key, &entry);
        self.stored(result)?;
        self.commit(key, entry)
    }

    /// Takes the right to send the part of an alert that is due. `None` when the ledger refuses.
    fn claim_part(&mut self, alert: usize, bot: i64, last: bool) -> Result<Option<i64>, Fault> {
        let (row, at) = (&self.alerts[alert], now());
        let part = row.part();
        if !row.queued {
            let key = row.key();
            let entry = Entry::Alerted {
                step: AlertStep::Queued { last },
                at,
            };
            let result = self.store.alerts().enqueue(part, bot, at, key, &entry);
            self.stored(result)?;
            self.commit(key, entry)?;
        }
        let result = self.store.alerts().claim(part, at);
        let Some(number) = self.stored(result)? else {
            self.take_state(alert)?;
            return Ok(None);
        };
        let row = &mut self.alerts[alert];
        row.state = AlertState::Out;
        Ok(Some(row.old_attempts + i64::from(number)))
    }

    fn take_receipt(&mut self, receipt: &Receipt) -> Result<(), Refusal> {
        let index = self.alerts.iter().position(|row| row.id == receipt.alert);
        let index = index.ok_or_else(unknown_send)?;
        let (row, at) = (&self.alerts[index], now());
        let (part, key, from_before) = (row.part(), row.key(), row.old_attempts > 0);
        if receipt.part > row.part || receipt.attempt < 1 {
            return Err(unknown_send());
        }
        if receipt.attempt <= row.old_attempts {
            if let Some(step) = row.old_step(receipt) {
                self.record(key, Entry::Alerted { step, at })?;
            }
            return Ok(());
        }
        let attempt = u32::try_from(receipt.attempt - row.old_attempts);
        let attempt = attempt.map_err(|_| unknown_send())?;
        if receipt.part < row.part || row.state.ended() {
            // The first end stays. The ledger only still tells whether there was such an attempt.
            let of = AlertPart {
                part: receipt.part,
                ..part
            };
            let made = self.store.alerts().attempts(of);
            return match self.stored(made)? {
                Some((made, _)) if attempt > made => Err(unknown_send()),
                // The part ended before the ledger, so the journal knows every attempt at it.
                None if from_before => Err(unknown_send()),
                _ => Ok(()),
            };
        }
        let step = match receipt.outcome {
            AlertOutcome::Received => AlertStep::Received,
            _ => AlertStep::Refused,
        };
        let entry = Entry::Alerted { step, at };
        let ledger = self.store.alerts();
        let result = ledger.settle(part, attempt, receipt.outcome, at, key, &entry);
        let state = self.stored(result)?.ok_or_else(unknown_send)?;
        if state.ended() {
            self.commit(key, entry)?;
        } else {
            self.alerts[index].state = state;
        }
        Ok(())
    }
}

impl Engine {
    /// Hands out the next alert, and has written the attempt before anyone can make it.
    pub(crate) fn telegram_claim(&self, body: &Json) -> Result<Json, Refusal> {
        let Some(Json::Int(bot)) = body.get("bot") else {
            return Err(invalid("no bot"));
        };
        let mut core = self.core();
        core.ready()?;
        let nothing = Json::object([("send", Json::Null)]);
        if core.store.alerts().stopped().is_some() {
            return Ok(nothing);
        }
        let mut index = 0;
        while let Some(alert) = core.alerts.get(index) {
            let part = alert.part;
            let message = (alert.state == AlertState::Due)
                .then(|| core.alert_message(&alert.source, *bot, part));
            let Some(message) = message.flatten() else {
                index += 1;
                continue;
            };
            let Some(attempt) = core.claim_part(index, *bot, message.last)? else {
                // The ledger can know that this part has arrived. Then the next one is due.
                if core.alerts[index].part == part {
                    index += 1;
                }
                continue;
            };
            let alert = &core.alerts[index];
            let mut send = Json::object([
                ("key", format!("{}:{}", alert.id, alert.part).into()),
                ("attempt", Json::Int(attempt)),
                ("text", message.text.into()),
            ]);
            for (name, value) in message.fields {
                send = send.with(name, value);
            }
            return Ok(Json::object([("send", send)]));
        }
        Ok(nothing)
    }

    pub(crate) fn telegram_receipt(&self, body: &Json) -> Result<Json, Refusal> {
        let receipt = Receipt::read(body)?;
        let mut core = self.core();
        core.ready()?;
        let taken = core.take_receipt(&receipt);
        // The bridge gives a receipt up after a 4xx. When it is unknown whether it was saved, the core
        // has stopped, and the bridge has to repeat it to the next one.
        core.ready()?;
        taken?;
        Ok(Json::object([]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeated_receipt_changes_nothing_whatever_the_alert_says() {
        // The queue needs no words: this alert is about nothing.
        let mut alert = Alert::new(Uuid::NIL, ());
        let id = alert.id;
        let receipt = |part, attempt| Receipt {
            alert: id,
            part,
            attempt,
            outcome: AlertOutcome::Received,
        };
        let take = |alert: &mut Alert<()>, receipt: &Receipt| {
            let step = alert.old_step(receipt);
            step.map(|step| alert.apply(step).unwrap()).is_some()
        };
        for (part, last) in [(0, false), (1, true)] {
            alert.apply(AlertStep::Attempted { last }).unwrap();
            let received = receipt(part, part as i64 + 1);
            assert!(take(&mut alert, &received));
            let after = (alert.part, alert.state, alert.next_seq);
            assert!(!take(&mut alert, &received));
            assert!(!take(&mut alert, &receipt(0, 1)));
            assert_eq!((alert.part, alert.state, alert.next_seq), after);
        }
        assert_eq!(alert.state, AlertState::Received);
        assert!(!take(&mut alert, &receipt(1, 3)));
    }
}
