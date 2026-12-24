//! Items of an external tracker kept as to-dos (lina#1138), through `POST` and `GET /goals/items`.

use lina_core::goals::{self as cg, External, TodoId};
use lina_core::store::AgentId;
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use super::acts::{APPROVED, Ledger, mail};
use crate::magpie::Magpie;
use crate::server::Core;
use crate::{api_get, api_json, db_init, events_after, new_todo, open_todo, start_gated, store};

const KEY: &str = "github:conn-1:issue:9001";

fn delivery(key: &str, revision: i64, state: &str, milestone: &str, labels: &[&str]) -> Value {
    json!({
        "agent": "alpha", "text": format!("Fix the gate, revision {revision}"), "once_key": key,
        "external_ref": "https://tracker.example/yard/issues/7", "external_state": state,
        "external_revision": revision, "milestone": milestone, "labels": labels,
    })
}

async fn send(core: &Core, body: &Value) -> (u16, Value) {
    api_json(core, Method::POST, "/goals/items", None, Some(body)).await
}

async fn sent(core: &Core, body: &Value) -> (u16, Value) {
    let (status, item) = send(core, body).await;
    ok! { status == 200 || status == 201, "{status} {item}" };
    (status, item)
}

fn id(item: &Value) -> Uuid {
    item["id"].as_str().unwrap().parse().unwrap()
}

async fn listed(core: &Core, query: &str) -> Vec<Value> {
    let list: Value = api_get(core, &format!("/goals/items?kind=todo{query}"))
        .await
        .json()
        .await
        .unwrap();
    list["items"].as_array().unwrap().clone()
}

#[tokio::test]
async fn an_imported_item_reads_back_and_only_a_newer_revision_of_its_key_changes_it() {
    let db = db_init("external_revisions", &["alpha", "beta"]);
    let s = store(&db, 1).await;
    let m = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &m, "external-revisions");

    let first = delivery(KEY, 1, "open", "M1", &["bug", "yard"]);
    let (status, item) = sent(&core, &first).await;
    eq! { (status, &item["state"], &item["on_person"]), (201, &json!("waiting"), &json!(true)) };
    for field in [
        "once_key",
        "external_ref",
        "external_state",
        "external_revision",
        "milestone",
        "labels",
    ] {
        eq! { item["todo"][field], first[field], "{field}" };
    }
    eq! { listed(&core, "").await, std::slice::from_ref(&item) };

    let seq: i64 = q1! { &s, "SELECT max(seq) FROM public.events" };
    let (status, again) = sent(&core, &delivery(KEY, 1, "closed", "M9", &[])).await;
    eq! { (status, &again), (200, &item) };
    ok! { events_after(&s, seq).await.is_empty() };
    let (_, third) = sent(&core, &delivery(KEY, 3, "open", "M3", &["yard"])).await;
    let (_, late) = sent(&core, &delivery(KEY, 2, "closed", "M2", &["old"])).await;
    let mut unordered = delivery(KEY, 9, "closed", "M9", &[]);
    unordered
        .as_object_mut()
        .unwrap()
        .remove("external_revision");
    let (_, unordered) = sent(&core, &unordered).await;
    eq! { (&late, &unordered), (&third, &third) };
    eq! { (id(&third), &third["title"], &third["todo"]["milestone"], &third["todo"]["labels"]),
    (id(&item), &json!("Fix the gate, revision 3"), &json!("M3"), &json!(["yard"])) };

    // The same object on a second connection, and the same key of another agent, are items of their own.
    let (status, other) = sent(
        &core,
        &delivery("github:conn-2:issue:9001", 1, "open", "M1", &[]),
    )
    .await;
    let mut beta = first.clone();
    beta["agent"] = json!("beta");
    let (beta_status, beta) = sent(&core, &beta).await;
    eq! { (status, beta_status), (201, 201) };
    let mut ids = vec![id(&item), id(&other), id(&beta)];
    ids.sort();
    ids.dedup();
    eq! { (ids.len(), listed(&core, "").await.len()), (3, 3) };

    for bad in [
        json!({"text": "x", "agent": "alpha", "external_revision": 1}),
        json!({"text": "x", "agent": "alpha", "once_key": " "}),
        json!({"text": "x", "agent": "alpha", "labels": [""]}),
    ] {
        let (status, body) = send(&core, &bad).await;
        eq! { (status, &body["error"]["code"]), (400, &json!("invalid_external")), "{bad}" };
    }
    let (status, body) = send(
        &core,
        &json!({"text": "x", "agent": "alpha", "external_state": "merged"}),
    )
    .await;
    eq! { (status, &body["error"]["code"]), (400, &json!("invalid_item")) };
    eq! { listed(&core, "").await.len(), 3 };
}

