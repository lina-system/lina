use lina_mock_magpie as magpie;
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::Store;
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const EARLIER: &str = "Find chair vendors";
const LATER: &str = "Five chair vendors";
const REPLY: &str = "Five vendors are the goal.";

/// The goal session's requests offer `plan`; every other request is the conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

/// One call of the tool, under an id no other call of the test binary has.
fn calling(name: &str, arguments: Value) -> (String, String, Value) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    (id, name.to_owned(), arguments)
}

fn call(name: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![calling(name, arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn content(message: &Value) -> &str {
    message["content"].as_str().unwrap_or_default()
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

fn api(core: &Core) -> &str {
    core.agents.strip_suffix("/agents").unwrap()
}

async fn get(core: &Core, path: &str) -> Value {
    let response = reqwest::Client::new()
        .get(format!("{}{path}", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    response.json().await.unwrap()
}

async fn history(core: &Core, path: &str) -> Vec<Value> {
    get(core, path).await["messages"]
        .as_array()
        .unwrap()
        .clone()
}

async fn talk(core: &Core, message: &str) -> Vec<(String, Value)> {
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": message}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
    body.split("\n\n")
        .filter_map(|block| {
            let field = |name: &str| block.lines().find_map(|line| line.strip_prefix(name));
            Some((
                field("event: ")?.to_owned(),
                serde_json::from_str(field("data: ")?).unwrap(),
            ))
        })
        .collect()
}

async fn titles(store: &Store, goal: Uuid) -> (String, Vec<String>) {
    store
        .shared(async |transaction| {
            let current = transaction
                .query_one("SELECT title FROM work.goals WHERE goal_id = $1", &[&goal])
                .await?
                .get(0);
            let rows = transaction
                .query(
                    "SELECT title FROM work.goal_titles WHERE goal_id = $1 ORDER BY n",
                    &[&goal],
                )
                .await?;
            Ok((current, rows.iter().map(|row| row.get(0)).collect()))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_title_renames_the_goal_and_keeps_the_earlier_one() {
    let (database, store) = store("goal_rename").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call(
                    "goal_open",
                    json!({"title": EARLIER, "purpose": "Vendors to choose from", "direction": "Five office chair vendors."}),
                ),
            ),
            ("app", text("The goal is open.")),
            ("goal", call("goal_set", json!({"title": LATER}))),
            ("goal", text(REPLY)),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    talk(&core, "Find me five office chair vendors.").await;

    let goal: Uuid = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT goal_id FROM work.goals WHERE agent = 'alpha'", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap();

    // The reply is in the talk once the goal turn has committed the rename. Digests stay out of that
    // history, so the old title's absence there is not what keeps it.
    until("the goal was not renamed", async || {
        get(&core, &format!("/work/items/{goal}")).await["title"] == LATER
            && history(&core, &format!("/work/items/{goal}/talk"))
                .await
                .iter()
                .any(|message| content(message) == REPLY)
    })
    .await;

    let read = get(&core, &format!("/work/items/{goal}")).await;
    assert_eq!(read["title"], LATER);
    let (current, left) = titles(&store, goal).await;
    assert_eq!(current, LATER);
    assert_eq!(left, vec![EARLIER.to_owned()]);

    let talked = history(&core, &format!("/work/items/{goal}/talk")).await;
    assert!(
        talked.iter().any(|message| content(message) == REPLY),
        "{talked:?}"
    );
    assert!(
        talked
            .iter()
            .all(|message| !content(message).contains("[LINA goal]")),
        "{talked:?}"
    );
}
