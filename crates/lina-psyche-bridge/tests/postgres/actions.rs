// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the owner did by hand comes back from PostgreSQL.

use lina_psyche_bridge::JournalStore;

use crate::common::Script;
use crate::goal_actions::{items, mark_done, post, stuck_goal};
use crate::journal::host;
use crate::support::TestDb;

#[test]
fn acts_on_goals_and_to_dos_survive_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = host(JournalStore::new(test.open(), test.ledger()), &script);
    let goal = stuck_goal(&first, &script);
    let act = |path: &str, body: &str, status: u16| {
        let answer = post(&first, path, body);
        assert_eq!(answer.status, status, "{path}: {}", answer.body);
        answer.body.text_at(&["id"]).map(str::to_owned)
    };
    act(
        &format!("/{goal}/title"),
        r#"{"title": "박물관\u0000"}"#,
        200,
    );
    act(&format!("/{goal}/area"), r#"{"area": "여행"}"#, 200);
    for step in ["done", "seen", "undo", "done", "seen"] {
        act(&format!("/{goal}/{step}"), "", 200);
    }
    let import = r#"{"text": "fix it", "due": "2027-01-02", "once_key": "forge/7",
        "external_revision": 3, "external_state": "open", "external_ref": "forge#7",
        "milestone": "first", "labels": ["bug", "app"]}"#;
    let todo = act("", import, 201).unwrap();
    act("", r#"{"text": "milk"}"#, 201);
    act(&format!("/{todo}/answer"), r#"{"text": "fixed"}"#, 200);
    act(&format!("/{todo}/reopen"), "", 200);
    act(&format!("/{todo}/answer"), r#"{"text": ""}"#, 200);
    first.say("send the report");
    let card = first.open_cards();
    let card = card.iter().find(|id| {
        let item = first.get(&format!("/api/lina/goals/items/{id}")).body;
        item.text_at(&["todo", "opened_by"]) == Some("agent")
    });
    let card = card.unwrap();
    assert_eq!(first.answer(card, "reject").status, 200);
    act(&format!("/{card}/reopen"), "", 200);
    let shown = items(&first);
    drop(first);

    for _ in 0..2 {
        let again = host(JournalStore::new(test.open(), test.ledger()), &script);
        assert_eq!(items(&again), shown);
        // The same delivery finds the same to-do.
        assert_eq!(post(&again, "", import).status, 200);
        assert_eq!(items(&again), shown);
    }
    let again = host(JournalStore::new(test.open(), test.ledger()), &script);
    assert_eq!(post(&again, &format!("/{goal}/undo"), "").status, 200);
}

#[test]
fn a_done_mark_is_too_old_to_take_back_also_after_a_restart() {
    let (test, script) = (TestDb::new(), Script::default());
    let first = host(JournalStore::new(test.open(), test.ledger()), &script);
    let goal = stuck_goal(&first, &script);
    drop(first);
    let mut store = JournalStore::new(test.open(), test.ledger());
    mark_done(&mut store, &goal, 10 * 60_000);
    drop(store);
    let again = host(JournalStore::new(test.open(), test.ledger()), &script);
    let undo = post(&again, &format!("/{goal}/undo"), "");
    assert_eq!(undo.code(), Some("undo_expired"));
}
