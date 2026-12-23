//! What an item read says of a card's answers is what the answer route does with them (lina#1770).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::time::Duration;

use lina_core::goals::spend::Proposal;
use lina_core::goals::{self as cg, GoalId, NewTodo, OpenedBy, QuestionCard, TodoId};
use lina_core::store::{AgentId, Store};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::deadline::assert_item_schema;
use crate::events::{next_json, ws_from};
use crate::magpie::Magpie;
use crate::server::{Core, NO_OWNER, OTHER_ADDRESS, OWNER_ADDRESS};
use crate::spend::propose;
use crate::{api_json, db_init, new_todo, open_goal, open_todo, start_gated, store};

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
        sh! { s, |tx| cg::todo_approval(tx, todo, &approval).await };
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

async fn answer(core: &Core, todo: TodoId, from: &str, option: &str) -> (u16, Value) {
    let path = format!("/goals/items/{}/answer", todo.0);
    let body = json!({"option": option});
    api_json(core, Method::POST, &path, Some(from), Some(&body)).await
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
    }

    for card in gated {
        for option in ["approve", "reject"] {
            let (status, refused) = answer(&core, card, OTHER_ADDRESS, option).await;
            eq! { (status, &refused["error"]["code"]), (403, &none["reason"]), "{refused}" };
        }
        eq! { &accepts(&core, card, OWNER_ADDRESS).await, all_of(card), "a refused answer ends nothing" };
    }
    for (card, from, option) in [
        (question, OTHER_ADDRESS, "tea"),
        (gated[0], OWNER_ADDRESS, "reject"),
        (gated[3], OWNER_ADDRESS, "reject"),
    ] {
        let (status, ended) = answer(&core, card, from, option).await;
        eq! { status, 200, "{ended}" };
        let over = json!({"options": [], "reason": "not_open"});
        eq! { ended["items"][0]["todo"]["accepts"], over, "{ended}" };
    }

    // With no owner devices set no device answers a gated card.
    drop(core);
    let plain = Core::start_with_args(&db, &m, NO_OWNER);
    eq! { accepts(&plain, gated[1], OWNER_ADDRESS).await, none };
    eq! { accepts(&plain, gated[2], OWNER_ADDRESS).await, none };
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
    let told = async {
        loop {
            let frame = next_json(&mut open).await;
            if frame["resync"] == json!(true) {
                return frame;
            }
        }
    };
    let told = tokio::time::timeout(Duration::from_secs(60), told)
        .await
        .expect("the socket that stayed open is told too");
    eq! { told["cursor"], first["cursor"] };
    eq! { accepts(&core, card, OTHER_ADDRESS).await, json!({"options": ["reject", "approve"], "reason": null}) };
}
