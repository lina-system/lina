//! What an item read says of a card's answers is what the answer route does with them (lina#1770).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use lina_core::goals::spend::Proposal;
use lina_core::goals::{
    self as cg, EndedBy, Ending, GoalId, NewTodo, OpenedBy, QuestionCard, TodoId,
};
use lina_core::permissions::floor::{POST_PUBLISH, RUN_WRITE};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::deadline::assert_item_schema;
use crate::events::{Socket, next_json, ws_from};
use crate::magpie::Magpie;
use crate::server::{Core, NO_OWNER, OTHER_ADDRESS, OWNER_ADDRESS, owner_args};
use crate::spend::propose;
use crate::{
    api_json, close_todo, db_init, new_todo, open_goal, open_todo, owner, start_gated, store,
    tmp_dir,
};

fn approve_reject() -> Vec<String> {
    ["approve", "reject"].map(str::to_owned).to_vec()
}

async fn spending(s: &Store, goal: GoalId) -> TodoId {
    let budget: Proposal =
        serde_json::from_value(json!({"kind": "goal", "estimate": 4_000_000, "budget": 5_000_000}))
            .unwrap();
    propose(s, goal, budget).await
}

/// An approval card of a conversation, as the tools' gate opens it.
async fn asked(s: &Store, version: &str, approval: &Value) -> TodoId {
    let prefix = format!("question:{}:", Uuid::new_v4());
    let once_key = format!("{prefix}approval:{version}");
    let options = approve_reject();
    let card = QuestionCard {
        prefix: &prefix,
        once_key: &once_key,
        what: version,
        why: "",
        options: &options,
        recommend: "",
        judgement: true,
        approval: Some(approval),
        asking: false,
        secret: false,
    };
    sh! { s, |tx| cg::question_open(tx, &AgentId::new("alpha"), card).await }.unwrap()
}

/// A goal's own card: a worker's write approval when `approval` is set, else an ordinary question.
async fn on_goal(s: &Store, goal: GoalId, options: &[String], approval: Option<Value>) -> TodoId {
    let what = if approval.is_some() {
        "Write a file"
    } else {
        "Tea or coffee"
    };
    let new = NewTodo {
        options,
        opened_by: OpenedBy::Agent,
        ..new_todo(Some(goal), None, what)
    };
    let todo = open_todo(s, "alpha", new).await.unwrap();
    if let Some(approval) = approval {
        sh! { s, |tx| cg::todo_approval(tx, todo, RUN_WRITE, &approval).await };
    }
    todo
}

async fn accepts(core: &Core, todo: TodoId, from: &str) -> Value {
    let path = format!("/goals/items/{}", todo.0);
    let (status, item) = api_json(core, Method::GET, &path, Some(from), None).await;
    eq! { status, 200, "{item}" };
    assert_item_schema("TodoItem", &item);
    item["todo"]["accepts"].clone()
}

async fn reopens(core: &Core, todo: TodoId, from: &str) -> Value {
    let path = format!("/goals/items/{}", todo.0);
    let (status, item) = api_json(core, Method::GET, &path, Some(from), None).await;
    eq! { status, 200, "{item}" };
    assert_item_schema("TodoItem", &item);
    item["todo"]["reopen"].clone()
}

async fn answer(core: &Core, todo: TodoId, from: &str, option: &str) -> (u16, Value) {
    send(core, todo, from, &json!({"option": option})).await
}

async fn send(core: &Core, todo: TodoId, from: &str, body: &Value) -> (u16, Value) {
    let path = format!("/goals/items/{}/answer", todo.0);
    api_json(core, Method::POST, &path, Some(from), Some(body)).await
}

async fn events_of(s: &Store, todo: TodoId) -> i64 {
    let count =
        "SELECT count(*) FROM public.events WHERE source = 'goals' AND kind = 'todo' AND id = $1";
    q1! { s, count, todo.0.to_string() }
}

