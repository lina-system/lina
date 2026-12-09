use lina_mock_magpie as magpie;
mod server;
mod support;

use std::fs;
use std::path::Path;
use std::process;

use lina_core::store::{AgentId, Store};
use lina_core::work::{self, EndedBy, NewTodo, OpenedBy, Source, TodoId};
use magpie::Magpie;
use serde_json::{Value, json};
use server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN, owner_args};
use support::Database;
use uuid::Uuid;

async fn open_with_key(
    store: &Store,
    what: &str,
    once_key: Option<&str>,
    by: Option<EndedBy>,
) -> TodoId {
    let keeper = AgentId::new("alpha");
    let new = NewTodo {
        goal: None,
        task: None,
        what,
        why: "",
        recommend: "",
        material: "",
        once_key,
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Person,
    };
    store
        .shared(async |transaction| {
            let todo = work::todo_open(transaction, &keeper, new)
                .await?
                .expect("a to-do with no open once_key conflict opens");
            if let Some(by) = by {
                assert!(work::todo_close(transaction, todo, Some("done"), by, None).await?);
            }
            Ok(todo)
        })
        .await
        .unwrap()
}

async fn ended(store: &Store, what: &str, by: Option<EndedBy>) -> TodoId {
    open_with_key(store, what, None, by).await
}

async fn store(database: &Database) -> Store {
    Store::connect(&database.app_dsn(), 1).await.unwrap()
}

fn launch(database: &Database, name: &str) -> (Core, Magpie) {
    launch_as(database, name, true)
}

/// `owner` starts the core with the owner-device flags. Without them, no device is an owner's.
fn launch_as(database: &Database, name: &str, owner: bool) -> (Core, Magpie) {
    let folder =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("reopen-{name}-{}", process::id()));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    let magpie = Magpie::start(Vec::new());
    let owned = if owner {
        owner_args(&folder)
    } else {
        Vec::new()
    };
    let args: Vec<&str> = owned.iter().map(String::as_str).collect();
    let core = Core::start_with_args(database, &magpie, &args);
    (core, magpie)
}

fn url(core: &Core, path: &str) -> String {
    format!("{}{path}", core.agents.strip_suffix("/agents").unwrap())
}

async fn call(core: &Core, path: &str, from: Option<&str>) -> (u16, Value) {
    post(core, path, from, None).await
}

async fn post(core: &Core, path: &str, from: Option<&str>, body: Option<&Value>) -> (u16, Value) {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut request = client
        .post(url(core, path))
        .header("x-hermes-session-token", TOKEN);
    if let Some(from) = from {
        request = request.header("x-forwarded-for", from);
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let body = response.text().await.unwrap();
    (status, serde_json::from_str(&body).unwrap())
}

/// Ending a to-do and opening it again, from one caller.
async fn ends_and_opens_again(store: &Store, core: &Core, from: Option<&str>) {
    let todo = ended(store, "Buy stamps", None).await;
    let answer = json!({"text": "done"});
    let (status, body) = post(
        core,
        &format!("/work/items/{}/answer", todo.0),
        from,
        Some(&answer),
    )
    .await;
    assert_eq!(status, 200, "{from:?} answer {body}");
    assert_eq!(rows(store, todo).await.0, "done");

    let (status, body) = post(core, &format!("/work/items/{}/reopen", todo.0), from, None).await;
    assert_eq!(status, 200, "{from:?} reopen {body}");
    assert_eq!(rows(store, todo).await, ("open".to_owned(), None, None));
}

async fn rows(store: &Store, todo: TodoId) -> (String, Option<String>, Option<String>) {
    store
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT state, answer, ended_by FROM work.todos WHERE todo_id = $1",
                    &[&todo.0],
                )
                .await?;
            Ok((
                row.get::<_, String>(0),
                row.get::<_, Option<String>>(1),
                row.get::<_, Option<String>>(2),
            ))
        })
        .await
        .unwrap()
}

async fn events_after(store: &Store, seq: i64) -> Vec<(String, String, String)> {
    store
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT source, kind, id FROM memory.events WHERE seq > $1 ORDER BY seq",
                    &[&seq],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2)))
                .collect())
        })
        .await
        .unwrap()
}

async fn cursor(store: &Store) -> i64 {
    store
        .shared(async |transaction| {
            Ok(transaction
                .query_one("SELECT coalesce(max(seq), 0) FROM memory.events", &[])
                .await?
                .get(0))
        })
        .await
        .unwrap()
}

fn prepare(database: &Database) {
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
}

