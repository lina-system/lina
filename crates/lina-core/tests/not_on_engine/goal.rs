//! From tests/goal.rs.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, Reading, Stand, TaskId};
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::{Magpie, Reply, Request};
use crate::server::{Core, GOAL_DRIVER_ON, TOKEN};
use crate::support::{self, Database};

/// The goal session's requests offer `plan`; every other request is the conversation's.
fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

/// One session's requests, in the order they were answered.
fn asked(magpie: &Magpie, of: &str) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == of)
        .collect()
}

/// The messages of a request after its system prompt.
fn messages(request: &Request) -> Vec<Value> {
    request.body["messages"].as_array().unwrap()[1..].to_vec()
}

fn content(message: &Value) -> &str {
    message["content"].as_str().unwrap_or_default()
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

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A store with alpha served.
async fn store(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

/// alpha's open goal in a conversation of kind goal, with these tasks planned, as its session would plan them.
async fn goal(store: &Store, title: &str, tasks: Vec<NewTask>) -> (GoalId, Uuid, Vec<TaskId>) {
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
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                title,
                "do it well",
                None,
                None,
            )
            .await?;
            let tasks = if tasks.is_empty() {
                Vec::new()
            } else {
                work::plan_change(transaction, goal, &tasks, &[]).await?
            };
            Ok((goal, conversation, tasks))
        })
        .await
        .unwrap()
}

async fn stand(store: &Store, goal: GoalId) -> Stand {
    store
        .shared(async |transaction| work::stand(transaction, goal).await)
        .await
        .unwrap()
        .unwrap()
}

/// Waits until the goal reads `reading` with this detail, and returns that stand.
async fn reads(store: &Store, goal: GoalId, reading: Reading, detail: &[&str]) -> Stand {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let now = stand(store, goal).await;
        if now.reading == reading && now.detail == detail {
            return now;
        }
        assert!(
            Instant::now() < deadline,
            "the goal reads {now:?}, not {reading:?} {detail:?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// One value the shared read of `sql` with the one parameter `id` gives.
async fn one<T: for<'a> tokio_postgres::types::FromSql<'a>>(
    store: &Store,
    sql: &str,
    id: Uuid,
) -> T {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction.query_one(sql, &[&id]).await?.get(0))
        })
        .await
        .unwrap()
}

/// Whether no turn of the conversation is queued or running.
async fn settled(store: &Store, conversation: Uuid) -> bool {
    one(
        store,
        "SELECT NOT EXISTS (SELECT FROM memory.turns WHERE conversation_id = $1 AND state IN ('queued', 'running'))",
        conversation,
    )
    .await
}

/// The conversation's turns in order, each as (id, state).
async fn turns(store: &Store, conversation: Uuid) -> Vec<(String, String)> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let rows = transaction
                .query(
                    "SELECT turn_id::text, state FROM memory.turns WHERE conversation_id = $1 ORDER BY seq",
                    &[&conversation],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap()
}

/// alpha's messages from the person, oldest first, each as (conversation, native).
async fn persons(store: &Store) -> Vec<(String, Value)> {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            let rows = transaction
                .query(
                    "SELECT conversation_id, coalesce(native, '{}') FROM memory.messages
                     WHERE role = 'user' AND speaker = 'owner' ORDER BY message_id",
                    &[],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap()
}

/// The id of the person's message with these words.
async fn said_id(store: &Store, words: &str) -> i64 {
    store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT message_id FROM memory.messages
                     WHERE role = 'user' AND speaker = 'owner' AND strpos(content, $1) > 0",
                    &[&words],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

/// Posts the person's message to alpha and reads its turn to the end: the data of each frame, by its event.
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

/// lina#TBD: the engine stores a goal turn's note only when the turn starts, so words the person points at a goal
/// while its turn runs are not read at its next step.
#[tokio::test]
async fn a_running_goal_turn_reads_the_persons_words_at_its_next_step() {
    let (database, store) = store("goal_note_goal").await;
    let (goal, conversation, _) = goal(&store, "Find chair vendors", Vec::new()).await;
    let words = "Only vendors that deliver to Berlin.";
    let (gate, held) = mpsc::channel();
    let plan = json!({"add": [{"title": "Collect vendors", "purpose": "Collect the vendors the person asked for", "done_when": "RESULT.md names notes.md",
                               "kind": "other", "brief": "Collect vendors."}]});
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", Reply::GatedCalls(vec![calling("plan", plan)], held)),
            ("goal", text("The plan is set.")),
            (
                "app",
                call("goal_tell", json!({"goal": goal.0.to_string()})),
            ),
            ("app", text("I told the goal.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let woken = reads(&store, goal, Reading::Running, &["plan"]).await;

    // While the session's step runs, the person's words are pointed at the goal from the conversation.
    talk(&core, words).await;
    let said = persons(&store).await;
    assert_eq!(
        said[0].1["ref"],
        json!({"kind": "item", "id": goal.0.to_string()})
    );
    assert!(said[0].1.get("told").is_none());
    gate.send(()).unwrap();

    // The step after the plan carries them as one note, after the tool's result.
    until("the goal session did not take its next step", async || {
        asked(&magpie, "goal").len() == 2
    })
    .await;
    let step = messages(&asked(&magpie, "goal")[1]);
    let result = step
        .iter()
        .position(|message| message["role"] == "tool")
        .unwrap();
    assert_eq!(step.len(), result + 2, "{step:?}");
    let note = content(&step[result + 1]);
    assert!(note.starts_with("[LINA note]"), "{note}");
    assert!(
        note.ends_with(&format!(
            "The person said about this goal:\n- message {}: {words}",
            said_id(&store, words).await
        )),
        "{note}"
    );
    let [(carried, _)] = <[_; 1]>::try_from(turns(&store, conversation).await).unwrap();
    assert_eq!(persons(&store).await[0].1["told"], carried);
    let planned = reads(&store, goal, Reading::Waiting, &["queued: Collect vendors"]).await;
    assert!(planned.since > woken.since);
    // The words were told within the turn, so no wake follows for them.
    until("the goal turn did not end", async || {
        settled(&store, conversation).await
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 2);
}
