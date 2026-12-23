//! The feed settings and feedback routes (lina#815) against `contracts/openapi/memory.yaml`.

use std::sync::OnceLock;

use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS};
use crate::settings::{conforms_to, contract};
use crate::support::Database;
use crate::{api_json, db_init, start_gated};

async fn send(core: &Core, op: &str, path: &str, from: &str, body: Option<&Value>) -> (u16, Value) {
    static C: OnceLock<Value> = OnceLock::new();
    let c = C.get_or_init(|| {
        contract(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../contracts/openapi/memory.yaml"
        )))
    });
    let method = Method::from_bytes(op.split_once(' ').unwrap().0.as_bytes()).unwrap();
    let (status, answer) = api_json(core, method, path, Some(from), body).await;
    conforms_to(c, op, status, &answer);
    (status, answer)
}

async fn call(core: &Core, op: &str, path: &str, body: Value) -> (u16, Value) {
    send(core, op, path, OWNER_ADDRESS, Some(&body)).await
}

async fn settings(core: &Core) -> Value {
    let (status, held) = send(
        core,
        "GET /feed/settings",
        "/feed/settings",
        OWNER_ADDRESS,
        None,
    )
    .await;
    eq! { status, 200, "{held}" };
    held
}

fn said(answer: &Value) -> &str {
    answer["explanation"].as_str().unwrap()
}

