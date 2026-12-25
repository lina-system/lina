use super::{Harness, MachineId, ScriptedRunner, StatusCode, TaskOpts, facts};
use serde_json::{Value, json};

#[path = "live/gpu.rs"]
mod gpu;
#[path = "live/pressure.rs"]
mod pressure;
#[path = "live/quiet.rs"]
mod quiet;
#[path = "live/requeue_acts.rs"]
mod requeue_acts;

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

pub(super) async fn prepare(node: &ScriptedRunner, body: &Value) -> Value {
    node.client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&node.token)
        .json(body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["prepare"]
        .take()
}

pub(super) fn capacity(memory: u64) -> Value {
    let mut body = report();
    body["live"]["avail_memory_mib"] = json!(memory);
    body["live"]["avail_cpus"] = json!(8);
    body["live"]["disk_mib"] = json!(65536);
    body
}

#[tokio::test]
async fn fresh_join_reports_live_capacity_and_runs_without_a_room_setting() {
    let (h, _gate) = gated("livejoin", &["--lease", "6"]).await;
    let (_,_,run) = h.queue_one("Build", TaskOpts {
        done_when: r#"{"file":{"path":"ready.json","json":{"field":"ready","value":true}}}"#,
        brief: "echo '{\"ready\":true}' > ready.json\nprintf 'result: done\\nstands: Ready.\\nnext: Review it.\\n' > RESULT.md\n",
        needs: super::Needs {memory:Some(128),..Default::default()},
        ..Default::default()
    }).await;
    let _node = super::spawn_joined(
        &h,
        "worker",
        &h.dir("home"),
        &[
            "--disk-floor",
            "0",
            "--host-memory",
            "0",
            "--host-cpus",
            "0",
            "--gpu",
            "none",
        ],
    );
    let live = super::eventually("no authenticated live report", async || {
        let (_, view) = api(&h, Method::GET, "/nodes", None).await;
        let node = &view["nodes"][0];
        (node["seenAt"].is_number() && node["live"].is_object()).then(|| node["live"].clone())
    })
    .await;
    assert!(live.get("cap").is_none());
    assert_eq!(live["pressure"], "ok");
    h.reaches(run, "proven").await;
    let reservation: Value = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT reservation FROM goals.runs WHERE run_id=$1",
                    &[&run.0],
                )
                .await?
                .get(0))
        })
        .await;
    assert_eq!(reservation["memory_mib"], 128);
}

#[tokio::test]
async fn matching_generation_beats_a_larger_node_without_run_history() {
    let h = Harness::new("generation").await;
    let warm = h.scripted(&h.join("warm").await.1);
    let cold = h.scripted(&h.join("cold").await.1);
    let mut small = capacity(8192);
    let mut large = capacity(32000);
    let repo = "example/project";
    small["live"]["warm"] = json!([{"repo":repo,"base":"dev","commit":"a".repeat(40)}]);
    large["live"]["warm"] = json!([{"repo":repo,"base":"other","commit":"b".repeat(40)}]);
    assert!(prepare(&warm, &small).await.is_null());
    let (_, _, run) = h
        .queue_one(
            "Build",
            TaskOpts {
                kind: super::TaskKind::Code {
                    repo: repo.into(),
                    base: Some("dev".into()),
                },
                ..TaskOpts::default()
            },
        )
        .await;
    assert!(prepare(&cold, &large).await.is_null());
    assert_eq!(prepare(&warm, &small).await["run"], json!(run.0));
}

#[tokio::test]
async fn a_warm_retry_beats_balance_but_a_busy_tree_only_holds_it_for_twenty_seconds() {
    let h = Harness::new("livewarm").await;
    let warm = h.scripted(&h.join("warm").await.1);
    let cold = h.scripted(&h.join("cold").await.1);
    let (_, task, first) = h.queue_one("Build", TaskOpts::default()).await;
    let small = capacity(8192);
    let large = capacity(32000);
    assert_eq!(
        warm.poll_and_start(small.clone()).await["run"]["run"],
        json!(first.0)
    );
    assert!(
        h.shared(async |tx| super::goals::run_cancel(tx, first).await)
            .await
    );
    let retry = h.queue_run(task, "retry", None).await;
    assert!(prepare(&cold, &large).await.is_null());
    assert_eq!(
        warm.poll_and_start(small).await["run"]["run"],
        json!(retry.0)
    );
    assert!(
        h.shared(async |tx| super::goals::run_cancel(tx, retry).await)
            .await
    );
    let mut busy = capacity(1024);
    busy["live"]["build_runs"] = json!(1);
    assert!(prepare(&warm, &busy).await.is_null());
    let last = h.queue_run(task, "retry again", None).await;
    assert!(prepare(&cold, &large).await.is_null());
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET state_at=now()-interval '21 seconds' WHERE run_id=$1",
            &[&last.0],
        )
        .await?;
        Ok(())
    })
    .await;
    assert_eq!(prepare(&cold, &large).await["run"], json!(last.0));
}

