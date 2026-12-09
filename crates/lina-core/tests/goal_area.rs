//! A goal's area (lina#1548). An agent may only name an area the person already has. The person may name a new one.
//! Null is the inbox.

use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::process;
use std::time::{Duration, Instant};

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, Marked, NewTodo, OpenedBy};
use magpie::{Magpie, Reply, Request};
use serde_json::{Value, json};
use server::{Core, GOAL_DRIVER_ON, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;
use uuid::Uuid;

const TITLE: &str = "Buy chairs";
const PURPOSE: &str = "A chair to sit on";
const DIRECTION: &str = "Buy one chair.";
const PURPOSE_SENTENCE: &str = "Purpose is why the person wants it, in their terms, kept apart from the direction you write for its session.";
const OPEN_AREA: &str = "One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox.";
const SET_AREA: &str = "One of the person's areas, by its exact name. Leave it out when you do not know one: the goal stays in the inbox. It sets or changes this open goal's area.";

fn session(request: &Request) -> &'static str {
    let tools = request.body["tools"].as_array();
    if tools.is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == "plan")) {
        "goal"
    } else {
        "app"
    }
}

fn asked(magpie: &Magpie, kind: &str) -> Vec<Request> {
    magpie
        .requests()
        .into_iter()
        .filter(|request| session(request) == kind)
        .collect()
}

fn call(id: &str, name: &str, arguments: Value) -> Reply {
    Reply::Calls(vec![(id.to_owned(), name.to_owned(), arguments)])
}

fn text(words: &str) -> Reply {
    Reply::Stream(vec![words.to_owned()], None)
}

fn open_with(area: Option<&str>) -> Value {
    let mut arguments = json!({"title": TITLE, "purpose": PURPOSE, "direction": DIRECTION});
    if let Some(area) = area {
        arguments["area"] = json!(area);
    }
    arguments
}

async fn until(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(40);
    while !done().await {
        assert!(Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn prepare(name: &str) -> (Database, Store) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store)
}

async fn conversation(store: &Store) -> Uuid {
    let agent = AgentId::new("alpha");
    store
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
        .unwrap()
}

/// A done goal naming `area`, so the area exists and the driver does not wake it.
async fn done_area(store: &Store, area: &str) {
    let agent = AgentId::new("alpha");
    let conversation = conversation(store).await;
    store
        .shared(async |transaction| {
            let goal = work::goal_open(
                transaction,
                &agent,
                conversation,
                area,
                "do it",
                Some(area),
                None,
            )
            .await?;
            assert_eq!(
                work::goal_done_by_person(transaction, goal).await?,
                Marked::Done
            );
            Ok(())
        })
        .await
        .unwrap();
}

async fn post_talk(core: &Core) {
    let response = reqwest::Client::new()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Buy a chair."}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let body = response.text().await.unwrap();
    assert!(body.contains("event: run.completed"), "{body}");
}

fn tool(request: &Request, name: &str) -> Value {
    request.body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == name)
        .unwrap()["function"]
        .clone()
}

fn tool_result(request: &Request, id: &str) -> Value {
    request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool" && message["tool_call_id"] == id)
        .map(|message| serde_json::from_str(message["content"].as_str().unwrap()).unwrap())
        .next()
        .unwrap_or_else(|| panic!("{}", request.body))
}

async fn areas(store: &Store) -> Vec<String> {
    store
        .shared(async |transaction| work::areas(transaction).await)
        .await
        .unwrap()
}

async fn area_repos(store: &Store) -> Vec<String> {
    store
        .shared(async |transaction| work::area_repos(transaction).await)
        .await
        .unwrap()
}

async fn standing(store: &Store, title: &str) -> (Uuid, Option<String>, String) {
    store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT goal_id, area, state FROM work.goals WHERE title = $1",
                    &[&title],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2)))
        })
        .await
        .unwrap()
}

