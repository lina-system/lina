//! A decision a goal needs is asked once (lina#1757). The keeper asks with `todo_open`, one card and
//! no question card, and the goal session sees that to-do. A `goal_tell` that carries a decision the
//! person already made is recorded by the session and opens no to-do.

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

const WOOD: &str = "Which wood for the desk?";
const OAK: &str = "Use oak for the desk.";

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

fn call(name: &str, arguments: Value) -> Reply {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("call-{}", NEXT.fetch_add(1, Ordering::Relaxed));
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

async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

/// alpha's open goal with one planned task, so the driver queues a run and wakes no session yet.
async fn goal(store: &Store) -> (GoalId, Uuid) {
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
    let task = NewTask {
        title: "Collect vendors".to_owned(),
        purpose: "Collect vendors".to_owned(),
        done_when: "Collect vendors: RESULT.md names notes.md".to_owned(),
        kind: TaskKind::Other { doer: None },
        brief: "Collect vendors, and upload notes.md.".to_owned(),
        skills: Vec::new(),
        tool: Some("claude".to_owned()),
        after: Vec::new(),
        needs: Default::default(),
        secrets: Vec::new(),
    };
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
            work::plan_change(transaction, goal, &[task], &[]).await?;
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

async fn waiting(store: &Store, goal: GoalId) {
    let detail = ["queued: Collect vendors"];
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

/// The open to-dos, oldest first: id and what.
async fn todos(store: &Store) -> Vec<(Uuid, String)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT todo_id, what FROM work.todos ORDER BY created_at, todo_id",
                    &[],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap()
}

/// Cards in the chat that point at `item`.
async fn cards(store: &Store, item: Uuid) -> i64 {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM memory.messages WHERE native->'ref'->>'id' = $1",
                    &[&item.to_string()],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

async fn decisions(store: &Store, goal: GoalId) -> Vec<String> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT sentence FROM work.decisions WHERE goal_id = $1 ORDER BY decision_id",
                    &[&goal.0],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap()
}

/// Posts the person's message and reads the turn to its end. The body is the event stream.
async fn talk(core: &Core, message: &str) -> String {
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
    assert!(
        !body.contains("clarify.request"),
        "a goal's decision opened a question card: {body}"
    );
    body
}

fn digest_of(magpie: &Magpie) -> String {
    let requests = asked(magpie, "goal");
    content(&messages(&requests[0])[0]).to_owned()
}

#[tokio::test]
async fn a_goals_decision_asked_by_its_keeper_is_one_todo_and_no_question_card() {
    let (database, store) = store("goal_decision_ask").await;
    let (goal, conversation) = goal(&store).await;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call(
                    "todo_open",
                    json!({
                        "what": WOOD,
                        "why": "The build waits on the wood.",
                        "recommend": "Oak",
                        "options": ["Oak", "Walnut"]
                    }),
                ),
            ),
            ("app", text("Asked on the goal.")),
            (
                "app",
                call("goal_tell", json!({"goal": goal.0.to_string()})),
            ),
            ("app", text("The goal can see it.")),
            ("goal", text("The to-do is the ask.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    waiting(&store, goal).await;

    talk(&core, "The desk needs a wood.").await;
    let open = todos(&store).await;
    let [(todo, what)] = <[_; 1]>::try_from(open).unwrap();
    assert_eq!(what, WOOD);
    assert_eq!(cards(&store, todo).await, 1);

    talk(&core, "Still waiting on the wood.").await;
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let digest = digest_of(&magpie);
    assert!(
        digest.contains("Your other open to-dos:\n") && digest.contains(WOOD),
        "{digest}"
    );
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 1);
    let still = todos(&store).await;
    assert_eq!(still.len(), 1, "{still:?}");
    assert_eq!(cards(&store, todo).await, 1);
}

#[tokio::test]
async fn a_goal_tell_that_carries_a_decision_opens_no_todo() {
    let (database, store) = store("goal_decision_told").await;
    let (goal, conversation) = goal(&store).await;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call("goal_tell", json!({"goal": goal.0.to_string()})),
            ),
            ("app", text("Passed on as decided.")),
            (
                "goal",
                call("plan", json!({"decided": [{"said": OAK, "tier": 2}]})),
            ),
            ("goal", text("Recorded. No to-do.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    waiting(&store, goal).await;

    talk(&core, OAK).await;
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 2
    })
    .await;
    let digest = digest_of(&magpie);
    assert!(
        digest.contains(&format!("The person said about this goal:\n- {OAK}")),
        "{digest}"
    );
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 2);
    assert!(todos(&store).await.is_empty());
    assert_eq!(decisions(&store, goal).await, vec![OAK.to_owned()]);
}
