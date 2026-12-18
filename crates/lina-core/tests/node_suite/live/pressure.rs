use super::super::{goals, run_state};
use super::{Core, Harness, ScriptedRunner, StatusCode, TaskOpts, capacity, json, prepare};
use lina_core::artifacts;

async fn upload(
    node: &ScriptedRunner,
    run: goals::RunId,
    claim: &str,
    bytes: &'static [u8],
) -> StatusCode {
    let digest: String = artifacts::sha256(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    node.client
        .put(format!("{}/runs/{}/artifacts/notes.md", node.base, run.0))
        .bearer_auth(&node.token)
        .header("x-lina-claim", claim)
        .header("x-lina-sha256", digest)
        .body(bytes)
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn drain_moves_only_the_newest_batch_claim_and_fences_its_result() {
    let h = Harness::new("pressure").await;
    let a = h.scripted(&h.join("first").await.1);
    let (second, token) = h.join("second").await;
    let b = h.scripted(&token);
    let mut body = capacity(32768);
    let mut claims = Vec::new();
    let mut runs = Vec::new();
    for title in ["Older", "Newest", "Interactive"] {
        let (_, _, run) = h.queue_one(title, TaskOpts::default()).await;
        let given = a.poll_and_start(body.clone()).await["run"].clone();
        assert_eq!(given["run"], json!(run.0));
        claims.push(json!({"run":run.0,"claim":given["claim"]}));
        runs.push(run);
        body["claims"] = json!(claims);
    }
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET started_by='person' WHERE run_id=$1",
            &[&runs[2].0],
        )
        .await?;
        Ok(())
    })
    .await;
    let victim = runs[1];
    let old = claims[1]["claim"].as_str().unwrap();
    assert_eq!(
        upload(&a, victim, old, b"abandoned").await,
        StatusCode::NO_CONTENT
    );
    body["room"] = json!(10);
    body["live"]["avail_cpus"] = json!(0);
    body["live"]["avail_memory_mib"] = json!(0);
    body["live"]["pressure"] = json!("backpressure");
    let held = a.poll_and_start(body.clone()).await;
    assert_eq!(held["stop"], json!([]));
    body["live"]["pressure"] = json!("drain");
    let answer = a.poll_and_start(body).await;
    assert_eq!(answer["stop"], json!([victim.0]));
    assert_eq!(run_state(&h.store, victim).await, "queued");
    for r in [runs[0], runs[2]] {
        assert_eq!(run_state(&h.store, r).await, "running");
    }
    assert!(prepare(&b, &capacity(32768)).await.is_null());
    h.shared(async |tx| {
        let claim=goals::Claim(serde_json::from_value(claims[1]["claim"].clone()).unwrap());
        assert!(!goals::artifact_add(tx,victim,Some(claim),"late",&[0;32],0,false).await?);
        assert_eq!(tx.execute("UPDATE goals.runs SET not_before=now() WHERE run_id=$1 AND requeue_reason='pressure' AND not_before >= state_at + interval '5 seconds' AND claim IS NULL AND NOT start_accepted",&[&victim.0]).await?,1);
        Ok(())
    }).await;
    let next = b.poll_and_start(capacity(32768)).await;
    assert_eq!(next["run"]["run"], json!(victim.0));
    assert_ne!(next["run"]["claim"], claims[1]["claim"]);
    assert_eq!(
        a.end(&victim.0.to_string(), old, "late").await,
        StatusCode::CONFLICT
    );
    assert_eq!(upload(&a, victim, old, b"late").await, StatusCode::CONFLICT);
    assert!(
        h.shared(async |tx| goals::artifact(tx, victim, "notes.md").await)
            .await
            .is_none()
    );
    assert_eq!(
        upload(
            &b,
            victim,
            next["run"]["claim"].as_str().unwrap(),
            b"winner"
        )
        .await,
        StatusCode::NO_CONTENT
    );
    h.shared(async |tx| {
        assert_eq!(goals::requeue::newest(tx,second,goals::requeue::Reason::Drain).await?.map(|m|m.run),Some(victim.0));
        assert_eq!(tx.execute("UPDATE goals.runs SET not_before=now() WHERE run_id=$1 AND requeue_count=2 AND requeue_reason='drain'",&[&victim.0]).await?,1);
        Ok(())
    }).await;
    assert!(prepare(&b, &capacity(32768)).await.is_null());
    assert_eq!(run_state(&h.store, victim).await, "queued");
}

