// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Telegram delivery for reports that the core has marked due, and the live bridge that carries it.

mod bridge;
mod button;
mod http;
mod json;
mod offset;

pub use bridge::Bridge;
pub use json::Json;

use lina_contract::delivery::{DeliveryLedger, Notification, NotificationSettings, Report};

/// Record the conversation entry once, even if the device should stay silent.
/// Keep the returned attempt until the receiver can confirm its outcome via
/// [`DeliveryLedger::reconcile`]. A missing reply leaves another send blocked.
#[must_use = "retain the notification for receipt reconciliation"]
pub fn dispatch_due(
    ledger: &mut DeliveryLedger,
    report: Report,
    settings: &NotificationSettings,
    record: impl FnOnce(&Report),
    send: impl FnOnce(&Report),
) -> Option<Notification> {
    if ledger.report(&report.key).is_none() {
        record(&report);
    }
    let attempt = ledger.deliver(report, settings)?;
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
        fn dispatch(
            &mut self,
            due: Report,
            settings: &NotificationSettings,
        ) -> Option<Notification> {
            dispatch_due(
                &mut self.ledger,
                due,
                settings,
                |item| self.recorded.push(item.clone()),
                |item| self.sent.push(item.clone()),
            )
        }
    }

    #[test]
    fn turning_off_alerts_between_reports_keeps_both_conversation_entries() {
        let first = report("first");
        let second = report("second");
        let enabled = NotificationSettings::default();
        for muted in [
            NotificationSettings {
                mute_all: true,
                ..Default::default()
            },
            NotificationSettings {
                muted_agents: [second.agent.clone()].into(),
                ..Default::default()
            },
            NotificationSettings {
                muted_kinds: [second.kind.clone()].into(),
                ..Default::default()
            },
        ] {
            let mut bridge = Bridge::default();
            assert!(bridge.dispatch(first.clone(), &enabled).is_some());
            assert!(bridge.dispatch(second.clone(), &muted).is_none());
            assert!(bridge.dispatch(second.clone(), &enabled).is_none());
            assert_eq!(bridge.ledger.status(&second.key), Some(Status::Muted));
            assert_eq!(bridge.ledger.report(&second.key), Some(&second));
            assert_eq!(bridge.recorded, [first.clone(), second.clone()]);
            assert_eq!(bridge.sent, std::slice::from_ref(&first));
        }
    }

    #[test]
    fn an_unknown_outcome_and_a_confirmed_send_both_block_duplicates() {
        let mut bridge = Bridge::default();
        let enabled = NotificationSettings::default();
        let due = report("one");
        let attempt = bridge.dispatch(due.clone(), &enabled).unwrap();
        assert_eq!(bridge.ledger.status(&due.key), Some(Status::OutcomeUnknown));
        assert!(bridge.dispatch(due.clone(), &enabled).is_none());
        assert!(bridge.ledger.reconcile(&attempt, Receipt::Received));
        assert!(bridge.dispatch(due.clone(), &enabled).is_none());
        assert_eq!(bridge.ledger.status(&due.key), Some(Status::Sent));
        assert_eq!(bridge.recorded, std::slice::from_ref(&due));
        assert_eq!(bridge.sent, [due]);
    }

    #[test]
    fn a_confirmed_miss_retries_only_the_original_and_ignores_old_receipts() {
        let mut bridge = Bridge::default();
        let enabled = NotificationSettings::default();
        let due = report("one");
        let first = bridge.dispatch(due.clone(), &enabled).unwrap();
        assert!(bridge.ledger.reconcile(&first, Receipt::NotReceived));
        let mut replay = due.clone();
        replay.conversation = ConversationId::new("elsewhere").unwrap();
        replay.text = "Changed".into();
        let retry = bridge.dispatch(replay, &enabled).unwrap();
        assert!(!bridge.ledger.reconcile(&first, Receipt::Received));
        assert!(!bridge.ledger.reconcile(&first, Receipt::NotReceived));
        assert!(bridge.dispatch(due.clone(), &enabled).is_none());
        assert!(bridge.ledger.reconcile(&retry, Receipt::Received));
        assert_eq!(bridge.recorded, std::slice::from_ref(&due));
        assert_eq!(bridge.sent, [due.clone(), due]);
    }

    #[test]
    fn a_retry_respects_current_settings_for_the_original_report() {
        let mut bridge = Bridge::default();
        let due = report("one");
        let first = bridge
            .dispatch(due.clone(), &NotificationSettings::default())
            .unwrap();
        assert!(bridge.ledger.reconcile(&first, Receipt::NotReceived));
        let muted = NotificationSettings {
            muted_kinds: [due.kind.clone()].into(),
            ..Default::default()
        };
        let mut replay = due.clone();
        replay.kind = "weather".into();
        assert!(bridge.dispatch(replay, &muted).is_none());
        assert_eq!(bridge.ledger.status(&due.key), Some(Status::Muted));
        assert_eq!(bridge.recorded, std::slice::from_ref(&due));
        assert_eq!(bridge.sent, [due]);
    }
}
