//! At a goal's end, each tier-3 decision the agent made becomes one judgement to-do. A tier-2 decision opens none.
//! A second end and a restart open no second to-do. `keep` ends the to-do. `change` and the person's own words each
//! start one turn in the agent's conversation (lina#1542). A tier-3 decision `plan` records carries what it rests on,
//! which becomes its to-do's reason, and the to-do's item names the decision (lina#1836).

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, Content, Decision, GoalId, Origin};
use magpie::{Magpie, Reply, Request};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, TOKEN};
use support::Database;
use uuid::Uuid;

const LINE: &str = "The work stands.";
const FINISH: &str = "Finish report: the work stands.";
const TOLD: &str = "It is done.";
const SHED: &str = "The shed is blue.";
const DOOR: &str = "The door faces south.";
const ROOF: &str = "The roof stays tin.";
const PAINT: &str = "Use the cheap paint.";
const GREEN: &str = "Paint the door green.";
const FENCE: &str = "The fence stays low.";
const GATE: &str = "The gate stays shut.";
const BECAUSE: &str = "The neighbour's dog runs loose.";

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

fn calls_named(request: &Request, name: &str) -> usize {
    messages(request)
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .filter(|call| call["function"]["name"] == name)
        .count()
}

fn call(name: &str, arguments: Value) -> Reply {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let id = format!("ground-{}", NEXT.fetch_add(1, Ordering::Relaxed));
    Reply::Calls(vec![(id, name.to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn done() -> Value {
    json!({"state": "done", "line": LINE, "worked": ["The rules followed the runs up."], "failed": []})
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn passes() {
    tokio::time::sleep(Duration::from_secs(3)).await;
}

/// alpha's open goal with no task, so `done` is legal, and the decisions the session recorded.
async fn open_goal(name: &str) -> (Database, Store, GoalId, Vec<(i64, &'static str)>) {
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
                "Paint the shed",
                "do it well",
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    let recorded = [(SHED, 3i16), (PAINT, 2), (DOOR, 3), (ROOF, 3)];
    let mut ids = Vec::new();
    for (sentence, tier) in recorded {
        store
            .shared(async |transaction| {
                work::decision_add(
                    transaction,
                    goal,
                    Decision {
                        content: Content::Sentence(sentence),
                        origin: Origin::Agent,
                        tier: Some(tier),
                        todo: None,
                        message: None,
                        why: None,
                    },
                )
                .await
            })
            .await
            .unwrap();
        if tier == 3 {
            let id: i64 = store
                .shared(async |transaction| {
                    Ok(transaction
                        .query_one(
                            "SELECT decision_id FROM work.decisions WHERE goal_id = $1 AND sentence = $2",
                            &[&goal.0, &sentence],
                        )
                        .await?
                        .get(0))
                })
                .await
                .unwrap();
            ids.push((id, sentence));
        }
    }
    (database, store, goal, ids)
}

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

struct Opened {
    id: Uuid,
    what: String,
    why: String,
    recommend: String,
    once_key: String,
    options: Vec<String>,
    judgement: bool,
    state: String,
}

async fn todos(store: &Store) -> Vec<Opened> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT todo_id, what, why, recommend, once_key, options, judgement, state
                     FROM work.todos ORDER BY created_at, todo_id",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| Opened {
                    id: row.get(0),
                    what: row.get(1),
                    why: row.get(2),
                    recommend: row.get(3),
                    once_key: row.get(4),
                    options: row.get(5),
                    judgement: row.get(6),
                    state: row.get(7),
                })
                .collect())
        })
        .await
        .unwrap()
}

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

