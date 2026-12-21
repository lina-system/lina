use super::{Harness, ScriptedRunner, StatusCode, Uuid, Value, json, lina_node, server};

async fn append(node: &ScriptedRunner, run: Uuid, claim: &str, lines: &Value) -> reqwest::Response {
    node.client
        .post(format!("{}/runs/{run}/activity", node.base))
        .bearer_auth(&node.token)
        .json(&json!({"claim":claim,"lines":lines}))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn activity_follows_the_claim_and_cursor() {
    let h = Harness::new("activity").await;
    let (_, task, run) = h.queue_one("Review", Default::default()).await;
    let node = h.scripted(&h.join("reader").await.1);
    let other = h.scripted(&h.join("other").await.1);
    let given = node.poll(1, &[]).await;
    let claim = given["run"]["claim"].as_str().unwrap();
    let url = format!(
        "{}/api/lina/runs/{}/activity",
        lina_node::base(&h.core),
        run.0
    );
    let get = |suffix: &str| {
        node.client
            .get(format!("{url}{suffix}"))
            .header("x-lina-token", server::TOKEN)
    };
    assert_eq!(get("").send().await.unwrap().status(), StatusCode::OK);
    assert_eq!(
        get("").send().await.unwrap().json::<Value>().await.unwrap(),
        json!([])
    );
    assert_eq!(
        node.client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        get("?after=-1").send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let first =
        json!({"seq":1,"at":1800000000,"kind":"text","data":{"message":"a","text":"Reading"}});
    let second = json!({"seq":2,"at":1800000000,"kind":"test","data":{"passed":4,"failed":0}});
    let third = json!({"seq":3,"at":1800000001,"kind":"text","data":{"message":"a","text":"Reading the results."}});
    let batch = json!([first, second]);
    assert_eq!(given["run"]["supports_command_until"], true);
    assert_eq!(given["run"]["activity_after"], 0);
    assert!(given["run"].get("activity_usage").is_none());
    for invalid in [
        json!([first, third]),
        json!([second]),
        json!([{"seq":1,"at":1,"kind":"log","data":{}}]),
    ] {
        let response = append(&node, run.0, claim, &invalid).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            "invalid_activity"
        );
    }
    for (sender, key) in [(&other, claim), (&node, &Uuid::new_v4().to_string())] {
        let response = append(sender, run.0, key, &batch).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        assert_eq!(
            response.json::<Value>().await.unwrap()["error"]["code"],
            "stale_claim"
        );
    }
    let before = h.store.last_event().await.unwrap();
    let (a, b) = tokio::join!(
        append(&node, run.0, claim, &batch),
        append(&node, run.0, claim, &batch)
    );
    assert_eq!(a.status(), StatusCode::NO_CONTENT);
    assert_eq!(b.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        get("").send().await.unwrap().json::<Value>().await.unwrap(),
        batch
    );
    let first_event = next_event(&h, before, run.0).await;
    assert_eq!(
        append(&node, run.0, claim, &json!([second, third]))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        append(&node, run.0, claim, &batch).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        get("?after=2")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([third])
    );
    assert_eq!(
        get("").send().await.unwrap().json::<Value>().await.unwrap(),
        json!([second, third])
    );
    let second_event = next_event(&h, first_event.seq, run.0).await;
    assert!(second_event.at > first_event.at);
    let progress: String = h.shared(async |tx| {
        Ok(tx.query_one("UPDATE goals.runs SET activity_at = now() - interval '6 minutes', state_at = now() - interval '7 minutes', activity_notified_at = now() - interval '5 minutes' WHERE run_id = $1 RETURNING line", &[&run.0]).await?.get(0))
    }).await;
    assert_eq!(progress, "4 tests passed and 0 failed.");
    next_event(&h, second_event.seq, run.0).await;
    let item = h
        .shared(async |tx| super::goals::item(tx, task.0, std::time::Duration::ZERO).await)
        .await;
    assert_eq!(
        serde_json::to_value(item).unwrap()["task"]["runs"][0]["line"],
        "4 tests passed and 0 failed, last activity 6 minutes ago."
    );
    let usage = json!([
        {"seq":4,"at":1800000002,"kind":"usage","data":{"model":"a","tokens":900}},
        {"seq":5,"at":1800000003,"kind":"usage","data":{"model":"a","tokens":1200}},
        {"seq":6,"at":1800000004,"kind":"usage","data":{"model":"b","tokens":0}}
    ]);
    assert_eq!(
        append(&node, run.0, claim, &usage).await.status(),
        StatusCode::NO_CONTENT
    );
    assert!(
        h.shared(async |tx| super::goals::run_waits(
            tx,
            run,
            super::goals::Claim(claim.parse().unwrap()),
            std::time::SystemTime::now(),
            super::goals::Wait::Unstarted("retry")
        )
        .await)
            .await
    );
    let resumed = node.poll(1, &[]).await;
    assert_eq!(resumed["run"]["activity_after"], 6);
    let progress: String = h
        .shared(async |tx| {
            Ok(tx
                .query_one("SELECT line FROM goals.runs WHERE run_id=$1", &[&run.0])
                .await?
                .get(0))
        })
        .await;
    assert_eq!(progress, "Working.");
    assert_eq!(resumed["run"]["activity_usage"], json!({"a":1200,"b":0}));
    assert_eq!(
        append(&node, run.0, claim, &batch).await.status(),
        StatusCode::CONFLICT
    );
    let command = json!({"seq":7,"at":1800000005,"kind":"command","data":{"command":"check","exit_code":0,"tail":["https://example.org/?access_token=synthetic-private-token"]}});
    let active = resumed["run"]["claim"].as_str().unwrap();
    assert_eq!(
        append(&node, run.0, active, &json!([usage[2]]))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        get("?after=6")
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        json!([])
    );
    assert_eq!(
        append(&node, run.0, active, &json!([command]))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let body = get("?after=6").send().await.unwrap().text().await.unwrap();
    assert!(body.contains("example.org") && !body.contains("synthetic-private-token"));
}

#[tokio::test]
async fn a_quiet_command_shows_only_the_current_wait() {
    use super::{AgentId, goals};
    use std::time::{Duration, SystemTime};

    let h = Harness::new("activity_wait").await;
    let (goal, task, run) = h.queue_one("Build", Default::default()).await;
    let node = h.scripted(&h.join("builder").await.1);
    let given = node.poll(1, &[]).await;
    let claim = given["run"]["claim"].as_str().unwrap();
    let line = async || {
        let item = h
            .shared(async |tx| goals::item(tx, task.0, Duration::ZERO).await)
            .await;
        serde_json::to_value(item).unwrap()["task"]["runs"][0]["line"].take()
    };
    let now: i64 = h.shared(async |tx| {
        Ok(tx.query_one("UPDATE goals.runs SET state_at = now() - interval '7 minutes' WHERE run_id = $1 RETURNING floor(extract(epoch FROM now()))::bigint", &[&run.0]).await?.get(0))
    }).await;
    let step = |seq, id: &str, phase: &str| {
        json!({"seq":seq,"at":now-360,"kind":"step",
        "data":{"id":id,"name":"bash","phase":phase,"intent":null,"failed":null}})
    };
    let send = async |row: Value| append(&node, run.0, claim, &json!([row])).await.status();
    let mut start = step(1, "build", "start");
    start["data"]["command_until"] = json!(now + 600);
    let mut invalid = start.clone();
    invalid["data"]["intent"] = json!("private build arguments");
    assert_eq!(send(invalid).await, StatusCode::BAD_REQUEST);
    let mut reversed = start.clone();
    reversed["seq"] = json!(2);
    assert_eq!(
        append(
            &node,
            run.0,
            claim,
            &json!([step(1, "build", "end"), reversed])
        )
        .await
        .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(send(start.clone()).await, StatusCode::NO_CONTENT);
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET activity_at = now() - interval '6 minutes' WHERE run_id = $1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    start["data"]["command_until"] = json!(now + 900);
    assert_eq!(send(start.clone()).await, StatusCode::NO_CONTENT);
    node.poll(0, &[(&run.0.to_string(), claim)]).await;
    let activity = node
        .client
        .get(format!(
            "{}/api/lina/runs/{}/activity",
            lina_node::base(&h.core),
            run.0
        ))
        .header("x-lina-token", server::TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let mut original = step(1, "build", "start");
    original["data"]["command_until"] = json!(now + 600);
    assert_eq!(activity, json!([original]));
    start["seq"] = json!(2);
    assert_eq!(send(start.clone()).await, StatusCode::BAD_REQUEST);
    assert_eq!(
        line().await,
        "Waiting for a long command to finish, last activity 6 minutes ago."
    );
    let todo = h
        .shared(async |tx| {
            goals::todo_open(
                tx,
                &AgentId::new("alpha"),
                goals::NewTodo {
                    goal: Some(goal),
                    task: Some(task),
                    what: "Continue?",
                    why: "Check the build",
                    recommend: "",
                    material: "",
                    once_key: None,
                    options: &[],
                    due: None,
                    judgement: true,
                    held: false,
                    opened_by: goals::OpenedBy::Agent,
                },
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(line().await, "Waiting for your answer.");
    h.shared(async |tx| goals::todo_close(tx, todo, None, goals::EndedBy::Core, None).await)
        .await;
    assert_eq!(send(step(2, "build", "end")).await, StatusCode::NO_CONTENT);
    start["seq"] = json!(3);
    assert_eq!(send(start.clone()).await, StatusCode::BAD_REQUEST);
    assert_eq!(line().await, "Finished a step.");
    start["data"]["id"] = json!("expired");
    start["data"]["command_until"] = json!(now);
    assert_eq!(send(start).await, StatusCode::NO_CONTENT);
    assert_eq!(line().await, "Finished a step.");
    assert_eq!(
        send(step(4, "plain", "start")).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(line().await, "Running a command.");
    let until = SystemTime::now() + Duration::from_secs(600);
    assert!(
        h.shared(async |tx| goals::run_waits(
            tx,
            run,
            goals::Claim(claim.parse().unwrap()),
            until,
            goals::Wait::Limit
        )
        .await)
            .await
    );
    assert_eq!(line().await, "Waiting for the usage limit to reset.");
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET limit_until = now(), not_before = now() WHERE run_id = $1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let resumed = node.poll(1, &[]).await;
    assert_eq!(resumed["run"]["activity_after"], 4);
    assert_eq!(line().await, "Working.");
    let active = resumed["run"]["claim"].as_str().unwrap();
    let mut rejected = step(5, "rejected", "end");
    rejected["data"]["failed"] = json!(true);
    assert_eq!(
        append(&node, run.0, active, &json!([rejected]))
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(line().await, "A command failed.");
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET state_at = now() - interval '7 minutes', activity_at = now() - interval '6 minutes' WHERE run_id = $1",
            &[&run.0],
        )
        .await?;
        Ok(())
    }).await;
    assert_eq!(
        line().await,
        "A command failed, last activity 6 minutes ago."
    );
}

#[tokio::test]
async fn a_command_deadline_refreshes_an_open_task_without_more_activity() {
    use std::time::Duration;

    let h = Harness::new("activity_deadline").await;
    let (_, task, run) = h.queue_one("Build", Default::default()).await;
    let node = h.scripted(&h.join("builder").await.1);
    let given = node.poll(1, &[]).await;
    let claim = given["run"]["claim"].as_str().unwrap();
    let line = async || {
        let item = h
            .shared(async |tx| super::goals::item(tx, task.0, Duration::ZERO).await)
            .await;
        serde_json::to_value(item).unwrap()["task"]["runs"][0]["line"].take()
    };
    let before = h.store.last_event().await.unwrap();
    let at: i64 = h
        .shared(async |tx| {
            Ok(tx
                .query_one("SELECT floor(extract(epoch FROM now()))::bigint", &[])
                .await?
                .get(0))
        })
        .await;
    let start = json!([{"seq":1,"at":at,"kind":"step","data":{"id":"build","name":"bash","phase":"start","intent":null,"failed":null,"command_until":at+6}}]);
    assert_eq!(
        append(&node, run.0, claim, &start).await.status(),
        StatusCode::NO_CONTENT
    );
    let first = next_event(&h, before, run.0).await;
    assert_eq!(line().await, "Waiting for a long command to finish.");
    let activity_at = async || {
        h.shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT activity_at FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .get::<_, std::time::SystemTime>(0))
        })
        .await
    };
    let last = activity_at().await;
    tokio::time::timeout(Duration::from_secs(20), next_event(&h, first.seq, run.0))
        .await
        .expect("expiry alone must refresh the task");
    assert_eq!(line().await, "Working.");
    assert_eq!(activity_at().await, last);
}

async fn next_event(h: &Harness, after: i64, run: Uuid) -> lina_core::store::EventRow {
    super::eventually("run activity did not reach the app", async || {
        h.store
            .events_after(after)
            .await
            .unwrap()
            .into_iter()
            .find(|row| row.source == "goals" && row.kind == "run" && row.id == run.to_string())
    })
    .await
}

#[tokio::test]
async fn runs_keep_separate_cursors_and_proof() {
    let h = Harness::new("activity_examples").await;
    let node = h.scripted(&h.join("reader").await.1);
    let mut results = Vec::new();
    for (title, example) in [
        ("Code", include_str!("../fixtures/activity/code.json")),
        ("Routing", include_str!("../fixtures/activity/routing.json")),
        (
            "Research",
            include_str!("../fixtures/activity/research.json"),
        ),
    ] {
        let (_, _, run) = h.queue_one(title, Default::default()).await;
        let given = node.poll(1, &[]).await;
        let claim = given["run"]["claim"].as_str().unwrap();
        let mut lines: Value = serde_json::from_str(example).unwrap();
        if title == "Routing" {
            let rows = lines.as_array().unwrap();
            let before_start = json!(&rows[..4]);
            assert_eq!(
                append(&node, run.0, claim, &before_start).await.status(),
                StatusCode::NO_CONTENT
            );
            let url = format!(
                "{}/api/lina/runs/{}/activity?after=3",
                lina_node::base(&h.core),
                run.0
            );
            let visible = node
                .client
                .get(url)
                .header("x-lina-token", server::TOKEN)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            assert_eq!(visible, json!([rows[3]]));
        }
        assert_eq!(
            append(&node, run.0, claim, &lines).await.status(),
            StatusCode::NO_CONTENT
        );
        if title == "Code" {
            lines.as_array_mut().unwrap().remove(1);
        }
        results.push((run, lines));
    }
    for (run, expected) in results {
        let url = format!(
            "{}/api/lina/runs/{}/activity",
            lina_node::base(&h.core),
            run.0
        );
        let rows = node
            .client
            .get(url)
            .header("x-lina-token", server::TOKEN)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(rows, expected);
    }
}

#[tokio::test]
async fn the_checked_pull_is_visible_before_review_and_survives_a_new_head() {
    use super::{AgentId, TaskKind, TaskOpts, goals};
    use goals::{Check, Checked, Claim, End, Opened, Verdict};
    let h = Harness::new("activity_pull").await;
    let node = h.scripted(&h.join("builder").await.1);
    let repo = "example/project";
    let (_, task, first) = h
        .queue_one(
            "Check code",
            TaskOpts {
                kind: TaskKind::Code {
                    repo: repo.into(),
                    base: None,
                },
                ..Default::default()
            },
        )
        .await;
    let branch = format!("lina/{}", task.0);
    let mut history = Vec::new();
    for (head, verdict, state) in [
        ("a".repeat(40), Verdict::Rejected, "rejected"),
        ("b".repeat(64), Verdict::Accepted, "accepted"),
    ] {
        let run = if history.is_empty() {
            first
        } else {
            h.queue_run(task, "Retry", None).await
        };
        let given = node.poll(1, &[]).await;
        let claim = given["run"]["claim"].as_str().unwrap();
        let mut end = json!([{"seq":1,"at":1800000000,"kind":"end","data":{
            "pull_request":format!("/forge/pulls/{}", Uuid::new_v4()), "branch":branch,
            "files":[],"pictures":[],"numbers":[]
        }}]);
        for _ in 0..2 {
            assert_eq!(
                append(&node, run.0, claim, &end).await.status(),
                StatusCode::NO_CONTENT
            );
        }
        let url = format!(
            "{}/api/lina/runs/{}/activity",
            lina_node::base(&h.core),
            run.0
        );
        let read = async |after: i64| {
            node.client
                .get(format!("{url}?after={after}"))
                .header("x-lina-token", server::TOKEN)
                .send()
                .await
                .unwrap()
                .json::<Value>()
                .await
                .unwrap()
        };
        end[0]["data"]["pull_request"] = Value::Null;
        assert_eq!(read(0).await, end);
        let link: String = h
            .shared(async |tx| {
                let report = End {
                    cause: "exit",
                    exit_code: Some(0),
                    result: None,
                    head: Some(&head),
                };
                assert!(goals::run_end(tx, run, Claim(claim.parse().unwrap()), report).await?);
                let opened = Opened {
                    repo,
                    branch: &branch,
                    base: "main",
                    base_tip: None,
                };
                let checks = [Checked {
                    name: "pushed".into(),
                    passed: true,
                    detail: None,
                }];
                let pending = Check::Unverified("Awaiting review");
                assert!(
                    !goals::pull_request_record(tx, run, &"f".repeat(40), opened, &checks, pending)
                        .await?
                );
                assert!(
                    goals::pull_request_record(tx, run, &head, opened, &checks, pending).await?
                );
                assert!(
                    !goals::pull_request_record(tx, run, &head, opened, &checks, Check::Proven)
                        .await?
                );
                Ok(tx
                    .query_one(
                        "SELECT pull_request FROM goals.runs WHERE run_id = $1",
                        &[&run.0],
                    )
                    .await?
                    .get(0))
            })
            .await;
        assert!(link.starts_with("/forge/pulls/"));
        end[0]["data"]["pull_request"] = json!(link);
        assert_eq!(h.run_state(run).await, "unverified");
        assert_eq!(read(0).await, end);
        assert_eq!(read(1).await, json!([]));
        assert!(
            h.shared(async |tx| goals::run_verdict(
                tx,
                run,
                &AgentId::new("alpha"),
                verdict,
                "Review complete"
            )
            .await)
                .await
        );
        assert_eq!(h.run_state(run).await, state);
        assert_eq!(read(0).await, end);
        history.push((url, end));
    }
    assert_eq!(history[0].1, history[1].1);
    let previous = node
        .client
        .get(&history[0].0)
        .header("x-lina-token", server::TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(previous, history[0].1);
}

#[tokio::test]
async fn an_expired_claim_cannot_add_activity_before_reassignment() {
    let h = Harness::new("activity_expired").await;
    let (_, _, run) = h.queue_one("Review", Default::default()).await;
    let node = h.scripted(&h.join("reader").await.1);
    let given = node.poll(1, &[]).await;
    let claim = given["run"]["claim"].as_str().unwrap();
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET lease_until = now() - interval '1 second' WHERE run_id = $1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let lines = json!([{"seq":1,"at":1800000000,"kind":"test","data":{"passed":1,"failed":0}}]);
    assert_eq!(
        append(&node, run.0, claim, &lines).await.status(),
        StatusCode::CONFLICT
    );
    let rows = node
        .client
        .get(format!(
            "{}/api/lina/runs/{}/activity",
            lina_node::base(&h.core),
            run.0
        ))
        .header("x-lina-token", server::TOKEN)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(rows, json!([]));
}

#[tokio::test]
async fn a_late_end_stays_in_its_own_run() {
    use super::goals;
    let h = Harness::new("activity_late_end").await;
    let node = h.scripted(&h.join("builder").await.1);
    let (_, _, first) = h.queue_one("First", Default::default()).await;
    let given = node.poll(1, &[]).await;
    let claim = given["run"]["claim"].as_str().unwrap();
    let other = h.scripted(&h.join("reader").await.1);
    let (_, _, second) = h.queue_one("Second", Default::default()).await;
    let next = other.poll(1, &[]).await;
    let next_claim = next["run"]["claim"].as_str().unwrap();
    let read = async |run: Uuid, after: i64| {
        node.client
            .get(format!(
                "{}/api/lina/runs/{run}/activity?after={after}",
                lina_node::base(&h.core)
            ))
            .header("x-lina-token", server::TOKEN)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let checked = |seq: i64| json!({"seq":seq,"at":1800000000 + seq,"kind":"test","data":{"passed":seq,"failed":0}});
    let before: Vec<Value> = (1..=94).map(checked).collect();
    assert_eq!(
        append(&node, first.0, claim, &json!(before)).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(read(first.0, 0).await, json!(before));

    let started = json!([checked(1)]);
    assert_eq!(
        append(&other, second.0, next_claim, &started)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let end = json!([{"seq":95,"at":1800000095,"kind":"end","data":{
        "pull_request":null,"branch":null,"files":["report.md"],"pictures":[],"numbers":[]
    }}]);
    assert_eq!(
        append(&node, first.0, claim, &end).await.status(),
        StatusCode::NO_CONTENT
    );
    h.shared(async |tx| {
        let report = goals::End {
            cause: "exit",
            exit_code: Some(0),
            result: None,
            head: None,
        };
        let held = goals::Claim(claim.parse().unwrap());
        assert!(goals::run_end(tx, first, held, report).await?);
        assert!(goals::run_check(tx, first, goals::Check::Proven).await?);
        Ok(())
    })
    .await;
    assert_eq!(read(first.0, 94).await, end);
    assert_eq!(read(first.0, 0).await.as_array().unwrap().len(), 95);
    assert_eq!(read(second.0, 0).await, started);
    assert_eq!(h.run_state(first).await, "proven");
    assert_eq!(h.run_state(second).await, "running");
}

#[tokio::test]
async fn a_run_note_receipt_alone_does_not_advance_activity_at() {
    let h = Harness::new("activity_note_receipt").await;
    let (_, _, run) = h.queue_one("Check", Default::default()).await;
    let node = h.scripted(&h.join("reader").await.1);
    let given = node.poll(1, &[]).await;
    let claim = given["run"]["claim"].as_str().unwrap();
    let step = json!([{"seq":1,"at":1800000000,"kind":"command","data":{"command":"ls","exit_code":0,"tail":[]}}]);
    assert_eq!(
        append(&node, run.0, claim, &step).await.status(),
        StatusCode::NO_CONTENT
    );
    let before: std::time::SystemTime = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT activity_at FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .get(0))
        })
        .await;
    assert_eq!(
        h.shared(async |tx| super::goals::run_note(tx, run, "Report progress.").await)
            .await,
        super::goals::Noted::Left
    );
    let notes = h
        .shared(async |tx| super::goals::run_notes_hand(tx, &[run.0]).await)
        .await;
    let note_id = notes[0].note_id.expect("handed note id");
    let receipt = json!([{
        "seq": 2,
        "at": 1800000010,
        "kind": "text",
        "data": {"message": format!("run_note:{note_id}"), "text": "taken"}
    }]);
    assert_eq!(
        append(&node, run.0, claim, &receipt).await.status(),
        StatusCode::NO_CONTENT
    );
    let (after, outcome): (std::time::SystemTime, String) = h
        .shared(async |tx| {
            let after = tx
                .query_one(
                    "SELECT activity_at FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .get(0);
            let outcome = tx
                .query_one(
                    "SELECT outcome FROM goals.run_notes WHERE note_id = $1",
                    &[&note_id],
                )
                .await?
                .get(0);
            Ok((after, outcome))
        })
        .await;
    assert_eq!(after, before);
    assert_eq!(outcome, "taken");
}