#[tokio::test]
async fn a_closed_item_enters_closed_and_racing_newer_deliveries_after_a_restart_keep_its_id() {
    let db = db_init("external_closed", &["alpha"]);
    let s = store(&db, 1).await;
    let own = open_todo(&s, "alpha", new_todo(None, None, "Buy stamps"))
        .await
        .unwrap();
    let m = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &m, "external-closed");
    let (status, item) = sent(&core, &delivery(KEY, 1, "closed", "M1", &["bug"])).await;
    eq! { (status, &item["state"], &item["on_person"], &item["todo"]["answered_by"], &item["todo"]["answer"]),
    (201, &json!("done"), &json!(false), &json!("core"), &Value::Null) };
    eq! { listed(&core, "&final=true").await, std::slice::from_ref(&item) };
    drop(core);

    let m = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &m, "external-restarted");
    let (two, three) = (
        delivery(KEY, 2, "closed", "M2", &["two"]),
        delivery(KEY, 3, "closed", "M3", &["three"]),
    );
    let ((_, a), (_, b)) = tokio::join!(sent(&core, &three), sent(&core, &two));
    eq! { (id(&a), id(&b)), (id(&item), id(&item)) };
    let kept = listed(&core, "&final=true").await;
    eq! { (kept.len(), &kept[0]["state"], &kept[0]["todo"]["external_revision"], &kept[0]["todo"]["labels"]),
    (1, &json!("done"), &json!(3), &json!(["three"])) };
    let open = listed(&core, "").await;
    eq! { (open.len(), id(&open[0])), (1, own.0), "the person's own to-do stays open" };

    let (_, opened) = sent(&core, &delivery(KEY, 4, "open", "M3", &[])).await;
    eq! { (id(&opened), &opened["state"]), (id(&item), &json!("waiting")) };
    let (_, closed) = sent(&core, &delivery(KEY, 5, "closed", "M3", &[])).await;
    eq! { closed["state"], "done" };
}

#[tokio::test]
async fn a_newer_revision_keeps_the_due_day_and_the_end_the_person_gave() {
    let db = db_init("external_local", &["alpha"]);
    let s = store(&db, 1).await;
    let m = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &m, "external-local");
    let due = |revision: i64, day: &str| {
        let mut body = delivery(KEY, revision, "open", "M1", &[]);
        body["due"] = json!(day);
        body
    };
    sent(&core, &due(1, "2026-12-01")).await;
    let (_, item) = sent(&core, &due(2, "2026-12-02")).await;
    eq! { item["due"], "2026-12-02", "a due day nobody moved here follows the source" };
    let todo = id(&item);
    ex! { &s, "UPDATE goals.todos SET due = '2026-12-20' WHERE todo_id = $1", todo };
    let (_, item) = sent(&core, &due(3, "2026-12-03")).await;
    eq! { (&item["due"], &item["title"]), (&json!("2026-12-20"), &json!("Fix the gate, revision 3")) };

    let answer = format!("/goals/items/{todo}/answer");
    let (status, _) = api_json(
        &core,
        Method::POST,
        &answer,
        None,
        Some(&json!({"text": "Done by phone"})),
    )
    .await;
    eq! { status, 200 };
    for (revision, state) in [(4, "closed"), (5, "open")] {
        let (_, item) = sent(&core, &delivery(KEY, revision, state, "M1", &[])).await;
        eq! { (&item["state"], &item["todo"]["answered_by"], &item["todo"]["answer"], &item["todo"]["external_state"]),
        (&json!("done"), &json!("person"), &json!("Done by phone"), &json!(state)) };
    }
}

#[tokio::test]
async fn an_act_key_sent_as_external_data_touches_neither_the_act_nor_its_question() {
    let l = Ledger::new("external_act").await;
    let (_, task) = l.task("ask the vendors").await;
    let run = l.run(task).await;
    let key = l.go(&run, "mail", &mail(), APPROVED).await;
    l.lose(&run).await;
    l.settle_unread().await;
    let act = l.act_id(task, &key).await;
    let (before, question) = (l.row(task, &key).await, l.act_todos(act).await);
    eq! { (before.0.as_str(), question.len()), ("outcome_unknown", 1) };

    let m = Magpie::start(Vec::new());
    let (core, _) = start_gated(&l.db, &m, "external-act");
    for once_key in [format!("act:{act}"), format!("act:{act}:1")] {
        let (_, item) = sent(&core, &delivery(&once_key, 1, "open", "M1", &[])).await;
        let answer = format!("/goals/items/{}/answer", id(&item));
        let (status, body) = api_json(
            &core,
            Method::POST,
            &answer,
            None,
            Some(&json!({"text": cg::WAS_DONE})),
        )
        .await;
        eq! { (status, body["items"].as_array().unwrap().len()), (200, 1), "{body}" };
        sent(&core, &delivery(&once_key, 2, "closed", "M2", &[])).await;
    }
    eq! { (l.row(task, &key).await, l.act_todos(act).await), (before, question) };
    eq! { l.count("SELECT count(*) FROM goals.todos WHERE import_key IS NOT NULL AND once_key IS NOT NULL").await, 0 };
}

#[tokio::test]
async fn one_key_is_one_row_in_storage_whatever_the_state_of_the_to_do() {
    let db = db_init("external_storage", &["alpha"]);
    let s = store(&db, 2).await;
    let alpha = AgentId::new("alpha");
    let import = async |revision: i64| -> (TodoId, bool) {
        let external = External {
            once_key: Some(KEY),
            revision: Some(revision),
            ..Default::default()
        };
        sh! { &s, |tx| cg::todo_import(tx, &alpha, new_todo(None, None, "Fix the gate"), external).await }
    };
    let (a, b) = tokio::join!(import(1), import(2));
    ok! { a.0 == b.0 && a.1 != b.1, "{a:?} {b:?}" };
    ex! { &s, "UPDATE goals.todos SET state = 'done', ended_by = 'person' WHERE todo_id = $1", a.0.0 };
    eq! { import(3).await, (a.0, false) };
    let twice = s
        .shared(async |tx| {
            Ok(tx
                .execute(
                    "INSERT INTO goals.todos (todo_id, keeper, what, opened_by, import_key) VALUES ($1, 'alpha', 'x', 'person', $2)",
                    &[&Uuid::new_v4(), &KEY],
                )
                .await?)
        })
        .await;
    ok! { twice.is_err() };
}