#[tokio::test]
async fn a_busy_former_nodes_warm_tree_does_not_delay_relocation() {
    let h = Harness::new("pressurewarm").await;
    let former = h.scripted(&h.join("former").await.1);
    let peer = h.scripted(&h.join("peer").await.1);
    let repo = "example/project";
    let (_, _, run) = h
        .queue_one(
            "Build",
            TaskOpts {
                kind: super::super::TaskKind::Code {
                    repo: repo.into(),
                    base: Some("dev".into()),
                },
                ..TaskOpts::default()
            },
        )
        .await;
    let grant = former.poll_and_start(capacity(8192)).await;
    let mut drain = capacity(0);
    drain["claims"] = json!([{"run":run.0,"claim":grant["run"]["claim"]}]);
    drain["live"]["pressure"] = json!("drain");
    drain["live"]["avail_cpus"] = json!(0);
    assert_eq!(former.poll_and_start(drain).await["stop"], json!([run.0]));

    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET not_before=now() WHERE run_id=$1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let mut busy = capacity(1024);
    busy["live"]["build_runs"] = json!(1);
    busy["live"]["warm"] = json!([{"repo":repo,"base":"dev","commit":"a".repeat(40)}]);
    assert!(prepare(&former, &busy).await.is_null());
    assert_eq!(prepare(&peer, &capacity(8192)).await["run"], json!(run.0));
}

#[tokio::test]
async fn cancellation_before_pressure_survives_a_restart_and_late_upload() {
    let mut h = Harness::new("pressurecancel").await;
    let (id, token) = h.join("original").await;
    let (_, _, run) = h.queue_one("Cancel", TaskOpts::default()).await;
    let grant = h.scripted(&token).poll_and_start(capacity(32768)).await;
    let claim = grant["run"]["claim"].as_str().unwrap();
    assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
    assert!(
        h.shared(async |tx| goals::requeue::newest(tx, id, goals::requeue::Reason::Drain).await)
            .await
            .is_none()
    );
    drop(h.core);
    h.core = Core::start(&h.db, &h.magpie);
    let node = h.scripted(&token);
    assert_eq!(
        upload(&node, run, claim, b"late").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        node.end(&run.0.to_string(), claim, "late").await,
        StatusCode::CONFLICT
    );
    assert!(prepare(&node, &capacity(32768)).await.is_null());
    assert_eq!(run_state(&h.store, run).await, "cancelled");
}

#[tokio::test]
async fn newer_gpu_jobs_cannot_overtake_a_waiting_build() {
    let h = Harness::new("pressuregpu").await;
    let node = h.scripted(&h.join("gpu").await.1);
    let (_, _, build) = h.queue_one("Build", TaskOpts::default()).await;
    let mut body = capacity(0);
    body["facts"]["gpus"] = json!([{"index":0,"memory":8192,"vendor":"amd"}]);
    body["live"]["free_gpus"] = json!([0]);
    for i in 0..3 {
        let (_, _, train) = h
            .queue_one(
                "Train",
                TaskOpts {
                    needs: super::super::Needs {
                        gpu_memory: Some(8192),
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .await;
        if i == 2 {
            body["live"]["avail_memory_mib"] = json!(8192);
            assert_eq!(prepare(&node, &body).await["run"], json!(build.0));
        } else {
            assert_eq!(prepare(&node, &body).await["run"], json!(train.0));
            assert!(
                h.shared(async |tx| goals::run_cancel(tx, train).await)
                    .await
            );
        }
    }
}
