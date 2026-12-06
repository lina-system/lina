//! When a goal ends, its keeper's app conversation gets one turn that carries the finish report to the model and shows
//! the person only the agent's reply; the end the person marked themself gets none (lina#1758).

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;
use uuid::Uuid;

const FINISH: &str = "Finish report: the shed is painted blue";
const LINE: &str = "The shed is blue now.";
const TOLD: &str = "Your shed is done.";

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

fn call(name: &str, arguments: Value) -> Reply {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("end-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    Reply::Calls(vec![(id, name.to_owned(), arguments)])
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

/// alpha's open goal with no task, in a conversation of kind goal.
async fn open_goal(name: &str) -> (Database, Store, GoalId) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let agent = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal of alpha.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    let goal = store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &agent,
                conversation,
                "Paint the shed",
                "do it well",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    (database, store, goal)
}

/// The states of the turns of alpha's conversations other than a goal's.
async fn app_turns(store: &Store) -> Vec<String> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query(
                    "SELECT t.state FROM memory.turns t JOIN memory.conversations c USING (conversation_id)
                     WHERE c.kind <> 'goal' ORDER BY t.seq",
                    &[],
                )
                .await?
                .iter()
                .map(|row| row.get(0))
                .collect())
        })
        .await
        .unwrap()
}

/// Longer than several of the driver's passes.
async fn passes() {
    tokio::time::sleep(Duration::from_secs(3)).await;
}

#[tokio::test]
async fn a_goal_its_session_ends_is_told_once_in_the_keepers_conversation() {
    let (database, store, _) = open_goal("goal_end_told").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                call("goal_set", json!({"state": "done", "line": LINE})),
            ),
            ("goal", text(FINISH)),
            ("app", text(TOLD)),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the end was not told", async || {
        app_turns(&store).await == ["complete"]
    })
    .await;

    let requests = asked(&magpie, "app");
    assert_eq!(requests.len(), 1);
    let sent = requests[0].body["messages"].to_string();
    assert!(sent.contains(FINISH), "{sent}");
    assert!(sent.contains(&format!("Line: {LINE}")), "{sent}");

    let history: Value = reqwest::Client::new()
        .get(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let shown: Vec<&str> = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert_eq!(shown, [TOLD], "{history}");

    drop(core);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    passes().await;
    assert_eq!(app_turns(&store).await, ["complete"]);
    drop(core);
}

#[tokio::test]
async fn a_goal_the_person_marks_done_is_not_told() {
    let (database, store, goal) = open_goal("goal_end_person").await;
    let magpie = Magpie::keyed(session, vec![("goal", text("Waiting."))]);
    // The mark is a write of the app's, which the gate lets through from the owner's phone only.
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("goal-end-owner");
    fs::create_dir_all(&folder).unwrap();
    let owner = owner_args(&folder);
    let mut args = GOAL_DRIVER_ON.to_vec();
    args.extend(owner.iter().map(String::as_str));
    let core = Core::start_with_args(&database, &magpie, &args);
    until("the goal session was not woken", async || {
        !asked(&magpie, "goal").is_empty()
    })
    .await;
    let api = core.agents.strip_suffix("/agents").unwrap();
    let marked = reqwest::Client::new()
        .post(format!("{api}/work/items/{}/done", goal.0))
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .send()
        .await
        .unwrap();
    assert_eq!(marked.status(), StatusCode::OK);
    passes().await;
    assert!(app_turns(&store).await.is_empty());
    assert!(asked(&magpie, "app").is_empty());
}
