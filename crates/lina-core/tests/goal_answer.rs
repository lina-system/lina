use lina_mock_magpie as magpie;
mod opening;
mod server;
mod support;

use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTask, NewTodo, OpenedBy, Reading, Stand, TaskKind};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const QUEUED: &str = "queued: Collect vendors";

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

fn content(message: &Value) -> String {
    opening::text(message)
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

async fn stand(store: &Store, goal: GoalId) -> Stand {
    store
        .shared(async |transaction| work::stand(transaction, goal).await)
        .await
        .unwrap()
        .unwrap()
}

async fn wakes(store: &Store, goal: GoalId) -> i32 {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT wakes FROM work.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

async fn waiting(store: &Store, goal: GoalId) -> Stand {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        let now = stand(store, goal).await;
        if now.reading == Reading::Waiting && now.detail.iter().any(|line| line == QUEUED) {
            return now;
        }
        assert!(
            Instant::now() < deadline,
            "the goal reads {now:?}, not waiting on {QUEUED}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn todo<'a>(what: &'a str, key: &'a str) -> NewTodo<'a> {
    NewTodo {
        goal: None,
        task: None,
        what,
        why: "the run is queued",
        recommend: "Say which",
        material: "",
        once_key: Some(key),
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Agent,
    }
}

#[tokio::test]
async fn the_persons_answer_wakes_a_goal_that_reads_waiting() {
    let (database, store) = store("goal_waiting_answer").await;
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
    let (goal, fabric, shade) = store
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
            work::plan_change(transaction, goal, &[task], &[]).await?;
            let mut opened = Vec::new();
            for (what, key) in [("Pick a fabric", "fabric"), ("Pick a shade", "shade")] {
                let mut new = todo(what, key);
                new.goal = Some(goal);
                opened.push(work::todo_open(transaction, &agent, new).await?.unwrap());
            }
            Ok((goal, opened[0], opened[1]))
        })
        .await
        .unwrap();
    let magpie = Magpie::keyed(session, vec![("goal", text("Linen it is."))]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    let waiting = waiting(&store, goal).await;
    assert!(
        waiting
            .detail
            .iter()
            .any(|line| line.contains("Pick a fabric"))
            && waiting
                .detail
                .iter()
                .any(|line| line.contains("Pick a shade")),
        "{waiting:?}"
    );
    assert_eq!(asked(&magpie, "goal").len(), 0);
    assert_eq!(wakes(&store, goal).await, 0);

    let answered = reqwest::Client::new()
        .post(format!("{}/work/items/{}/answer", api(&core), fabric.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": "Linen"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);

    until("the goal session was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let digest = messages(&asked(&magpie, "goal")[0]);
    let first = content(&digest[0]);
    assert!(first.contains("Pick a fabric -> Linen (person)"), "{first}");
    assert!(
        first.contains("Why you are woken: a to-do of this goal was answered"),
        "{first}"
    );
    assert!(first.contains("Pick a shade"), "{first}");
    assert_eq!(wakes(&store, goal).await, 0);
    let still = stand(&store, goal).await;
    assert_eq!(still.reading, Reading::Waiting);
    assert!(still.detail.iter().any(|line| line == QUEUED), "{still:?}");
    let shade_state: String = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT state FROM work.todos WHERE todo_id = $1",
                    &[&shade.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(shade_state, "open");

    until("the goal turn did not end", async || {
        let settled: bool = store
            .shared(async |transaction| {
                Ok(transaction
                    .query_one(
                        "SELECT NOT EXISTS (SELECT FROM memory.turns
                         WHERE conversation_id = (SELECT conversation_id FROM work.goals WHERE goal_id = $1)
                           AND state IN ('queued', 'running'))",
                        &[&goal.0],
                    )
                    .await?
                    .get(0))
            })
            .await
            .unwrap();
        settled
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(asked(&magpie, "goal").len(), 1);
    assert_eq!(wakes(&store, goal).await, 0);
}

/// A goal turn's own question, answered on its card, starts the goal's next turn with the goal's digest: a goal's session
/// keeps no lines between turns, so without it the turn would read the answer alone.
#[tokio::test]
async fn an_answer_to_a_goal_turns_card_reaches_the_goal_with_its_digest() {
    let (database, store) = store("goal_turn_card_answer").await;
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
    let once_key = format!("question:{conversation}:clarify:ab12");
    let card = store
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
            .await?;
            Ok(
                work::todo_open(transaction, &agent, todo("Which city?", &once_key))
                    .await?
                    .unwrap(),
            )
        })
        .await
        .unwrap();
    let magpie = Magpie::keyed(session, vec![("goal", text("Lisbon it is."))]);
    let core = Core::start(&database, &magpie);

    let answered = reqwest::Client::new()
        .post(format!("{}/work/items/{}/answer", api(&core), card.0))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": "Lisbon"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);

    until("the goal session was not asked", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;
    let sent: String = messages(&asked(&magpie, "goal")[0])
        .iter()
        .map(content)
        .collect::<Vec<_>>()
        .join("\n\n");
    let digest = sent.find("Goal: Find chair vendors");
    let answer = sent.find("My answer to \"Which city?\": Lisbon");
    assert!(
        matches!((digest, answer), (Some(digest), Some(answer)) if digest < answer),
        "{sent}"
    );
}
