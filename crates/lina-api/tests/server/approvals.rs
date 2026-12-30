// SPDX-License-Identifier: LicenseRef-Sustainable-Use-1.0
use std::thread;

use lina_api::backend::*;
use lina_api::json::Json;

use crate::common::*;

fn verified(state: &str, count: i64) -> (String, Json, Json) {
    (state.into(), Json::Int(count), Json::Int(1))
}

#[test]
fn one_approval_sends_once_and_the_receipt_verifies_the_step() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("send the guide");
    assert_eq!(host.goal(), verified("waiting", 0));
    let card = &host.open_cards()[0];
    script.with(|state| state.send_shut = true);
    thread::scope(|scope| {
        let first = scope.spawn(|| host.answer(card, "approve"));
        script.until(|state| state.sends.len() == 1);
        // While the first is still sending, nothing else can use the card.
        for option in ["approve", "reject"] {
            assert_eq!(host.answer(card, option).code(), Some("not_open"));
        }
        assert_eq!(host.goal(), verified("running", 0));
        script.with(|state| state.send_shut = false);
        assert_eq!(first.join().unwrap().status, 200);
    });
    eventually(|| host.goal() == verified("done", 1));
    script.with(|state| {
        assert_eq!(state.sends.len(), 1);
        assert_eq!(state.sends[0].body, "the guide");
    });
    drop(host);
    let host = Host::start(&store, &script);
    eventually(|| host.goal() == verified("done", 1));
    assert_eq!(host.answer(card, "approve").code(), Some("not_open"));
    script.with(|state| assert_eq!((state.sends.len(), state.finds), (1, 0)));
}

#[test]
fn work_in_the_own_space_needs_no_card_and_an_outside_send_needs_exactly_one() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let cards_of_all_kinds = || {
        let items = host.client.items("kind=todo").unwrap().body;
        items.get("items").unwrap().list().len()
    };
    for own in [
        "work 치과 예약을 금요일 3시로 옮겨 줘",
        "work 메모에 라운지 비밀번호는 카드에 있다고 적어 줘",
        "work add milk to my to-dos",
        "work rm -rf ./build in the folder I chose",
        "research https://museum.example/hours It opens at nine.",
        "says Here is a draft of the mail to the hotel.",
    ] {
        let (_, talk) = host.say(own);
        assert!(talk.fault.is_none() && talk.answer.is_some(), "{own}");
        assert_eq!(cards_of_all_kinds(), 0, "{own}");
    }
    host.say("send 금요일에 도착합니다");
    assert_eq!(cards_of_all_kinds(), 1);
    let card = host.open_cards().remove(0);
    script.with(|state| assert!(state.sends.is_empty(), "it waits for the owner"));
    assert_eq!(host.answer(&card, "approve").status, 200);
    script.with(|state| assert_eq!(state.sends.len(), 1));
    assert!(host.open_cards().is_empty(), "it is asked once");
}

#[test]
fn a_part_that_does_not_fit_takes_only_what_waits_for_it() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let answer = host.say("several the guide").1.answer.unwrap();
    let whole = "I prepared all of it.\n\n\
        This part of the work was left out, and the rest goes on:\n\
        - a message to team: it is empty or has no step of its own\n\
        - a job (“after the empty one”): it waits for something that was left out";
    assert_eq!(answer, whole);
    // The good send and the job that waits for nothing.
    assert_eq!(host.goal().2, Json::Int(2));
    let card = host.open_cards().remove(0);
    assert!(host.open_cards().len() == 1);
    assert_eq!(host.answer(&card, "approve").status, 200);
    script.with(|state| assert_eq!(state.sends[0].body, "the guide"));
    drop(host);
    let host = Host::start(&store, &script);
    assert_eq!(host.answers(), [answer], "the journal has what was shown");
    assert_eq!(host.goal().2, Json::Int(2));
}

#[test]
fn a_send_for_a_step_that_is_taken_goes_alone() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    let answer = host.say("claims the guide").1.answer.unwrap();
    for stray in ["a stray", "a second"] {
        let line = format!("- a message to team (“{stray}”): its step belongs to something else");
        assert!(answer.contains(&line), "{answer}");
    }
    assert!(!answer.contains("the guide"), "{answer}");
    assert_eq!(
        host.goal().2,
        Json::Int(2),
        "the research and the good send"
    );
    let cards = host.open_cards();
    assert_eq!(cards.len(), 1);
    assert_eq!(host.answer(&cards[0], "approve").status, 200);
    script.with(|state| {
        let sent: Vec<_> = state.sends.iter().map(|send| &*send.body).collect();
        assert_eq!(sent, ["the guide"]);
    });
    eventually(|| host.goal() == ("done".into(), Json::Int(2), Json::Int(2)));
}

