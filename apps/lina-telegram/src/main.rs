// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! Telegram bridge using the shared core protocol.

use lina_contract::{
    AgentId, ConversationId, OnceKey,
    delivery::{DeliveryLedger, NotificationSettings, Receipt, Report, Status},
};
use lina_telegram::dispatch_due;
use std::time::SystemTime;

fn self_check() -> Result<(), &'static str> {
    let mut ledger = DeliveryLedger::default();
    let report = Report {
        key: OnceKey::new("offline").unwrap(),
        conversation: ConversationId::new("check").unwrap(),
        agent: AgentId::new("check").unwrap(),
        promised_at: SystemTime::UNIX_EPOCH,
        kind: "check".into(),
        text: "ok".into(),
    };
    let mut records = 0;
    let mut alerts = 0;
    let mut dispatch = || {
        dispatch_due(
            &mut ledger,
            report.clone(),
            &NotificationSettings::default(),
            |_| records += 1,
            |_| alerts += 1,
        )
    };
    let first = dispatch().ok_or("missing notification")?;
    if dispatch().is_some()
        || records != 1
        || alerts != 1
        || !ledger.reconcile(&first, Receipt::Received)
        || ledger.status(&report.key) != Some(Status::Sent)
    {
        return Err("Telegram delivery check failed");
    }
    println!("lina-telegram self-check passed (offline)");
    Ok(())
}

fn main() -> Result<(), &'static str> {
    if std::env::args_os().skip(1).eq(["--self-check"]) {
        return self_check();
    }
    Err("lina-telegram is not connected yet")
}
