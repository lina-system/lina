use super::{Harness, MachineId, ScriptedRunner, StatusCode, TaskOpts, facts};
use serde_json::{Value, json};

async fn stored(h: &Harness, id: MachineId) -> (String, Value, i64) {
    h.shared(async |tx| {
        let row = tx
            .query_one(
                "SELECT xmin::text, facts, (SELECT count(*) FROM public.events
            WHERE source = 'goals' AND kind = 'machine' AND id = $2)
            FROM public.nodes WHERE node_id = $1",
                &[&id.0, &id.0.to_string()],
            )
            .await?;
        Ok((row.get(0), row.get(1), row.get(2)))
    })
    .await
}

async fn send(node: &ScriptedRunner, body: &Value) -> StatusCode {
    node.client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&node.token)
        .json(body)
        .send()
        .await
        .unwrap()
        .status()
}

fn report() -> Value {
    json!({"build":lina_core::VERSION,"tools":["claude"],"claims":[],"facts":facts(),
        "live":{"avail_memory_mib":512,"avail_cpus":1.5,"free_gpus":[],"pressure":"ok",
            "build_runs":0,"unrealized_memory_mib":0}})
}

#[tokio::test]
async fn live_updates_leave_the_node_row_and_event_stream_untouched() {
    let h = Harness::new("livefacts").await;
    let (id, token) = h.join("box").await;
    let node = h.scripted(&token);
    let mut body = report();
    assert_eq!(send(&node, &body).await, StatusCode::OK);
    let first = stored(&h, id).await;
    assert_eq!(first.1["memory"], 128000);
    assert!(first.1.get("live").is_none());
    body["live"]["avail_cpus"] = json!(0.25);
    for _ in 0..2 {
        assert_eq!(send(&node, &body).await, StatusCode::OK);
        assert_eq!(stored(&h, id).await, first);
    }
    body["facts"]["memory"] = json!(64000);
    assert_eq!(send(&node, &body).await, StatusCode::OK);
    let changed = stored(&h, id).await;
    assert_ne!(changed.0, first.0);
    assert_eq!(changed.1["memory"], 64000);
    assert_eq!(changed.2, first.2 + 1);
}

#[tokio::test]
async fn a_bad_live_report_cannot_fall_back_to_room_but_an_old_node_can_take_work() {
    let h = Harness::new("liveroom").await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    let (_, _, run) = h.queue_one("Build", TaskOpts::default()).await;
    let mut body = report();
    let answer = node.poll_and_start(body.clone()).await;
    assert!(answer["prepare"].is_null() && answer["run"].is_null());
    let live = body.as_object_mut().unwrap().remove("live").unwrap();
    assert_eq!(send(&node, &body).await, StatusCode::UNPROCESSABLE_ENTITY);
    body["room"] = json!(1);
    body["live"] = Value::Null;
    assert_eq!(send(&node, &body).await, StatusCode::UNPROCESSABLE_ENTITY);
    body["live"] = live;
    body["live"]["avail_cpus"] = json!(-0.5);
    assert_eq!(send(&node, &body).await, StatusCode::UNPROCESSABLE_ENTITY);
    body["live"]["avail_cpus"] = json!(0);
    body["live"]["avail_memory_mib"] = json!(0);
    body["live"]["pressure"] = json!("drain");
    assert_eq!(send(&node, &body).await, StatusCode::OK);
    assert!(node.poll(0, &[]).await["run"].is_null());
    let grant = node.poll(1, &[]).await;
    assert_eq!(grant["run"]["run"], json!(run.0));
    let lease = async || {
        h.shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT lease_until FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .get::<_, std::time::SystemTime>(0))
        })
        .await
    };
    let before = lease().await;
    body["claims"] = json!([{"run":run.0,"claim":grant["run"]["claim"]}]);
    assert_eq!(send(&node, &body).await, StatusCode::OK);
    assert!(lease().await > before);
}

use super::{
    button::{api, gated},
    server::{Core, owner_args},
};
use reqwest::Method;

