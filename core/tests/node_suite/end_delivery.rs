use super::*;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use std::sync::{Arc, Mutex};
use std::time::Duration;

async fn send(node: &ScriptedRunner, run: RunId, body: &Value) -> reqwest::Response {
    node.client
        .post(format!("{}/runs/{}/end-report", node.base, run.0))
        .bearer_auth(&node.token)
        .header("x-lina-claim", body["claim"].as_str().unwrap())
        .json(body)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn durable_end_survives_lost_replies_expiry_and_restart() {
    let mut h = Harness::with_args("receipts", &["--lease", "90"]).await;
    let (_, token) = h.join("worker").await;
    let (_, other) = h.join("other").await;
    for checks in [false, true] {
        let node = h.scripted(&token);
        let (_, task, run) = h.queue_one("result", TaskOpts::default()).await;
        let given = node.poll(1, &[]).await;
        let marker = Uuid::new_v4().to_string();
        let body = json!({"claim":given["run"]["claim"],"checks":checks,"cause":"future_cause","exit_code":0,"checkpoint":{"journal":marker}});
        let digest = base16ct::lower::encode_string(&sha2::Sha256::digest(
            serde_json::to_vec(&body).unwrap(),
        ));
        let first = send(&node, run, &body).await;
        assert_eq!(first.status(), StatusCode::ACCEPTED);
        assert_eq!(first.headers()["x-lina-end-digest"], digest);
        let row = h
            .shared(async |tx| {
                Ok(tx
                    .query_one(
                        "SELECT state, payload, digest FROM goals.end_reports WHERE run_id=$1",
                        &[&run.0],
                    )
                    .await?)
            })
            .await;
        assert_eq!(row.get::<_, String>(0), "pending");
        assert!(
            !row.get::<_, Vec<u8>>(1)
                .windows(marker.len())
                .any(|w| w == marker.as_bytes())
        );
        assert_eq!(row.get::<_, String>(2), digest);
        let mut changed = body.clone();
        changed["exit_code"] = json!(5);
        assert_eq!(
            send(&node, run, &changed).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            send(&h.scripted(&other), run, &body).await.status(),
            StatusCode::CONFLICT
        );
        h.shared(async |tx| {
            tx.execute(
                "UPDATE goals.runs SET lease_until=now()-interval '2 days' WHERE run_id=$1",
                &[&run.0],
            )
            .await?;
            assert!(!goals::run_cancel_silent(tx, run, Duration::from_secs(1)).await?);
            Ok(())
        })
        .await;
        h.core.terminate();
        h.core = Core::start(&h.db, &h.magpie);
        let node = h.scripted(&token);
        let (a, b) = tokio::join!(send(&node, run, &body), send(&node, run, &body));
        for response in [a, b] {
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            assert_eq!(response.headers()["x-lina-end-digest"], digest);
            assert_eq!(response.headers()["x-lina-end-outcome"], "unknown");
        }
        let state = run_info(&h.store, run).await;
        assert_eq!(state.0, "unverified");
        assert_eq!(state.1, "end report: outcome unknown");
        assert!(state.3.is_none());
        h.shared(async |tx| {
            assert!(!goals::run_verdict(tx,run,&AgentId::new("alpha"),goals::Verdict::Accepted,"ok").await?);
            assert_eq!(tx.query_one("SELECT count(*) FROM goals.runs WHERE task_id=$1",&[&task.0]).await?.get::<_,i64>(0),1);
            assert_eq!(tx.query_one("SELECT count(*) FROM goals.end_reports WHERE run_id=$1 AND state='unknown' AND reason IS NOT NULL AND payload IS NOT NULL",&[&run.0]).await?.get::<_,i64>(0),1);
            Ok(())
        }).await;
    }
}

#[tokio::test]
async fn end_registration_separates_lease_recovery_from_explicit_stop() {
    let h = Harness::with_args("receipt_cancel", &["--lease", "90"]).await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    for checks in [false, true] {
        for stage in [true, false] {
            let (_, task, run) = h.queue_one("cancel", TaskOpts::default()).await;
            let given = node.poll(1, &[]).await;
            let body =
                json!({"claim":given["run"]["claim"],"checks":checks,"cause":"exit","exit_code":0});
            if stage {
                assert_eq!(send(&node, run, &body).await.status(), StatusCode::ACCEPTED);
            }
            h.shared(async |tx| {
                if stage {
                    assert!(goals::run_cancel(tx, run).await?);
                } else {
                    tx.execute(
                        "UPDATE goals.runs SET lease_until=now()-interval '2 days' WHERE run_id=$1",
                        &[&run.0],
                    )
                    .await?;
                    assert!(goals::run_cancel_silent(tx, run, Duration::from_secs(1)).await?);
                    assert!(!goals::run_cancel_silent(tx, run, Duration::from_secs(1)).await?);
                }
                let rows = tx
                    .query(
                        "SELECT run_id FROM goals.runs WHERE task_id=$1 AND run_id<>$2",
                        &[&task.0, &run.0],
                    )
                    .await?;
                assert_eq!(rows.len(), usize::from(!stage));
                Ok(())
            })
            .await;
            assert_eq!(send(&node, run, &body).await.status(), StatusCode::CONFLICT);
            assert_eq!(run_state(&h.store, run).await, "cancelled");
            if !stage {
                let next = node.poll(1, &[]).await;
                let id: Uuid = serde_json::from_value(next["run"]["run"].clone()).unwrap();
                h.shared(async |tx| goals::run_cancel(tx, RunId(id)).await)
                    .await;
            }
        }
    }
}
use sha2::Digest;

async fn expire_lease(h: &Harness, run: RunId) {
    h.shared(async |tx| {
        let sql =
            "UPDATE goals.runs SET lease_until=now()-interval '1 minute' WHERE run_id=$1 AND state='running'";
        assert_eq!(tx.execute(sql, &[&run.0]).await?, 1);
        Ok(())
    })
    .await;
}

/// Waits until a lease that no poll renews is over.
async fn lease_runs_out(h: &Harness, run: RunId) {
    eventually("the lease did not end", async || {
        h.shared(async |tx| {
            let sql = "SELECT lease_until < clock_timestamp() FROM goals.runs WHERE run_id=$1";
            Ok(tx.query_one(sql, &[&run.0]).await?.get::<_, bool>(0))
        })
        .await
        .then_some(())
    })
    .await;
}

async fn assert_stale(reply: reqwest::Response, what: &str) {
    assert_eq!(reply.status(), StatusCode::CONFLICT, "{what}");
    let refusal: Value = reply.json().await.unwrap();
    assert_eq!(refusal["error"]["code"], "stale_claim", "{what}");
}

#[tokio::test]
async fn an_expired_lease_takes_finished_work_only_while_its_claim_stands() {
    let h = Harness::new("end_after_lease").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let code = TaskKind::Code {
        repo: lina_node::origin(&h.scratch.0).to_str().unwrap().into(),
        base: None,
    };
    for (fate, kind, exit_code) in [
        ("held", TaskKind::Other { doer: None }, 0),
        ("cancelled", TaskKind::Other { doer: None }, 0),
        // These wait for a poll to renew the lease.
        ("failed", TaskKind::Other { doer: None }, 3),
        ("code", code, 0),
        // Last: the core queues another run for it.
        ("reassigned", TaskKind::Other { doer: None }, 0),
    ] {
        let opts = TaskOpts {
            kind,
            ..Default::default()
        };
        let (.., run) = h.queue_one(fate, opts).await;
        let given = node.poll(1, &[]).await;
        assert_eq!(given["run"]["run"], json!(run.0));
        let claim = given["run"]["claim"].as_str().unwrap();
        expire_lease(&h, run).await;
        let revoked = h
            .shared(async |tx| match fate {
                "cancelled" => goals::run_cancel(tx, run).await,
                "reassigned" => goals::run_cancel_silent(tx, run, Duration::from_secs(30)).await,
                _ => Ok(false),
            })
            .await;
        let upload = node
            .client
            .put(format!("{}/runs/{}/artifacts/notes.md", node.base, run.0))
            .bearer_auth(&token)
            .header("x-lina-claim", claim)
            .header("x-lina-sha256", goals::resume::hash(b"notes"))
            .body("notes")
            .send()
            .await
            .unwrap();
        let body = json!({"claim":claim,"checks":false,"cause":"exit","exit_code":exit_code});
        if revoked {
            assert_stale(upload, fate).await;
        } else {
            assert_eq!(upload.status(), StatusCode::NO_CONTENT, "{fate}");
        }
        if fate == "held" {
            assert_eq!(send(&node, run, &body).await.status(), StatusCode::ACCEPTED);
            let reply = send(&node, run, &body).await;
            assert_eq!(reply.headers()["x-lina-end-outcome"], "recorded");
            h.reaches(run, "unverified").await;
            continue;
        }
        assert_stale(send(&node, run, &body).await, fate).await;
        let state = if revoked { "cancelled" } else { "running" };
        assert_eq!(h.run_state(run).await, state, "{fate}");
        // A later poll renews a claim that stands, and only then the report counts.
        node.poll(0, &[(&run.0.to_string(), claim)]).await;
        let reply = send(&node, run, &body).await;
        if revoked {
            assert_stale(reply, fate).await;
            assert_eq!(h.run_state(run).await, "cancelled", "{fate}");
        } else {
            assert_eq!(reply.status(), StatusCode::ACCEPTED, "{fate}");
        }
    }
}

/// At the limit no other run replaces a lost one, so a refused report would lose the work for good.
#[tokio::test]
async fn finished_work_counts_after_the_lease_at_the_run_limit() {
    let h = Harness::new("late_at_limit").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let (goal, task, run) = h.queue_one("limit", TaskOpts::default()).await;
    let given = node.poll(1, &[]).await;
    assert_eq!(given["run"]["run"], json!(run.0));
    let (own, connection) = tokio_postgres::connect(&h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let earlier = own
        .execute(
            "WITH t AS (INSERT INTO goals.tasks (task_id, goal_id, n, title, done_when, kind, brief, tool, state, state_why)
                 VALUES (gen_random_uuid(), $1, 99, 'Earlier', 'Checked', 'other', 'Earlier work', 'claude', 'dropped', 'Not needed')
                 RETURNING task_id)
             INSERT INTO goals.runs (run_id, task_id, attempt, brief, started_by, state, state_at)
             SELECT gen_random_uuid(), task_id, i, 'Earlier work', 'plan', 'cancelled', now()
             FROM t, generate_series(1, 39) AS i",
            &[&goal.0],
        )
        .await
        .unwrap();
    assert_eq!(earlier, 39);
    expire_lease(&h, run).await;
    let body = json!({"claim":given["run"]["claim"],"checks":false,"cause":"exit","exit_code":0,"result":"result: done\nstands: Written.\nnext: Read.\n"});
    // As a node does: the first request registers the report, the second one records it.
    assert_eq!(send(&node, run, &body).await.status(), StatusCode::ACCEPTED);
    let reply = send(&node, run, &body).await;
    assert_eq!(reply.headers()["x-lina-end-outcome"], "recorded");
    h.reaches(run, "unverified").await;
    let runs: i64 = own
        .query_one(
            "SELECT count(*) FROM goals.runs WHERE task_id = $1",
            &[&task.0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(runs, 1);
}

#[tokio::test]
async fn a_late_hand_back_takes_the_branch_only_at_the_persons_commit() {
    let h = Harness::new("late_hand_back").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let kind = TaskKind::Code {
        repo: lina_node::origin(&h.scratch.0).to_str().unwrap().into(),
        base: None,
    };
    let (_, task, _) = h
        .queue_one(
            "code",
            TaskOpts {
                kind,
                ..Default::default()
            },
        )
        .await;
    let theirs = "b".repeat(40);
    h.shared(async |tx| {
        assert_eq!(
            goals::branch_take_over(tx, task).await?,
            goals::Moved::Moved
        );
        assert_eq!(
            goals::branch_hand_back(tx, task, &theirs).await?,
            goals::Moved::Moved
        );
        Ok(())
    })
    .await;
    let given = node.poll(1, &[]).await;
    let run = RunId(serde_json::from_value(given["run"]["run"].clone()).unwrap());
    expire_lease(&h, run).await;
    for (head, status, holder) in [
        ("a".repeat(40), StatusCode::CONFLICT, "owner"),
        (theirs, StatusCode::NO_CONTENT, "run"),
    ] {
        let reply = node
            .client
            .post(format!("{}/runs/{}/push", node.base, run.0))
            .bearer_auth(&token)
            .json(&json!({"claim":given["run"]["claim"],"head":head}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), status, "{head}");
        let held: String = h
            .shared(async |tx| {
                let sql = "SELECT branch_holder FROM goals.tasks WHERE task_id=$1";
                Ok(tx.query_one(sql, &[&task.0]).await?.get(0))
            })
            .await;
        assert_eq!(held, holder);
    }
}

/// Stands between a node and the core, and answers 502 to every path that contains one of the fragments in `refused`.
#[derive(Clone)]
struct Relay {
    core: String,
    client: reqwest::Client,
    refused: Arc<Mutex<&'static [&'static str]>>,
    /// The last part of each path asked for, and the status the node got.
    seen: Arc<Mutex<Vec<(String, StatusCode)>>>,
}

impl Relay {
    async fn start(core: &Core) -> (Self, String) {
        let relay = Self {
            core: lina_node::base(core).to_owned(),
            client: lina_core::http_client::new(),
            refused: Arc::default(),
            seen: Arc::default(),
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = axum::Router::new()
            .fallback(relayed)
            .with_state(relay.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        (relay, url)
    }

    fn refuse(&self, paths: &'static [&'static str]) {
        *self.refused.lock().unwrap() = paths;
    }

    async fn answered(&self, name: &str, status: StatusCode) {
        eventually("the node did not get that answer", async || {
            let seen = self.seen.lock().unwrap();
            seen.iter()
                .any(|(n, s)| n == name && *s == status)
                .then_some(())
        })
        .await;
    }
}

async fn relayed(
    State(relay): State<Relay>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, HeaderMap, Bytes) {
    let path = uri.path();
    let refused = *relay.refused.lock().unwrap();
    let answer = if refused.iter().any(|part| path.contains(part)) {
        (StatusCode::BAD_GATEWAY, HeaderMap::new(), Bytes::new())
    } else {
        let request = relay
            .client
            .request(method, format!("{}{uri}", relay.core))
            .headers(headers)
            .body(body);
        let mut reply = request.send().await.unwrap();
        let (status, headers) = (reply.status(), std::mem::take(reply.headers_mut()));
        (status, headers, reply.bytes().await.unwrap())
    };
    let name = path.rsplit('/').next().unwrap().to_owned();
    if name != "poll" && !answer.0.is_success() {
        eprintln!("relay: {name} got {}", answer.0);
    }
    relay.seen.lock().unwrap().push((name, answer.0));
    answer
}

#[tokio::test]
async fn a_node_keeps_an_end_refused_after_the_lease_until_the_core_takes_it_or_stops_the_run() {
    let brief = "echo once >> work-count; until test -f proceed; do sleep 0.1; done; exit 3";
    for cancelled in [false, true] {
        let h = Harness::new(if cancelled { "late_stop" } else { "late_kept" }).await;
        let (_, token) = h.join("worker").await;
        let opts = TaskOpts {
            brief,
            ..Default::default()
        };
        let (_, task, run) = h.queue_one("work", opts).await;
        let (relay, url) = Relay::start(&h.core).await;
        let _runner = lina_node::Runner::start_at(&h.dir("worker"), &url, &token, 1, &h.bin, &[]);
        let work = h.task_dir("worker", task).join("work");
        eventually("worker did not start", async || {
            work.join("work-count").is_file().then_some(())
        })
        .await;
        // Without polls the lease ends, and the node reports before it polls again.
        relay.refuse(&["/poll"]);
        relay.answered("poll", StatusCode::BAD_GATEWAY).await;
        expire_lease(&h, run).await;
        fs::write(work.join("proceed"), b"").unwrap();
        relay.answered("end-report", StatusCode::CONFLICT).await;
        if cancelled {
            assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
        }
        relay.refuse(&[]);
        let saved = h.dir("worker").join("end-reports");
        eventually("the node kept the report", async || {
            let mut names = fs::read_dir(&saved)
                .unwrap()
                .map(|e| e.unwrap().file_name());
            names
                .all(|n| n.as_encoded_bytes().starts_with(b"."))
                .then_some(())
        })
        .await;
        let state = if cancelled { "cancelled" } else { "unverified" };
        h.reaches(run, state).await;
        assert_eq!(
            fs::read_to_string(work.join("work-count")).unwrap(),
            "once\n"
        );
    }
}

/// The node stands still past its lease, as after a sleep of its machine, and hands the work in before its next poll.
#[tokio::test]
async fn a_node_frozen_past_its_lease_hands_in_the_work_with_its_files() {
    use rustix::process::{Pid, Signal, kill_process};
    for (name, code, exit, refused_first) in [
        ("frozen_done", false, 0, false),
        ("frozen_failed", false, 3, true),
        ("frozen_code", true, 0, true),
    ] {
        let h = Harness::with_args(name, &["--lease", LEASE]).await;
        let (_, token) = h.join("worker").await;
        let kind = if code {
            TaskKind::Code {
                repo: lina_node::origin(&h.scratch.0).to_str().unwrap().into(),
                base: None,
            }
        } else {
            TaskKind::Other { doer: None }
        };
        let commit = if code {
            "git add notes.md; git commit -qm done;"
        } else {
            ""
        };
        let brief = format!(
            "echo once >> ../work-count; until test -f ../proceed; do sleep 0.1; done; echo notes > notes.md; {commit} printf 'result: done\\nstands: It is written.\\nnext: Read it.\\nartifacts: notes.md\\n\\nSee it.\\n' > RESULT.md; echo > ../ended; exit {exit}"
        );
        let opts = TaskOpts {
            kind,
            brief: &brief,
            ..Default::default()
        };
        let (_, task, run) = h.queue_one("work", opts).await;
        let (relay, url) = Relay::start(&h.core).await;
        let runner = lina_node::Runner::start_at(&h.dir("worker"), &url, &token, 1, &h.bin, &[]);
        let folder = h.task_dir("worker", task);
        eventually("worker did not start", async || {
            folder.join("work-count").is_file().then_some(())
        })
        .await;
        let node = Pid::from_raw(i32::try_from(runner.pid()).unwrap()).unwrap();
        kill_process(node, Signal::STOP).unwrap();
        fs::write(folder.join("proceed"), b"").unwrap();
        lease_runs_out(&h, run).await;
        eventually("the tool did not end", async || {
            folder.join("ended").is_file().then_some(())
        })
        .await;
        // The node can poll first when it goes on, which renews the lease and hides the fault.
        relay.refuse(&["/poll"]);
        kill_process(node, Signal::CONT).unwrap();
        let first = if refused_first {
            StatusCode::CONFLICT
        } else {
            StatusCode::ACCEPTED
        };
        relay.answered("end-report", first).await;
        relay.refuse(&[]);
        let (_, exit_code, result, head) = h.reaches(run, "unverified").await;
        assert_eq!(exit_code, Some(exit), "{name}");
        assert!(result.unwrap().contains("It is written."), "{name}");
        assert_eq!(head.is_some(), code, "{name}");
        let kept: (i64, i64) = h
            .shared(async |tx| {
                let sql = "SELECT (SELECT count(*) FROM goals.artifacts WHERE run_id=$1 AND name='notes.md'),
                    (SELECT count(*) FROM goals.runs WHERE task_id=$2)";
                let row = tx.query_one(sql, &[&run.0, &task.0]).await?;
                Ok((row.get(0), row.get(1)))
            })
            .await;
        assert_eq!(kept, (1, 1), "{name}: the file, and no second run");
        assert_eq!(
            fs::read_to_string(folder.join("work-count")).unwrap(),
            "once\n"
        );
    }
}

const COMMITS: &str = "echo once >> work-count; until test -f proceed; do sleep 0.1; done; rm proceed; printf 'result: done\\nstands: It is written.\\nnext: Read it.\\n' > RESULT.md; git add work-count; git commit -qm done";

/// A real node behind a relay, with a code run at work until `proceed` is written to the returned folder.
async fn committing(h: &Harness) -> (Relay, lina_node::Runner, TaskId, RunId, PathBuf) {
    let (_, token) = h.join("worker").await;
    let opts = TaskOpts {
        kind: TaskKind::Code {
            repo: lina_node::origin(&h.scratch.0).to_str().unwrap().into(),
            base: None,
        },
        brief: COMMITS,
        ..Default::default()
    };
    let (_, task, run) = h.queue_one("work", opts).await;
    let (relay, url) = Relay::start(&h.core).await;
    let runner = lina_node::Runner::start_at(&h.dir("worker"), &url, &token, 1, &h.bin, &[]);
    let work = h.task_dir("worker", task).join("work");
    eventually("worker did not start", async || {
        work.join("work-count").is_file().then_some(())
    })
    .await;
    (relay, runner, task, run, work)
}

#[tokio::test]
async fn a_commit_made_while_the_core_is_away_is_pushed_before_the_run_is_reported() {
    // The lease is short and runs out through failed polls, which the node repeats soon. After a poll that went well it
    // waits a third of the lease, so a lease ended in the store would be renewed only then.
    let h = Harness::with_args("away_push", &["--lease", LEASE]).await;
    let (relay, _runner, task, run, work) = committing(&h).await;
    relay.refuse(&["/"]);
    fs::write(work.join("proceed"), b"").unwrap();
    relay.answered("push", StatusCode::BAD_GATEWAY).await;
    lease_runs_out(&h, run).await;
    // No poll renews the lease before the core answered that the run still holds its branch, so that question always
    // meets a lease that is over. A poll may renew it before the push that follows.
    relay.refuse(&["/poll"]);
    relay.answered("push", StatusCode::NO_CONTENT).await;
    relay.refuse(&[]);
    let (.., head) = h.reaches(run, "unverified").await;
    let branch = format!("lina/{}", task.0);
    let pushed = lina_node::tip(&h.scratch.0.join("origin.git"), &branch);
    assert!(head.is_some() && head == pushed, "{head:?} {pushed:?}");
    assert_eq!(
        fs::read_to_string(work.join("work-count")).unwrap(),
        "once\n"
    );
}

/// A node without a network reaches neither the core nor origin.
#[tokio::test]
async fn a_commit_made_while_core_and_origin_are_away_is_pushed_before_the_run_is_reported() {
    let h = Harness::new("offline_push").await;
    let (relay, _runner, task, run, work) = committing(&h).await;
    let origin = h.scratch.0.join("origin.git");
    let away = h.scratch.0.join("origin.away");
    relay.refuse(&["/"]);
    fs::rename(&origin, &away).unwrap();
    fs::write(work.join("proceed"), b"").unwrap();
    // The node asks to push again, or it gave the push up and reports the end.
    eventually(
        "the node did not ask the core after the tool ended",
        async || {
            let seen = relay.seen.lock().unwrap();
            seen.iter()
                .any(|(n, s)| (n == "push" || n == "end-report") && *s == StatusCode::BAD_GATEWAY)
                .then_some(())
        },
    )
    .await;
    fs::rename(&away, &origin).unwrap();
    relay.refuse(&[]);
    let (.., head) = h.reaches(run, "unverified").await;
    let pushed = lina_node::tip(&origin, &format!("lina/{}", task.0));
    assert!(head.is_some() && head == pushed, "{head:?} {pushed:?}");
}

/// The commit an earlier run left on the branch is no work of the next run.
#[tokio::test]
async fn a_run_that_pushes_nothing_is_not_taken_for_the_run_before_it() {
    let h = Harness::new("nothing_pushed").await;
    let (_, token) = h.join("worker").await;
    let opts = TaskOpts {
        kind: TaskKind::Code {
            repo: lina_node::origin(&h.scratch.0).to_str().unwrap().into(),
            base: None,
        },
        brief: "echo one > one; git add one; git commit -qm one; exit 3",
        ..Default::default()
    };
    let (_, task, first) = h.queue_one("work", opts).await;
    let _runner = h.runner("worker", &token, 1, &[]);
    let (.., head) = h.reaches(first, "rejected").await;
    let pushed = lina_node::tip(&h.scratch.0.join("origin.git"), &format!("lina/{}", task.0));
    assert!(head.is_some() && head == pushed, "{head:?} {pushed:?}");

    let brief = "printf 'result: done\\nstands: It is written.\\nnext: Read it.\\n' > RESULT.md";
    let second = h.queue_run(task, brief, None).await;
    let (cause, exit_code, _, head) = h.reaches(second, "rejected").await;
    assert_eq!(
        (cause.as_str(), exit_code, head),
        ("exit: no branch head was pushed", Some(0), None)
    );
}

#[tokio::test]
async fn a_stop_ends_the_wait_for_the_last_push() {
    let h = Harness::new("stop_last_push").await;
    let (relay, _runner, task, run, work) = committing(&h).await;
    relay.refuse(&["/push"]);
    fs::write(work.join("proceed"), b"").unwrap();
    relay.answered("push", StatusCode::BAD_GATEWAY).await;
    assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
    eventually("the node did not end the run", async || {
        h.shared(async |tx| {
            let sql = "SELECT exit_confirmed FROM goals.runs WHERE run_id=$1";
            Ok(tx
                .query_one(sql, &[&run.0])
                .await?
                .get::<_, Option<bool>>(0))
        })
        .await
        .filter(|confirmed| *confirmed)
    })
    .await;
    let seen = relay.seen.lock().unwrap().clone();
    assert!(!seen.iter().any(|(n, _)| n == "end-report"), "{seen:?}");
    let branch = format!("lina/{}", task.0);
    let pushed = lina_node::tip(&h.scratch.0.join("origin.git"), &branch);
    assert_eq!(pushed, None);
}

#[tokio::test]
async fn a_restarted_node_delivers_its_saved_end_after_the_lease_expired() {
    let mut h = Harness::new("saved_end_after_lease").await;
    let (_, token) = h.join("worker").await;
    let brief = "echo once >> work-count; until test -f proceed; do sleep 0.1; done";
    let (_, task, run) = h
        .queue_one(
            "work",
            TaskOpts {
                brief,
                ..Default::default()
            },
        )
        .await;
    let mut runner = h.runner("slot", &token, 1, &[]);
    let work = h.task_dir("slot", task).join("work");
    eventually("worker did not start", async || {
        work.join("work-count").is_file().then_some(())
    })
    .await;
    let claim: Uuid = h
        .shared(async |tx| {
            let sql = "SELECT claim FROM goals.runs WHERE run_id=$1";
            Ok(tx.query_one(sql, &[&run.0]).await?.get(0))
        })
        .await;
    let saved = h.dir("slot").join("end-reports").join(format!(
        "{}.{}.{}",
        run.0,
        task.0,
        goals::resume::hash(claim.as_bytes())
    ));
    h.core.terminate();
    fs::write(work.join("proceed"), b"").unwrap();
    eventually("the end was not saved", async || {
        saved.is_file().then_some(())
    })
    .await;
    runner.kill();
    expire_lease(&h, run).await;
    h.core = Core::start(&h.db, &h.magpie);
    let _runner = h.runner("slot", &token, 1, &[]);
    eventually("the saved end was not settled", async || {
        (!saved.exists()).then_some(())
    })
    .await;
    let (recorded, runs): (i64, i64) = h
        .shared(async |tx| {
            let sql = "SELECT (SELECT count(*) FROM goals.end_reports WHERE run_id=$1 AND state='recorded'), (SELECT count(*) FROM goals.runs WHERE task_id=$2)";
            let row = tx.query_one(sql, &[&run.0, &task.0]).await?;
            Ok((row.get(0), row.get(1)))
        })
        .await;
    assert_eq!(
        (recorded, runs),
        (1, 1),
        "the node dropped its saved end unrecorded"
    );
    assert_eq!(
        fs::read_to_string(work.join("work-count")).unwrap(),
        "once\n"
    );
}

#[tokio::test]
async fn worker_recovers_exact_bytes_after_either_reply_is_lost() {
    for (checks, stage, name) in [
        (false, true, "plainstage"),
        (true, true, "checkstage"),
        (false, false, "plainfinal"),
        (true, false, "checkfinal"),
    ] {
        let mut h = Harness::with_args(name, &["--lease", "90"]).await;
        let (_, token) = h.join("test").await;
        let gate = h.gate().await;
        gate.open();
        let lost = gate.lose_reply(if stage { "/end-report" } else { "/end" });
        let brief = if checks {
            "echo once >> work-count; printf 'test:\\n\\t@echo checked >> check-count\\n\\t@echo ok\\n' > Makefile; printf 'result: done\\nstands: It is written.\\nnext: Read it.\\n' > RESULT.md"
        } else {
            "echo once >> work-count"
        };
        // Leave room on loaded macOS CI runners for both make test and the restart before deadline.
        let condition = r#"{"command":{"argv":["make","test"],"timeout_secs":45,"stdout":"ok"}}"#;
        let (_, task, run) = h
            .queue_one(
                "work",
                TaskOpts {
                    brief,
                    done_when: if checks { condition } else { "done" },
                    ..Default::default()
                },
            )
            .await;
        let root = h.dir("slot");
        let mut runner = lina_node::Runner::start_at(&root, &gate.base, &token, 1, &h.bin, &[]);
        let received = tokio::time::timeout(Duration::from_secs(60), lost).await;
        if !matches!(received, Ok(Ok(()))) {
            let state = h
                .shared(async |tx| {
                    let run_row = tx
                        .query_one(
                            "SELECT state, cause, start_accepted, exit_code FROM goals.runs WHERE run_id=$1",
                            &[&run.0],
                        )
                        .await?;
                    let report = tx
                        .query_opt(
                            "SELECT state, reason FROM goals.end_reports WHERE run_id=$1",
                            &[&run.0],
                        )
                        .await?
                        .map(|r| (r.get::<_, String>(0), r.get::<_, Option<String>>(1)));
                    let obs = tx
                        .query_opt(
                            "SELECT observation FROM goals.run_checks WHERE run_id=$1",
                            &[&run.0],
                        )
                        .await?
                        .map(|r| r.get::<_, Option<Value>>(0));
                    Ok((
                        run_row.get::<_, String>(0),
                        run_row.get::<_, Option<String>>(1),
                        run_row.get::<_, bool>(2),
                        run_row.get::<_, Option<i32>>(3),
                        report,
                        obs,
                    ))
                })
                .await;
            let log =
                fs::read_to_string(h.task_dir("slot", task).join("log.txt")).unwrap_or_default();
            panic!("lost reply did not fire for {name}: {received:?}; run={state:?}; log={log}");
        }
        runner.kill();
        let before=h.shared(async |tx| Ok(tx.query_one("SELECT node_id,claim,digest,state,payload FROM goals.end_reports WHERE run_id=$1",&[&run.0]).await?)).await;
        let claim = goals::resume::hash(before.get::<_, Uuid>(1).as_bytes());
        let name_on_disk = format!("{}.{}.{claim}", run.0, task.0);
        let dir = root.join("end-reports");
        let pending = dir.join(&name_on_disk);
        let key = goals::delivery::Key::open(&dir).unwrap();
        let original = key
            .read(&name_on_disk, &fs::read(&pending).unwrap())
            .unwrap();
        let digest = goals::resume::hash(&original);
        let envelope: Value = serde_json::from_slice(&original).unwrap();
        assert_eq!(envelope["checks"], checks);
        assert!(before.get::<_, String>(2) == digest);
        if stage {
            assert_eq!(before.get::<_, String>(3), "pending");
            let binding = format!(
                "{}:{}:{}:{}",
                run.0,
                before.get::<_, Uuid>(0),
                before.get::<_, Uuid>(1),
                digest
            );
            let key = goals::delivery::Key::open(&h.core.home).unwrap();
            assert!(key.read(&binding, before.get(4)).unwrap() == original);
        } else {
            assert_eq!(before.get::<_, String>(3), "recorded");
        }
        h.core.terminate();
        h.core = Core::start(&h.db, &h.magpie);
        let _runner = h.runner("slot", &token, 1, &[]);
        eventually("receipt was not confirmed", async || {
            (!pending.exists()).then_some(())
        })
        .await;
        let work = h.task_dir("slot", task).join("work");
        let observation = if checks {
            Some(
                eventually("check was not observed", async || {
                    h.shared(async |tx| {
                        Ok(tx
                            .query_opt(
                                "SELECT observation FROM goals.run_checks WHERE run_id=$1 AND observation IS NOT NULL",
                                &[&run.0],
                            )
                            .await?
                            .map(|r| r.get::<_, Value>(0)))
                    })
                    .await
                })
                .await,
            )
        } else {
            None
        };
        assert_eq!(
            fs::read_to_string(work.join("work-count")).unwrap(),
            "once\n"
        );
        if checks {
            let log_path = h.task_dir("slot", task).join("log.txt");
            let count = fs::read_to_string(work.join("check-count")).unwrap_or_else(|err| {
                let log = fs::read_to_string(&log_path).unwrap_or_default();
                panic!(
                    "missing check-count ({err}) for {name}; observation={observation:?}; log={log}"
                );
            });
            assert!(
                count == "checked\n",
                "unexpected check-count for {name}: got {count:?}, expected \"checked\\n\"; observation={observation:?}; log={}",
                fs::read_to_string(&log_path).unwrap_or_default()
            );
        } else {
            assert!(!work.join("check-count").exists());
        }
        let counts=h.shared(async |tx| Ok(tx.query_one("SELECT (SELECT count(*) FROM goals.runs WHERE task_id=$1), (SELECT count(*) FROM goals.end_reports WHERE run_id=$2 AND digest=$3 AND state='recorded' AND payload IS NULL), (SELECT count(*) FROM goals.run_checks WHERE run_id=$2)",&[&task.0,&run.0,&digest]).await?)).await;
        assert_eq!(
            (
                counts.get::<_, i64>(0),
                counts.get::<_, i64>(1),
                counts.get::<_, i64>(2)
            ),
            (1, 1, i64::from(checks))
        );
        println!(
            "delivery checks={checks} stage_loss={stage} bytes_match=true runs=1 receipts=1 observations={} duplicates=0",
            i64::from(checks)
        );
    }
}

#[tokio::test]
async fn registered_sample_and_receipt_rollback_together() {
    let h = Harness::with_args("delivery_sample", &["--lease", "90"]).await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let (_, _, run) = h.queue_one("usage", TaskOpts::default()).await;
    let claim = node.poll(1, &[]).await["run"]["claim"].clone();
    let mut body = json!({"claim":claim,"cause":"exit","checks":false,"exit_code":0,"result":null,"head":null,"resources":{"class_key":"make test","peak_anon_mib":123,"cpu_secs":1.0,"wall_secs":4.25}});
    let (owner, conn) = tokio_postgres::connect(&h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    owner
        .batch_execute("REVOKE INSERT ON goals.end_reports FROM lina_app")
        .await
        .unwrap();
    assert_eq!(
        send(&node, run, &body).await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(
        owner
            .query_opt("SELECT 1 FROM goals.end_reports WHERE run_id=$1", &[&run.0])
            .await
            .unwrap()
            .is_none()
    );
    owner.batch_execute("GRANT INSERT ON goals.end_reports TO lina_app; REVOKE INSERT ON goals.run_usage FROM lina_app").await.unwrap();
    assert_eq!(send(&node, run, &body).await.status(), StatusCode::ACCEPTED);
    assert_eq!(
        send(&node, run, &body).await.status(),
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert_eq!(h.run_state(run).await, "running");
    assert!(owner.query_opt("SELECT 1 FROM goals.end_reports WHERE run_id=$1 AND state='pending' AND payload IS NOT NULL",&[&run.0]).await.unwrap().is_some());
    owner
        .batch_execute("GRANT INSERT ON goals.run_usage TO lina_app")
        .await
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            send(&node, run, &body).await.status(),
            StatusCode::NO_CONTENT
        );
    }
    body["resources"]["peak_anon_mib"] = json!(9876);
    assert_eq!(send(&node, run, &body).await.status(), StatusCode::CONFLICT);
    assert_eq!(
        owner
            .query_one(
                "SELECT peak_anon_mib FROM goals.run_usage WHERE run_id=$1",
                &[&run.0]
            )
            .await
            .unwrap()
            .get::<_, i32>(0),
        123
    );
}

#[tokio::test]
async fn only_unregistered_work_is_reassigned_after_the_hold() {
    for checks in [false, true] {
        let name = if checks {
            "quiet_checked"
        } else {
            "quiet_plain"
        };
        let mut h = Harness::with_args(name, &["--lease", "90"]).await;
        let (id, token) = h.join("quiet").await;
        let node = h.scripted(&token);
        let mut cases = Vec::new();
        for stage in [true, false] {
            let (_, task, run) = h.queue_one("work", TaskOpts::default()).await;
            let given = node.poll(1, &[]).await;
            assert_eq!(given["run"]["run"], json!(run.0));
            let body = json!({"claim":given["run"]["claim"],"checks":checks,"cause":"future_cause","exit_code":0});
            if stage {
                assert_eq!(send(&node, run, &body).await.status(), StatusCode::ACCEPTED);
            }
            cases.push((run, task, body, stage));
        }
        h.core.terminate();
        h.shared(async |tx| {
            tx.execute("UPDATE public.nodes SET seen_at=now()-interval '2000 seconds' WHERE node_id=$1",&[&id.0]).await?;
            tx.execute("UPDATE goals.runs SET state_at=now()-interval '3 hours',lease_until=now()-interval '2000 seconds' WHERE node_id=$1",&[&id.0]).await?;
            goals::runs_recover_quiet(tx,SystemTime::now(),Duration::from_secs(1800)).await?;
            goals::runs_recover_quiet(tx,SystemTime::now(),Duration::from_secs(1800)).await?;
            tx.execute("UPDATE goals.end_reports SET registered_at=now()-interval '120 seconds' WHERE node_id=$1",&[&id.0]).await?;
            Ok(())
        }).await;
        assert_eq!(h.run_state(cases[0].0).await, "running");
        assert_eq!(h.run_state(cases[1].0).await, "cancelled");
        let home = h.core.home.clone();
        let restarted = Core::launch(
            &h.db,
            &h.magpie,
            &[("LINA_HOME", home.to_str().unwrap())],
            server::GOAL_DRIVER_ON,
        );
        let node = ScriptedRunner::of(&restarted, &token);
        h.reaches(cases[0].0, "unverified").await;
        for (run, task, body, stage) in cases {
            let response = send(&node, run, &body).await;
            if stage {
                assert_eq!(response.status(), StatusCode::NO_CONTENT);
                assert_eq!(response.headers()["x-lina-end-outcome"], "unknown");
                assert!(
                    response.headers()["x-lina-end-digest"]
                        == goals::resume::hash(&serde_json::to_vec(&body).unwrap())
                );
            } else {
                assert_eq!(response.status(), StatusCode::CONFLICT);
            }
            let count = h
                .shared(async |tx| {
                    Ok(tx
                        .query_one(
                            "SELECT count(*) FROM goals.runs WHERE task_id=$1 AND run_id<>$2",
                            &[&task.0, &run.0],
                        )
                        .await?
                        .get::<_, i64>(0))
                })
                .await;
            assert_eq!(count, i64::from(!stage));
            println!(
                "hold checks={checks} registered={stage} replacements={count} duplicate_followups=0"
            );
        }
    }
}

#[tokio::test]
async fn only_an_approved_claim_can_register_and_replay_an_end() {
    let h = Harness::with_args("approved_end", &["--lease", "90"]).await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let poll = async |body: Value| {
        node.client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let (_, task, run) = h.queue_one("approval", TaskOpts::default()).await;
    let offer = poll(json!({"build":lina_core::VERSION,"room":1,"claims":[],"facts":super::facts(),"tools":["claude"]})).await;
    let p = &offer["prepare"];
    assert_eq!(p["run"], json!(run.0));
    assert!(p.get("supports_end_report").is_none());
    let mut body = json!({"claim":p["claim"],"cause":"exit","exit_code":0,"checks":false});
    assert_eq!(send(&node, run, &body).await.status(), StatusCode::CONFLICT);
    poll(json!({"release":{"run":p["run"],"claim":p["claim"]}})).await;
    assert_eq!(h.run_state(run).await, "queued");
    assert_eq!(send(&node, run, &body).await.status(), StatusCode::CONFLICT);
    let answer = node.poll(1, &[]).await;
    let given = &answer["run"];
    assert_eq!(given["run"], p["run"]);
    assert_ne!(given["claim"], p["claim"]);
    assert_eq!(given["supports_end_report"], true);
    assert_eq!(send(&node, run, &body).await.status(), StatusCode::CONFLICT);
    body["claim"] = given["claim"].clone();
    assert_eq!(send(&node, run, &body).await.status(), StatusCode::ACCEPTED);
    for _ in 0..2 {
        let reply = send(&node, run, &body).await;
        assert_eq!(reply.status(), StatusCode::NO_CONTENT);
        assert_eq!(reply.headers()["x-lina-end-outcome"], "recorded");
    }
    h.shared(async |tx| {
        let row=tx.query_one("SELECT NOT start_accepted AND claim IS NULL, (SELECT count(*) FROM goals.end_reports WHERE run_id=$1), (SELECT count(*) FROM goals.runs WHERE task_id=$2) FROM goals.runs WHERE run_id=$1",&[&run.0,&task.0]).await?;
        assert!(row.get::<_,bool>(0));
        assert_eq!((row.get::<_,i64>(1),row.get::<_,i64>(2)),(1,1));
        Ok(())
    }).await;
}

#[tokio::test]
async fn a_live_node_recovers_a_check_after_the_claim_and_two_replies_are_lost() {
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, Uri},
        response::IntoResponse,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::sync::Notify;
    for (name, checks, cancel) in [
        ("after_release", true, false),
        ("taken_check", true, true),
        ("no_check", false, false),
    ] {
        let h = Harness::with_args(name, &["--lease", LEASE]).await;
        let (_, token) = h.join("worker").await;
        let kind = if cancel {
            TaskKind::Code {
                repo: lina_node::origin(&h.scratch.0).to_str().unwrap().into(),
                base: None,
            }
        } else {
            TaskKind::Other { doer: None }
        };
        let brief = "echo once >> work-count; printf 'test:\\n\\t@echo checked >> check-count\\n\\t@echo ok\\n' > Makefile; printf 'result: done\\nstands: It is written.\\nnext: Read it.\\n' > RESULT.md";
        let code = format!("{brief}; git add .; git commit -qm done");
        let condition = r#"{"command":{"argv":["make","test"],"timeout_secs":20,"stdout":"ok"}}"#;
        let (_, task, run) = h
            .queue_one(
                "work",
                TaskOpts {
                    kind,
                    brief: if cancel { &code } else { brief },
                    done_when: if checks { condition } else { "done" },
                    ..Default::default()
                },
            )
            .await;
        let base = lina_node::base(&h.core).to_owned();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let released = Arc::new(Notify::new());
        let failed = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let attempts = Arc::new(AtomicUsize::new(0));
        let client = lina_core::http_client::new();
        let router = Router::new().fallback({
            let (failed, resume, attempts) = (failed.clone(), resume.clone(), attempts.clone());
            let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
            move |uri: Uri, headers: HeaderMap, body: Bytes| {
                let (failed, resume, attempts, released, stopped) = (
                    failed.clone(),
                    resume.clone(),
                    attempts.clone(),
                    released.clone(),
                    stopped.clone(),
                );
                let (client, base) = (client.clone(), base.clone());
                async move {
                    let path = uri.path();
                    let retired = path.ends_with("/poll")
                        && stopped.load(Ordering::SeqCst)
                        && serde_json::from_slice::<Value>(&body).unwrap()["claims"] == json!([]);
                    if path.ends_with("/end-report") && attempts.fetch_add(1, Ordering::SeqCst) == 1
                    {
                        failed.notify_one();
                        resume.notified().await;
                        return StatusCode::BAD_GATEWAY.into_response();
                    }
                    let mut response = client
                        .post(format!("{base}{path}"))
                        .headers(headers)
                        .body(body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status();
                    let headers = std::mem::take(response.headers_mut());
                    let bytes = response.bytes().await.unwrap();
                    if path.ends_with("/poll")
                        && status.is_success()
                        && serde_json::from_slice::<Value>(&bytes).unwrap()["stop"]
                            == json!([run.0])
                    {
                        stopped.store(true, Ordering::SeqCst);
                    }
                    if retired && status.is_success() {
                        released.notify_one();
                    }
                    if path.ends_with("/end") {
                        assert!(status.is_success());
                        released.notified().await;
                        return StatusCode::BAD_GATEWAY.into_response();
                    }
                    (status, headers, bytes).into_response()
                }
            }
        });
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let root = h.dir("worker");
        let _runner = lina_node::Runner::start_at(&root, &url, &token, 1, &h.bin, &[]);
        tokio::time::timeout(Duration::from_secs(30), failed.notified())
            .await
            .expect("no retry after release");
        let check = async || {
            h.shared(async |tx| Ok(tx.query_opt("SELECT check_id,deadline,observation IS NOT NULL FROM goals.run_checks WHERE run_id=$1",&[&run.0]).await?.map(|r|(r.get::<_,Uuid>(0),r.get::<_,std::time::SystemTime>(1),r.get::<_,bool>(2))))).await
        };
        let initial = check().await;
        assert_eq!(initial.map(|x| x.2), checks.then_some(false));
        if cancel {
            assert_eq!(
                h.shared(async |tx| goals::branch_take_over(tx, task).await)
                    .await,
                goals::Moved::Moved
            );
            h.reaches(run, "cancelled").await;
        }
        resume.notify_one();
        tokio::time::timeout(Duration::from_secs(18), async {
            while attempts.load(Ordering::SeqCst) < 3
                || fs::read_dir(root.join("end-reports"))
                    .unwrap()
                    .any(|e| !e.unwrap().file_name().as_encoded_bytes().starts_with(b"."))
            {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the live node abandoned the recorded end");
        let work = h.task_dir("worker", task).join("work");
        assert_eq!(
            fs::read_to_string(work.join("work-count")).unwrap(),
            "once\n"
        );
        assert_eq!(
            check().await,
            initial.map(|(id, deadline, _)| (id, deadline, !cancel))
        );
        if checks && !cancel {
            assert_eq!(
                fs::read_to_string(work.join("check-count")).unwrap(),
                "checked\n"
            );
        } else {
            assert!(!work.join("check-count").exists());
        }
        let runs: i64 = h
            .shared(async |tx| {
                Ok(tx
                    .query_one(
                        "SELECT count(*) FROM goals.runs WHERE task_id=$1",
                        &[&task.0],
                    )
                    .await?
                    .get(0))
            })
            .await;
        assert_eq!(runs, 1);
        server.abort();
    }
}