#[test]
fn nothing_is_sent_for_a_rejected_corrected_or_unverified_request() {
    let (store, script) = (MemoryStore::default(), Script::default());
    let host = Host::start(&store, &script);
    host.say("send no");
    let card = host.open_cards().remove(0);
    let other = host.client.answer(&card, "approve", "mail: someone else");
    assert_eq!(other.unwrap().code(), Some("approval_changed"));
    assert_eq!(host.answer(&card, "reject").status, 200);
    assert_eq!(host.goal(), verified("stuck", 0));
    assert_eq!(host.answer(&card, "approve").code(), Some("not_open"));

    let (old, _) = host.say("send old words");
    let card = host.open_cards().remove(0);
    host.talk(Uuid::random().unwrap(), "never mind", Some(old));
    assert_eq!(host.goal(), verified("stopped", 0));
    assert_eq!(host.answer(&card, "approve").code(), Some("not_open"));

    host.say("spoof hello");
    let card = host.open_cards().remove(0);
    assert_eq!(
        host.answer(&card, "approve").code(),
        Some("sender_not_verified")
    );
    // The refusal used nothing up: the owner can still reject it.
    assert_eq!(host.open_cards(), [card]);
    script.with(|state| assert!(state.sends.is_empty()));
}

#[test]
fn a_send_with_an_unknown_outcome_is_checked_and_never_repeated() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into());
    let host = Host::start(&store, &script);
    host.say("send once");
    let card = host.open_cards().remove(0);
    let answer = host.answer(&card, "approve");
    let item = &answer.body.get("items").unwrap().list()[0];
    assert_eq!(item.text_at(&["state"]), Some("stuck"));
    assert!(host.open_cards().is_empty());
    drop(host);

    // The receiver cannot be read at first, so it stays unknown.
    let host = Host::start(&store, &script);
    assert_eq!(host.goal(), verified("stuck", 0));
    assert!(host.open_cards().is_empty());
    drop(host);

    // It never arrived. The owner has to approve again before a second attempt.
    script.with(|state| state.finding = Some(Finding::NotAccepted));
    let host = Host::start(&store, &script);
    script.with(|state| assert_eq!(state.sends.len(), 1));
    let next = host.open_cards().remove(0);
    assert_ne!(next, card);
    script.with(|state| state.send_results = [Err(fault(FaultKind::OutcomeUnknown))].into());
    host.answer(&next, "approve");
    drop(host);

    script.with(|state| state.finding = Some(Finding::Accepted));
    let host = Host::start(&store, &script);
    eventually(|| host.goal() == verified("done", 1));
    script.with(|state| assert_eq!(state.sends.len(), 2));
}

#[test]
fn an_approval_cut_off_while_sending_is_unknown_after_a_restart() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.send_shut = true);
    let host = Host::start(&store, &script);
    host.say("send slowly");
    let card = host.open_cards().remove(0);
    thread::scope(|scope| {
        let sending = scope.spawn(|| host.answer(&card, "approve"));
        script.until(|state| state.sends.len() == 1);
        let next = Host::start(&store, &script);
        assert_eq!(next.goal(), verified("stuck", 0));
        assert!(next.open_cards().is_empty());
        script.with(|state| state.send_shut = false);
        // The old core sent it but may not claim an outcome it could not record.
        assert_eq!(sending.join().unwrap().code(), Some("outcome_unknown"));
    });
    script.with(|state| assert_eq!(state.sends.len(), 1));
}

#[test]
fn a_send_that_did_not_go_out_asks_again_with_a_new_card() {
    let (store, script) = (MemoryStore::default(), Script::default());
    script.with(|state| state.send_results = [Err(fault(FaultKind::Transient))].into());
    let host = Host::start(&store, &script);
    host.say("send twice");
    let card = host.open_cards().remove(0);
    host.answer(&card, "approve");
    let next = host.open_cards().remove(0);
    assert_eq!(host.answer(&card, "approve").code(), Some("not_open"));
    assert_eq!(host.answer(&next, "approve").status, 200);
    eventually(|| host.goal() == verified("done", 1));
}