/// The next `resync` of a socket that stays open. Its device is looked at every 15 seconds.
async fn told(open: &mut Socket) -> Value {
    let told = async {
        loop {
            let frame = next_json(open).await;
            if frame["resync"] == json!(true) {
                return frame;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(60), told)
        .await
        .expect("the socket that stayed open is told too")
}

fn replace_script(folder: &Path, text: &str) {
    let next = folder.join("tailscale.next");
    fs::write(&next, text).unwrap();
    fs::set_permissions(&next, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&next, folder.join("tailscale")).unwrap();
}

#[tokio::test]
async fn a_card_reads_the_answers_the_route_takes_from_the_device_that_asks() {
    let db = db_init("card_accepts", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, folder) = start_gated(&db, &m, "card-accepts");
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "Album", None).await;
    let (both, drinks) = (
        approve_reject(),
        ["tea", "coffee"].map(str::to_owned).to_vec(),
    );
    let key_only = format!("question:{}:approval:cc", Uuid::new_v4());
    let gated = [
        spending(&s, goal).await,
        asked(
            &s,
            "aa",
            &json!({"target": "Connect", "code": "mcp_connect", "data": {}}),
        )
        .await,
        asked(&s, "bb", &json!({"target": "Send"})).await,
        on_goal(&s, goal, &both, Some(json!({"target": "/srv/file"}))).await,
        // The key alone closes a card for an outward act, also when no approval is set on it.
        open_todo(
            &s,
            "alpha",
            NewTodo {
                options: &both,
                once_key: Some("outward:no-approval"),
                ..new_todo(None, None, "Send the letter")
            },
        )
        .await
        .unwrap(),
        // So does the key of an approval of a conversation.
        open_todo(
            &s,
            "alpha",
            NewTodo {
                options: &both,
                once_key: Some(&key_only),
                ..new_todo(None, None, "Run the command")
            },
        )
        .await
        .unwrap(),
    ];
    let question = on_goal(&s, goal, &drinks, None).await;
    let every = json!({"options": both, "reason": null});
    let spend = json!({"options": ["reject", "approve"], "reason": null});
    let all_of = |card: TodoId| if card == gated[0] { &spend } else { &every };
    let none = json!({"options": [], "reason": "not_owner_device"});

    let whois = fs::read_to_string(folder.join("tailscale")).unwrap();
    let asks = folder.join("asks");
    fs::write(&asks, "").unwrap();
    let counted = whois.replacen(
        "#!/bin/sh\n",
        &format!("#!/bin/sh\necho \"$3\" >> '{}'\n", asks.display()),
        1,
    );
    replace_script(&folder, &counted);
    let asked_times = || fs::read_to_string(&asks).unwrap().lines().count();

    for from in [OWNER_ADDRESS, OTHER_ADDRESS] {
        let any = json!({"options": drinks, "reason": null});
        eq! { accepts(&core, question, from).await, any };
    }
    eq! { asked_times(), 0, "an ordinary question needs no device" };
    for from in [OWNER_ADDRESS, OTHER_ADDRESS] {
        let before = asked_times();
        let (_, list) = api_json(&core, Method::GET, "/goals/items", Some(from), None).await;
        eq! { asked_times() - before, 1, "one list asks once for all its cards" };
        for card in gated {
            let want = if from == OWNER_ADDRESS {
                all_of(card)
            } else {
                &none
            };
            let id = json!(card.0);
            let mut listed = list["items"].as_array().unwrap().iter();
            let listed = listed.find(|i| i["id"] == id).unwrap();
            eq! { &listed["todo"]["accepts"], want, "{listed}" };
            eq! { &accepts(&core, card, from).await, want };
        }
        let before = asked_times();
        let (_, board) = api_json(&core, Method::GET, "/goals/board", Some(from), None).await;
        eq! { asked_times() - before, 1, "the board asks once for all its cards" };
        for card in [gated[0], gated[3]] {
            let want = if from == OWNER_ADDRESS {
                all_of(card)
            } else {
                &none
            };
            let id = json!(card.0);
            let mut rows = board["needs_me"].as_array().unwrap().iter();
            let row = rows.find(|r| r["item"]["id"] == id).unwrap();
            eq! { &row["item"]["todo"]["accepts"], want, "on the board: {row}" };
        }
    }

    for card in gated {
        for option in ["approve", "reject"] {
            let (status, refused) = answer(&core, card, OTHER_ADDRESS, option).await;
            eq! { (status, &refused["error"]["code"]), (403, &none["reason"]), "{refused}" };
        }
        // Reopening takes an answer back, so it asks the same gate whatever kind of card it is.
        let path = format!("/goals/items/{}/reopen", card.0);
        let (status, refused) =
            api_json(&core, Method::POST, &path, Some(OTHER_ADDRESS), None).await;
        eq! { (status, &refused["error"]["code"]), (403, &none["reason"]), "{refused}" };
        eq! { &accepts(&core, card, OWNER_ADDRESS).await, all_of(card), "a refused answer ends nothing" };
    }
    for (card, from, option) in [
        (question, OTHER_ADDRESS, "tea"),
        (gated[0], OWNER_ADDRESS, "reject"),
        (gated[3], OWNER_ADDRESS, "reject"),
    ] {
        let before = asked_times();
        let (status, ended) = answer(&core, card, from, option).await;
        eq! { status, 200, "{ended}" };
        eq! { asked_times() - before, 1, "every answer asks once" };
        let over = json!({"options": [], "reason": "not_open"});
        eq! { ended["items"][0]["todo"]["accepts"], over, "{ended}" };
    }
    // Who may open them again: anyone the question, an owner device the approval, nobody a spending or an open card.
    let may = json!({"allowed": true, "reason": null});
    let no = |reason: &str| json!({"allowed": false, "reason": reason});
    for (card, owner, other, lookups) in [
        (question, may.clone(), may.clone(), 0),
        (gated[3], may.clone(), no("not_owner_device"), 1),
        (gated[0], no("not_reopenable"), no("not_reopenable"), 0),
        (gated[2], no("not_reopenable"), no("not_reopenable"), 1),
    ] {
        for (from, want) in [(OWNER_ADDRESS, owner), (OTHER_ADDRESS, other)] {
            let before = asked_times();
            eq! { reopens(&core, card, from).await, want, "{from}" };
            eq! { asked_times() - before, lookups, "only a card that a device can still change asks" };
        }
    }
    let path = format!("/goals/items/{}/reopen", gated[3].0);
    let (_, again) = api_json(&core, Method::POST, &path, Some(OWNER_ADDRESS), None).await;
    eq! { again["todo"]["accepts"], every, "opened again: {again}" };
    eq! { again["todo"]["reopen"], no("not_reopenable"), "opened again: {again}" };
    eq! { answer(&core, gated[3], OWNER_ADDRESS, "reject").await.0, 200 };
    let new = json!({"agent": "alpha", "text": "Buy stamps"});
    let path = "/goals/items";
    let (_, added) = api_json(&core, Method::POST, path, Some(OTHER_ADDRESS), Some(&new)).await;
    eq! { added["todo"]["accepts"], json!({"options": [], "reason": null}), "added: {added}" };

    // With no owner devices set no device answers or reopens a gated card.
    drop(core);
    let plain = Core::start_with_args(&db, &m, NO_OWNER);
    eq! { reopens(&plain, gated[3], OWNER_ADDRESS).await, no("not_owner_device") };
    eq! { reopens(&plain, question, OTHER_ADDRESS).await, may };
    for card in [gated[1], gated[2]] {
        eq! { accepts(&plain, card, OWNER_ADDRESS).await, none };
        let path = format!("/goals/items/{}/reopen", card.0);
        let (status, refused) =
            api_json(&plain, Method::POST, &path, Some(OWNER_ADDRESS), None).await;
        eq! { (status, &refused["error"]["code"]), (403, &none["reason"]), "{refused}" };
    }
    // No device reopens a connection, so the reason is not the device.
    assert!(close_todo(&s, gated[1], Some("reject"), EndedBy::Person).await);
    eq! { reopens(&plain, gated[1], OWNER_ADDRESS).await, no("not_reopenable") };
}

#[tokio::test]
async fn an_open_card_follows_a_change_of_the_devices_rights_through_a_resync() {
    let db = db_init("card_rights", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, folder) = start_gated(&db, &m, "card-rights");
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "Album", None).await;
    let card = spending(&s, goal).await;
    eq! { accepts(&core, card, OTHER_ADDRESS).await["reason"], "not_owner_device" };
    let mut open = ws_from(&core, None, Some(OTHER_ADDRESS)).await;
    let tail = next_json(&mut open).await;

    let whois = fs::read_to_string(folder.join("tailscale")).unwrap();
    replace_script(&folder, &whois.replace("device=stranger", "device=phone"));

    let mut again = ws_from(&core, tail["cursor"].as_str(), Some(OTHER_ADDRESS)).await;
    let first = next_json(&mut again).await;
    eq! { first["resync"], json!(true), "a socket opened again: {first}" };
    eq! { told(&mut open).await["cursor"], first["cursor"] };
    eq! { accepts(&core, card, OTHER_ADDRESS).await, json!({"options": ["reject", "approve"], "reason": null}) };
}

