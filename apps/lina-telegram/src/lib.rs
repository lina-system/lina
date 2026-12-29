// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Telegram delivery for reports that the core has marked due, and the live bridge that carries it.

mod bridge;
mod button;
mod commands;
mod http;
mod json;
mod offset;
mod words;

pub use bridge::Bridge;
pub use json::Json;
pub use words::{Language, Words, Zone};

use lina_contract::delivery::{DeliveryLedger, Notification, NotificationSettings, Report};

/// Record the conversation entry once and send its alert. Silence is up to the owner's Telegram and device settings.
/// Keep the returned attempt until the receiver can confirm its outcome via
/// [`DeliveryLedger::reconcile`]. A missing reply leaves another send blocked.
#[must_use = "retain the notification for receipt reconciliation"]
pub fn dispatch_due(
    ledger: &mut DeliveryLedger,
    report: Report,
    record: impl FnOnce(&Report),
    send: impl FnOnce(&Report),
) -> Option<Notification> {
    if ledger.report(&report.key).is_none() {
        record(&report);
    }
    let attempt = ledger.deliver(report, &NotificationSettings::default())?;
    // A replay may supply different text or a different destination.
    let original = ledger.report(attempt.key()).expect("reserved report");
    send(original);
    Some(attempt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lina_contract::{
        AgentId, ConversationId, OnceKey,
        delivery::{Receipt, Status},
    };
    use std::time::SystemTime;

    fn report(key: &str) -> Report {
        Report {
            key: OnceKey::new(key).unwrap(),
            conversation: ConversationId::new("camp").unwrap(),
            agent: AgentId::new("river").unwrap(),
            promised_at: SystemTime::UNIX_EPOCH,
            kind: "water level".into(),
            text: "Unchanged".into(),
        }
    }

    #[derive(Default)]
    struct Bridge {
        ledger: DeliveryLedger,
        recorded: Vec<Report>,
        sent: Vec<Report>,
    }

    impl Bridge {
        fn dispatch(&mut self, due: Report) -> Option<Notification> {
            dispatch_due(
                &mut self.ledger,
                due,
                |item| self.recorded.push(item.clone()),
                |item| self.sent.push(item.clone()),
            )
        }
    }

    #[test]
    fn every_report_is_recorded_and_sent_whatever_its_kind_or_agent() {
        let mut bridge = Bridge::default();
        let mut other = report("second");
        other.agent = AgentId::new("hill").unwrap();
        other.kind = "weather".into();
        for due in [report("first"), other.clone()] {
            assert!(bridge.dispatch(due).is_some());
        }
        assert_eq!(bridge.recorded, [report("first"), other]);
        assert_eq!(bridge.sent, bridge.recorded);
    }

    #[test]
    fn an_unknown_outcome_and_a_confirmed_send_both_block_duplicates() {
        let mut bridge = Bridge::default();
        let due = report("one");
        let attempt = bridge.dispatch(due.clone()).unwrap();
        assert_eq!(bridge.ledger.status(&due.key), Some(Status::OutcomeUnknown));
        assert!(bridge.dispatch(due.clone()).is_none());
        assert!(bridge.ledger.reconcile(&attempt, Receipt::Received));
        assert!(bridge.dispatch(due.clone()).is_none());
        assert_eq!(bridge.ledger.status(&due.key), Some(Status::Sent));
        assert_eq!(bridge.recorded, std::slice::from_ref(&due));
        assert_eq!(bridge.sent, [due]);
    }

    #[test]
    fn a_confirmed_miss_retries_only_the_original_and_ignores_old_receipts() {
        let mut bridge = Bridge::default();
        let due = report("one");
        let first = bridge.dispatch(due.clone()).unwrap();
        assert!(bridge.ledger.reconcile(&first, Receipt::NotReceived));
        let mut replay = due.clone();
        replay.conversation = ConversationId::new("elsewhere").unwrap();
        replay.text = "Changed".into();
        let retry = bridge.dispatch(replay).unwrap();
        assert!(!bridge.ledger.reconcile(&first, Receipt::Received));
        assert!(!bridge.ledger.reconcile(&first, Receipt::NotReceived));
        assert!(bridge.dispatch(due.clone()).is_none());
        assert!(bridge.ledger.reconcile(&retry, Receipt::Received));
        assert_eq!(bridge.recorded, std::slice::from_ref(&due));
        assert_eq!(bridge.sent, [due.clone(), due]);
    }
}