#[tokio::test]
async fn concurrent_polls_cannot_duplicate_a_run_or_a_whole_gpu() {
    let h = Harness::new("livegpu").await;
    let (_, a) = h.join("a").await;
    let (_, b) = h.join("b").await;
    let (a, b) = (h.scripted(&a), h.scripted(&b));
    let mut body = capacity(0);
    body["live"]["avail_cpus"] = json!(0);
    body["live"]["free_gpus"] = json!([1]);
    body["facts"]["gpus"] = json!([{"index":1,"memory":8192,"vendor":"amd"}]);
    let gpu = || TaskOpts {
        needs: super::Needs {
            gpu_memory: Some(8192),
            ..Default::default()
        },
        ..Default::default()
    };
    let (_, _, run) = h.queue_one("Train", gpu()).await;
    let (left, right) = tokio::join!(prepare(&a, &body), prepare(&b, &body));
    assert_ne!(left.is_null(), right.is_null());
    let (owner, grant) = if left.is_null() {
        (&b, right)
    } else {
        (&a, left)
    };
    assert_eq!(grant["run"], json!(run.0));
    assert_eq!(grant["gpu"], 1);
    h.queue_one("Train again", gpu()).await;
    let (one, two) = tokio::join!(prepare(owner, &body), prepare(owner, &body));
    assert!(one.is_null() && two.is_null());
}

#[tokio::test]
async fn one_better_offer_does_not_hold_the_entire_backlog() {
    let h = Harness::new("livespread").await;
    let best = h.scripted(&h.join("best").await.1);
    let peer = h.scripted(&h.join("peer").await.1);
    let mut better = capacity(8192);
    better["live"]["avail_cpus"] = json!(5);
    assert!(prepare(&best, &better).await.is_null());
    let (_, _, first) = h.queue_one("One", TaskOpts::default()).await;
    let (_, _, second) = h.queue_one("Two", TaskOpts::default()).await;
    let mut next = capacity(6144);
    next["live"]["avail_cpus"] = json!(4);
    assert_eq!(prepare(&peer, &next).await["run"], json!(second.0));
    assert_eq!(prepare(&best, &better).await["run"], json!(first.0));
}

#[tokio::test]
async fn live_placement_prefers_balance_then_holds_an_aged_build_in_its_tier() {
    let h = Harness::new("liveorder").await;
    let (_, a) = h.join("busy").await;
    let (_, b) = h.join("idle").await;
    let (a, b) = (h.scripted(&a), h.scripted(&b));
    let mut big = capacity(16384);
    big["live"]["avail_cpus"] = json!(16);
    let small = capacity(8192);
    assert!(prepare(&b, &big).await.is_null());
    let (_, _, batch) = h.queue_one("Batch", TaskOpts::default()).await;
    let (_, _, ops) = h.queue_one("Ops", TaskOpts::default()).await;
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET started_by='person' WHERE run_id=$1",
            &[&ops.0],
        )
        .await?;
        Ok(())
    })
    .await;
    assert!(prepare(&a, &small).await.is_null());
    assert_eq!(prepare(&b, &big).await["run"], json!(ops.0));
    // Remove the competing offer so it cannot mask a broken age hold.
    assert_eq!(send(&a, &capacity(0)).await, StatusCode::OK);
    let (_, _, little) = h
        .queue_one(
            "Small",
            TaskOpts {
                needs: super::Needs {
                    memory: Some(512),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await;
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET state_at=now()-interval '1 minute' WHERE run_id=$1",
            &[&batch.0],
        )
        .await?;
        Ok(())
    })
    .await;
    // The unacknowledged ops reservation leaves 1 GiB, enough only for Small.
    assert!(prepare(&b, &capacity(5120)).await.is_null());
    assert_eq!(h.run_state(little).await, "queued");
    assert_eq!(prepare(&b, &big).await["run"], json!(batch.0));
}

#[tokio::test]
async fn live_capacity_reserves_a_lost_reply_and_requeues_only_before_start() {
    let h = Harness::new("livegrant").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let (_, _, run) = h.queue_one("First", TaskOpts::default()).await;
    let (_, _, next) = h.queue_one("Second", TaskOpts::default()).await;
    let mut body = report();
    body["live"]["avail_memory_mib"] = json!(4096);
    body["live"]["disk_mib"] = json!(16384);
    let first = prepare(&node, &body).await;
    assert_eq!(first["run"], json!(run.0));
    assert_eq!(first["reservation"]["limit_mib"], 8192);
    assert!(prepare(&node, &body).await.is_null());
    let refusal = json!({"disk_refused":first});
    assert_eq!(send(&node, &refusal).await, StatusCode::OK);
    assert_eq!(h.run_state(run).await, "queued");
    let second = node.poll_and_start(body).await;
    assert_eq!(second["run"]["run"], json!(next.0));
    assert_eq!(
        send(&node, &json!({"disk_refused":second["prepare"]})).await,
        StatusCode::OK
    );
    assert_eq!(h.run_state(next).await, "running");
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
    let stored: i64 = h
        .shared(async |tx| {
            let sql = "SELECT floor(extract(epoch FROM seen_at))::bigint FROM public.nodes WHERE name = 'b-live'";
            Ok(tx.query_one(sql, &[]).await?.get(0))
        })
        .await;
    assert_eq!(after["nodes"][1]["seenAt"], json!(stored));
}