#[tokio::test]
async fn a_failed_device_lookup_keeps_a_card_closed_until_a_resync_opens_it() {
    let db = db_init("card_lookup", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, folder) = start_gated(&db, &m, "card-lookup");
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "Album", None).await;
    let card = spending(&s, goal).await;
    let question = on_goal(&s, goal, &["tea".to_owned()], None).await;
    let open_to_owner = json!({"options": ["reject", "approve"], "reason": null});
    eq! { accepts(&core, card, OWNER_ADDRESS).await, open_to_owner };
    let mut open = ws_from(&core, None, Some(OWNER_ADDRESS)).await;
    let tail = next_json(&mut open).await;

    let whois = fs::read_to_string(folder.join("tailscale")).unwrap();
    let unknown = json!({"options": [], "reason": "device_unknown"});
    // One lookup fails at once, one never ends.
    for broken in ["#!/bin/sh\nexit 1\n", "#!/bin/sh\nexec sleep 600\n"] {
        replace_script(&folder, broken);
        eq! { accepts(&core, card, OWNER_ADDRESS).await, unknown };
    }
    replace_script(&folder, "#!/bin/sh\nexit 1\n");
    let (status, refused) = answer(&core, card, OWNER_ADDRESS, "approve").await;
    eq! { (status, &refused["error"]["code"]), (403, &json!("not_owner_device")), "{refused}" };
    eq! { answer(&core, question, OWNER_ADDRESS, "tea").await.0, 200 };
    // The open socket's own look fails too. That says nothing about the device, so it is told nothing yet: neither in
    // the frame that shows the look was made nor in the next one.
    let looked = folder.join("looked");
    replace_script(
        &folder,
        &format!("#!/bin/sh\n: > '{}'\nexit 1\n", looked.display()),
    );
    let quiet = async {
        let mut after = false;
        loop {
            let frame = next_json(&mut open).await;
            eq! { frame.get("resync"), None, "during the outage: {frame}" };
            if after {
                return;
            }
            after = looked.exists();
        }
    };
    tokio::time::timeout(Duration::from_secs(60), quiet)
        .await
        .expect("the socket that stayed open looks at its device");
    replace_script(&folder, &whois);

    let mut again = ws_from(&core, tail["cursor"].as_str(), Some(OWNER_ADDRESS)).await;
    let first = next_json(&mut again).await;
    eq! { first["resync"], json!(true), "a socket opened again: {first}" };
    told(&mut open).await;
    eq! { accepts(&core, card, OWNER_ADDRESS).await, open_to_owner };

    // A later outage is told as the first one was.
    replace_script(&folder, "#!/bin/sh\nexit 1\n");
    eq! { accepts(&core, card, OWNER_ADDRESS).await, unknown };
    replace_script(&folder, &whois);
    let mut later = ws_from(&core, first["cursor"].as_str(), Some(OWNER_ADDRESS)).await;
    let second = next_json(&mut later).await;
    eq! { second["resync"], json!(true), "after a second outage: {second}" };
}

