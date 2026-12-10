use lina_core::store::Store;
use lina_core::work::{EndedBy, NewTodo, Source, TodoId};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS};
use crate::{
    api_get, api_json, close_todo, db_init, events_after, new_task, new_todo, open_goal, open_todo,
    owner, plan, start_gated, store,
};

async fn detail(s: &Store, id: Uuid) -> Vec<String> {
    q1! { s, "SELECT detail FROM work.items WHERE item_id = $1", id }
}

#[tokio::test]
async fn an_open_to_do_s_detail_carries_no_awaited_value() {
    let db = db_init("todo_detail", &["alpha"]);
    let s = store(&db, 1).await;
    let alone = open_todo(&s, "alpha", new_todo(None, None, "Sign the lease"))
        .await
        .unwrap()
        .0;
    eq! { detail(&s, alone).await, Vec::<String>::new() };
    let goal = open_goal(&s, "alpha", "Plan the trip", None).await;
    let task = plan(&s, goal, &[new_task("Book the train", &[])]).await[0];
    let asked = open_todo(
        &s,
        "alpha",
        new_todo(Some(goal), Some(task), "Which class?"),
    )
    .await
    .unwrap()
    .0;
    let waiting = vec!["Which class?".to_owned()];
    eq! { (detail(&s, asked).await, detail(&s, task.0).await, detail(&s, goal.0).await), (vec![], waiting.clone(), waiting) };
}

#[tokio::test]
async fn the_migration_marks_the_to_dos_an_agent_or_the_core_opened() {
    let db = db_init("todo_opened_by_migration", &["alpha"]);
    let s = store(&db, 1).await;
    for (what, why, once_key) in [
        ("persons", "", None),
        ("agents", "The plan waits on it.", None),
        ("cores", "", Some("drive:ask")),
    ] {
        open_todo(
            &s,
            "alpha",
            NewTodo {
                why,
                once_key,
                ..new_todo(None, None, what)
            },
        )
        .await;
    }
    let owner = owner(&db).await;
    owner.batch_execute("DROP FUNCTION memory.search(text[], vector, text, integer); ALTER TABLE work.todos DROP COLUMN opened_by").await.unwrap();
    owner
        .batch_execute(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../services/store/migrations/0122_todo_opened_by.sql"
        )))
        .await
        .unwrap();
    let marks: Vec<(String, String)> = owner
        .query("SELECT what, opened_by FROM work.todos ORDER BY what", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    eq! { marks, [("agents", "agent"), ("cores", "agent"), ("persons", "person")].map(|(w, m)| (w.into(), m.into())) };
}

async fn open_key(s: &Store, what: &str, key: Option<&str>, by: Option<EndedBy>) -> TodoId {
    let todo = open_todo(
        s,
        "alpha",
        NewTodo {
            once_key: key,
            ..new_todo(None, None, what)
        },
    )
    .await
    .expect("opens");
    if let Some(by) = by {
        ok! { close_todo(s, todo, Some("done"), by).await };
    }
    todo
}
async fn todo_row(s: &Store, todo: TodoId) -> (String, Option<String>, Option<String>) {
    sh! { s, |tx| { let r = tx.query_one("SELECT state, answer, ended_by FROM work.todos WHERE todo_id = $1", &[&todo.0]).await?; Ok((r.get(0), r.get(1), r.get(2))) } }
}
async fn cursor(s: &Store) -> i64 {
    q1! { s, "SELECT coalesce(max(seq), 0) FROM memory.events" }
}
async fn post_reopen(core: &Core, id: Uuid, from: Option<&str>) -> (u16, Value) {
    api_json(
        core,
        Method::POST,
        &format!("/work/items/{id}/reopen"),
        from,
        None,
    )
    .await
}
async fn assert_refused(s: &Store, core: &Core, todo: TodoId, want: u16, code: &str) {
    let (before, seq) = (todo_row(s, todo).await, cursor(s).await);
    let (st, body) = post_reopen(core, todo.0, Some(OWNER_ADDRESS)).await;
    eq! { (st, &body["error"]["code"], todo_row(s, todo).await), (want, &json!(code), before), "{body}" };
    ok! { events_after(s, seq).await.is_empty() };
}
async fn ends_and_opens_again(s: &Store, core: &Core, from: Option<&str>) {
    let todo = open_key(s, "Buy stamps", None, None).await;
    let (st, body) = api_json(
        core,
        Method::POST,
        &format!("/work/items/{}/answer", todo.0),
        from,
        Some(&json!({"text": "done"})),
    )
    .await;
    eq! { (st, todo_row(s, todo).await.0.as_str()), (200, "done"), "{from:?} {body}" };
    let (st, body) = post_reopen(core, todo.0, from).await;
    eq! { (st, todo_row(s, todo).await), (200, ("open".into(), None, None)), "{from:?} {body}" };
}