async fn goal_rows(store: &Store) -> i64 {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT count(*) FROM work.goals", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

/// Goal conversations carry the agent policy, so an unscoped read sees none of them.
async fn goal_conversations(store: &Store) -> i64 {
    let agent = AgentId::new("alpha");
    store
        .scoped(&agent, async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM memory.conversations WHERE kind = 'goal'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

async fn work_events(store: &Store, goal: Uuid) -> i64 {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT count(*) FROM memory.events
                     WHERE source = 'work' AND kind = 'goal' AND id = $1",
                    &[&goal.to_string()],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

async fn item(core: &Core, id: Uuid) -> Value {
    let root = core.agents.strip_suffix("/agents").unwrap();
    let response = reqwest::Client::new()
        .get(format!("{root}/work/items/{id}"))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    response.json().await.unwrap()
}

fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap()
}

fn url(core: &Core, path: &str) -> String {
    format!("{}{path}", core.agents.strip_suffix("/agents").unwrap())
}

async fn post(core: &Core, path: &str, body: &Value) -> (u16, Value) {
    let response = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(url(core, path))
        .header("x-hermes-session-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(body)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap())
}

#[tokio::test]
async fn an_open_goal_can_change_its_area_and_one_that_is_not_open_cannot() {
    let (_database, store) = prepare("goal_area_change").await;
    let agent = AgentId::new("alpha");
    let conversation = conversation(&store).await;
    let goal = store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &agent,
                conversation,
                TITLE,
                DIRECTION,
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    let opened = work_events(&store, goal.0).await;

    let changed = store
        .shared(async |transaction| work::goal_area(transaction, goal, "album").await)
        .await
        .unwrap();
    assert!(changed);
    let (id, area, state) = standing(&store, TITLE).await;
    assert_eq!(
        (id, area.as_deref(), state.as_str()),
        (goal.0, Some("album"), "open")
    );
    assert_eq!(work_events(&store, goal.0).await, opened + 1);

    let same = store
        .shared(async |transaction| work::goal_area(transaction, goal, "album").await)
        .await
        .unwrap();
    assert!(!same);
    assert_eq!(standing(&store, TITLE).await.1.as_deref(), Some("album"));
    assert_eq!(work_events(&store, goal.0).await, opened + 1);

    let moved = store
        .shared(async |transaction| work::goal_area(transaction, goal, "shelf").await)
        .await
        .unwrap();
    assert!(moved);
    assert_eq!(standing(&store, TITLE).await.1.as_deref(), Some("shelf"));
    assert_eq!(
        area_repos(&store).await,
        vec!["album".to_owned(), "shelf".to_owned()]
    );
    assert_eq!(work_events(&store, goal.0).await, opened + 2);

    let stopped = store
        .shared(async |transaction| work::goal_stop(transaction, goal, "waiting").await)
        .await
        .unwrap();
    assert!(stopped);
    let after_stop = work_events(&store, goal.0).await;
    let refused = store
        .shared(async |transaction| work::goal_area(transaction, goal, "album").await)
        .await
        .unwrap();
    assert!(!refused);
    assert_eq!(standing(&store, TITLE).await.1.as_deref(), Some("shelf"));
    assert_eq!(standing(&store, TITLE).await.2, "stopped");
    assert_eq!(work_events(&store, goal.0).await, after_stop);
}

#[tokio::test]
async fn goal_open_with_an_area_a_goal_already_has_puts_the_goal_there() {
    let (database, store) = prepare("goal_area_open").await;
    done_area(&store, "album").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", call("open", "goal_open", open_with(Some(" album ")))),
            ("app", text("The goal is open.")),
            ("goal", text("Nothing to plan yet.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post_talk(&core).await;
    until("the goal did not open", async || {
        asked(&magpie, "app").len() >= 2
    })
    .await;

    let app = asked(&magpie, "app");
    let offered = tool(&app[0], "goal_open");
    let required = offered["parameters"]["required"].as_array().unwrap();
    assert!(required.iter().any(|name| name == "purpose"));
    assert!(required.iter().all(|name| name != "area"));
    assert_eq!(
        offered["parameters"]["properties"]["area"]["description"],
        OPEN_AREA
    );
    let description = offered["description"].as_str().unwrap();
    assert!(description.contains(PURPOSE_SENTENCE), "{description}");
    assert!(description.contains(OPEN_AREA), "{description}");

    let opened = tool_result(&app[1], "open");
    assert!(opened.get("error").is_none(), "{opened}");
    let (id, area, _) = standing(&store, TITLE).await;
    assert_eq!(area.as_deref(), Some("album"));
    assert_eq!(opened["goal"], id.to_string());
    assert_eq!(item(&core, id).await["goal"]["area"], "album");
    assert_eq!(areas(&store).await, vec!["album".to_owned()]);
}

#[tokio::test]
async fn goal_open_refuses_an_unknown_area_and_none_leaves_the_goal_in_the_inbox() {
    let (database, store) = prepare("goal_area_inbox").await;
    let blank = json!({
        "title": "Blank area",
        "purpose": PURPOSE,
        "direction": DIRECTION,
        "area": "   ",
    });
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call("unknown", "goal_open", open_with(Some("studio"))),
            ),
            ("app", call("none", "goal_open", open_with(None))),
            ("app", call("blank", "goal_open", blank)),
            ("app", text("Done.")),
            ("goal", text("Nothing to plan yet.")),
            ("goal", text("Nothing to plan yet.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post_talk(&core).await;
    until("the opens did not finish", async || {
        asked(&magpie, "app").len() >= 4
    })
    .await;

    let app = asked(&magpie, "app");
    let refused = tool_result(&app[1], "unknown");
    assert_eq!(refused["error"], "there is no area yet; leave area out");
    let none = tool_result(&app[2], "none");
    let blank_result = tool_result(&app[3], "blank");
    assert_eq!(none["title"], TITLE);
    assert_eq!(blank_result["title"], "Blank area");
    assert!(none.get("error").is_none(), "{none}");
    assert!(blank_result.get("error").is_none(), "{blank_result}");

    // The refused call wrote no goal and no conversation. The two that name no area are in the inbox.
    assert_eq!(goal_rows(&store).await, 2);
    assert_eq!(goal_conversations(&store).await, 2);
    assert!(areas(&store).await.is_empty());
    for title in [TITLE, "Blank area"] {
        let (id, area, state) = standing(&store, title).await;
        assert_eq!(area, None, "{title}");
        assert_eq!(state, "open");
        assert!(item(&core, id).await["goal"]["area"].is_null());
    }
}

#[tokio::test]
async fn the_refusal_names_the_areas() {
    let (database, store) = prepare("goal_area_list").await;
    let mut names: Vec<String> = (0..21).map(|n| format!("area-{n:02}")).collect();
    store
        .shared(async |transaction| {
            for name in names.iter().rev() {
                transaction
                    .execute("INSERT INTO work.area_repos (area) VALUES ($1)", &[name])
                    .await?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let magpie = Magpie::keyed(
        session,
        vec![
            (
                "app",
                call("unknown", "goal_open", open_with(Some("studio"))),
            ),
            ("app", text("Done.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post_talk(&core).await;
    until("the refusal did not finish", async || {
        asked(&magpie, "app").len() >= 2
    })
    .await;

    names.sort();
    let expected = format!(
        "no area is named 'studio'; the areas are: {}, and 1 more",
        names[..20].join(", ")
    );
    assert_eq!(
        tool_result(&asked(&magpie, "app")[1], "unknown")["error"],
        expected
    );
    assert_eq!(goal_rows(&store).await, 0);
    assert!(areas(&store).await.is_empty());
}

#[tokio::test]
async fn goal_set_sets_an_open_goals_area_and_changes_it() {
    let (database, store) = prepare("goal_area_set").await;
    done_area(&store, "album").await;
    done_area(&store, "shelf").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", call("open", "goal_open", open_with(None))),
            ("app", text("The goal is open.")),
            (
                "goal",
                call("to-album", "goal_set", json!({"area": " album "})),
            ),
            ("goal", call("again", "goal_set", json!({"area": "album"}))),
            (
                "goal",
                call("to-shelf", "goal_set", json!({"area": "shelf"})),
            ),
            ("goal", text("The area is shelf.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post_talk(&core).await;
    until("the area was not changed", async || {
        asked(&magpie, "goal").len() >= 4
    })
    .await;

    let goal_turns = asked(&magpie, "goal");
    let offered = tool(&goal_turns[0], "goal_set");
    assert_eq!(
        offered["parameters"]["properties"]["area"]["description"],
        SET_AREA
    );
    let description = offered["description"].as_str().unwrap();
    assert!(description.contains(SET_AREA), "{description}");

    assert_eq!(
        tool_result(&goal_turns[1], "to-album"),
        json!({"area": "album"})
    );
    assert_eq!(
        tool_result(&goal_turns[2], "again"),
        json!({"area": "album"})
    );
    assert_eq!(
        tool_result(&goal_turns[3], "to-shelf"),
        json!({"area": "shelf"})
    );
    let (id, area, state) = standing(&store, TITLE).await;
    assert_eq!(area.as_deref(), Some("shelf"));
    assert_eq!(state, "open");
    assert_eq!(item(&core, id).await["goal"]["area"], "shelf");
    assert_eq!(
        areas(&store).await,
        vec!["album".to_owned(), "shelf".to_owned()]
    );
}

#[tokio::test]
async fn goal_set_refuses_an_unknown_area_and_writes_nothing_else() {
    let (database, store) = prepare("goal_area_refuse").await;
    done_area(&store, "album").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", call("open", "goal_open", open_with(None))),
            ("app", text("The goal is open.")),
            ("goal", call("empty", "goal_set", json!({}))),
            ("goal", call("blank", "goal_set", json!({"area": "   "}))),
            (
                "goal",
                call(
                    "unknown",
                    "goal_set",
                    json!({"area": "studio", "title": "Renamed"}),
                ),
            ),
            ("goal", text("Nothing changed.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post_talk(&core).await;
    until("the refusals did not finish", async || {
        asked(&magpie, "goal").len() >= 4
    })
    .await;

    let goal_turns = asked(&magpie, "goal");
    assert_eq!(
        tool_result(&goal_turns[1], "empty")["error"],
        "goal_set needs a state, a title, or an area"
    );
    assert_eq!(
        tool_result(&goal_turns[2], "blank")["error"],
        "goal_set needs an area"
    );
    assert_eq!(
        tool_result(&goal_turns[3], "unknown")["error"],
        "no area is named 'studio'; the areas are: album"
    );
    let (id, area, _) = standing(&store, TITLE).await;
    assert_eq!(area, None);
    assert_eq!(item(&core, id).await["title"], TITLE);
    assert_eq!(areas(&store).await, vec!["album".to_owned()]);
}

#[tokio::test]
async fn goal_set_refuses_a_change_of_area_when_the_goal_is_not_open() {
    let (database, store) = prepare("goal_area_stopped").await;
    done_area(&store, "album").await;
    done_area(&store, "shelf").await;
    let magpie = Magpie::keyed(
        session,
        vec![
            ("app", call("open", "goal_open", open_with(Some("album")))),
            ("app", text("The goal is open.")),
            (
                "goal",
                call(
                    "stop",
                    "goal_set",
                    json!({"state": "stopped", "why": "waiting"}),
                ),
            ),
            (
                "goal",
                call(
                    "move",
                    "goal_set",
                    json!({"area": "shelf", "title": "Renamed"}),
                ),
            ),
            ("goal", call("same", "goal_set", json!({"area": "album"}))),
            ("goal", text("Stopped.")),
        ],
    );
    let core = Core::start_with_args(&database, &magpie, GOAL_DRIVER_ON);
    post_talk(&core).await;
    until("the stopped goal was not answered", async || {
        asked(&magpie, "goal").len() >= 4
    })
    .await;

    let goal_turns = asked(&magpie, "goal");
    assert_eq!(tool_result(&goal_turns[1], "stop")["goal"], "stopped");
    assert_eq!(
        tool_result(&goal_turns[2], "move")["error"],
        "the goal is stopped"
    );
    assert_eq!(
        tool_result(&goal_turns[3], "same"),
        json!({"area": "album"})
    );
    let (id, area, state) = standing(&store, TITLE).await;
    assert_eq!(area.as_deref(), Some("album"));
    assert_eq!(state, "stopped");
    let read = item(&core, id).await;
    assert_eq!(read["title"], TITLE);
    assert_eq!(read["goal"]["area"], "album");
    assert_eq!(
        areas(&store).await,
        vec!["album".to_owned(), "shelf".to_owned()]
    );
}

#[tokio::test]
async fn the_person_names_an_area_and_a_repeat_or_a_refusal_writes_nothing() {
    let (database, store) = prepare("goal_area_person").await;
    let agent = AgentId::new("alpha");
    let conversation = conversation(&store).await;
    let goal = store
        .shared(async |transaction| {
            work::goal_open(
                transaction,
                &agent,
                conversation,
                TITLE,
                DIRECTION,
                None,
                None,
            )
            .await
        })
        .await
        .unwrap();
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("goal-area-person-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let owner = owner_args(&folder);
    let args: Vec<&str> = owner.iter().map(String::as_str).collect();
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &args);

    let path = format!("/work/items/{}/area", goal.0);
    let before = work_events(&store, goal.0).await;
    for sent in [
        json!({"area": "inbox"}),
        json!({"area": " inbox "}),
        json!({"area": "brain"}),
        json!({"area": " brain "}),
    ] {
        let (status, answer) = post(&core, &path, &sent).await;
        assert_eq!(status, 400, "{sent} {answer}");
        assert_eq!(code(&answer), "reserved_area");
    }
    for sent in [
        "../studio",
        "a/b",
        "-studio",
        ".studio",
        "a b",
        "a:b",
        "a?b",
    ] {
        let (status, answer) = post(&core, &path, &json!({"area": sent})).await;
        assert_eq!(status, 400, "{sent} {answer}");
        assert_eq!(code(&answer), "invalid_area");
    }
    assert_eq!(work_events(&store, goal.0).await, before);
    assert_eq!(standing(&store, TITLE).await.1, None);
    assert!(areas(&store).await.is_empty());

    let (status, body) = post(&core, &path, &json!({"area": "  studio  "})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["kind"], "goal");
    assert_eq!(body["goal"]["area"], "studio");
    assert_eq!(standing(&store, TITLE).await.1.as_deref(), Some("studio"));
    assert_eq!(work_events(&store, goal.0).await, before + 1);
    assert_eq!(areas(&store).await, vec!["studio".to_owned()]);

    let written = work_events(&store, goal.0).await;
    let (status, body) = post(&core, &path, &json!({"area": "studio"})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["goal"]["area"], "studio");
    assert_eq!(work_events(&store, goal.0).await, written);

    for sent in [json!({"area": ""}), json!({"area": "   "}), json!({})] {
        let (status, answer) = post(&core, &path, &sent).await;
        assert_eq!(status, 400, "{sent} {answer}");
        assert_eq!(code(&answer), "empty_area");
    }
    assert_eq!(work_events(&store, goal.0).await, written);
    assert_eq!(standing(&store, TITLE).await.1.as_deref(), Some("studio"));

    let stopped = store
        .shared(async |transaction| work::goal_stop(transaction, goal, "waiting").await)
        .await
        .unwrap();
    assert!(stopped);
    let held = work_events(&store, goal.0).await;
    let (status, answer) = post(&core, &path, &json!({"area": "album"})).await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(code(&answer), "not_open");
    assert_eq!(standing(&store, TITLE).await.1.as_deref(), Some("studio"));
    assert_eq!(areas(&store).await, vec!["studio".to_owned()]);
    assert_eq!(work_events(&store, goal.0).await, held);

    let (status, body) = post(&core, &path, &json!({"area": "studio"})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["goal"]["area"], "studio");
    assert_eq!(work_events(&store, goal.0).await, held);

    let todo = store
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
    let missing = "00000000-0000-4000-8000-000000000000";
    let sent = json!({"area": "album"});
    for path in [
        format!("/work/items/{missing}/area"),
        format!("/work/items/{}/area", todo.0),
        "/work/items/not-a-uuid/area".to_owned(),
    ] {
        let (status, answer) = post(&core, &path, &sent).await;
        assert_eq!(status, 404, "{path} {answer}");
        assert_eq!(code(&answer), "unknown_item");
    }
    assert_eq!(standing(&store, TITLE).await.1.as_deref(), Some("studio"));
    assert_eq!(work_events(&store, goal.0).await, held);
    assert_eq!(areas(&store).await, vec!["studio".to_owned()]);
}
