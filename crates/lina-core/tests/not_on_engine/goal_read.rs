//! From tests/goal_read.rs.

use std::time::{Duration, Instant};

use lina_core::store::Store;
use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply, Request};
use crate::server::{Core, GOAL_DRIVER_ON, TOKEN};
use crate::support;

/// The goal session's requests offer `plan`; every other request is a conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn asked(magpie: &Magpie, of: &str) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == of)
        .collect()
}

fn call(id: &str, name: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), name.to_owned(), arguments)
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

async fn post(core: &Core, agent: &str, message: &str) {
    let response = reqwest::Client::new()
        .post(format!("{}/{agent}/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
}

fn results(body: &Value) -> Vec<(String, Value)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| {
            (
                message["tool_call_id"].as_str().unwrap().to_owned(),
                serde_json::from_str(message["content"].as_str().unwrap()).unwrap(),
            )
        })
        .collect()
}

fn by_id_in(body: &Value, id: &str) -> Value {
    results(body)
        .into_iter()
        .find(|(call, _)| call == id)
        .unwrap_or_else(|| panic!("{}", body))
        .1
}

/// lina#TBD: the engine drops a key a tool's schema does not allow before the core sees the call, so a need the plan
/// does not take is not refused.
#[tokio::test]
async fn a_goal_turn_is_refused_needs_the_plan_does_not_take() {
    let database = support::database("goal_needs");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let task = |tool: &str, needs: Value| {
        json!({
            "add": [{
                "title": "Render the clip",
                "purpose": "A clip to show",
                "done_when": "RESULT.md names clip.md",
                "kind": "other",
                "brief": "Render one.",
                "tool": tool,
                "needs": needs
            }]
        })
    };
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                Reply::Calls(vec![call(
                    "call_open_goal",
                    "goal_open",
                    json!({"title": "Render a clip", "purpose": "A clip to watch", "direction": "Render it."}),
                )]),
            ),
            ("app", text("The goal is open.")),
            (
                "goal",
                Reply::Calls(vec![call(
                    "call_unknown",
                    "plan",
                    task("claude", json!({"cpus": 8})),
                )]),
            ),
            (
                "goal",
                Reply::Calls(vec![call(
                    "call_sub",
                    "plan",
                    task("subagent", json!({"os": "linux"})),
                )]),
            ),
            ("goal", text("Nothing is planned.")),
        ],
    );
    let core = Core::launch(&database, &magpie, &[], GOAL_DRIVER_ON);
    post(&core, "alpha", "Render a clip.").await;
    until("the goal turn did not finish", async || {
        asked(&magpie, "goal").len() >= 3
    })
    .await;

    let goal = asked(&magpie, "goal");
    let unknown = by_id_in(&goal[1].body, "call_unknown");
    assert!(
        unknown["error"].as_str().unwrap().contains("cpus"),
        "{unknown}"
    );
    let subagent = by_id_in(&goal[2].body, "call_sub");
    assert!(
        subagent["error"]
            .as_str()
            .unwrap()
            .contains("takes no needs"),
        "{subagent}"
    );
    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let tasks: i64 = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM work.tasks", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(tasks, 0);
}