#[tokio::test]
async fn follows_and_feedback_are_explained_retried_undone_and_kept_over_a_restart() {
    let db = db_init("feed_routes", &["alpha", "beta"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "feed-routes");

    let empty = settings(&core).await;
    eq! { empty["follows"], json!([]) };
    eq! { empty["least_check_minutes"], json!(15) };
    eq! { empty["agents"].as_array().unwrap().len(), 2 };
    ok! { empty["guide"].as_str().unwrap().contains("every 6 hours") };

    let new = json!({"request_id": Uuid::new_v4(), "kind": "topic", "subject": "Chess", "agents": ["alpha"]});
    let post = "POST /feed/follows";
    let (status, _) = send(&core, post, "/feed/follows", OTHER_ADDRESS, Some(&new)).await;
    eq! { status, 403 };
    let (status, added) = call(&core, post, "/feed/follows", new.clone()).await;
    eq! { status, 200, "{added}" };
    eq! { added["follow"]["check_minutes"], empty["default_check_minutes"] };
    let name = empty["agents"][0]["name"].as_str().unwrap();
    ok! { said(&added).contains(name) && said(&added).contains("every 6 hours"), "{added}" };
    eq! { call(&core, post, "/feed/follows", new.clone()).await, (200, added.clone()) };

    let mut bad = new.clone();
    bad["request_id"] = json!(Uuid::new_v4());
    eq! { call(&core, post, "/feed/follows", bad.clone()).await.1["error"]["code"], "already_followed" };
    bad["subject"] = json!("Go");
    bad["check_minutes"] = json!(14);
    eq! { call(&core, post, "/feed/follows", bad.clone()).await.0, 400 };
    bad["check_minutes"] = json!(15);
    bad["agents"] = json!(["nobody"]);
    eq! { call(&core, post, "/feed/follows", bad).await.0, 404 };

    let path = format!("/feed/follows/{}", added["follow"]["id"].as_str().unwrap());
    let edit = json!({"request_id": Uuid::new_v4(), "revision": 1, "agents": ["alpha", "beta"], "check_minutes": 90});
    let (status, edited) = call(&core, "PATCH /feed/follows/{id}", &path, edit).await;
    eq! { status, 200, "{edited}" };
    ok! { said(&edited).contains("every 90 minutes"), "{edited}" };
    let at = |revision: i64| json!({"request_id": Uuid::new_v4(), "revision": revision});
    let pause = "POST /feed/follows/{id}/pause";
    let (status, stale) = call(&core, pause, &format!("{path}/pause"), at(1)).await;
    eq! { (status, &stale["error"]["code"]), (409, &json!("stale")) };
    eq! { stale["current"], edited["follow"] };
    let (_, paused) = call(&core, pause, &format!("{path}/pause"), at(2)).await;
    ok! { said(&paused).starts_with("Paused."), "{paused}" };
    let resume = "POST /feed/follows/{id}/resume";
    let (_, resumed) = call(&core, resume, &format!("{path}/resume"), at(3)).await;
    eq! { resumed["effect"], "resumed" };

    let mut given = Vec::new();
    for (signal, kind, target) in [
        ("read", "item", "sample-1"),
        ("save", "item", "sample-1"),
        ("hide", "item", "sample-2"),
        ("fewer", "item", "sample-3"),
        ("exclude", "source", "news.example"),
        ("exclude", "topic", "Chess"),
    ] {
        let body = json!({"request_id": Uuid::new_v4(), "signal": signal, "target_kind": kind, "target": target});
        let op = "POST /feed/feedback";
        let (status, answer) = call(&core, op, "/feed/feedback", body.clone()).await;
        eq! { status, 200, "{answer}" };
        eq! { call(&core, op, "/feed/feedback", body).await, (200, answer.clone()) };
        given.push(answer);
    }
    let words: std::collections::BTreeSet<_> = given.iter().map(said).collect();
    eq! { words.len(), given.len() };
    ok! { said(&given[5]).contains("You still follow it"), "{}", given[5] };
    // Opening a card is not a preference.
    eq! { given[0]["settings_revision"], resumed["settings_revision"] };

    let undo = "POST /feed/feedback/{id}/undo";
    let undo_path = format!("/feed/feedback/{}/undo", given[5]["feedback"]["id"]);
    let body = json!({"request_id": Uuid::new_v4()});
    let (status, undone) = call(&core, undo, &undo_path, body).await;
    eq! { (status, &undone["state"]["excluded"]), (200, &json!(false)) };
    let body = json!({"request_id": Uuid::new_v4()});
    eq! { call(&core, undo, "/feed/feedback/999999/undo", body).await.0, 404 };

    let before = settings(&core).await;
    eq! { before["follows"][0], resumed["follow"] };
    let signals: Vec<_> = before["feedback"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["signal"].as_str().unwrap())
        .collect();
    eq! { signals, ["exclude", "fewer", "hide", "save"] };
    drop(core);
    let (core, _) = start_gated(&db, &magpie, "feed-routes-again");
    eq! { settings(&core).await, before };

    let remove = format!("{path}?request_id={}&revision=4", Uuid::new_v4());
    let op = "DELETE /feed/follows/{id}";
    let (status, removed) = send(&core, op, &remove, OWNER_ADDRESS, None).await;
    eq! { (status, &removed["effect"]), (200, &json!("removed")) };
    eq! { send(&core, op, &remove, OWNER_ADDRESS, None).await, (200, removed) };
    eq! { settings(&core).await["follows"], json!([]) };
}

fn new_follow(subject: &str, agents: &[&str]) -> Value {
    json!({"request_id": Uuid::new_v4(), "kind": "source", "subject": subject, "agents": agents})
}

async fn retire_alpha(db: &Database) {
    let (owner, link) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(link);
    owner
        .batch_execute("UPDATE world.agents SET deleted_at = now() WHERE agent_id = 'alpha'")
        .await
        .unwrap();
}

#[tokio::test]
async fn a_source_name_that_says_nothing_is_refused() {
    let db = db_init("feed_no_name", &["alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "feed-no-name");
    for name in ["/#top", "https:///#section"] {
        let new = new_follow(name, &["alpha"]);
        let (status, answer) = call(&core, "POST /feed/follows", "/feed/follows", new).await;
        eq! { (status, &answer["error"]["code"]), (400, &json!("invalid_feed_change")), "{name}" };
        let body = json!({"request_id": Uuid::new_v4(), "signal": "exclude", "target_kind": "source", "target": name});
        eq! { call(&core, "POST /feed/feedback", "/feed/feedback", body).await.0, 400, "{name}" };
    }
}

#[tokio::test]
async fn a_retry_finds_its_change_after_an_agent_it_names_is_retired() {
    let db = db_init("feed_retired_retry", &["alpha", "beta"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "feed-retired-retry");
    let (post, patch) = ("POST /feed/follows", "PATCH /feed/follows/{id}");
    let new = new_follow("example.org", &["alpha"]);
    let (_, added) = call(&core, post, "/feed/follows", new.clone()).await;
    let path = format!("/feed/follows/{}", added["follow"]["id"].as_str().unwrap());
    let edit = json!({"request_id": Uuid::new_v4(), "revision": 1, "agents": ["alpha"], "check_minutes": 90});
    let (_, edited) = call(&core, patch, &path, edit.clone()).await;
    retire_alpha(&db).await;

    for (op, path, body, first) in [
        (post, "/feed/follows", new, &added),
        (patch, path.as_str(), edit, &edited),
    ] {
        let (status, again) = call(&core, op, path, body).await;
        eq! { status, 200, "{again}" };
        for part in ["id", "revision", "agents", "check_minutes"] {
            eq! { again["follow"][part], first["follow"][part] };
        }
        eq! { again["settings_revision"], first["settings_revision"] };
    }
    // Only a retry may name it.
    let new = new_follow("example.net", &["alpha"]);
    eq! { call(&core, post, "/feed/follows", new).await.0, 404 };
    let edit = json!({"request_id": Uuid::new_v4(), "revision": 2, "agents": ["alpha"]});
    eq! { call(&core, patch, &path, edit).await.0, 404 };
}

#[tokio::test]
async fn a_follow_names_its_retired_agents_as_checking_nothing() {
    let db = db_init("feed_retired", &["alpha", "beta"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "feed-retired");
    for new in [
        new_follow("example.org", &["alpha"]),
        new_follow("example.com", &["alpha", "beta"]),
    ] {
        eq! { call(&core, "POST /feed/follows", "/feed/follows", new).await.0, 200 };
    }
    retire_alpha(&db).await;
    let held = settings(&core).await;
    let beta = held["agents"][0]["name"].as_str().unwrap();
    let (gone, shared) = (said(&held["follows"][0]), said(&held["follows"][1]));
    ok! { gone.starts_with("No agent checks") && gone.contains("alpha"), "{gone}" };
    ok! { shared.starts_with(&format!("{beta} checks")) && shared.contains("alpha is no longer"), "{shared}" };
}