async fn goal_state(store: &Store, goal: GoalId) -> String {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT state FROM work.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

/// Person decisions that name a to-do: origin, tier, sentence, todo id.
async fn person_decisions(store: &Store, goal: GoalId) -> Vec<(String, i16, String, Uuid)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT origin, tier, sentence, todo_id FROM work.decisions
                     WHERE goal_id = $1 AND origin = 'person' ORDER BY decision_id",
                    &[&goal.0],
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

fn api(core: &Core) -> &str {
    core.agents.strip_suffix("/agents").unwrap()
}

async fn answer(core: &Core, todo: Uuid, body: Value) -> (StatusCode, Value) {
    let response = reqwest::Client::new()
        .post(format!("{}/work/items/{todo}/answer", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let json = response.json().await.unwrap();
    (status, json)
}

async fn read(core: &Core, item: Uuid) -> Value {
    let response = reqwest::Client::new()
        .get(format!("{}/work/items/{item}", api(core)))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.json().await.unwrap()
}

/// The agent's decisions of the goal, in the order they were recorded.
async fn agent_decisions(store: &Store, goal: GoalId) -> Vec<String> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT sentence FROM work.decisions
                     WHERE goal_id = $1 AND origin = 'agent' ORDER BY decision_id",
                    &[&goal.0],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await
        .unwrap()
}

fn joined(requests: &[Request]) -> String {
    requests
        .iter()
        .flat_map(messages)
        .filter_map(|message| message["content"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn a_tier_3_decision_becomes_one_to_do_when_the_goal_ends() {
    let (database, store, goal, decisions) = open_goal("goal_ground").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            ("goal", call("goal_set", done())),
            ("goal", call("goal_set", done())),
            ("goal", text(FINISH)),
            ("app", text(TOLD)),
            ("app", text("The door stays.")),
            ("app", text("The roof stays.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the end was not told", async || {
        app_turns(&store).await == ["complete"]
    })
    .await;

    let goal_requests = asked(&magpie, "goal");
    assert_eq!(
        goal_requests.len(),
        3,
        "the second goal_set was not requested"
    );
    assert_eq!(calls_named(&goal_requests[2], "goal_set"), 2);
    assert_eq!(goal_state(&store, goal).await, "done");

    let opened = todos(&store).await;
    assert_eq!(opened.len(), 3);
    let by_what: HashMap<String, Opened> = opened
        .into_iter()
        .map(|todo| (todo.what.clone(), todo))
        .collect();
    assert!(by_what.keys().all(|what| what != PAINT));
    for (id, sentence) in &decisions {
        let todo = by_what.get(*sentence).expect(sentence);
        assert!(todo.judgement);
        assert_eq!(todo.options, ["keep", "change"]);
        assert_eq!(todo.recommend, "keep");
        assert_eq!(todo.why, "");
        assert_eq!(todo.once_key, format!("decision:{id}"));
        assert_eq!(todo.state, "open");
        assert_eq!(cards(&store, todo.id).await, 1);
    }

    drop(core);
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    passes().await;
    assert_eq!(todos(&store).await.len(), 3);
    assert_eq!(app_turns(&store).await, ["complete"]);

    let shed = by_what[SHED].id;
    let door = by_what[DOOR].id;
    let roof = by_what[ROOF].id;
    let (status, body) = answer(&core, shed, json!({"rest": "as_recommended"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "judgement");
    assert_eq!(
        todos(&store)
            .await
            .into_iter()
            .find(|todo| todo.id == shed)
            .unwrap()
            .state,
        "open"
    );
    assert_eq!(app_turns(&store).await, ["complete"]);

    let (status, _) = answer(&core, shed, json!({"option": "keep"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        todos(&store)
            .await
            .into_iter()
            .find(|todo| todo.id == shed)
            .unwrap()
            .state,
        "done"
    );
    assert_eq!(app_turns(&store).await, ["complete"]);
    assert_eq!(asked(&magpie, "goal").len(), 3);
    assert_eq!(
        person_decisions(&store, goal).await,
        [("person".to_owned(), 3, format!("{SHED} -> keep"), shed)]
    );

    let (status, _) = answer(&core, door, json!({"option": "change"})).await;
    assert_eq!(status, StatusCode::OK);
    until("the change was not carried", async || {
        app_turns(&store).await == ["complete", "complete"]
    })
    .await;
    let change = joined(&asked(&magpie, "app")[1..2]);
    assert!(
        change.contains(&format!("My answer to \"{DOOR}\": change")),
        "{change}"
    );
    assert_eq!(
        person_decisions(&store, goal).await[1],
        ("person".to_owned(), 3, format!("{DOOR} -> change"), door)
    );

    let (status, _) = answer(&core, roof, json!({"text": GREEN})).await;
    assert_eq!(status, StatusCode::OK);
    until("the words were not carried", async || {
        app_turns(&store).await == ["complete", "complete", "complete"]
    })
    .await;
    let words = joined(&asked(&magpie, "app")[2..3]);
    assert!(words.contains(GREEN), "{words}");
    assert_eq!(
        person_decisions(&store, goal).await[2],
        ("person".to_owned(), 3, format!("{ROOF} -> {GREEN}"), roof)
    );
    passes().await;
    assert_eq!(asked(&magpie, "goal").len(), 3);
    assert_eq!(todos(&store).await.len(), 3);
    drop(core);
}

#[tokio::test]
async fn a_tier_3_decision_rests_on_its_why_and_its_to_do_names_it() {
    let (database, store, goal, earlier) = open_goal("goal_ground_why").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "goal",
                call(
                    "plan",
                    json!({"decided": [{"said": FENCE, "tier": 2}, {"said": GATE, "tier": 3}]}),
                ),
            ),
            (
                "goal",
                call(
                    "plan",
                    json!({"decided": [{"said": GATE, "tier": 3, "why": BECAUSE}]}),
                ),
            ),
            ("goal", call("goal_set", done())),
            ("goal", text(FINISH)),
            ("app", text(TOLD)),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    until("the end was not told", async || {
        app_turns(&store).await == ["complete"]
    })
    .await;

    let refused = joined(&asked(&magpie, "goal")[1..2]);
    assert!(
        refused.contains("a tier-3 decided entry needs why"),
        "{refused}"
    );
    assert_eq!(
        agent_decisions(&store, goal).await,
        [SHED, PAINT, DOOR, ROOF, GATE]
    );

    let opened = todos(&store).await;
    let gate = opened.iter().find(|todo| todo.what == GATE).unwrap();
    assert_eq!(gate.why, BECAUSE);
    let shed = opened.iter().find(|todo| todo.what == SHED).unwrap();
    assert_eq!(shed.why, "");

    let gate_id: i64 = gate.once_key["decision:".len()..].parse().unwrap();
    let item = read(&core, gate.id).await;
    assert_eq!(item["todo"]["decision"], gate_id, "{item}");
    assert_eq!(item["todo"]["reason"], BECAUSE, "{item}");
    assert!(item["todo"].get("once_key").is_none(), "{item}");
    let item = read(&core, shed.id).await;
    assert_eq!(item["todo"]["decision"], earlier[0].0, "{item}");

    let added = reqwest::Client::new()
        .post(format!("{}/work/items", api(&core)))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"agent": "alpha", "text": "Buy milk"}))
        .send()
        .await
        .unwrap();
    let added: Value = added.json().await.unwrap();
    assert!(added["todo"].get("decision").is_none(), "{added}");
    drop(core);
}
