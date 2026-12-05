//! An agent's automations (lina#1900) through the real `lina-core serve`: the list, pause, resume, run now and remove,
//! and the one `work` event of kind `routine` each change appends. The tick runs through its public function with
//! `now` injected.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use lina_core::routine;
use lina_core::store::{AgentId, Store};
use lina_core::tick::tick;
use lina_core::work::{RoutineChange, RoutineId};
use magpie::{Magpie, Reply};
use reqwest::StatusCode;
use serde_json::{Value, json};
use server::{Core, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;
use uuid::Uuid;

const PROMPT: &str = "Write down what changed.";

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

fn epoch(text: &str) -> i64 {
    instant(text).timestamp()
}

fn now() -> i64 {
    DateTime::<Utc>::from(SystemTime::now()).timestamp()
}

/// A yearly routine, so no slot comes due while a test runs.
fn yearly() -> RoutineChange<'static> {
    RoutineChange {
        cron: Some("0 0 1 1 *"),
        zone: Some("UTC"),
        prompt: Some(PROMPT),
        on: None,
    }
}

async fn set(store: &Store, agent: &str, name: &str, at: &str) -> RoutineId {
    routine::set(store, &AgentId::new(agent), name, yearly(), instant(at))
        .await
        .unwrap()
        .unwrap()
}

/// A core behind the gate, and a store on its database with the agents `alpha` and `beta`.
async fn start(name: &str, replies: Vec<Reply>) -> (Database, Store, Core, Magpie) {
    let database = support::database(name);
    for agent in ["alpha", "beta"] {
        database.lina_core(&["agent", "set", agent, "--model", "test-model"]);
    }
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let magpie = Magpie::start(replies);
    let args = owner_args(&folder);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = Core::start_with_args(&database, &magpie, &args);
    (database, store, core, magpie)
}

fn url(core: &Core, path: &str) -> String {
    format!("{}{path}", core.agents.strip_suffix("/agents").unwrap())
}

