//! The person renames a goal (lina#1656). The earlier title stays. An empty title or an unknown goal is refused, and
//! a refusal writes nothing.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::process;

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTodo, OpenedBy};
use magpie::Magpie;
use serde_json::{Value, json};
use server::{Core, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;
use uuid::Uuid;

const EARLIER: &str = "Find chair vendors";
const LATER: &str = "Five chair vendors";

struct Running {
    // The core was started against this database and this mock, so both outlive it.
    #[allow(dead_code)]
    database: Database,
    store: Store,
    core: Core,
    #[allow(dead_code)]
    magpie: Magpie,
    goal: GoalId,
}

async fn open(name: &str) -> Running {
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
                EARLIER,
                "Five office chair vendors.",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("goal-title-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let owner = owner_args(&folder);
    let args: Vec<&str> = owner.iter().map(String::as_str).collect();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &args);
    Running {
        database,
        store,
        core,
        magpie,
        goal,
    }
}

fn url(core: &Core, path: &str) -> String {
    format!("{}{path}", core.agents.strip_suffix("/agents").unwrap())
}

async fn post(core: &Core, path: &str, body: Option<&Value>) -> (u16, Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client
        .post(url(core, path))
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS);
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap())
}

/// The goal's title, the titles it has left, and how many work events name it.
async fn kept(store: &Store, goal: GoalId) -> (String, Vec<String>, i64) {
    store
        .shared(async |transaction| {
            let title = transaction
                .query_one(
                    "SELECT title FROM work.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0);
            let rows = transaction
                .query(
                    "SELECT title FROM work.goal_titles WHERE goal_id = $1 ORDER BY n",
                    &[&goal.0],
                )
                .await?;
            let events = transaction
                .query_one(
                    "SELECT count(*) FROM memory.events
                     WHERE source = 'work' AND kind = 'goal' AND id = $1",
                    &[&goal.0.to_string()],
                )
                .await?
                .get(0);
            Ok((title, rows.iter().map(|row| row.get(0)).collect(), events))
        })
        .await
        .unwrap()
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap()
}

#[tokio::test]
async fn the_person_renames_a_goal_and_the_earlier_title_stays() {
    let running = open("goal_title_rename").await;
    let before = kept(&running.store, running.goal).await;
    let sent = json!({"title": format!("  {LATER}  ")});
    let (status, body) = post(
        &running.core,
        &format!("/work/items/{}/title", running.goal.0),
        Some(&sent),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["kind"], "goal");
    assert_eq!(body["id"], running.goal.0.to_string());
    assert_eq!(body["title"], LATER);

    let (title, left, events) = kept(&running.store, running.goal).await;
    assert_eq!(title, LATER);
    assert_eq!(left, vec![EARLIER.to_owned()]);
    assert_eq!(events, before.2 + 1);
    drop(running);
}

#[tokio::test]
async fn an_empty_title_is_refused_and_nothing_is_written() {
    let running = open("goal_title_empty").await;
    let before = kept(&running.store, running.goal).await;
    let path = format!("/work/items/{}/title", running.goal.0);
    for body in [json!({"title": ""}), json!({"title": "   "}), json!({})] {
        let (status, answer) = post(&running.core, &path, Some(&body)).await;
        assert_eq!(status, 400, "{body} {answer}");
        assert_eq!(code(&answer), "empty_title");
    }
    assert_eq!(kept(&running.store, running.goal).await, before);
    drop(running);
}

#[tokio::test]
async fn an_unknown_goal_is_refused_and_nothing_is_written() {
    let running = open("goal_title_unknown").await;
    let before = kept(&running.store, running.goal).await;
    let agent = AgentId::new("alpha");
    let todo = running
        .store
        .shared(async |transaction| {
            work::todo_open(
                transaction,
                &agent,
                NewTodo {
                    goal: None,
                    task: None,
                    what: "Buy stamps",
                    why: "",
                    recommend: "",
                    material: "",
                    once_key: None,
                    options: &[],
                    due: None,
                    judgement: false,
                    held: false,
                    opened_by: OpenedBy::Person,
                },
            )
            .await
        })
        .await
        .unwrap()
        .expect("a to-do with no once_key opens");
    let title = json!({"title": "A title"});
    let missing = "00000000-0000-4000-8000-000000000000";
    for path in [
        format!("/work/items/{missing}/title"),
        format!("/work/items/{}/title", todo.0),
        "/work/items/not-a-uuid/title".to_owned(),
    ] {
        let (status, body) = post(&running.core, &path, Some(&title)).await;
        assert_eq!(status, 404, "{path} {body}");
        assert_eq!(code(&body), "unknown_item");
    }
    assert_eq!(kept(&running.store, running.goal).await, before);
    let what: String = running
        .store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT what FROM work.todos WHERE todo_id = $1", &[&todo.0])
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(what, "Buy stamps");
    drop(running);
}