async fn views(h: &Harness, task: super::TaskId) -> Value {
    let get = async |path: &str| {
        let (status, value) = api(h, Method::GET, path, None).await;
        assert_eq!(status, StatusCode::OK);
        value
    };
    let nodes = get("/nodes").await;
    let at = &nodes["nodes"][0]["seenAt"];
    let item = get(&format!("/goals/items/{}", task.0)).await;
    let list = get("/goals/items?kind=task").await;
    assert_eq!(&item["task"]["runs"][0]["silent_since"], at);
    assert_eq!(&list["items"][0]["task"]["runs"][0]["silent_since"], at);
    at.clone()
}

async fn expire(h: &Harness, id: MachineId, run: super::RunId) {
    h.shared(async |tx| {
        tx.execute("UPDATE public.nodes SET seen_at = now() - interval '2000 seconds' WHERE node_id=$1", &[&id.0]).await?;
        tx.execute("UPDATE goals.runs SET state_at=now()-interval '3 hours',lease_until=now()-interval '2100 seconds' WHERE run_id=$1", &[&run.0]).await?;
        Ok(())
    }).await;
}

#[tokio::test]
async fn current_contact_reaches_both_views_and_only_a_returning_node_can_omit_a_claim() {
    let (mut h, gate) = gated("livecontact", &["--hold", "1800", "--lease", "1"]).await;
    let (id, token) = h.join("box").await;
    let (_, task, run) = h.queue_one("Build", TaskOpts::default()).await;
    assert_eq!(
        h.scripted(&token).poll(1, &[]).await["run"]["run"],
        json!(run.0)
    );
    expire(&h, id, run).await;
    let before = stored(&h, id).await;
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(send(&h.scripted(&token), &report()).await, StatusCode::OK);
    assert_eq!(stored(&h, id).await, before);
    assert!(views(&h, task).await.as_u64().unwrap() >= at);
    let (_, other) = h.join("other").await;
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert!(h.scripted(&other).poll(1, &[]).await["run"].is_null());
    assert_eq!(super::run_state(&h.store, run).await, "running");
    let mut args = owner_args(&gate.0);
    args.extend(["--hold", "1800", "--lease", "2", "--goal-driver", "on"].map(String::from));
    drop(h.core);
    h.core = Core::start_with_args(
        &h.db,
        &h.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    assert!(views(&h, task).await.is_null());
    assert_eq!(super::run_state(&h.store, run).await, "running");
    let (_, spare) = h.join("spare").await;
    let spare = h.scripted(&spare);
    assert!(spare.poll(1, &[]).await["run"].is_null());
    super::eventually("expired lease did not recover", async || {
        (super::run_state(&h.store, run).await == "cancelled").then_some(())
    })
    .await;
    let next = spare.poll(1, &[]).await;
    assert!(next["run"]["run"].is_string());
    assert_eq!(
        h.shared(async |tx| Ok(tx
            .query_one(
                "SELECT count(*) FROM goals.runs WHERE task_id=$1",
                &[&task.0]
            )
            .await?
            .get::<_, i64>(0)))
            .await,
        2
    );
}

#[tokio::test]
async fn restart_preserves_a_recent_legacy_record_but_drops_live_contact() {
    let (mut h, gate) = gated("livelegacy", &[]).await;
    let (_, legacy) = h.join("a-old").await;
    let (_, live) = h.join("b-live").await;
    h.scripted(&legacy).poll(0, &[]).await;
    assert_eq!(send(&h.scripted(&live), &report()).await, StatusCode::OK);
    let (_, before) = api(&h, Method::GET, "/nodes", None).await;
    assert!(before["nodes"][1]["seenAt"].is_number());
    let args = owner_args(&gate.0);
    drop(h.core);
    h.core = Core::start_with_args(
        &h.db,
        &h.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let (status, after) = api(&h, Method::GET, "/nodes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["nodes"][0]["name"], "a-old");
    assert!(after["nodes"][0]["seenAt"].is_number());
    assert_eq!(after["nodes"][0]["reported"], true);
    assert_eq!(after["nodes"][1]["name"], "b-live");
    assert!(after["nodes"][1]["seenAt"].is_null());
}

#[tokio::test]
async fn renewal_keeps_recent_history_but_waits_for_the_new_token_to_report() {
    for live in [false, true] {
        let (h, _gate) = gated(if live { "renewlive" } else { "renewroom" }, &[]).await;
        let (id, token) = h.join("box").await;
        let old = h.scripted(&token);
        let (_, task, run) = h.queue_one("Build", TaskOpts::default()).await;
        assert_eq!(old.poll(1, &[]).await["run"]["run"], json!(run.0));
        let node = async || api(&h, Method::GET, "/nodes", None).await.1["nodes"][0].clone();
        let history = node().await["seenAt"].clone();
        assert!(history.is_number());
        if live {
            assert_eq!(send(&old, &report()).await, StatusCode::OK);
        }
        let (status, change) = api(
            &h,
            Method::POST,
            "/nodes/box/remove",
            Some(json!({"renew":true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, joined) = api(
            &h,
            Method::POST,
            "/node/join",
            Some(json!({"code":change["invite"]["code"]})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(joined["node"], json!(id.0));
        assert_eq!(send(&old, &report()).await, StatusCode::UNAUTHORIZED);
        let waiting = node().await;
        assert_eq!(waiting["seenAt"], history);
        assert_eq!(waiting["reported"], false);
        let path = format!("/goals/items/{}", task.0);
        for (url, prefix) in [(path.as_str(), ""), ("/goals/items?kind=task", "/items/0")] {
            let (status, item) = api(&h, Method::GET, url, None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                item.pointer(&format!("{prefix}/task/runs/0/silent_since")),
                Some(&Value::Null)
            );
        }
        let new = h.scripted(joined["token"].as_str().unwrap());
        if live {
            assert_eq!(send(&new, &report()).await, StatusCode::OK);
        } else {
            new.poll(0, &[]).await;
        }
        assert_eq!(node().await["reported"], true);
    }
}

#[tokio::test]
async fn renewing_a_node_discards_its_contact_and_rejects_the_old_reporter() {
    let (h, _gate) = gated("liveforget", &[]).await;
    let (id, token) = h.join("box").await;
    let old = h.scripted(&token);
    old.poll(0, &[]).await;
    h.shared(async |tx| {
        tx.execute(
            "UPDATE public.nodes SET seen_at = now() - interval '2000 seconds' WHERE node_id=$1",
            &[&id.0],
        )
        .await?;
        Ok(())
    })
    .await;
    assert_eq!(send(&old, &report()).await, StatusCode::OK);
    let (status, change) = api(
        &h,
        Method::POST,
        "/nodes/box/remove",
        Some(json!({"renew":true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(send(&old, &report()).await, StatusCode::UNAUTHORIZED);
    let (_, nodes) = api(&h, Method::GET, "/nodes", None).await;
    assert_eq!(nodes["nodes"][0]["joined"], false);
    assert!(nodes["nodes"][0]["seenAt"].is_null());
    let (status, joined) = api(
        &h,
        Method::POST,
        "/node/join",
        Some(json!({"code":change["invite"]["code"]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(joined["node"], json!(id.0));
    assert_eq!(send(&old, &report()).await, StatusCode::UNAUTHORIZED);
    let (_, nodes) = api(&h, Method::GET, "/nodes", None).await;
    assert!(nodes["nodes"][0]["seenAt"].is_null());
}

#[tokio::test]
async fn stored_contact_after_expiry_is_not_a_new_omission_after_restart() {
    let args = ["--hold", "86400", "--lease", "1"];
    let mut h = Harness::with_args("liveomission", &args).await;
    let (id, token) = h.join("box").await;
    let (_, other) = h.join("other").await;
    let (_, _, run) = h.queue_one("Build", TaskOpts::default()).await;
    assert_eq!(
        h.scripted(&token).poll(1, &[]).await["run"]["run"],
        json!(run.0)
    );
    h.shared(async |tx| {
        tx.execute("UPDATE public.nodes SET seen_at=now()-interval '12 hours' WHERE node_id=$1", &[&id.0]).await?;
        tx.execute("UPDATE goals.runs SET state_at=now()-interval '30 hours',lease_until=now()-interval '13 hours' WHERE run_id=$1", &[&run.0]).await?;
        Ok(())
    }).await;
    drop(h.core);
    h.core = Core::start_with_args(&h.db, &h.magpie, &args);
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let other = h.scripted(&other);
    assert!(other.poll(1, &[]).await["run"].is_null());
    assert_eq!(super::run_state(&h.store, run).await, "running");
    assert_eq!(send(&h.scripted(&token), &report()).await, StatusCode::OK);
    assert!(other.poll(1, &[]).await["run"]["run"].is_string());
    assert_eq!(super::run_state(&h.store, run).await, "rejected");
}