/// The status and body of one call; a write comes from the owner's device.
async fn call(core: &Core, method: reqwest::Method, path: &str) -> (StatusCode, Value) {
    let mut request = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .request(method.clone(), url(core, path))
        .header("x-hermes-session-token", TOKEN);
    if method != reqwest::Method::GET {
        request = request.header("x-forwarded-for", OWNER_ADDRESS);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    (status, serde_json::from_str(&body).unwrap_or(Value::Null))
}

async fn list(core: &Core, agent: &str) -> Vec<Value> {
    let (status, body) = call(
        core,
        reqwest::Method::GET,
        &format!("/agents/{agent}/automations"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["automations"].as_array().unwrap().clone()
}

async fn act(core: &Core, verb: &str, agent: &str, id: Uuid) -> (StatusCode, Value) {
    let path = format!("/agents/{agent}/automations/{id}");
    match verb {
        "delete" => call(core, reqwest::Method::DELETE, &path).await,
        _ => call(core, reqwest::Method::POST, &format!("{path}/{verb}")).await,
    }
}

/// The ids of the routine events after `cursor`, and the new cursor.
async fn changes(store: &Store, cursor: i64) -> (Vec<Uuid>, i64) {
    let events = store.events_after(cursor).await.unwrap();
    let next = events.last().map_or(cursor, |event| event.seq);
    let ids = events
        .iter()
        .filter(|event| (event.source.as_str(), event.kind.as_str()) == ("work", "routine"))
        .map(|event| event.id.parse().unwrap())
        .collect();
    (ids, next)
}

async fn fire_count(store: &Store, routine: RoutineId) -> i64 {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM work.fires WHERE routine_id = $1",
                    &[&routine.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn pause_resume_and_the_list_of_an_agents_routines() {
    let (_database, store, core, _magpie) = start("automations_list", Vec::new()).await;
    let yearly = set(&store, "alpha", "yearly", "2030-06-01T00:00:00Z").await;
    set(&store, "beta", "other", "2030-06-01T00:00:00Z").await;
    // The slot of 2031 is due, and the next is 2032.
    assert_eq!(tick(&store, instant("2031-01-01T00:00:00Z")).await.len(), 2);
    let fired: Uuid = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT turn_id FROM work.fires WHERE routine_id = $1",
                    &[&yearly.0],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();

    // Alpha's routine only: not beta's, and neither core job.
    let listed = list(&core, "alpha").await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    let line = &listed[0];
    assert_eq!(
        (
            line["id"].as_str(),
            line["kind"].as_str(),
            line["name"].as_str()
        ),
        (
            Some(yearly.0.to_string().as_str()),
            Some("routine"),
            Some("yearly")
        )
    );
    assert_eq!(line["when"], "0 0 1 1 * UTC");
    assert_eq!(line["state"], "on");
    assert_eq!(line["next_run"], epoch("2032-01-01T00:00:00Z"));
    let fires = line["fires"].as_array().unwrap();
    assert_eq!(fires.len(), 1);
    assert_eq!(fires[0]["slot"], epoch("2031-01-01T00:00:00Z"));
    assert_eq!(fires[0]["missed"], 0);
    assert_eq!(fires[0]["turn"], fired.to_string());
    assert!(fires[0]["at"].as_i64().unwrap() > 0);
    assert_eq!(list(&core, "beta").await[0]["name"], "other");
    let (status, body) = call(&core, reqwest::Method::GET, "/agents/nobody/automations").await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::NOT_FOUND, &json!("unknown_agent"))
    );

    // A pause is one event; pausing again writes nothing. A paused routine has no next run and is skipped by the tick.
    let cursor = store.last_event().await.unwrap();
    let (status, paused) = act(&core, "pause", "alpha", yearly.0).await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(
        (&paused["state"], &paused["next_run"]),
        (&json!("off"), &Value::Null)
    );
    let (_, again) = act(&core, "pause", "alpha", yearly.0).await;
    assert_eq!(again, paused);
    let (events, cursor) = changes(&store, cursor).await;
    assert_eq!(events, [yearly.0]);
    // Only beta's routine, which is still on, fires.
    let turns = tick(&store, instant("2100-01-01T00:00:00Z")).await;
    assert_eq!(turns.len(), 1);
    assert_eq!(fire_count(&store, yearly).await, 1);

    // A resume is one event and due after now, so the slots of the pause do not fire; resuming again writes nothing.
    let cursor = store.last_event().await.unwrap();
    let before = now();
    let (status, resumed) = act(&core, "resume", "alpha", yearly.0).await;
    assert_eq!(status, StatusCode::OK, "{resumed}");
    assert_eq!(resumed["state"], "on");
    assert!(resumed["next_run"].as_i64().unwrap() > before, "{resumed}");
    assert_eq!(resumed["fires"], line["fires"]);
    let (_, again) = act(&core, "resume", "alpha", yearly.0).await;
    assert_eq!(again, resumed);
    assert_eq!(changes(&store, cursor).await.0, [yearly.0]);

    // An id that is not this agent's live routine is unknown: another agent's, a core job's, or no uuid.
    let job: Uuid = store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT routine_id FROM work.routines WHERE job = 'keep'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    for (agent, id) in [("beta", yearly.0), ("alpha", job)] {
        let (status, body) = act(&core, "pause", agent, id).await;
        assert_eq!(
            (status, &body["error"]["code"]),
            (StatusCode::NOT_FOUND, &json!("unknown_automation"))
        );
    }
    let (status, body) = call(
        &core,
        reqwest::Method::POST,
        "/agents/alpha/automations/not-a-uuid/pause",
    )
    .await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::NOT_FOUND, &json!("unknown_automation"))
    );
}

#[tokio::test]
async fn run_now_queues_one_turn_and_remove_keeps_the_fires() {
    let replies = vec![Reply::Stream(vec!["Nothing changed.".into()], None)];
    let (_database, store, core, _magpie) = start("automations_run", replies).await;
    let yearly = set(&store, "alpha", "yearly", "2030-06-01T00:00:00Z").await;
    let next_run = list(&core, "alpha").await[0]["next_run"].clone();

    let cursor = store.last_event().await.unwrap();
    let (status, line) = act(&core, "run", "alpha", yearly.0).await;
    assert_eq!(status, StatusCode::OK, "{line}");
    let fires = line["fires"].as_array().unwrap();
    let [fire] = &fires[..] else {
        panic!("{fires:?} is not one fire");
    };
    assert_eq!(fire["missed"], 0);
    assert_eq!(line["next_run"], next_run);
    let turn: Uuid = fire["turn"].as_str().unwrap().parse().unwrap();
    let (events, cursor) = changes(&store, cursor).await;
    assert_eq!(events, [yearly.0]);

    // The turn is in the routine's conversation and carries the routine's opener and prompt.
    let deadline = Instant::now() + Duration::from_secs(30);
    let (opener, state) = loop {
        let row: Option<(String, String)> = store
            .scoped(&AgentId::new("alpha"), async |transaction| {
                Ok(transaction
                    .query_opt(
                        "SELECT m.content, t.state FROM memory.turns t
                        JOIN work.routines r ON r.conversation_id = t.conversation_id
                        JOIN memory.messages m ON m.turn_id = t.turn_id AND m.role = 'user'
                        WHERE t.turn_id = $1 AND r.routine_id = $2",
                        &[&turn, &yearly.0],
                    )
                    .await?
                    .map(|row| (row.get(0), row.get(1))))
            })
            .await
            .unwrap();
        if let Some(found) = row {
            break found;
        }
        assert!(Instant::now() < deadline, "the run's turn never queued");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(opener.starts_with("[LINA routine] "), "{opener:?}");
    assert!(opener.ends_with(PROMPT), "{opener:?}");
    assert!(
        ["queued", "running", "complete"].contains(&state.as_str()),
        "{state}"
    );

    // Remove: no line, one event, and the fire stays with the removed row.
    let (status, _) = act(&core, "delete", "alpha", yearly.0).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(changes(&store, cursor).await.0, [yearly.0]);
    assert!(list(&core, "alpha").await.is_empty());
    assert_eq!(fire_count(&store, yearly).await, 1);
    let (status, body) = act(&core, "delete", "alpha", yearly.0).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::NOT_FOUND, &json!("unknown_automation"))
    );
    for verb in ["pause", "resume", "run"] {
        let (status, _) = act(&core, verb, "alpha", yearly.0).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{verb}");
    }

    // The name is free: set again, it is a new routine with no history.
    let again = set(&store, "alpha", "yearly", "2030-06-01T00:00:00Z").await;
    assert_ne!(again, yearly);
    let listed = list(&core, "alpha").await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["id"], again.0.to_string());
    assert_eq!(listed[0]["fires"], json!([]));
    assert_eq!(fire_count(&store, yearly).await, 1);
}
