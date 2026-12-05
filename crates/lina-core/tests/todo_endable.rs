//! Which to-do the person can end with a tick (lina#1859). The item read says so, empty text is taken only then,
//! a tick of a done goal wakes nothing, and a tick with no goal is not an answer in a goal session's digest.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, GoalId, NewTodo, OpenedBy};
use lina_mock_magpie as magpie;
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

mod server;
mod support;

use server::{Core, GOAL_DRIVER_ON, TOKEN};

const AGENT: &str = "alpha";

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

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn store(name: &str) -> (support::Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", AGENT, "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

fn api(core: &Core) -> &str {
    core.agents.strip_suffix("/agents").unwrap()
}

async fn goal(store: &Store, title: &str) -> GoalId {
    let agent = AgentId::new(AGENT);
    let conversation: Uuid = store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You drive one goal.')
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
                title,
                "do it",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap()
}

async fn open_todo(
    store: &Store,
    goal: Option<GoalId>,
    what: &str,
    opened_by: OpenedBy,
    options: &[&str],
    judgement: bool,
    once_key: Option<&str>,
) -> Uuid {
    let options: Vec<String> = options.iter().map(|option| (*option).to_owned()).collect();
    let new = NewTodo {
        goal,
        task: None,
        what,
        why: "",
        recommend: "",
        material: "",
        once_key,
        options: &options,
        due: None,
        judgement,
        held: false,
        opened_by,
    };
    store
        .shared(async |transaction| work::todo_open(transaction, &AgentId::new(AGENT), new).await)
        .await
        .unwrap()
        .unwrap()
        .0
}

async fn read(core: &Core, id: Uuid) -> Value {
    let response = reqwest::Client::new()
        .get(format!("{}/work/items/{id}", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

async fn tick(core: &Core, id: Uuid, text: &str) -> (StatusCode, Value) {
    let response = reqwest::Client::new()
        .post(format!("{}/work/items/{id}/answer", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": text}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.json().await.unwrap();
    (status, body)
}

async fn turns(store: &Store) -> i64 {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM memory.turns", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

struct Case {
    what: &'static str,
    opened_by: OpenedBy,
    options: &'static [&'static str],
    judgement: bool,
    once_key: Option<&'static str>,
    /// None, or the title of a goal opened for this row.
    goal: Option<&'static str>,
    /// Stop or mark done after opening, when `goal` is set.
    settle: Option<&'static str>,
    endable: bool,
}

#[tokio::test]
async fn the_item_says_which_to_do_a_tick_can_end() {
    let (database, store) = store("todo_endable_rows").await;
    let cases = [
        Case {
            what: "Buy milk",
            opened_by: OpenedBy::Person,
            options: &[],
            judgement: false,
            once_key: None,
            goal: None,
            settle: None,
            endable: true,
        },
        Case {
            what: "Water the fern",
            opened_by: OpenedBy::Agent,
            options: &[],
            judgement: false,
            once_key: None,
            goal: None,
            settle: None,
            endable: true,
        },
        Case {
            what: "File the receipt",
            opened_by: OpenedBy::Agent,
            options: &[],
            judgement: false,
            once_key: None,
            goal: Some("Close the books"),
            settle: Some("done"),
            endable: true,
        },
        Case {
            what: "Note the pause",
            opened_by: OpenedBy::Agent,
            options: &[],
            judgement: false,
            once_key: None,
            goal: Some("Hold the trip"),
            settle: Some("stopped"),
            endable: true,
        },
        Case {
            what: "Pick a day",
            opened_by: OpenedBy::Agent,
            options: &["Monday", "Tuesday"],
            judgement: false,
            once_key: None,
            goal: None,
            settle: None,
            endable: false,
        },
        Case {
            what: "Spend the budget",
            opened_by: OpenedBy::Agent,
            options: &[],
            judgement: true,
            once_key: None,
            goal: None,
            settle: None,
            endable: false,
        },
        Case {
            what: "Which venue",
            opened_by: OpenedBy::Agent,
            options: &[],
            judgement: false,
            once_key: Some("question:11111111-1111-1111-1111-111111111111:clarify:ab"),
            goal: None,
            settle: None,
            endable: false,
        },
        Case {
            what: "Name the vendor",
            opened_by: OpenedBy::Agent,
            options: &[],
            judgement: false,
            once_key: None,
            goal: Some("Find vendors"),
            settle: None,
            endable: false,
        },
    ];
    let mut ids = Vec::new();
    for case in &cases {
        let goal = match case.goal {
            Some(title) => Some(goal(&store, title).await),
            None => None,
        };
        if let (Some(goal), Some(settle)) = (goal, case.settle) {
            store
                .shared(async |transaction| {
                    let settled = match settle {
                        "done" => {
                            matches!(
                                work::goal_done_by_person(transaction, goal).await?,
                                work::Marked::Done
                            )
                        }
                        "stopped" => work::goal_stop(transaction, goal, "paused").await?,
                        other => panic!("unknown settle {other}"),
                    };
                    assert!(settled, "{settle}");
                    Ok(())
                })
                .await
                .unwrap();
        }
        ids.push(
            open_todo(
                &store,
                goal,
                case.what,
                case.opened_by,
                case.options,
                case.judgement,
                case.once_key,
            )
            .await,
        );
    }
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    for (case, id) in cases.iter().zip(&ids) {
        let item = read(&core, *id).await;
        assert_eq!(item["todo"]["endable"], case.endable, "{}", case.what);
    }
    let spaced = tick(&core, ids[0], "   ").await;
    assert_eq!(spaced.0, StatusCode::OK, "{}", spaced.1);
    assert_eq!(read(&core, ids[0]).await["todo"]["answer"], "");

    for (case, id) in cases.iter().zip(&ids).skip(1) {
        let (status, body) = tick(&core, *id, "").await;
        let after = read(&core, *id).await;
        if case.endable {
            assert_eq!(status, StatusCode::OK, "{} {body}", case.what);
            assert_eq!(after["state"], "done", "{}", case.what);
            assert_eq!(after["todo"]["answer"], "", "{}", case.what);
        } else {
            assert_eq!(status, StatusCode::BAD_REQUEST, "{} {body}", case.what);
            assert_eq!(body["error"]["code"], "not_endable", "{}", case.what);
            assert_eq!(body["error"]["message"], "this to-do needs an answer");
            assert_eq!(after["state"], "waiting", "{}", case.what);
        }
    }
    assert!(magpie.requests().is_empty(), "{:?}", magpie.requests());
}

#[tokio::test]
async fn a_tick_on_a_done_goals_to_do_wakes_nothing() {
    let (database, store) = store("todo_endable_wake").await;
    let goal = goal(&store, "Close the books").await;
    store
        .shared(async |transaction| {
            assert!(matches!(
                work::goal_done_by_person(transaction, goal).await?,
                work::Marked::Done
            ));
            Ok(())
        })
        .await
        .unwrap();
    let todo = open_todo(
        &store,
        Some(goal),
        "File the receipt",
        OpenedBy::Agent,
        &[],
        false,
        None,
    )
    .await;
    let magpie = Magpie::start(vec![text("This wake should not happen.")]);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(turns(&store).await, 0);
    assert!(magpie.requests().is_empty());

    let (status, body) = tick(&core, todo, "").await;

    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(read(&core, todo).await["state"], "done");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        assert_eq!(
            turns(&store).await,
            0,
            "a tick of a done goal woke a session"
        );
        assert!(
            magpie.requests().is_empty(),
            "a tick of a done goal asked the model"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn a_tick_outside_a_goal_is_not_an_answer_in_a_goal_digest() {
    let (database, store) = store("todo_endable_digest").await;
    let _mending = goal(&store, "Mend the gate").await;
    let cloth = goal(&store, "Choose a cloth").await;
    store
        .shared(async |transaction| {
            assert!(work::goal_stop(transaction, cloth, "paused").await?);
            Ok(())
        })
        .await
        .unwrap();
    let fern = open_todo(
        &store,
        None,
        "Water the fern",
        OpenedBy::Agent,
        &[],
        false,
        None,
    )
    .await;
    let pick = open_todo(
        &store,
        Some(cloth),
        "Pick a cloth",
        OpenedBy::Agent,
        &[],
        false,
        None,
    )
    .await;
    let (gate, held) = mpsc::channel();
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", Reply::Gated(vec!["Noted.".into()], held)),
            ("goal", text("Cloth noted.")),
            ("goal", text("Still mending.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the open goal was not woken", async || {
        asked(&magpie, "goal").len() == 1
    })
    .await;

    let (status, body) = tick(&core, fern, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let answered = reqwest::Client::new()
        .post(format!("{}/work/items/{pick}/answer", api(&core)))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"text": "Linen"}))
        .send()
        .await
        .unwrap();
    assert_eq!(answered.status(), StatusCode::OK);
    gate.send(()).unwrap();

    until("the goal was not woken again after the tick", async || {
        asked(&magpie, "goal").len() >= 3
    })
    .await;
    let digest = asked(&magpie, "goal")
        .iter()
        .map(|request| content(&messages(request)[0]).to_owned())
        .find(|digest| {
            digest.contains("Goal: Mend the gate") && digest.contains("Pick a cloth -> Linen")
        })
        .expect("the later digest of the open goal");
    assert!(!digest.contains("Water the fern ->"), "{digest}");
}
