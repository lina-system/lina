use super::{Harness, ScriptedRunner, StatusCode, TaskNeeds, TaskOpts};
use lina_core::goals::sizing::{Estimate, estimate};
use serde_json::json;

async fn record(h: &Harness, node: &ScriptedRunner, class: &str, size: i32) {
    let (_, _, run) = h.queue_one("Build", TaskOpts::default()).await;
    let poll = node.poll(1, &[]).await;
    assert_eq!(poll["run"]["run"], json!(run.0));
    let url = format!("{}/runs/{}/end", node.base, run.0);
    let wall = size + 1;
    let mut end = json!({
        "claim": poll["run"]["claim"], "cause": "exit", "exit_code": 0,
        "result": "result: done\nstands: Ready.\nnext: Review it.\n",
        "resources": {"class_key": class, "peak_anon_mib": size * 512,
                      "cpu_secs": size * wall, "wall_secs": wall}
    });
    let post = |body: &serde_json::Value| {
        node.client
            .post(&url)
            .bearer_auth(&node.token)
            .json(body)
            .send()
    };
    assert_eq!(post(&end).await.unwrap().status(), StatusCode::NO_CONTENT);
    if size == 20 {
        end["resources"]["peak_anon_mib"] = json!(1);
        assert_eq!(post(&end).await.unwrap().status(), StatusCode::CONFLICT);
    }
}

#[tokio::test]
async fn a_class_uses_joined_needs_until_twenty_reports_and_only_the_latest_hundred() {
    let h = Harness::new("run_sizing").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let mut needs = TaskNeeds::default();
    let class = "cargo test";
    let read =
        async |needs: &TaskNeeds| h.shared(async |tx| estimate(tx, class, needs).await).await;
    assert_eq!(
        read(&needs).await,
        Estimate {
            memory_mib: None,
            parallelism: 4.0
        }
    );
    needs.joined.memory = Some(3072);
    record(&h, &node, "cargo check", 200).await;
    record(&h, &node, class, 150).await;
    for size in 2..=101 {
        record(&h, &node, class, size).await;
        let (memory, parallelism) = match size {
            19 => (3072, 4.0),
            20 => (12800, 11.5),
            21 => (13824, 12.0),
            101 => (61440, 51.5),
            _ => continue,
        };
        assert_eq!(
            read(&needs).await,
            Estimate {
                memory_mib: Some(memory),
                parallelism
            }
        );
    }
}

#[tokio::test]
async fn wrapped_commands_use_the_recorded_inner_class_at_claim_time() {
    let h = Harness::new("wrapped_size").await;
    let node = h.scripted(&h.join("worker").await.1);
    for _ in 0..20 {
        record(&h, &node, "cargo test", 5).await;
    }
    let (_, _, run) = h
        .queue_one(
            "Test",
            TaskOpts {
                tool: Some("shell"),
                brief: "sh -c 'cargo test -p demo'",
                ..Default::default()
            },
        )
        .await;
    let mut body = json!({"tools":["shell"],"facts":super::facts(),"claims":[],
        "live":{"pressure":"ok","avail_cpus":1,"avail_memory_mib":3583,"disk_mib":65536,
            "free_gpus":[],"unrealized_memory_mib":0,"build_runs":0}});
    assert!(node.poll_and_start(body.clone()).await["prepare"].is_null());
    body["live"]["avail_memory_mib"] = json!(3584);
    let poll = node.poll_and_start(body).await;
    assert_eq!(poll["prepare"]["run"], json!(run.0));
    let reservation = &poll["prepare"]["reservation"];
    assert_eq!(reservation["memory_mib"], 3584);
    assert_eq!(reservation["limit_mib"], 7168);
    assert_eq!(reservation["parallelism"], 5.0);
}
