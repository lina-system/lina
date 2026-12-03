//! The same decision opened twice is one to-do (lina#1589): a goal's session that opens the decision its agent already
//! left open on the person gets that to-do's id, and an answer to one of two such to-dos ends both, each opener told as
//! for its own.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, NewTodo};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const WHAT: &str = "싱글 발매일을 12월 11일과 12월 18일 중에서 정하기";
const LATER: &str = "12월 18일";

/// The goal session's requests offer `plan`; every other request is the conversation's.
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

fn decision(due: &str) -> Value {
    json!({"what": WHAT, "why": "The release plan waits on it.", "recommend": "12월 11일",
           "options": ["12월 11일", LATER], "due": due})
}

fn last(request: &Request) -> &Value {
    request.body["messages"].as_array().unwrap().last().unwrap()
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

/// Each to-do of alpha, oldest first: its id, state, answer and goal.
async fn todos(store: &Store) -> Vec<(Uuid, String, Option<String>, Option<Uuid>)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT todo_id, state, answer, goal_id FROM work.todos ORDER BY created_at, todo_id",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_goal_session_opening_its_agents_decision_gets_that_todo() {
    let (database, store) = store("todo_twin_open").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", call("todo_open", decision("2026-12-04"))),
            (
                "app",
                call(
                    "goal_open",
                    json!({"title": "발매 마감 일정 조사", "direction": "Find each release deadline."}),
                ),
            ),
            ("app", text("I left the date to you and opened the goal.")),
            ("goal", call("todo_open", decision("2026-12-05"))),
            ("goal", text("The date is the person's.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Leave the release date to me as a to-do, and look into the deadlines."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("event: run.completed")
    );
    until(
        "the goal session did not read its call's result",
        async || {
            magpie
                .requests()
                .iter()
                .filter(|request| session(request) == "goal")
                .count()
                == 2
        },
    )
    .await;

    let todos = todos(&store).await;
    assert_eq!(todos.len(), 1, "{todos:?}");
    let (first, state, _, goal) = &todos[0];
    assert_eq!((state.as_str(), goal), ("open", &None));
    let asked = magpie.requests();
    let result = last(
        asked
            .iter()
            .rfind(|request| session(request) == "goal")
            .unwrap(),
    );
    assert_eq!(result["role"], "tool");
    let result: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    assert_eq!(result, json!({"todo": first}));
}

#[tokio::test]
async fn an_answer_to_one_of_two_same_decisions_ends_both_and_tells_each_opener() {
    let (database, store) = store("todo_twin_answer").await;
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
    let options = ["12월 11일".to_owned(), LATER.to_owned()];
    let (goal, goals) = store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                "발매 마감 일정 조사",
                "",
                None,
            )
            .await?;
            let mut opened = Vec::new();
            for goal in [None, Some(goal)] {
                let new = NewTodo {
                    goal,
                    task: None,
                    what: WHAT,
                    why: "The release plan waits on it.",
                    recommend: "12월 11일",
                    material: "",
                    awaited: None,
                    once_key: None,
                    options: &options,
                    due: None,
                    judgement: false,
                };
                opened.push(work::todo_open(transaction, &agent, new).await?.unwrap());
            }
            Ok((goal, opened[1]))
        })
        .await
        .unwrap();
    let magpie = Magpie::start(vec![text("The 18th it is.")]);
    let core = Core::start(&database, &magpie);

    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .post(format!("{api}/work/items/{}/answer", goals.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"option": LATER}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let todos = todos(&store).await;
    assert_eq!(todos.len(), 2);
    for (_, state, answer, _) in &todos {
        assert_eq!((state.as_str(), answer.as_deref()), ("done", Some(LATER)));
    }
    let decided: Vec<(String, Option<Uuid>)> = store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT sentence, todo_id FROM work.decisions WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?;
            Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
        })
        .await
        .unwrap();
    assert_eq!(decided, vec![(format!("{WHAT} -> {LATER}"), Some(goals.0))]);
    until("the agent was not told", async || {
        magpie.requests().len() == 1
    })
    .await;
    let words = format!("My answer to \"{WHAT}\": {LATER}");
    let sent = magpie.requests()[0].body["messages"].clone();
    assert!(
        sent.as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "user"
                && message["content"]
                    .as_str()
                    .unwrap_or_default()
                    .ends_with(&words)),
        "{sent}"
    );
}

#[tokio::test]
async fn a_decision_opened_again_as_a_judgement_is_one_that_rest_leaves_open() {
    let (database, store) = store("todo_twin_judgement").await;
    let mut judged = decision("2026-12-05");
    judged["judgement"] = json!(true);
    let magpie = Magpie::start(vec![
        call("todo_open", decision("2026-12-04")),
        call("todo_open", judged),
        text("The date is yours."),
    ]);
    let core = Core::start(&database, &magpie);
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Leave the release date to me."}))
        .send()
        .await
        .unwrap();
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("event: run.completed")
    );
    let [(todo, ..)] = <[_; 1]>::try_from(todos(&store).await).unwrap();

    let api = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .post(format!("{api}/work/items/{todo}/answer"))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"rest": "as_recommended"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let refusal: Value = response.json().await.unwrap();
    assert_eq!(refusal["error"]["code"], "judgement", "{refusal}");
    let [(_, state, ..)] = <[_; 1]>::try_from(todos(&store).await).unwrap();
    assert_eq!(state, "open");
}
