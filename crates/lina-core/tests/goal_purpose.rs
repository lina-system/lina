//! A goal opened with goal_open keeps why the person wants it, in their terms, apart from the
//! working direction of its session (lina#1792).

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
const DIRECTION: &str = "의자를 산다.";
const ASKED: &str = "Why the person wants the goal, in their terms, apart from the direction";
const SENTENCE: &str = "Purpose is why the person wants it, in their terms, kept apart from the direction you write for its session.";

/// The goal session's requests offer `plan`; every other request is the conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn asked(magpie: &Magpie, kind: &str) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == kind)
        .collect()
}

fn call(id: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), "goal_open".to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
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

fn goal_open_tool(request: &Request) -> Value {
    request.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == "goal_open")
        .unwrap()["function"]
        .clone()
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

async fn goal_count(database: &support::Database) -> i64 {
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM work.goals", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_goal_keeps_why_the_person_wants_it_apart_from_its_direction() {
    let database = store("goal_purpose_kept");
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call(
                    "call_open",
                    json!({"title": "Buy chairs", "purpose": PURPOSE, "direction": DIRECTION}),
                ),
            ),
            ("app", text("The goal is open.")),
            ("goal", text("Nothing to plan yet.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post(&core).await;
    until("the goal did not open", async || {
        asked(&magpie, "app").len() >= 2 && !asked(&magpie, "goal").is_empty()
    })
    .await;

    let app = asked(&magpie, "app");
    let tool = goal_open_tool(&app[0]);
    assert!(
        tool["parameters"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|name| name == "purpose")
    );
    assert_eq!(
        tool["parameters"]["properties"]["purpose"]["description"],
        ASKED
    );
    assert!(tool["description"].as_str().unwrap().contains(SENTENCE));

    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let id: uuid::Uuid = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT goal_id FROM work.goals WHERE title = 'Buy chairs'",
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
    assert_eq!(item["goal"]["purpose"], PURPOSE);
    assert_eq!(item["goal"]["direction"], DIRECTION);
}

#[tokio::test]
async fn goal_open_refuses_a_goal_with_no_purpose() {
    let database = store("goal_purpose_refused");
    let omit = json!({"title": "Buy chairs", "direction": DIRECTION});
    let blank = json!({"title": "Buy chairs", "purpose": "   ", "direction": DIRECTION});
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", call("call_omit", omit)),
            ("app", call("call_blank", blank)),
            ("app", text("Nothing was opened.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post(&core).await;
    until("the goal did not refuse the opens", async || {
        asked(&magpie, "app").len() >= 3
    })
    .await;

    let app = asked(&magpie, "app");
    // The engine checks a call against the tool's schema before the core sees it, and says which field is missing: a
    // goal without a purpose never reaches the core, whose refusal the blank purpose below still holds.
    let omitted = result_text(&app[1], "call_omit");
    assert!(
        omitted
            .starts_with("Validation failed for tool \"goal_open\":\n  - purpose: is required\n"),
        "{omitted}"
    );
    let blanks = tool_result(&app[2], "call_blank");
    assert_eq!(
        blanks["error"], "goal_open needs a purpose: why the person wants it",
        "{blanks}"
    );
    drop(core);
    assert_eq!(goal_count(&database).await, 0);
}
