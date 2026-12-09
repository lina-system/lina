//! A task planned for a goal keeps what it is for, in the person's words, apart from the check the
//! run is verified by (lina#1699).

use lina_mock_magpie as magpie;
mod opening;
mod server;
mod support;

use std::time::{Duration, Instant};

use lina_core::store::Store;
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};

const PURPOSE: &str = "의자를 살 곳을 고른다";
const CHECK: &str = "RESULT.md names vendors.md";
const ASKED: &str =
    "What the task is for, in the person's words, apart from the check in done_when";

/// The goal session's requests offer `plan`; every other request is the conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn asked(magpie: &Magpie) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == "goal")
        .collect()
}

fn call(id: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), "plan".to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn open() -> Reply {
    Reply::Calls(vec![(
        "call_open".to_owned(),
        "goal_open".to_owned(),
        json!({"title": "Buy chairs", "purpose": "A place to sit", "direction": "의자를 산다."}),
    )])
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn post(core: &Core) {
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Buy a chair."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
}

fn store(name: &str) -> support::Database {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    database
}

fn task_fields(request: &Request) -> Value {
    let tool = request.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "plan")
        .unwrap();
    tool["function"]["parameters"]["properties"]["add"]["items"].clone()
}

fn result_text(request: &Request, id: &str) -> String {
    request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .map(opening::text)
        .unwrap_or_else(|| panic!("{}", request.body))
}

fn tool_result(request: &Request, id: &str) -> Value {
    serde_json::from_str(&result_text(request, id)).unwrap()
}

async fn task_count(database: &support::Database) -> i64 {
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM work.tasks", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_planned_task_keeps_what_it_is_for_apart_from_its_check() {
    let database = store("purpose_kept");
    let plan = json!({"add": [{
        "title": "Pick a shop",
        "purpose": PURPOSE,
        "done_when": CHECK,
        "kind": "other",
        "brief": "Name one shop.",
    }]});
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", open()),
            ("app", text("The goal is open.")),
            ("goal", call("call_plan", plan)),
            ("goal", text("The task is planned.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post(&core).await;
    until("the goal did not plan", async || asked(&magpie).len() >= 2).await;

    let goal = asked(&magpie);
    let fields = task_fields(&goal[0]);
    assert!(
        fields["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "purpose")
    );
    assert_eq!(fields["properties"]["purpose"]["description"], ASKED);
    let planned = tool_result(&goal[1], "call_plan");
    assert_eq!(planned["tasks"][0]["title"], "Pick a shop", "{planned}");

    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let id: uuid::Uuid = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT task_id FROM work.tasks WHERE title = 'Pick a shop'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let root = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .get(format!("{root}/work/items/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let item: Value = response.json().await.unwrap();
    assert_eq!(item["task"]["purpose"], PURPOSE);
    assert_eq!(item["task"]["done_when"], CHECK);
}

#[tokio::test]
async fn plan_refuses_a_task_with_no_purpose() {
    let database = store("purpose_refused");
    let omit = json!({"add": [{
        "title": "Pick a shop",
        "done_when": CHECK,
        "kind": "other",
        "brief": "Name one shop.",
    }]});
    let blank = json!({"add": [{
        "title": "Pick a shop",
        "purpose": "   ",
        "done_when": CHECK,
        "kind": "other",
        "brief": "Name one shop.",
    }]});
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", open()),
            ("app", text("The goal is open.")),
            ("goal", call("call_omit", omit)),
            ("goal", call("call_blank", blank)),
            ("goal", text("Nothing was planned.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post(&core).await;
    until("the goal did not refuse the plans", async || {
        asked(&magpie).len() >= 3
    })
    .await;

    let goal = asked(&magpie);
    // The engine checks a call against the tool's schema before the core sees it, and says which field is missing: a
    // task without a purpose never reaches the core, so its own refusal of a missing field cannot be reached here.
    let omitted = result_text(&goal[1], "call_omit");
    assert!(
        omitted
            .starts_with("Validation failed for tool \"plan\":\n  - add/0/purpose: is required\n"),
        "{omitted}"
    );
    let blanks = tool_result(&goal[2], "call_blank");
    assert_eq!(
        blanks["error"], "every task needs a title, a purpose and a done_when",
        "{blanks}"
    );
    drop(core);
    assert_eq!(task_count(&database).await, 0);
}