/// A local program that is not the believed proxy sends the address of an owner device.
#[tokio::test]
async fn a_card_stays_closed_to_a_local_program_that_names_an_owner_device() {
    let db = db_init("card_local_caller", &["alpha"]);
    let m = Magpie::start(vec![]);
    let mut args = owner_args(&tmp_dir("card-local-caller"));
    let own: u32 = args.last().unwrap().parse().unwrap();
    *args.last_mut().unwrap() = (own + 1).to_string();
    let flags: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = Core::start_with_args(&db, &m, &flags);
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "Album", None).await;
    let card = spending(&s, goal).await;
    let question = on_goal(&s, goal, &["tea".to_owned()], None).await;

    let unknown = json!({"options": [], "reason": "device_unknown"});
    eq! { accepts(&core, card, OWNER_ADDRESS).await, unknown };
    let (status, refused) = answer(&core, card, OWNER_ADDRESS, "approve").await;
    eq! { (status, &refused["error"]["code"]), (403, &json!("not_owner_device")), "{refused}" };
    let mut open = ws_from(&core, None, Some(OWNER_ADDRESS)).await;
    let tail = next_json(&mut open).await;
    let cursor = tail["cursor"].as_str().unwrap();
    ok! { !cursor.contains("-owner"), "{cursor}" };
    eq! { answer(&core, question, OWNER_ADDRESS, "tea").await.0, 200 };
}

