// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! The queue of alerts: what is due, who has it and what became of it. It treats what an alert is about
//! as opaque and gets the finished [`Message`] from outside.

use super::invalid;
use crate::backend::*;
use crate::engine::{Core, Engine, Refusal, now};
use crate::json::Json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Due,
    /// Handed out. It blocks a repeat until Telegram is known not to have it.
    Unknown,
    Sent,
    Refused,
}

pub(crate) struct Alert<S> {
    id: Uuid,
    source: S,
    /// A long text goes out as several messages, each after the one before it arrived.
    part: usize,
    /// Whether the attempted part is the last one.
    last: bool,
    attempts: u64,
    state: State,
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
    /// `None` while the outcome is unknown.
    step: Option<AlertStep>,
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
            attempts: 0,
            state: State::Due,
            next_seq: 0,
        }
    }

    fn apply(&mut self, step: AlertStep) -> Result<(), &'static str> {
        let wanted = match step {
            AlertStep::Attempted { .. } => State::Due,
            _ => State::Unknown,
        };
        if self.state != wanted {
            return Err("the alert was settled");
        }
        self.state = match step {
            AlertStep::Attempted { last } => {
                self.attempts += 1;
                self.last = last;
                State::Unknown
            }
            AlertStep::Received if self.last => State::Sent,
            AlertStep::Received => {
                self.part += 1;
                State::Due
            }
            AlertStep::NotReceived => State::Due,
            AlertStep::Refused => State::Refused,
        };
        self.next_seq += 1;
        Ok(())
    }

    /// The step that a receipt still has to make. Only the outstanding attempt can change anything, so a
    /// repeated or late receipt gives `None`.
    fn step_of(&self, receipt: &Receipt) -> Result<Option<AlertStep>, Refusal> {
        let made = self.attempts as i64;
        if receipt.part > self.part || !(1..=made).contains(&receipt.attempt) {
            return Err(unknown_send());
        }
        let outstanding =
            self.state == State::Unknown && (receipt.part, receipt.attempt) == (self.part, made);
        Ok(receipt.step.filter(|_| outstanding))
    }
}

impl Receipt {
    fn read(body: &Json) -> Result<Self, Refusal> {
        let step = match (body.text_at(&["outcome"]), body.get("error_code")) {
            (Some("received"), _) => Some(AlertStep::Received),
            // Telegram will not take this message later either.
            (Some("not_received"), Some(Json::Int(400 | 403))) => Some(AlertStep::Refused),
            (Some("not_received"), _) => Some(AlertStep::NotReceived),
            (Some("outcome_unknown"), _) => None,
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
            step,
        })
    }
}

impl Core {
    pub(crate) fn apply_alerted(
        &mut self,
        alert: Uuid,
        step: AlertStep,
    ) -> Result<(), &'static str> {
        let alert = self.alerts.iter_mut().find(|row| row.id == alert);
        alert.ok_or("no such alert")?.apply(step)
    }

    fn record_alert(&mut self, alert: usize, step: AlertStep) -> Result<(), Fault> {
        let key = LogKey {
            request_id: self.alerts[alert].id,
            log_seq: self.alerts[alert].next_seq,
        };
        self.record(key, Entry::Alerted { step, at: now() })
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
        let due = core.alerts.iter().enumerate().find_map(|(index, alert)| {
            (alert.state == State::Due)
                .then(|| core.alert_message(&alert.source, *bot, alert.part))
                .flatten()
                .map(|message| (index, message))
        });
        let Some((index, message)) = due else {
            return Ok(Json::object([("send", Json::Null)]));
        };
        let last = message.last;
        core.record_alert(index, AlertStep::Attempted { last })?;
        let alert = &core.alerts[index];
        let mut send = Json::object([
            ("key", format!("{}:{}", alert.id, alert.part).into()),
            ("attempt", Json::Int(alert.attempts as i64)),
            ("text", message.text.into()),
        ]);
        for (name, value) in message.fields {
            send = send.with(name, value);
        }
        Ok(Json::object([("send", send)]))
    }

    pub(crate) fn telegram_receipt(&self, body: &Json) -> Result<Json, Refusal> {
        let receipt = Receipt::read(body)?;
        let mut core = self.core();
        core.ready()?;
        let index = core.alerts.iter().position(|row| row.id == receipt.alert);
        let index = index.ok_or_else(unknown_send)?;
        if let Some(step) = core.alerts[index].step_of(&receipt)? {
            core.record_alert(index, step)?;
        }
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
            step: Some(AlertStep::Received),
        };
        let take = |alert: &mut Alert<()>, receipt: &Receipt| {
            let step = alert.step_of(receipt).expect("a known send");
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
        assert_eq!(alert.state, State::Sent);
        assert!(alert.step_of(&receipt(1, 3)).is_err());
    }
}
