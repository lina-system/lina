// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the app shows before anybody speaks comes back from PostgreSQL: the settings, the
//! read marks, and a correction with the reports of its goal.

use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;
use lina_psyche_bridge::JournalStore;

use crate::common::{Host, Script, config, eventually, fault, message_id};
use crate::journal::host;
use crate::settings::{everything, patch, roll_back};
use crate::support::TestDb;

#[test]
fn settings_and_their_history_survive_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = host(JournalStore::new(test.open(), test.ledger()), &script);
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
        let again = host(JournalStore::new(test.open(), test.ledger()), &script);
        assert_eq!(everything(&again), shown);
    }
    let again = host(JournalStore::new(test.open(), test.ledger()), &script);
    assert_eq!(roll_back(&again).status, 200);
}

#[test]
fn a_notice_that_was_read_stays_read_after_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let at_once = Config {
        lookup_limit: Duration::ZERO,
        ..config()
    };
    let first = Host::open(
        JournalStore::new(test.open(), test.ledger()),
        &script,
        at_once,
    );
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
        let again = host(JournalStore::new(test.open(), test.ledger()), &script);
        assert_eq!(again.get("/api/lina/notices").body, shown);
    }
}

#[test]
fn a_correction_and_both_versions_of_its_report_survive_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = host(JournalStore::new(test.open(), test.ledger()), &script);
    script.with(|state| {
        state.proofs = [Ok(Evidence::Missing), Ok(Evidence::Missing)].into();
        let page = |url: &str| (url.to_owned(), format!("The page {url}"));
        state.pages = ["https://a.example/1", "https://a.example/2"]
            .map(page)
            .into();
    });
    let (wrong, _) = first.say("research https://a.example/1 아홉 시\u{0}");
    eventually(|| first.goal().0 == "stuck");
    let right = Uuid::random().unwrap();
    let words = "research https://a.example/2 열 시, `let t = 10;`";
    first.talk(right, words, Some(wrong));
    eventually(|| first.goal().0 == "stuck");
    let shown = |host: &Host| {
        let read = |path: &str| {
            let answer = host.get(&format!("/api/lina/{path}"));
            assert_eq!(answer.status, 200, "{path}: {}", answer.body);
            answer.body
        };
        let reports = read("reports");
        let [report] = reports.get("reports").unwrap().list() else {
            panic!("{reports}");
        };
        let path = format!("reports/{}", report.text_at(&["id"]).unwrap());
        let (old, new) = (read(&format!("{path}?version=1")), read(&path));
        assert!(old.text_at(&["body"]).unwrap().starts_with("아홉 시\u{0}"));
        assert!(new.text_at(&["body"]).unwrap().starts_with("열 시"));
        let pages = read("agents/lina/talk/sources");
        assert_eq!(pages.list().len(), 2);
        (reports.clone(), old, new, pages, host.history())
    };
    let before = shown(&first);
    drop(first);
    for _ in 0..2 {
        let again = host(JournalStore::new(test.open(), test.ledger()), &script);
        assert_eq!(shown(&again), before);
        let repeat = again.talk(right, words, Some(wrong));
        assert_eq!(repeat.delivery.as_deref(), Some("duplicate"));
        let late = again.talk(Uuid::random().unwrap(), "late", Some(wrong));
        assert_eq!(late.refused, Some((409, "not_latest".into())));
        let message = message_id(right).replace("lina", "other");
        let path = format!("/api/lina/agents/lina/talk/messages/{message}/correct");
        let body = format!(
            r#"{{"id":"{}","parts":[{{"type":"text","text":"x"}}]}}"#,
            Uuid::random().unwrap()
        );
        let body = lina_api::json::Json::parse(&body).unwrap();
        let other = again.client.call("POST", &path, Some(&body)).unwrap();
        assert_eq!(other.status, 404);
    }
}