#[tokio::test]
async fn an_approval_without_options_reads_as_taking_no_answer() {
    let db = db_init("card_no_answer", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _folder) = start_gated(&db, &m, "card-no-answer");
    let s = store(&db, 2).await;
    // As goals::open_proposal_cards opens it.
    let new = NewTodo {
        once_key: Some("learn_proposal:one"),
        judgement: true,
        opened_by: OpenedBy::Agent,
        ..new_todo(None, None, "Post a library proposal issue")
    };
    let card = open_todo(&s, "alpha", new).await.unwrap();
    let approval = json!({"target": "example/library", "data": {}});
    sh! { &s, |tx| cg::todo_approval(tx, card, POST_PUBLISH, &approval).await };

    for (from, status) in [(OWNER_ADDRESS, 400), (OTHER_ADDRESS, 403)] {
        let none = json!({"options": [], "reason": "no_answer"});
        eq! { accepts(&core, card, from).await, none, "{from}" };
        for body in [
            json!({"option": "approve"}),
            json!({"option": "reject"}),
            json!({"text": "approve"}),
            json!({"text": ""}),
            json!({"rest": "as_recommended"}),
        ] {
            let (got, refused) = send(&core, card, from, &body).await;
            eq! { got, status, "{from} {body}: {refused}" };
        }
    }
}

#[tokio::test]
async fn a_question_that_went_ahead_by_default_still_takes_an_answer_from_every_device() {
    let db = db_init("card_defaulted", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _folder) = start_gated(&db, &m, "card-defaulted");
    let s = store(&db, 2).await;
    let drinks = ["tea", "coffee"].map(str::to_owned);
    for from in [OWNER_ADDRESS, OTHER_ADDRESS] {
        let new = NewTodo {
            options: &drinks,
            recommend: "tea",
            once_key: Some("drink"),
            opened_by: OpenedBy::Agent,
            ..new_todo(None, None, "Tea or coffee")
        };
        let question = open_todo(&s, "alpha", new).await.unwrap();
        let ended = sh! { &s, |tx| cg::todo_default(tx, question, Ending::Heard).await };
        eq! { ended, Some(None), "it went ahead" };
        let any = json!({"options": drinks, "reason": null});
        eq! { accepts(&core, question, from).await, any, "{from}" };
        // Asked again, it is answered on its new card, and on the old one only once that is over.
        let before = events_of(&s, question).await;
        let again = open_todo(&s, "alpha", new).await.unwrap();
        eq! { events_of(&s, question).await, before + 1, "the old card is told that the new one opened" };
        let over = json!({"options": [], "reason": "not_open"});
        eq! { accepts(&core, question, from).await, over, "{from}" };
        let (status, refused) = answer(&core, question, from, "coffee").await;
        eq! { (status, &refused["error"]["code"]), (409, &over["reason"]), "{refused}" };
        eq! { accepts(&core, again, from).await, any, "{from}" };
        eq! { answer(&core, again, from, "tea").await.0, 200 };
        eq! { events_of(&s, question).await, before + 2, "and that it ended" };
        let path = format!("/goals/items/{}/reopen", again.0);
        eq! { api_json(&core, Method::POST, &path, Some(from), None).await.0, 200 };
        eq! { events_of(&s, question).await, before + 3, "and that it was opened again" };
        let ended = sh! { &s, |tx| cg::todo_default(tx, again, Ending::Heard).await };
        eq! { ended, Some(None), "the new one went ahead too" };
        eq! { events_of(&s, question).await, before + 4, "and that it went ahead" };
        eq! { accepts(&core, question, from).await, any, "{from}" };
        let (status, items) = answer(&core, question, from, "coffee").await;
        eq! { status, 200, "{items}" };
        eq! { accepts(&core, question, from).await["reason"], "not_open" };
    }
}

