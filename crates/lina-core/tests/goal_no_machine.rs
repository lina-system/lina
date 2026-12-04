//! A goal digest names each queued run that no joined machine can take, and drops that once one can.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, Reading, TaskKind};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const NO_MACHINE: &str = "   run 1: queued; no machine can take it";
const QUEUED: &str = "   run 1: queued";

/// The goal session's requests offer `plan`; every other request is the conversation's.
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

fn messages(request: &Request) -> Vec<Value> {
    request.body["messages"].as_array().unwrap()[1..].to_vec()
}

fn content(message: &Value) -> &str {
    message["content"].as_str().unwrap_or_default()
}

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

fn run_lines(digest: &str) -> Vec<&str> {
    digest
        .lines()
        .filter(|line| line.starts_with("   run "))
        .collect()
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

fn task(title: &str) -> NewTask {
    NewTask {
        title: title.to_owned(),
        done_when: format!("{title}: RESULT.md names notes.md"),
        kind: TaskKind::Other { doer: None },
        brief: format!("{title}, and upload notes.md."),
        skills: Vec::new(),
        tool: Some("claude".to_owned()),
        after: Vec::new(),
    }
}

/// alpha's open goal, with these tasks planned, before the driver queues their runs.
async fn goal(store: &Store, tasks: Vec<NewTask>) -> (GoalId, Uuid) {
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
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                "Find chair vendors",
                "do it well",
                None,
            )
            .await?;
            work::plan_change(transaction, goal, &tasks, &[]).await?;
            Ok(goal)
        })
        .await
        .unwrap();
    (goal, conversation)
}

async fn stand(store: &Store, goal: GoalId) -> work::Stand {
    store
        .shared(async |transaction| work::stand(transaction, goal).await)
        .await
        .unwrap()
        .unwrap()
}

async fn waiting(store: &Store, goal: GoalId, detail: &[&str]) {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let now = stand(store, goal).await;
        if now.reading == Reading::Waiting && now.detail == detail {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the goal reads {now:?}, not waiting {detail:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn settled(store: &Store, conversation: Uuid) -> bool {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT NOT EXISTS (SELECT FROM memory.turns
                     WHERE conversation_id = $1 AND state IN ('queued', 'running'))",
                    &[&conversation],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

async fn talk(core: &Core, message: &str) {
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
}

fn digest_of(magpie: &Magpie, n: usize) -> String {
    let requests = asked(magpie, "goal");
    content(&messages(&requests[n])[0]).to_owned()
}

/// A joined machine that lists `claude` and has a free slot, with no runner polling, so the runs stay queued.
async fn claude_joins(store: &Store) {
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
            let tools = vec!["claude".to_owned()];
            let facts = work::Facts {
                os: work::Os::Linux,
                arch: "x86_64".to_owned(),
                cpus: 32,
                memory: 128_000,
                gpus: Vec::new(),
                permissions: work::Permissions::default(),
                slots: 1,
                gpu_slots: 1,
                steady: true,
                fast_link: true,
            };
            work::machine_seen(transaction, machine, &tools, &facts).await?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_digest_says_each_queued_run_has_no_machine_until_one_can_take_it() {
    let (database, store) = store("goal_no_machine").await;
    let (goal, conversation) = goal(
        &store,
        vec![task("Collect vendors"), task("Collect prices")],
    )
    .await;
    let tell = || call("goal_tell", json!({"goal": goal.0.to_string()}));
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", tell()),
            ("app", text("I passed that on.")),
            ("goal", text("Both wait.")),
            ("app", tell()),
            ("app", text("I passed that on too.")),
            ("goal", text("A machine can take them.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    waiting(
        &store,
        goal,
        &["queued: Collect vendors", "queued: Collect prices"],
    )
    .await;

    talk(&core, "Also name each vendor's city.").await;
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let waiting_digest = digest_of(&magpie, 0);
    assert_eq!(
        run_lines(&waiting_digest),
        [NO_MACHINE, NO_MACHINE],
        "{waiting_digest}"
    );
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;

    claude_joins(&store).await;
    talk(&core, "And each vendor's lead time.").await;
    until("the goal session was not woken again", async || {
        asked(&magpie, "goal").len() == 2
    })
    .await;
    let taken_digest = digest_of(&magpie, 1);
    assert_eq!(run_lines(&taken_digest), [QUEUED, QUEUED], "{taken_digest}");
}

fn tool_results(magpie: &Magpie, wake: usize) -> Vec<Value> {
    asked(magpie, "goal")[wake].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap())
        .collect()
}

/// With no machine joined, the run's line says no machine can take it. A to-do that asks the person to turn a work
/// machine on and connect it does not open (lina#1650).
#[tokio::test]
async fn a_goal_with_no_machine_joined_opens_no_todo_asking_to_turn_a_work_machine_on() {
    let (database, store) = store("goal_no_machine_todo").await;
    let (goal, conversation) = goal(&store, vec![task("Collect vendors")]).await;
    let tell = || call("goal_tell", json!({"goal": goal.0.to_string()}));
    let ask = |what: &str| {
        json!({
            "task": 1,
            "what": what,
            "why": "The run is queued",
            "recommend": "Wait",
            "material": ""
        })
    };
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", tell()),
            ("app", text("I passed that on.")),
            (
                "goal",
                call("todo_open", ask("Turn on and connect a work machine")),
            ),
            (
                "goal",
                call("todo_open", ask("작업 기계를 켜고 연결해 주세요")),
            ),
            ("goal", text("No machine can take the run.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    waiting(&store, goal, &["queued: Collect vendors"]).await;

    talk(&core, "Also name each vendor's city.").await;
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 3
    })
    .await;
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;

    let digest = digest_of(&magpie, 0);
    assert_eq!(run_lines(&digest), [NO_MACHINE], "{digest}");
    let refused = json!({
        "error": "a to-do never asks the person to turn a work machine on and connect it, and the run's line already says no machine can take it"
    });
    assert_eq!(tool_results(&magpie, 2), vec![refused.clone(), refused]);
    let todos: i64 = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM work.todos", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(todos, 0);
    drop(core);
}