#[tokio::test]
async fn an_offline_node_keeps_its_last_report_with_its_time_until_its_token_is_renewed() {
    let (mut h, gate) = gated("livelast", &[]).await;
    let (_, token) = h.join("box").await;
    let node = async |h: &Harness| api(h, Method::GET, "/nodes", None).await.1["nodes"][0].clone();
    assert!(node(&h).await.get("lastReport").is_none());
    let mut body = report();
    body["live"]["disk_mib"] = json!(4096);
    assert_eq!(send(&h.scripted(&token), &body).await, StatusCode::OK);
    // The stored report is replaced once it is five minutes old.
    h.shared(async |tx| {
        tx.execute(
            "UPDATE public.nodes SET contact_at = now() - interval '6 minutes'",
            &[],
        )
        .await?;
        Ok(())
    })
    .await;
    body["live"]["disk_mib"] = json!(2048);
    assert_eq!(send(&h.scripted(&token), &body).await, StatusCode::OK);
    let before = node(&h).await["lastReport"].clone();
    assert_eq!(before["live"]["disk_mib"], 2048);
    // A report within the five minutes changes neither the stored values nor their time.
    h.shared(async |tx| {
        let sql = "UPDATE public.nodes SET contact_at = now() - interval '4 minutes'";
        Ok(tx.execute(sql, &[]).await?)
    })
    .await;
    body["live"]["disk_mib"] = json!(1024);
    assert_eq!(send(&h.scripted(&token), &body).await, StatusCode::OK);
    let args = owner_args(&gate.0);
    drop(h.core);
    h.core = Core::start_with_args(
        &h.db,
        &h.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let after = node(&h).await;
    assert_eq!(after["reported"], true);
    assert!(after.get("live").is_none(), "an old report is not current");
    assert_eq!(after["lastReport"]["live"], before["live"]);
    let (then, now) = (&before["at"], &after["lastReport"]["at"]);
    assert!((then.as_i64().unwrap() - 240).abs_diff(now.as_i64().unwrap()) <= 2);
    let renew = json!({"renew": true});
    let (status, _) = api(&h, Method::POST, "/nodes/box/remove", Some(renew)).await;
    assert_eq!(status, StatusCode::OK);
    let renewed = node(&h).await;
    assert!(renewed.get("lastReport").is_none());
    assert_eq!(renewed["reported"], false);
}

/// The core stores the contact of some live reports at once (lina#2557), and `gated` starts it with its default hold.
#[tokio::test]
async fn a_report_stored_with_its_contact_keeps_its_capacity_over_a_restart() {
    let (mut h, gate) = gated("livefirst", &["--lease", "6"]).await;
    let (_, token) = h.join("box").await;
    let mut body = report();
    body["live"]["disk_mib"] = json!(4096);
    assert_eq!(send(&h.scripted(&token), &body).await, StatusCode::OK);
    let mut args = vec!["--lease".to_owned(), "6".to_owned()];
    args.extend(owner_args(&gate.0));
    drop(h.core);
    h.core = Core::start_with_args(
        &h.db,
        &h.magpie,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let (_, read) = api(&h, Method::GET, "/nodes", None).await;
    assert_eq!(read["nodes"][0]["lastReport"]["live"]["disk_mib"], 4096);
    // The app calls a node disconnected by the wait after which the core tells of a silent one.
    assert_eq!(read["silentAfter"], 6 + 1800);
}

#[tokio::test]
async fn a_permission_reads_as_allowed_denied_or_not_checked() {
    let (h, _gate) = gated("livegrants", &[]).await;
    let (_, token) = h.join("box").await;
    let runner = h.scripted(&token);
    let mut old = facts();
    old["permissions"] = json!(["accessibility"]);
    let mut new = facts();
    new["grants"] = json!({"screen_recording": false, "accessibility": true});
    new["allocation"] = json!("whole_device");
    for (sent, screen, control, allocation) in [
        (facts(), Value::Null, Value::Null, Value::Null),
        (old, Value::Null, json!(true), Value::Null),
        (new, json!(false), json!(true), json!("whole_device")),
    ] {
        runner.poll_with(0, &[], &sent).await;
        let node = api(&h, Method::GET, "/nodes", None).await.1["nodes"][0].clone();
        let expected =
            json!({"screenRecording": screen, "accessibility": control, "browser": null});
        assert_eq!(node["grants"], expected);
        assert_eq!(node["allocation"], allocation);
    }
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
        assert!(waiting.get("live").is_none());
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
        let before = stored(&h, id).await;
        for _ in 0..2 {
            if live {
                assert_eq!(send(&new, &report()).await, StatusCode::OK);
            } else {
                new.poll(0, &[]).await;
            }
            let after = stored(&h, id).await;
            assert_eq!(after.1, before.1);
            assert_eq!(after.2, before.2 + 1);
            assert_eq!(node().await["reported"], true);
        }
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