#[tokio::test]
async fn a_question_put_on_hold_still_reads_the_answers_it_takes() {
    let db = db_init("card_hold", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _folder) = start_gated(&db, &m, "card-hold");
    let s = store(&db, 2).await;
    let drinks = ["tea", "coffee"].map(str::to_owned);
    let key = format!("question:{}:clarify:0a", Uuid::new_v4());
    let new = NewTodo {
        options: &drinks,
        recommend: "tea",
        once_key: Some(&key),
        opened_by: OpenedBy::Agent,
        ..new_todo(None, None, "Tea or coffee")
    };
    let question = open_todo(&s, "alpha", new).await.unwrap();
    let path = format!("/goals/items/{}/hold", question.0);
    for hold in [true, false] {
        let body = json!({"hold": hold});
        let from = Some(OWNER_ADDRESS);
        let (status, item) = api_json(&core, Method::POST, &path, from, Some(&body)).await;
        eq! { status, 200, "{item}" };
        assert_item_schema("TodoItem", &item);
        eq! { item["todo"]["accepts"], json!({"options": drinks, "reason": null}), "{item}" };
        eq! { item["todo"]["reopen"], json!({"allowed": false, "reason": "not_reopenable"}), "{item}" };
    }
}

/// The device is looked up after the card is read and before its lock is taken. A card that becomes an approval in
/// between stays closed.
#[tokio::test]
async fn a_card_that_becomes_an_approval_during_the_lookup_stays_closed() {
    let db = db_init("card_turned_approval", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, folder) = start_gated(&db, &m, "card-turned-approval");
    let s = store(&db, 2).await;
    let both = approve_reject();
    let new = NewTodo {
        options: &both,
        opened_by: OpenedBy::Agent,
        ..new_todo(None, None, "Write a file")
    };
    let card = open_todo(&s, "alpha", new).await.unwrap();
    let whois = fs::read_to_string(folder.join("tailscale")).unwrap();
    let (looks, goes_on) = (folder.join("looks"), folder.join("goes-on"));
    let held = format!(
        "#!/bin/sh\n: > '{}'\nwhile [ ! -e '{}' ]; do sleep 0.02; done\n",
        looks.display(),
        goes_on.display()
    );
    replace_script(&folder, &whois.replacen("#!/bin/sh\n", &held, 1));
    let becomes = async {
        while !looks.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let approval = json!({"target": "/srv/file"});
        sh! { &s, |tx| cg::todo_approval(tx, card, RUN_WRITE, &approval).await };
        fs::write(&goes_on, "").unwrap();
    };
    let both_end = async { tokio::join!(answer(&core, card, OTHER_ADDRESS, "approve"), becomes) };
    let ((status, refused), ()) = tokio::time::timeout(Duration::from_secs(20), both_end)
        .await
        .expect("the answer looks up its device");
    eq! { (status, &refused["error"]["code"]), (403, &json!("not_owner_device")), "{refused}" };
    // A failed lookup would refuse it too, in other words.
    ok! { !refused.to_string().contains("could not find out"), "{refused}" };
    eq! { accepts(&core, card, OWNER_ADDRESS).await, json!({"options": both, "reason": null}), "still open" };
}

