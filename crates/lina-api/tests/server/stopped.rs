// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What the owner still has to do for a goal that was stopped, and what the cards of one goal mean
//! for the others.

use std::time::Duration;

use lina_api::Config;
use lina_api::backend::*;

use crate::common::*;

/// Every call of the runtime that a model answers: replies, checks and judgments.
fn model_calls(script: &Script) -> (usize, usize, usize) {
    script.with(|state| (state.runs.len(), state.checked.len(), state.judged))
}

fn state_of(host: &Host, item: &str) -> String {
    let item = host.get(&format!("/api/lina/goals/items/{item}")).body;
    item.text_at(&["state"]).unwrap().to_owned()
}

/// Goals that changed in the same millisecond have no order, so this looks at all of them.
fn a_goal_is_done(host: &Host) -> bool {
    let goals = host.client.items("kind=goal").unwrap().body;
    let goals = goals.get("items").unwrap().list();
    goals
        .iter()
        .any(|goal| goal.text_at(&["state"]) == Some("done"))
}

#[test]
fn a_stopped_goal_ends_its_approvals_and_keeps_only_what_the_owner_has_to_look_up() {
    // In the goal with one send nothing is left after the answer, as in one that can be reviewed.
    let cases = [("send", 1), ("twice", 2)].map(|case| ["approve", "reject"].map(|s| (case, s)));
    for ((ask, count), sent) in cases.into_iter().flatten() {
        let (store, script) = (MemoryStore::default(), Script::default());
        script.with(|state| state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into());
        let config = Config {
            lookup_pause: Duration::from_millis(1),
            lookup_limit: Duration::ZERO,
            ..Config::default()
        };
        let host = Host::open(store.clone(), &script, config);
        eventually(|| host.get("/health/ready").status == 200);
        let (request, _) = host.say(&format!("{ask} the invitation"));
        let cards = host.open_cards();
        assert_eq!(cards.len(), count);
        // Nobody knows whether the first one went out, and then the owner takes the request back.
        let team = host.answer(&cards[0], "approve");
        assert_eq!(team.status, 200, "{}", team.body);
        host.talk(Uuid::random().unwrap(), "never mind", Some(request));
        assert_eq!(host.goal().0, "stopped");
        if let Some(second) = cards.get(1) {
            assert_eq!(state_of(&host, second), "dropped");
            let late = host.client.answer(second, "approve", "mail: guests");
            assert_eq!(late.unwrap().code(), Some("not_open"));
        }

        // Only the owner can find out about the first one, so that question stays open.
        eventually(|| host.open_cards().len() == 1);
        let question = host.open_cards().remove(0);
        assert!(!cards.contains(&question));

        let before = model_calls(&script);
        let target = host.get(&format!("/api/lina/goals/items/{question}")).body;
        let target = target.text_at(&["todo", "approval", "target"]).unwrap();
        let answered = host.client.answer(&question, sent, target).unwrap();
        assert_eq!(answered.status, 200, "{}", answered.body);
        assert!(host.open_cards().is_empty());
        // The goal of a later message is checked and judged, so a call for the stopped one would
        // have come before these.
        host.say("research https://museum.example At nine.");
        eventually(|| a_goal_is_done(&host));
        let (runs, checked, judged) = before;
        assert_eq!(model_calls(&script), (runs + 1, checked + 1, judged + 1));
        script.with(|state| {
            let last = state.checked.last().unwrap();
            assert_eq!(last.request, "research https://museum.example At nine.");
            assert_eq!(state.sends.len(), 1);
        });
    }
}

#[test]
fn no_number_of_cards_of_open_or_stopped_goals_keeps_a_new_goal_from_starting() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    for n in 0..6 {
        let (request, _) = host.say(&format!("send the stopped one {n}"));
        host.talk(Uuid::random().unwrap(), "never mind", Some(request));
    }
    assert_eq!(host.open_cards().len(), 0, "a stopped goal left its cards");
    for n in 0..6 {
        host.say(&format!("send the open one {n}"));
    }
    assert_eq!(host.open_cards().len(), 6);
    host.say("research https://museum.example At nine.");
    eventually(|| a_goal_is_done(&host));
    assert_eq!(host.open_cards().len(), 6);
}