#[tokio::test]
async fn the_person_opens_again_a_to_do_they_ended() {
    let db = db_init("reopen_person", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let todo = open_key(&s, "Buy stamps", None, Some(EndedBy::Person)).await;
    let (core, _) = start_gated(&db, &magpie, "reopen-person");
    let before = cursor(&s).await;
    let (st, item) = post_reopen(&core, todo.0, Some(OWNER_ADDRESS)).await;
    eq! { (st, &item["state"], &item["on_person"], &item["todo"]["answer"], &item["todo"]["answered_by"]), (200, &json!("waiting"), &json!(true), &Value::Null, &Value::Null), "{item}" };
    eq! { (todo_row(&s, todo).await, events_after(&s, before).await), (("open".into(), None, None), vec![("work".into(), "todo".into(), todo.0.to_string())]) };
    let open: Value = api_get(&core, "/work/items?on_person=true")
        .await
        .json()
        .await
        .unwrap();
    let ids: Vec<String> = open["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap().into())
        .collect();
    let finished: Value = api_get(&core, "/work/items?final=true")
        .await
        .json()
        .await
        .unwrap();
    eq! { (ids, &finished["items"]), (vec![todo.0.to_string()], &json!([])) };
}

#[tokio::test]
async fn an_answer_the_core_and_an_open_to_do_are_refused_and_an_unknown_id_is_missing() {
    let db = db_init("reopen_refused", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let answer = open_key(
        &s,
        "Which day",
        None,
        Some(EndedBy::Agent(Source::Evidence)),
    )
    .await;
    let core_ended = open_key(&s, "The tool passed", None, Some(EndedBy::Core)).await;
    let open = open_key(&s, "Still open", None, None).await;
    let (core, _) = start_gated(&db, &magpie, "reopen-refused");
    for todo in [answer, core_ended, open] {
        assert_refused(&s, &core, todo, 409, "not_reopenable").await;
    }
    let seq = cursor(&s).await;
    let (st, body) = post_reopen(&core, Uuid::nil(), Some(OWNER_ADDRESS)).await;
    eq! { (st, &body["error"]["code"]), (404, &json!("unknown_item")), "{body}" };
    ok! { events_after(&s, seq).await.is_empty() };
}

#[tokio::test]
async fn ending_and_opening_again_follow_one_rule_whether_or_not_owner_devices_are_set() {
    let db = db_init("reopen_one_rule", &["alpha"]);
    let s = store(&db, 1).await;
    {
        let m = Magpie::start(Vec::new());
        let plain = Core::start(&db, &m);
        ends_and_opens_again(&s, &plain, None).await;
    }
    let m = Magpie::start(Vec::new());
    let (with_devices, _) = start_gated(&db, &m, "reopen-devices");
    for from in [Some(OWNER_ADDRESS), Some(OTHER_ADDRESS), None] {
        ends_and_opens_again(&s, &with_devices, from).await;
    }
}

#[tokio::test]
async fn reopening_a_closed_once_key_to_do_is_refused_while_another_open_to_do_holds_that_key() {
    let db = db_init("reopen_once_key_conflict", &["alpha"]);
    let (s, magpie) = (store(&db, 1).await, Magpie::start(Vec::new()));
    let first = open_key(
        &s,
        "First stuck notice",
        Some("stuck:goal-1"),
        Some(EndedBy::Person),
    )
    .await;
    let second = open_key(&s, "Second stuck notice", Some("stuck:goal-1"), None).await;
    let (core, _) = start_gated(&db, &magpie, "reopen-once-key");
    assert_refused(&s, &core, first, 409, "not_reopenable").await;
    ok! { close_todo(&s, second, Some("done"), EndedBy::Person).await };
    let (st, item) = post_reopen(&core, first.0, Some(OWNER_ADDRESS)).await;
    eq! { (st, todo_row(&s, first).await), (200, ("open".into(), None, None)), "{item}" };
}
