//! A goal's to-do the agent closes on the person's earlier word, in a turn the person opened about something else, keeps
//! none of that turn's words: the goal takes the agent's line as its decision and asks nothing again (lina#1756).

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, NewTodo, OpenedBy};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use uuid::Uuid;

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

#[tokio::test]
async fn a_close_on_the_persons_earlier_word_takes_no_words_of_this_turn() {
    let database = support::database("goal_close_earlier");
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
    // A stopped goal, so its session's first wake is the one the close brings.
    let todo = store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                "Plan the pottery class",
                "do it well",
                None,
                None,
            )
            .await?;
            work::goal_stop(transaction, goal, "it used its 40 runs").await?;
            let new = NewTodo {
                goal: Some(goal),
                task: None,
                what: "Which class time?",
                why: "the booking waits on it",
                recommend: "Say which",
                material: "",
                once_key: None,
                options: &[],
                due: None,
                judgement: false,
                held: false,
                opened_by: OpenedBy::Agent,
            };
            Ok(work::todo_open(transaction, &agent, new).await?.unwrap())
        })
        .await
        .unwrap();
    let words = "The budget is 200,000 a month.";
    let line = "Tuesdays at 6, as the person chose earlier";
    let close = json!({"todo": todo.0, "answer": line, "source": "earlier"});
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", text("The class is stopped.")),
            (
                "app",
                Reply::Calls(vec![("call_close".into(), "todo_close".into(), close)]),
            ),
            ("app", text("Noted.")),
            ("goal", text("The time is set.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    // A stopped goal is told in the keeper's chat (lina#1758). The message waits until that turn has ended.
    until("the end was not told", async || {
        app_turns(&store).await == ["complete"]
    })
    .await;
    let client = reqwest::Client::new();
    let talked = client
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": words}))
        .send()
        .await
        .unwrap();
    assert_eq!(talked.status(), StatusCode::OK);
    let frames = talked.text().await.unwrap();
    assert!(frames.contains("event: run.completed"), "{frames}");

    until("the goal session was not woken", async || {
        !asked(&magpie, "goal").is_empty()
    })
    .await;

    let api = core.agents.strip_suffix("/agents").unwrap();
    let read = client
        .get(format!("{api}/work/items/{}", todo.0))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let read: Value = read.json().await.unwrap();
    assert_eq!(read["todo"]["answer"], Value::Null, "{read}");
    assert_eq!(read["todo"]["note"], line, "{read}");
    assert_eq!(read["todo"]["answered_by"], "agent", "{read}");
    assert_eq!(read["todo"]["answer_source"], "earlier", "{read}");

    let decision: String = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT concat_ws(' | ', origin, message_id, sentence) FROM work.decisions
                     WHERE todo_id = $1",
                    &[&todo.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(decision, format!("agent | Which class time? -> {line}"));

    let digest = asked(&magpie, "goal")[0].body["messages"][1]["content"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        digest.contains(&format!(
            "Decided:\n- Which class time? -> {line} (agent)\n"
        )),
        "{digest}"
    );
    assert!(!digest.contains("Open to-dos:"), "{digest}");
    assert!(!digest.contains("200,000"), "{digest}");
}
