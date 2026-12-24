use super::{
    Core, Harness, ScriptedRunner, TaskOpts, facts, goals, lina_node::Runner, live::capacity,
    releases,
};
use serde_json::{Value, json};
use std::{
    fs,
    time::{Duration, SystemTime},
};
use tokio::time::timeout;

#[tokio::test]
async fn one_free_slot_starts_each_arrival_once_before_the_renewal_poll() {
    let h = Harness::with_args("wake_slot", &["--lease", "90"]).await;
    let (_, token) = h.join("solo").await;
    let gate = h.gate().await;
    let mut idle = gate.idle();
    let mut runner = Runner::start_at(&h.dir("solo"), &gate.base, &token, 1, &h.bin, &[]);
    timeout(Duration::from_secs(30), idle.changed())
        .await
        .unwrap()
        .unwrap();
    let job = || TaskOpts {
        brief: "echo start >> ../starts\n",
        ..Default::default()
    };
    let (_, first, _) = h.queue_one("first", job()).await;
    let (_, second, queued) = h.queue_one("second", job()).await;
    timeout(Duration::from_secs(10), gate.waiting())
        .await
        .expect("no execution after the empty poll");
    assert_eq!(h.run_state(queued).await, "queued");
    gate.open();
    timeout(
        Duration::from_secs(10),
        runner.logged(&format!("finished run {}", queued.0)),
    )
    .await
    .unwrap();
    for task in [first, second] {
        assert_eq!(
            fs::read_to_string(h.task_dir("solo", task).join("starts")).unwrap(),
            "start\n"
        );
    }
}

fn request() -> Value {
    json!({"accepts_wait":true, "room":1, "tools":["claude"], "claims":[], "facts":facts()})
}

async fn hint(node: &ScriptedRunner, epoch: &Value) -> Value {
    node.client
        .post(format!("{}/wait", node.base))
        .bearer_auth(&node.token)
        .json(epoch)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn a_gap_commit_is_visible_to_both_waiters_but_only_one_poll_claims() {
    let mut h = Harness::with_args("wake_gap", &["--lease", "90"]).await;
    let (_, token) = h.join("one").await;
    let a = h.scripted(&token);
    let b = h.scripted(&h.join("two").await.1);
    let old = a.poll_and_start(request()).await["queue_epoch"].take();
    assert!(old.is_string());
    h.core = {
        drop(h.core);
        Core::start_with_args(&h.db, &h.magpie, &["--lease", "90"])
    };
    let a = h.scripted(&token);
    let b = h.scripted(&b.token);
    assert!(hint(&a, &old).await.is_null());
    let first = a.poll_and_start(request()).await["queue_epoch"].take();
    let second = b.poll_and_start(request()).await["queue_epoch"].take();
    assert!(first.is_string() && second.is_string());
    let (_, _, run) = h.queue_one("gap", TaskOpts::default()).await;
    assert!(hint(&b, &first).await.is_null());
    assert_eq!(hint(&a, &first).await, first);
    assert_eq!(hint(&a, &first).await, first);
    assert_eq!(hint(&b, &second).await, second);
    assert_eq!(h.run_state(run).await, "queued");
    let (left, right) = tokio::join!(a.poll_and_start(request()), b.poll_and_start(request()));
    let grants: Vec<_> = [left, right]
        .into_iter()
        .filter_map(|v| v["run"]["run"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(grants, [run.0.to_string()]);
    assert!(hint(&a, &first).await.is_null());
    assert!(hint(&b, &second).await.is_null());
}

#[tokio::test]
async fn an_idle_node_of_the_previous_release_is_woken_only_for_a_run_of_its_version() {
    // An unanswered wait ends after a third of the lease.
    let h = Harness::with_args("wake_previous", &["--lease", "6"]).await;
    let node = h.scripted(&h.join("older").await.1);
    let mut idle = request();
    idle["build"] = json!(releases::previous());
    let answer = node
        .client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&node.token)
        .json(&idle)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let epoch = answer.json::<Value>().await.unwrap()["queue_epoch"].take();
    assert!(epoch.is_string());
    let (_, _, run) = h.queue_one("new", TaskOpts::default()).await;
    assert!(hint(&node, &epoch).await.is_null());

    h.shared(async |tx| {
        let sql = "UPDATE goals.runs SET started_runtime = jsonb_build_object('node', $2::text) WHERE run_id = $1";
        assert_eq!(tx.execute(sql, &[&run.0, &releases::previous()]).await?, 1);
        Ok(())
    })
    .await;
    assert_eq!(hint(&node, &epoch).await, epoch);
}

#[tokio::test]
async fn only_a_current_live_offer_wakes_when_a_requeued_run_becomes_due() {
    let h = Harness::with_args("wake_live", &["--lease", "90"]).await;
    let node = h.scripted(&h.join("worker").await.1);
    assert!(node.poll(1, &[]).await.get("queue_epoch").is_none());
    let mut available = capacity(8192);
    available["accepts_wait"] = json!(true);
    let epoch = node.poll_and_start(available.clone()).await["queue_epoch"].take();
    assert!(epoch.is_string());
    let mut closed = capacity(0);
    closed["accepts_wait"] = json!(true);
    closed["live"]["avail_cpus"] = json!(0);
    closed["live"]["pressure"] = json!("backpressure");
    assert!(
        node.poll_and_start(closed)
            .await
            .get("queue_epoch")
            .is_none()
    );
    let (_, _, run) = h.queue_one("later", TaskOpts::default()).await;
    assert!(hint(&node, &epoch).await.is_null());
    let granted = node.poll_and_start(available.clone()).await;
    let claim = goals::Claim(serde_json::from_value(granted["run"]["claim"].clone()).unwrap());
    let mut full = available.clone();
    full["live"]["cap"] = json!(1);
    full["claims"] = json!([{"run":run.0,"claim":claim.0}]);
    let renewed = node.poll_and_start(full).await;
    assert_eq!(renewed["stop"], json!([]));
    assert!(renewed.get("queue_epoch").is_none());
    let due = SystemTime::now() + Duration::from_secs(1);
    assert!(
        h.shared(async |tx| {
            goals::run_waits(tx, run, claim, due, goals::Wait::Unstarted("retry")).await
        })
        .await
    );
    let idle = node.poll_and_start(available.clone()).await;
    let waiting = &idle["queue_epoch"];
    assert!(waiting.is_string());
    assert_eq!(hint(&node, waiting).await, *waiting);
    assert!(SystemTime::now() >= due);
    assert_eq!(h.run_state(run).await, "queued");
    assert_eq!(
        node.poll_and_start(available).await["run"]["run"],
        json!(run.0)
    );
}
