// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
//! What is left of a request that the owner withdrew, after the core reads its journal again.

use lina_api::backend::*;

use crate::common::*;

fn approve(host: &Host) {
    let card = host.open_cards().remove(0);
    host.answer(&card, "approve");
}

#[test]
fn a_withdrawn_request_leaves_a_conversation_that_replays_without_its_text() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let mut gone = vec![host.say("replay").0];
    let (kept, _) = host.say("says something else");
    for text in [
        "send the salary",
        "work on the salary",
        "both the salary",
        "fails salary",
    ] {
        gone.push(host.say(text).0);
    }
    // The reply to a correction gives the goal of the first message a new plan.
    let (first, _) = host.say("send the salary");
    let second = Uuid::random().unwrap();
    host.talk(second, "send the rent", Some(first));
    gone.push(first);
    let open = host.open_cards().len();
    assert_eq!(open, 2);
    drop(host);

    gone.iter().for_each(|request| store.withdraw(*request));
    let mut before = None;
    for _ in 0..3 {
        let host = Host::start(&store, &script);
        let history = host.history();
        assert!(!format!("{history:?}").contains("salary"), "{history:?}");
        assert!(host.answers().contains(&"something else".into()));
        assert_eq!(host.state(WITHDRAWN), "complete");
        // Only the plan of the correction still has something to approve.
        assert_eq!(host.open_cards().len(), 1);
        assert_eq!(*before.get_or_insert(history.clone()), history);
    }

    // What comes after the withdrawal replays as it happened, also for the withdrawn goals.
    let host = Host::start(&store, &script);
    store.withdraw(second);
    let fault = host.answer(&host.open_cards()[0], "approve");
    assert_eq!(fault.code(), Some("refused"));
    drop(host);
    let host = Host::start(&store, &script);
    assert!(host.open_cards().is_empty());
    host.talk(Uuid::random().unwrap(), "work on the rent", Some(second));
    let history = host.history();
    let goals = host.client.items("kind=goal").unwrap().body;
    let states = |goals: &lina_api::json::Json| -> Vec<String> {
        let goals = goals.get("items").unwrap().list().iter();
        goals
            .map(|goal| goal.text_at(&["state"]).unwrap().to_owned())
            .collect()
    };
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.history(), history);
    let again = host.client.items("kind=goal").unwrap().body;
    assert_eq!(states(&again), states(&goals));
    assert_eq!(states(&again).iter().filter(|s| *s != "stopped").count(), 1);
    assert_ne!(kept, second);
    script.with(|state| assert!(state.sends.is_empty()));
}

#[test]
fn a_withdrawn_send_with_an_unknown_outcome_stays_unknown_and_is_put_to_the_owner() {
    for sent in [true, false] {
        let (store, script) = (MemoryStore::default(), Script::default());
        script.with(|state| state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into());
        let host = Host::start(&store, &script);
        let (request, _) = host.say("send the salary");
        approve(&host);
        drop(host);
        store.withdraw(request);

        // A record of the receiver cannot be about a content that nobody knows any more.
        script.with(|state| {
            state.finding = Some(Finding::NotAccepted);
            state.finds = 0;
        });
        let asked = |host: &Host| {
            let about = |text: &&String| text.contains("a message that you approved went out");
            host.answers().iter().filter(about).count()
        };
        for _ in 0..2 {
            let host = Host::start(&store, &script);
            assert_eq!((host.open_cards().len(), asked(&host)), (1, 1));
        }
        let host = Host::start(&store, &script);
        let question = host.open_cards().remove(0);
        let answer = host.get(&format!("/api/lina/goals/items/{question}")).body;
        assert!(!answer.to_string().contains("salary"), "{answer}");
        let option = if sent { "approve" } else { "reject" };
        let target = answer.text_at(&["todo", "approval", "target"]).unwrap();
        let answered = host.client.answer(&question, option, target).unwrap();
        assert_eq!(answered.status, 200, "{}", answered.body);
        drop(host);

        let host = Host::start(&store, &script);
        assert_eq!((host.open_cards().len(), asked(&host)), (0, 1));
        script.with(|state| assert_eq!((state.sends.len(), state.finds), (1, 0)));
    }
}

