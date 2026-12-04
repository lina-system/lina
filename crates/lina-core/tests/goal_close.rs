//! A goal session that closes its own to-do in a turn with no message of the person leaves the to-do ended by the
//! agent with its note and no answer, and asking the same question again revises that to-do in place (lina#1689).

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, NewTodo, OpenedBy, TaskKind};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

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
    let id = format!("close-{}", NEXT.fetch_add(1, Ordering::Relaxed));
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

fn api(core: &Core) -> &str {
    core.agents.strip_suffix("/agents").unwrap()
}

fn new_todo<'a>(
    goal: GoalId,
    what: &'a str,
    once_key: Option<&'a str>,
    recommend: &'a str,
) -> NewTodo<'a> {
    NewTodo {
        goal: Some(goal),
        task: None,
        what,
        why: "the paint waits on it",
        recommend,
        material: "",
        once_key,
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    }
}

async fn answer(core: &Core, id: Uuid, words: &str) {
    let answered = reqwest::Client::new()
        .post(format!("{}/work/items/{id}/answer", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": words}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);
}

async fn settled(store: &Store, goal: GoalId) {
    until("the goal turn did not end", async || {
        store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT NOT EXISTS (SELECT FROM memory.turns
                         WHERE conversation_id = (SELECT conversation_id FROM work.goals WHERE goal_id = $1)
                           AND state IN ('queued', 'running'))",
                        &[&goal.0],
                    )
                    .await?
                    .get::<_, bool>(0))
            })
            .await
            .unwrap()
    })
    .await;
}

#[tokio::test]
async fn a_session_that_closes_its_own_question_leaves_no_answer_and_asks_again_in_place() {
    let (database, store) = store("goal_close_own_question").await;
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
    let (goal, fabric, size, question) = store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                "Find chair vendors",
                "do it well",
                None,
                None,
            )
            .await?;
            let task = NewTask {
                title: "Collect vendors".to_owned(),
                done_when: "Collect vendors: RESULT.md names notes.md".to_owned(),
                kind: TaskKind::Other { doer: None },
                brief: "Collect vendors, and upload notes.md.".to_owned(),
                skills: Vec::new(),
                tool: Some("claude".to_owned()),
                after: Vec::new(),
                purpose: "Collect vendors".to_owned(),
                needs: Default::default(),
                secrets: Vec::new(),
            };
            work::plan_change(transaction, goal, &[task], &[]).await?;
            let fabric = work::todo_open(
                transaction,
                &agent,
                new_todo(goal, "Pick a fabric", Some("fabric"), "Say which"),
            )
            .await?
            .unwrap();
            let size = work::todo_open(
                transaction,
                &agent,
                new_todo(goal, "Pick a size", Some("size"), "Say which"),
            )
            .await?
            .unwrap();
            let question = work::todo_open(
                transaction,
                &agent,
                new_todo(goal, "Which shade?", None, "Grey"),
            )
            .await?
            .unwrap();
            Ok((goal, fabric, size, question))
        })
        .await
        .unwrap();
    let question_id = question.0;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                call(
                    "todo_close",
                    json!({"todo": question_id, "answer": "답은 아직 없음", "source": "evidence"}),
                ),
            ),
            ("goal", text("Waiting.")),
            (
                "goal",
                call(
                    "todo_open",
                    json!({"what": "Which shade?", "why": "the paint waits on it", "recommend": "Grey"}),
                ),
            ),
            ("goal", text("Asked again.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);

    answer(&core, fabric.0, "Linen").await;
    until("the goal session was not woken twice", async || {
        asked(&magpie, "goal").len() >= 2
    })
    .await;
    settled(&store, goal).await;

    let row = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT state, answer, note, ended_by FROM work.todos WHERE todo_id = $1",
                    &[&question_id],
                )
                .await?)
        })
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>("state"), "done");
    assert_eq!(row.get::<_, Option<String>>("answer"), None);
    assert_eq!(
        row.get::<_, Option<String>>("note").as_deref(),
        Some("답은 아직 없음")
    );
    assert_eq!(
        row.get::<_, Option<String>>("ended_by").as_deref(),
        Some("agent")
    );

    let read = reqwest::Client::new()
        .get(format!("{}/work/items/{question_id}", api(&core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(read.status(), StatusCode::OK);
    let read: Value = read.json().await.unwrap();
    assert_eq!(read["todo"]["answer"], Value::Null, "{read}");
    assert_eq!(read["todo"]["note"], "답은 아직 없음", "{read}");
    assert_eq!(read["todo"]["answered_by"], "agent", "{read}");

    answer(&core, size.0, "Large").await;
    until("the goal session was not woken again", async || {
        asked(&magpie, "goal").len() >= 4
    })
    .await;
    settled(&store, goal).await;

    let rows = store
        .shared(async |transaction| {
            Ok(transaction
                .query(
                    "SELECT todo_id, state, answer FROM work.todos
                     WHERE goal_id = $1 AND what = 'Which shade?'",
                    &[&goal.0],
                )
                .await?)
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "a second to-do was opened");
    assert_eq!(rows[0].get::<_, Uuid>("todo_id"), question_id);
    assert_eq!(rows[0].get::<_, String>("state"), "open");
    assert_eq!(rows[0].get::<_, Option<String>>("answer"), None);

    let last = asked(&magpie, "goal").pop().unwrap();
    let id = question_id.to_string();
    let seen = last.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|message| {
            message["role"] == "tool"
                && message["content"].as_str().is_some_and(|c| c.contains(&id))
        });
    assert!(seen, "no tool result names {id}");
}
