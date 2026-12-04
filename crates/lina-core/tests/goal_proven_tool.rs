//! A goal's plan, and its re-route of a task, never name a tool that no joined machine offers as proven.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, FailingTool, GoalId};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON};
use support::Database;
use uuid::Uuid;

const REFUSED: &str = "no joined machine offers the tool codex as proven; the proven tools: claude. Name one of them, \
    or leave tool out";

/// The goal session's requests offer `plan`. The one other request here is for the sentence of the failing tool's
/// notice, which offers no tools.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn call(name: &str, arguments: Value) -> Reply {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    Reply::Calls(vec![(id, name.to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn add(tool: &str) -> Value {
    json!({"title": "Collect vendors", "purpose": "Find the vendors", "done_when": "RESULT.md names vendors.md", "kind": "other",
           "brief": "Collect five vendors.", "tool": tool})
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

/// A joined machine on which claude passed its proof run and codex failed it, with no runner polling.
async fn machine(store: &Store) {
    store
        .shared(async |transaction| {
            let machine = work::machine_invite(
                transaction,
                "box",
                &AgentId::new("alpha"),
                "box",
                Duration::from_secs(600),
            )
            .await?;
            work::machine_join(transaction, "box", "synthetic-token-box")
                .await?
                .unwrap();
            let passing = vec!["claude".to_owned()];
            let facts = work::Facts {
                os: work::Os::Linux,
                arch: "x86_64".to_owned(),
                cpus: 32,
                memory: 128_000,
                gpus: Vec::new(),
                permissions: work::Permissions::default(),
                unconfined: Vec::new(),
                user_setup: Vec::new(),
                slots: 1,
                gpu_slots: 1,
                steady: true,
                fast_link: true,
            };
            work::machine_seen(transaction, machine, &passing, &facts).await?;
            let failing = [FailingTool {
                tool: "codex".to_owned(),
                failure: work::Failure {
                    kind: work::FailureKind::NoToken,
                    exit_code: Some(1),
                    tail: "not signed in".to_owned(),
                },
            }];
            work::machine_tools(transaction, machine, &failing).await
        })
        .await
        .unwrap();
}

/// alpha's open goal with no tasks, which the driver wakes its session to plan.
async fn goal(store: &Store) -> GoalId {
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
    store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &agent,
                conversation,
                "Find chair vendors",
                "do it well",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap()
}

/// The goal's tasks in plan order: number, tool and state.
async fn tasks(store: &Store, goal: GoalId) -> Vec<(i32, Option<String>, String)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT n, tool, state FROM work.tasks WHERE goal_id = $1 ORDER BY n",
                    &[&goal.0],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_plan_and_a_re_route_name_only_a_tool_a_joined_machine_offers_as_proven() {
    let (database, store) = store("goal_proven_tool").await;
    machine(&store).await;
    let goal = goal(&store).await;
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", call("plan", json!({"add": [add("codex")]}))),
            ("goal", call("plan", json!({"add": [add("claude")]}))),
            (
                "goal",
                call(
                    "plan",
                    json!({"drop": [{"task": 1, "why": "claude's runs failed"}], "add": [add("codex")]}),
                ),
            ),
            ("goal", text("Task 1 stays with claude.")),
        ],
    );
    let _core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let asked = || -> Vec<Request> {
        let requests = magpie.requests().into_iter();
        requests
            .filter(|request| session(request) == "goal")
            .collect()
    };
    until("the goal session did not end its turn", async || {
        asked().len() == 4
    })
    .await;

    let last = &asked()[3];
    let results: Vec<Value> = last.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(
        results,
        [
            json!({"error": REFUSED}),
            json!({"tasks": [{"n": 1, "title": "Collect vendors"}]}),
            json!({"error": REFUSED}),
        ]
    );
    assert_eq!(
        tasks(&store, goal).await,
        [(1, Some("claude".to_owned()), "planned".to_owned())]
    );
}