#[test]
fn a_request_that_is_withdrawn_while_the_core_runs_sends_nothing_and_stops_nothing_else() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let (request, _) = host.say("send the salary");
    store.withdraw(request);
    let card = host.open_cards().remove(0);
    let refused = host.answer(&card, "approve");
    assert_eq!((refused.status, refused.code()), (422, Some("refused")));
    script.with(|state| assert!(state.sends.is_empty()));
    assert_eq!(host.say("hello").1.answer.as_deref(), Some("re: hello"));
}

#[test]
fn a_send_is_not_repeated_after_the_request_for_the_first_one_was_withdrawn() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    // Nobody can judge the goal, so it stays open and can be corrected.
    let busy = || Err(fault(FaultKind::Transient));
    script.with(|state| state.judgments = std::iter::repeat_with(busy).take(100).collect());
    let (request, _) = host.say("send the salary");
    approve(&host);
    // The reply to the correction asks for the same send again.
    host.talk(Uuid::random().unwrap(), "send the salary", Some(request));
    drop(host);
    store.withdraw(request);
    let host = Host::start(&store, &script);
    let card = host.open_cards().remove(0);
    assert_eq!(host.answer(&card, "approve").code(), Some("send_blocked"));
    script.with(|state| assert_eq!(state.sends.len(), 1));
}

#[test]
fn the_sends_of_two_withdrawn_plans_of_one_goal_still_replay() {
    for sent in [true, false] {
        let (store, script) = (MemoryStore::default(), Script::default());
        let host = Host::start(&store, &script);
        let busy = || Err(fault(FaultKind::Transient));
        script.with(|state| {
            state.judgments = std::iter::repeat_with(busy).take(100).collect();
            if !sent {
                state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into();
            }
        });
        let (first, _) = host.say("send the salary");
        approve(&host);
        let second = Uuid::random().unwrap();
        // Both replies call their step 1.
        let other = host.talk(second, "work on the rent", Some(first));
        assert_eq!(other.fault, None);
        let third = Uuid::random().unwrap();
        host.talk(third, "send the rent", Some(second));
        if sent {
            approve(&host);
            script.with(|state| assert_eq!(state.sends.len(), 2));
        }
        drop(host);
        for request in [first, second, third] {
            store.withdraw(request);
            Host::start(&store, &script);
        }
    }
}

#[test]
fn a_request_that_is_withdrawn_while_the_core_starts_is_not_looked_for() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into());
    let host = Host::start(&store, &script);
    let (request, _) = host.say("send the salary");
    approve(&host);
    drop(host);
    script.with(|state| {
        state.start_shut = true;
        state.finding = Some(Finding::NotAccepted);
        state.finds = 0;
    });
    let host = Host::open(store.clone(), &script, config());
    // The core has read its journal before it starts the runtime.
    script.until(|state| state.starts == 2);
    store.withdraw(request);
    script.with(|state| state.start_shut = false);
    eventually(|| host.get("/health/ready").status == 200);
    assert_eq!(host.open_cards().len(), 1);
    script.with(|state| assert_eq!((state.finds, state.sends.len()), (0, 1)));
}

#[test]
fn a_running_core_stops_looking_for_a_send_once_its_request_is_withdrawn() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let config = lina_api::Config {
        lookup_pause: std::time::Duration::from_millis(300),
        ..Default::default()
    };
    let host = Host::open(store.clone(), &script, config);
    eventually(|| host.get("/health/ready").status == 200);
    script.with(|state| state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into());
    let (request, _) = host.say("send the salary");
    approve(&host);
    store.withdraw(request);
    script.with(|state| {
        assert_eq!(state.finds, 0);
        state.finding = Some(Finding::NotAccepted);
    });
    eventually(|| host.open_cards().len() == 1);
    let (history, cards) = (host.history(), host.open_cards());
    assert_eq!(script.with(|state| state.finds), 0);
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.open_cards(), cards);
    assert_eq!(host.history().last(), history.last());
    script.with(|state| assert_eq!((state.finds, state.sends.len()), (0, 1)));
}

#[test]
fn a_blank_receipt_still_proves_nothing_once_its_request_is_withdrawn() {
    for case in RECEIPTS {
        let (store, script) = (MemoryStore::default(), Script::default());
        let start = || Host::start(&store, &script);
        withdraw_after_receipt(case, &script, start, |request| store.withdraw(request));
    }
}