/// Reopening an ordinary card looks up no device. One that becomes an approval before its lock is taken stays ended.
#[tokio::test]
async fn an_ended_card_that_becomes_an_approval_while_its_reopening_waits_stays_ended() {
    let db = db_init("card_reopen_approval", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _folder) = start_gated(&db, &m, "card-reopen-approval");
    let s = store(&db, 2).await;
    let both = approve_reject();
    let gate = owner(&db).await;
    let new = NewTodo {
        options: &both,
        opened_by: OpenedBy::Agent,
        ..new_todo(None, None, "Write a file")
    };
    let card = open_todo(&s, "alpha", new).await.unwrap();
    assert!(close_todo(&s, card, Some("reject"), EndedBy::Person).await);
    let path = format!("/goals/items/{}/reopen", card.0);
    let ordinary = "UPDATE goals.todos SET approval = NULL WHERE todo_id = $1";
    let lock = "BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0))";
    let blocks = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND pg_backend_pid() = ANY(pg_blocking_pids(pid)))";
    let becomes = "UPDATE goals.todos SET approval = $2 WHERE todo_id = $1";
    let approval = json!({"target": "/srv/file", "code": "run_write", "revision": "one"});
    // The core's own work can wait for the lock too, and then the card changes before the request reads it. That round
    // proves only the first check, whose words differ: it looks the device up. So go on until the second one refuses.
    let rounds = async {
        loop {
            eq! { gate.execute(ordinary, &[&card.0]).await.unwrap(), 1 };
            gate.batch_execute(lock).await.unwrap();
            let sent = api_json(&core, Method::POST, &path, Some(OTHER_ADDRESS), None);
            let changes = async {
                while !gate.query_one(blocks, &[]).await.unwrap().get::<_, bool>(0) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                eq! { gate.execute(becomes, &[&card.0, &approval]).await.unwrap(), 1 };
                gate.batch_execute("COMMIT").await.unwrap();
            };
            let ((status, refused), ()) = tokio::join!(sent, changes);
            eq! { (status, &refused["error"]["code"]), (403, &json!("not_owner_device")), "{refused}" };
            if refused.to_string().contains("could not find out") {
                return;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), rounds)
        .await
        .expect("the check under the lock refuses a reopening");
    let now: String = q1! { &s, "SELECT state FROM goals.todos WHERE todo_id = $1", card.0 };
    eq! { now, "done" };
}

#[tokio::test]
async fn as_recommended_never_ends_an_approval() {
    let db = db_init("card_rest", &["alpha"]);
    let m = Magpie::start(vec![]);
    let (core, _folder) = start_gated(&db, &m, "card-rest");
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "Album", None).await;
    let (both, drinks) = (approve_reject(), ["tea".to_owned()]);
    let recommended = |what, options, recommend| NewTodo {
        options,
        recommend,
        opened_by: OpenedBy::Agent,
        ..new_todo(Some(goal), None, what)
    };
    let write = recommended("Write a file", &both, "approve");
    let approval = open_todo(&s, "alpha", write).await.unwrap();
    let target = json!({"target": "/srv/file"});
    sh! { &s, |tx| cg::todo_approval(tx, approval, RUN_WRITE, &target).await };
    // The key alone makes it an approval, as it does for the route.
    let send_out = NewTodo {
        once_key: Some("outward:no-approval"),
        ..recommended("Send the letter", &both, "approve")
    };
    open_todo(&s, "alpha", send_out).await.unwrap();
    let tea = recommended("Which drink", &drinks, "tea");
    let question = open_todo(&s, "alpha", tea).await.unwrap();

    let rest = json!({"rest": "as_recommended"});
    let (status, ended) = send(&core, question, OTHER_ADDRESS, &rest).await;
    eq! { status, 200, "{ended}" };
    let ids: Vec<&Value> = ended["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| &i["id"])
        .collect();
    eq! { ids, [&json!(question.0)], "only the question ends" };
    let (status, refused) = send(&core, approval, OWNER_ADDRESS, &rest).await;
    eq! { (status, &refused["error"]["code"]), (400, &json!("not_an_option")), "{refused}" };
    eq! { accepts(&core, approval, OWNER_ADDRESS).await, json!({"options": both, "reason": null}) };
}
