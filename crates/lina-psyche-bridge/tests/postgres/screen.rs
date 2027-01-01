// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app shows before anybody speaks comes back from PostgreSQL: the settings and the read marks.

use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;
use lina_psyche_bridge::JournalStore;

use crate::common::{Host, Script, config, eventually, fault};
use crate::journal::host;
use crate::settings::{everything, patch, roll_back};
use crate::support::TestDb;

#[test]
fn settings_and_their_history_survive_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = host(JournalStore::new(test.open()), &script);
    for change in [
        r#"{"day_start_hours": {"준\u0000": 5}, "channels": {"kakao": true}}"#,
        r#"{"channels": {"kakao": null}, "spending": {"day": 0, "month": 7, "margin_percent": 50}}"#,
    ] {
        assert_eq!(patch(&first, change).status, 200);
    }
    assert_eq!(roll_back(&first).status, 200);
    let shown = everything(&first);
    drop(first);
    for _ in 0..2 {
        let again = host(JournalStore::new(test.open()), &script);
        assert_eq!(everything(&again), shown);
    }
    let again = host(JournalStore::new(test.open()), &script);
    assert_eq!(roll_back(&again).status, 200);
}

#[test]
fn a_notice_that_was_read_stays_read_after_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let at_once = Config {
        lookup_limit: Duration::ZERO,
        ..config()
    };
    let first = Host::open(JournalStore::new(test.open()), &script, at_once);
    eventually(|| first.get("/health/ready").status == 200);
    // Nobody can tell whether the approved message went out, which the core reports.
    script.with(|state| {
        state.finding = Some(Finding::Inconclusive);
        state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into();
    });
    first.say("send the report");
    let card = first.open_cards().remove(0);
    assert_eq!(first.answer(&card, "approve").status, 200);
    eventually(|| !first.open_cards().is_empty());
    let notices = || first.get("/api/lina/notices").body;
    let before = notices();
    let id = before.get("notices").unwrap().list()[0].text_at(&["id"]);
    let path = format!("/api/lina/notices/{}/read", id.unwrap());
    assert_eq!(first.client.call("POST", &path, None).unwrap().status, 200);
    let shown = notices();
    assert_ne!(shown, before);
    drop(first);
    for _ in 0..2 {
        let again = host(JournalStore::new(test.open()), &script);
        assert_eq!(again.get("/api/lina/notices").body, shown);
    }
}