#[tokio::test]
async fn the_person_opens_again_a_to_do_they_ended() {
    let database = support::database("reopen_person");
    prepare(&database);
    let store = store(&database).await;
    let todo = ended(&store, "Buy stamps", Some(EndedBy::Person)).await;
    let (core, _magpie) = launch(&database, "person");
    let before = cursor(&store).await;

    let (status, item) = call(
        &core,
        &format!("/work/items/{}/reopen", todo.0),
        Some(OWNER_ADDRESS),
    )
    .await;

    assert_eq!(status, 200, "{item}");
    assert_eq!(item["state"], "waiting");
    assert_eq!(item["on_person"], true);
    assert_eq!(item["todo"]["answer"], Value::Null);
    assert_eq!(item["todo"]["answered_by"], Value::Null);
    assert_eq!(rows(&store, todo).await, ("open".to_owned(), None, None));
    assert_eq!(
        events_after(&store, before).await,
        vec![("work".to_owned(), "todo".to_owned(), todo.0.to_string())]
    );
    let open = call_get(&core, "/work/items?on_person=true").await;
    let ids: Vec<String> = open["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, vec![todo.0.to_string()]);
    let finished = call_get(&core, "/work/items?final=true").await;
    assert_eq!(finished["items"], json!([]));
}

#[tokio::test]
async fn an_answer_the_core_and_an_open_to_do_are_refused_and_an_unknown_id_is_missing() {
    let database = support::database("reopen_refused");
    prepare(&database);
    let store = store(&database).await;
    let answer = ended(&store, "Which day", Some(EndedBy::Agent(Source::Evidence))).await;
    let core_ended = ended(&store, "The tool passed", Some(EndedBy::Core)).await;
    let open = ended(&store, "Still open", None).await;
    let (core, _magpie) = launch(&database, "refused");

    for todo in [answer, core_ended, open] {
        let before = rows(&store, todo).await;
        let seq = cursor(&store).await;
        let (status, body) = call(
            &core,
            &format!("/work/items/{}/reopen", todo.0),
            Some(OWNER_ADDRESS),
        )
        .await;
        assert_eq!(status, 409, "{body}");
        assert_eq!(body["error"]["code"], "not_reopenable");
        assert_eq!(rows(&store, todo).await, before);
        assert!(events_after(&store, seq).await.is_empty());
    }

    let seq = cursor(&store).await;
    let missing = Uuid::nil();
    let (status, body) = call(
        &core,
        &format!("/work/items/{missing}/reopen"),
        Some(OWNER_ADDRESS),
    )
    .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"]["code"], "unknown_item");
    assert!(events_after(&store, seq).await.is_empty());
}

/// With no owner devices, and with them set, ending a to-do and opening it again both succeed.
/// With devices set, that holds for the owner's device, another device, and a caller whois cannot name.
#[tokio::test]
async fn ending_and_opening_again_follow_one_rule_whether_or_not_owner_devices_are_set() {
    let database = support::database("reopen_one_rule");
    prepare(&database);
    let store = store(&database).await;

    // One core holds the store. The second starts after the first has exited.
    {
        let (plain, _magpie) = launch_as(&database, "plain", false);
        ends_and_opens_again(&store, &plain, None).await;
    }

    let (with_devices, _magpie) = launch_as(&database, "devices", true);
    for from in [Some(OWNER_ADDRESS), Some(OTHER_ADDRESS), None] {
        ends_and_opens_again(&store, &with_devices, from).await;
    }
}

#[tokio::test]
async fn reopening_a_closed_once_key_to_do_is_refused_while_another_open_to_do_holds_that_key() {
    let database = support::database("reopen_once_key_conflict");
    prepare(&database);
    let store = store(&database).await;
    let first = open_with_key(
        &store,
        "First stuck notice",
        Some("stuck:goal-1"),
        Some(EndedBy::Person),
    )
    .await;
    let second = open_with_key(&store, "Second stuck notice", Some("stuck:goal-1"), None).await;
    let (core, _magpie) = launch(&database, "once-key");

    let before = rows(&store, first).await;
    let seq = cursor(&store).await;
    let (status, body) = call(
        &core,
        &format!("/work/items/{}/reopen", first.0),
        Some(OWNER_ADDRESS),
    )
    .await;

    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "not_reopenable");
    assert_eq!(rows(&store, first).await, before);
    assert!(events_after(&store, seq).await.is_empty());

    store
        .shared(async |transaction| {
            assert!(
                work::todo_close(transaction, second, Some("done"), EndedBy::Person, None).await?
            );
            Ok(())
        })
        .await
        .unwrap();

    let (status, item) = call(
        &core,
        &format!("/work/items/{}/reopen", first.0),
        Some(OWNER_ADDRESS),
    )
    .await;
    assert_eq!(status, 200, "{item}");
    assert_eq!(rows(&store, first).await, ("open".to_owned(), None, None));
}

async fn call_get(core: &Core, path: &str) -> Value {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client
        .get(url(core, path))
        .header("x-hermes-session-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    response.json().await.unwrap()
}
