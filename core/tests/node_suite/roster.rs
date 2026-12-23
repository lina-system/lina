//! What the machine roster decides over the wire (lina#1020): who takes work, whose word is shown, and what an edit may
//! say.

use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::button::{api, gated};
use super::live::{capacity, prepare};
use super::{Harness, ScriptedRunner, TaskOpts, goals, run_state};

async fn read(h: &Harness) -> Value {
    let (status, view) = api(h, Method::GET, "/machines", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view
}

async fn put(h: &Harness, base: &str, machines: Value) -> (StatusCode, Value) {
    let body = json!({"base": base, "reason": "Roles for the test", "machines": machines});
    api(h, Method::PUT, "/machines", Some(body)).await
}

async fn set(h: &Harness, machines: Value) -> Value {
    let base = read(h).await["revision"]["rev"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, written) = put(h, &base, machines).await;
    assert_eq!(status, StatusCode::OK, "{written}");
    written
}

fn machine(name: &str, roles: &[&str]) -> Value {
    json!({"name": name, "roles": roles, "lifecycle": "joined"})
}

async fn queue(h: &Harness, title: &str) -> goals::RunId {
    h.queue_one(title, TaskOpts::default()).await.2
}

#[tokio::test]
async fn only_a_build_machine_takes_a_run_while_the_others_only_report() {
    let (h, _gate) = gated("roster_roles", &[]).await;
    let [laptop, attic, shed, leaving] = ["laptop", "attic", "shed", "leaving"];
    let mut nodes = Vec::new();
    for name in [laptop, attic, leaving, shed] {
        nodes.push((name, h.scripted(&h.join(name).await.1)));
    }
    let mut draining = machine(leaving, &["linux_build_server"]);
    draining["lifecycle"] = json!("draining");
    set(
        &h,
        json!([
            machine(laptop, &["user_computer"]),
            machine(attic, &["main_core"]),
            draining,
            machine(shed, &["linux_build_server"]),
        ]),
    )
    .await;
    let run = queue(&h, "Build").await;
    for (name, node) in &nodes {
        let prepared = prepare(node, &capacity(32_000)).await;
        if *name == shed {
            assert_eq!(prepared["run"], json!(run.0));
        } else {
            assert!(prepared.is_null(), "{name} took {prepared}");
            // An older node polls with a count of free places instead of its capacity.
            assert!(node.poll(1, &[]).await["run"].is_null(), "{name}");
        }
    }
    // Each poll still counts as a report.
    let view = read(&h).await;
    for shown in view["machines"].as_array().unwrap() {
        assert!(shown["node"]["seenAt"].is_number(), "{shown}");
    }
}

#[tokio::test]
async fn the_node_beside_the_server_takes_runs_on_a_sole_computer_only_while_the_person_is_away() {
    let (h, _gate) = gated("roster_sole", &[]).await;
    let node = h.scripted(&h.join("laptop").await.1);
    set(
        &h,
        json!([machine("laptop", &["main_core", "user_computer"])]),
    )
    .await;
    let first = queue(&h, "First").await;
    let away = |beside: bool| {
        let mut poll = capacity(32_000);
        poll["facts"]["beside_server"] = json!(beside);
        poll
    };
    let mut present = away(true);
    present["live"]["pressure"] = json!("backpressure");
    present["live"]["avail_memory_mib"] = json!(0);
    present["live"]["avail_cpus"] = json!(0);

    assert!(prepare(&node, &away(false)).await.is_null());
    assert!(prepare(&node, &present).await.is_null());
    assert_eq!(prepare(&node, &away(true)).await["run"], json!(first.0));

    let second = queue(&h, "Second").await;
    assert!(prepare(&node, &present).await.is_null());
    assert_eq!(run_state(&h.store, second).await, "queued");
}

async fn check(node: &ScriptedRunner, name: &str, body: &Value) -> StatusCode {
    let url = format!("{}/machine-reports/{name}", node.base);
    let sent = node.client.put(url).bearer_auth(&node.token).json(body);
    sent.send().await.unwrap().status()
}

#[tokio::test]
async fn a_read_only_report_is_shown_and_makes_no_node_out_of_the_machine() {
    let (h, _gate) = gated("roster_reports", &[]).await;
    let shed = h.scripted(&h.join("shed").await.1);
    let other = h.scripted(&h.join("other").await.1);
    let mut tablet = machine("tablet", &["user_computer"]);
    tablet["read_by"] = json!("shed");
    set(
        &h,
        json!([
            machine("shed", &["linux_build_server"]),
            machine("other", &["linux_build_server"]),
            machine("phone", &["user_computer"]),
            machine("desk", &["user_computer"]),
            tablet,
        ]),
    )
    .await;
    let before = read(&h).await["revision"].clone();
    let run = queue(&h, "Build").await;

    // The gate's owner device is the phone.
    let said = json!({"ok": true, "line": "Helper 1.2, grants held"});
    let helper = async |name: &str, body: &Value| {
        let path = format!("/machines/reports/{name}");
        api(&h, Method::PUT, &path, Some(body.clone())).await.0
    };
    assert_eq!(helper("phone", &said).await, StatusCode::NO_CONTENT);
    assert_eq!(helper("desk", &said).await, StatusCode::FORBIDDEN);
    assert_eq!(helper("shed", &said).await, StatusCode::FORBIDDEN);
    assert_eq!(helper("nowhere", &said).await, StatusCode::NOT_FOUND);
    let extra = json!({"ok": true, "line": "", "live": {"avail_cpus": 8}});
    assert_eq!(helper("phone", &extra).await, StatusCode::BAD_REQUEST);

    let low = json!({"ok": false, "line": "Disk nearly full"});
    assert_eq!(check(&shed, "tablet", &low).await, StatusCode::NO_CONTENT);
    assert_eq!(check(&other, "tablet", &low).await, StatusCode::FORBIDDEN);
    assert_eq!(check(&shed, "desk", &low).await, StatusCode::FORBIDDEN);

    let view = read(&h).await;
    let shown = |name: &str| {
        let all = view["machines"].as_array().unwrap();
        all.iter()
            .find(|m| m["entry"]["name"] == name)
            .unwrap()
            .clone()
    };
    let (phone, tablet) = (shown("phone"), shown("tablet"));
    assert_eq!(phone["report"]["line"], said["line"]);
    assert_eq!(
        (&phone["report"]["via"], &phone["report"]["from"]),
        (&json!("helper"), &json!("phone"))
    );
    assert_eq!(
        (&tablet["report"]["ok"], &tablet["report"]["via"]),
        (&json!(false), &json!("check"))
    );
    assert!(shown("desk")["report"].is_null());
    assert!(phone["node"].is_null() && tablet["node"].is_null());
    assert_eq!(view["revision"], before, "a report is not an edit");
    let (_, nodes) = api(&h, Method::GET, "/nodes", None).await;
    assert_eq!(nodes["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(run_state(&h.store, run).await, "queued");
}

#[tokio::test]
async fn the_person_edits_reviews_and_undoes_the_roster_from_an_owner_device() {
    let (h, _gate) = gated("roster_routes", &[]).await;
    let node = h.scripted(&h.join("shed").await.1);
    assert!(prepare(&node, &capacity(32_000)).await.is_null());
    let view = read(&h).await;
    let shed = &view["machines"][0];
    assert_eq!(shed["entry"]["roles"], json!(["linux_build_server"]));
    assert!(shed["entry"].get("roles_assumed").is_none(), "{shed}");
    assert_eq!(shed["node"]["live"]["avail_memory_mib"], 32_000);
    let base = view["revision"]["rev"].as_str().unwrap();

    // What was read beside the entry cannot be sent as if the person had declared it.
    let mut computed = shed["entry"].clone();
    computed["live"] = shed["node"]["live"].clone();
    let (status, refused) = put(&h, base, json!([computed])).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.starts_with("machines[0].live: "), "{message}");

    let edited = json!([
        machine("shed", &["linux_build_server"]),
        machine("laptop", &["user_computer"])
    ]);
    let (status, written) = put(&h, base, edited.clone()).await;
    assert_eq!(status, StatusCode::OK, "{written}");
    assert_eq!(written["machines"], edited);
    assert_eq!(written["revision"]["by"]["device"], "phone");
    assert_eq!(written["revision"]["reason"], "Roles for the test");
    let (status, stale) = put(&h, base, edited).await;
    assert_eq!(
        (status, &stale["error"]["code"]),
        (StatusCode::CONFLICT, &json!("stale"))
    );

    let newest = written["revision"]["rev"].as_str().unwrap();
    let undo = json!({"base": newest, "reason": "Not my laptop"});
    let (status, undone) = api(&h, Method::POST, "/machines/undo", Some(undo)).await;
    assert_eq!(status, StatusCode::OK, "{undone}");
    assert_eq!(undone["revision"]["restores"], base);
    assert_eq!(undone["machines"].as_array().unwrap().len(), 1);

    let (_, history) = api(&h, Method::GET, "/machines/history?limit=2", None).await;
    let reasons: Vec<_> = history["revisions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reason"].as_str().unwrap())
        .collect();
    assert_eq!(reasons, ["Not my laptop", "Roles for the test"]);
    let path = format!("/machines/history/{newest}");
    let (_, kept) = api(&h, Method::GET, &path, None).await;
    assert_eq!(kept["machines"], written["machines"]);
}

#[tokio::test]
async fn an_invite_from_the_app_can_name_the_roles() {
    let (h, _gate) = gated("roster_invite", &[]).await;
    let invite = async |body: Value| api(&h, Method::POST, "/nodes/invites", Some(body)).await;
    let (status, refused) = invite(json!({"name": "mac", "roles": ["mainframe"]})).await;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (StatusCode::BAD_REQUEST, &json!("invalid_roles"))
    );
    let (status, refused) = invite(json!({"name": "mac", "roles": []})).await;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid_roster"))
    );
    assert_eq!(read(&h).await["machines"], json!([]));
    let (status, _) = invite(json!({"name": "mac", "roles": ["mac_build_machine"]})).await;
    assert_eq!(status, StatusCode::OK);
    let view = read(&h).await;
    let entry = &view["machines"][0]["entry"];
    assert_eq!(entry["roles"], json!(["mac_build_machine"]));
    assert_eq!(entry["lifecycle"], "preparing");
    assert_eq!(view["revision"]["by"]["device"], "phone");
}
