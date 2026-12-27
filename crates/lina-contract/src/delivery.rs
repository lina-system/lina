// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! In-memory delivery of due reports. The core owns the schedule and report text.

use crate::{AgentId, ConversationId, OnceKey};
use std::collections::{BTreeMap, BTreeSet};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub key: OnceKey,
    pub conversation: ConversationId,
    pub agent: AgentId,
    pub promised_at: SystemTime,
    pub kind: String,
    pub text: String,
}

#[derive(Default)]
pub struct NotificationSettings {
    pub mute_all: bool,
    pub muted_kinds: BTreeSet<String>,
    pub muted_agents: BTreeSet<AgentId>,
}

/// A single send attempt for the recorded report.
#[derive(Debug)]
pub struct Notification {
    key: OnceKey,
    attempt: u64,
}

impl Notification {
    pub fn key(&self) -> &OnceKey {
        &self.key
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ready,
    Muted,
    OutcomeUnknown,
    Sent,
}

pub enum Receipt {
    Received,
    NotReceived,
}

struct Entry {
    report: Report,
    status: Status,
    attempt: u64,
}

#[derive(Default)]
pub struct DeliveryLedger {
    entries: BTreeMap<OnceKey, Entry>,
}

impl DeliveryLedger {
    pub fn report(&self, key: &OnceKey) -> Option<&Report> {
        self.entries.get(key).map(|entry| &entry.report)
    }

    pub fn status(&self, key: &OnceKey) -> Option<Status> {
        self.entries.get(key).map(|entry| entry.status)
    }

    /// Record the promise once and check current settings immediately before sending.
    /// Replays cannot change the original report or revive a muted notification.
    pub fn deliver(
        &mut self,
        report: Report,
        settings: &NotificationSettings,
    ) -> Option<Notification> {
        let entry = self
            .entries
            .entry(report.key.clone())
            .or_insert_with(|| Entry {
                report,
                status: Status::Ready,
                attempt: 0,
            });
        if entry.status != Status::Ready {
            return None;
        }
        if settings.mute_all
            || settings.muted_kinds.contains(&entry.report.kind)
            || settings.muted_agents.contains(&entry.report.agent)
        {
            entry.status = Status::Muted;
            return None;
        }
        // Reserve before handing off so even a lost reply blocks a duplicate.
        entry.attempt = entry.attempt.checked_add(1)?;
        entry.status = Status::OutcomeUnknown;
        Some(Notification {
            key: entry.report.key.clone(),
            attempt: entry.attempt,
        })
    }

    /// Apply a confirmed receipt to the outstanding attempt. Ignore stale answers.
    pub fn reconcile(&mut self, notification: &Notification, receipt: Receipt) -> bool {
        let Some(entry) = self.entries.get_mut(&notification.key) else {
            return false;
        };
        if entry.status != Status::OutcomeUnknown || entry.attempt != notification.attempt {
            return false;
        }
        entry.status = match receipt {
            Receipt::Received => Status::Sent,
            Receipt::NotReceived => Status::Ready,
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn each_mute_applies_to_the_next_alert_without_erasing_or_deferring_the_report() {
        let second = report("second");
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
            let mut ledger = DeliveryLedger::default();
            let enabled = NotificationSettings::default();
            assert!(ledger.deliver(report("first"), &enabled).is_some());
            assert!(ledger.deliver(second.clone(), &muted).is_none());
            assert_eq!(ledger.status(&second.key), Some(Status::Muted));
            let mut replay = second.clone();
            replay.text = "Changed".into();
            assert!(ledger.deliver(replay, &enabled).is_none());
            assert_eq!(ledger.report(&second.key), Some(&second));
        }
    }

    #[test]
    fn retry_checks_current_settings_against_the_original_agent() {
        let mut ledger = DeliveryLedger::default();
        let mut settings = NotificationSettings::default();
        let original = report("one");
        settings.muted_agents.insert(AgentId::new("other").unwrap());
        settings.muted_kinds.insert("weather".into());
        let first = ledger.deliver(original.clone(), &settings).unwrap();
        assert!(ledger.reconcile(&first, Receipt::NotReceived));
        settings.muted_agents.insert(original.agent.clone());
        let mut replay = original.clone();
        replay.agent = AgentId::new("replacement").unwrap();
        assert!(ledger.deliver(replay, &settings).is_none());
        assert_eq!(ledger.status(first.key()), Some(Status::Muted));
        assert_eq!(ledger.report(first.key()), Some(&original));
    }

    #[test]
    fn only_confirmed_nonreceipt_allows_another_attempt() {
        let mut ledger = DeliveryLedger::default();
        let settings = NotificationSettings::default();
        let item = report("one");
        let send = |ledger: &mut DeliveryLedger| ledger.deliver(item.clone(), &settings);
        let first = send(&mut ledger).unwrap();
        assert_eq!(ledger.status(&item.key), Some(Status::OutcomeUnknown));
        assert!(send(&mut ledger).is_none());
        assert!(ledger.reconcile(&first, Receipt::NotReceived));
        let retry = send(&mut ledger).unwrap();
        assert!(!ledger.reconcile(&first, Receipt::NotReceived));
        assert!(send(&mut ledger).is_none());
        assert!(ledger.reconcile(&retry, Receipt::Received));
        assert!(!ledger.reconcile(&retry, Receipt::NotReceived));
        assert_eq!(ledger.status(&item.key), Some(Status::Sent));
        assert!(send(&mut ledger).is_none());
    }
}
