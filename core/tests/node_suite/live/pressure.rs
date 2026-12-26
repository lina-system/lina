use super::super::{goals, run_state};
use super::{Core, Harness, ScriptedRunner, StatusCode, TaskOpts, capacity, json, prepare};
use lina_core::artifacts;

async fn upload(
    node: &ScriptedRunner,
    run: goals::RunId,
    claim: &str,
    bytes: &'static [u8],
) -> StatusCode {
    let digest = base16ct::lower::encode_string(&artifacts::sha256(bytes));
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

fn max_backoff_attempts(elapsed: std::time::Duration) -> usize {
    let mut allowed = 1usize;
    let mut waited = std::time::Duration::ZERO;
    let mut step = std::time::Duration::from_secs(5);
    let max_step = std::time::Duration::from_secs(300);
    while waited + step <= elapsed {
        waited += step;
        allowed += 1;
        step = (step * 2).min(max_step);
    }
    allowed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evicted_run_whose_pinned_commit_is_missing_from_origin_backs_off_on_the_second_node_and_resumes_on_the_first()
 {
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, Instant};

    let h = Harness::new("missing_pin_backoff").await;
    let origin = super::super::lina_node::origin(&h.scratch.0);
    let evicted = h.scratch.0.join("evicted.flag");
    let brief = format!(
        "if [ ! -f '{evicted}' ]; then echo $$ > started.flag; exec sleep 60; fi\n\
         rm -f started.flag\n\
         printf 'done\\n' > done.txt\n\
         git add done.txt\n\
         git -c user.name=Worker -c user.email=worker@example.invalid commit -qm done\n\
         printf 'result: done\\nstands: Done.\\nnext: Nothing.\\n' > RESULT.md\n",
        evicted = evicted.display()
    );
    let (_, task, run) = h
        .queue_one(
            "Local commit task",
            TaskOpts {
                kind: super::super::TaskKind::Code {
                    repo: origin.display().to_string(),
                    base: None,
                },
                tool: Some("claude"),
                brief: &brief,
                // The nodes report the free memory of the machine the test runs on.
                needs: super::super::Needs {
                    memory: Some(128),
                    ..Default::default()
                },
                ..TaskOpts::default()
            },
        )
        .await;
    let branch = format!("lina/{}", task.0);
    let first_work = h.task_dir("first", task).join("work");
    fs::create_dir_all(first_work.parent().unwrap()).unwrap();
    let run_git = |cwd: &Path, args: &[&str]| {
        let out = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    run_git(
        first_work.parent().unwrap(),
        &[
            "clone",
            "-q",
            "--origin",
            "origin",
            origin.to_str().unwrap(),
            "work",
        ],
    );
    run_git(&first_work, &["checkout", "-qb", &branch]);
    fs::write(first_work.join("local.txt"), "only on first node\n").unwrap();
    run_git(&first_work, &["add", "local.txt"]);
    run_git(
        &first_work,
        &[
            "-c",
            "user.name=Worker",
            "-c",
            "user.email=worker@example.invalid",
            "commit",
            "-qm",
            "local-only",
        ],
    );
    let local_commit = run_git(&first_work, &["rev-parse", "HEAD"]);
    fs::write(
        first_work.join(".git/info/exclude"),
        "RESULT.md\nPROGRESS.md\nout/\n",
    )
    .unwrap();
    assert!(
        !Command::new("git")
            .arg("-C")
            .arg(&origin)
            .args(["cat-file", "-t", &local_commit])
            .output()
            .unwrap()
            .status
            .success(),
        "local commit must not exist on origin"
    );

    let (first_id, first_key) = h.join("first").await;
    let mut first = super::super::lina_node::Runner::start_live(
        &h.dir("first"),
        &h.core,
        &first_key,
        1,
        &h.bin,
        &[],
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let claim = loop {
        if Instant::now() >= deadline {
            let run_row = h
                .shared(async |tx| {
                    Ok(tx
                        .query_opt(
                            "SELECT state, cause, node_id, start_accepted, started_runtime::text FROM goals.runs WHERE run_id=$1",
                            &[&run.0],
                        )
                        .await?
                        .map(|r| {
                            format!(
                                "state={} cause={:?} node={:?} started={} rt={:?}",
                                r.get::<_, String>(0),
                                r.get::<_, Option<String>>(1),
                                r.get::<_, Option<uuid::Uuid>>(2),
                                r.get::<_, bool>(3),
                                r.get::<_, Option<String>>(4),
                            )
                        }))
                })
                .await;
            let log =
                fs::read_to_string(h.task_dir("first", task).join("log.txt")).unwrap_or_default();
            let node_row = h
                .shared(async |tx| {
                    Ok(tx
                        .query_opt(
                            "SELECT to_jsonb(n)::text FROM public.nodes n WHERE node_id=$1",
                            &[&first_id.0],
                        )
                        .await?
                        .map(|r| r.get::<_, String>(0)))
                })
                .await;
            panic!(
                "first node did not start run at local commit; run={run_row:?} node={node_row:?} flag={} log=\n{log}",
                first_work.join("started.flag").exists()
            );
        }
        let row = h
            .shared(async |tx| {
                Ok(tx
                    .query_opt(
                        "SELECT state, started_runtime->>'checkout', claim
                         FROM goals.runs WHERE run_id=$1 AND start_accepted",
                        &[&run.0],
                    )
                    .await?)
            })
            .await;
        if let Some(row) = row
            && row.get::<_, String>(0) == "running"
            && first_work.join("started.flag").exists()
        {
            assert_eq!(
                row.get::<_, Option<String>>(1).as_deref(),
                Some(local_commit.as_str())
            );
            break row.get::<_, uuid::Uuid>(2);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // Drain first node to evict the run while its local-only commit exists only on first.
    let mut drain = capacity(0);
    drain["claims"] = json!([{"run": run.0, "claim": claim}]);
    drain["live"]["pressure"] = json!("drain");
    drain["live"]["avail_cpus"] = json!(0);
    let first_script = h.scripted(&first_key);
    assert_eq!(
        first_script.poll_and_start(drain).await["stop"],
        json!([run.0])
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < deadline,
            "run was not requeued by pressure"
        );
        let requeued = h
            .shared(async |tx| {
                Ok(tx
                    .query_opt(
                        "SELECT 1 FROM goals.runs WHERE run_id=$1 AND state='queued'
                         AND requeue_reason='pressure' AND requeue_from=$2",
                        &[&run.0, &first_id.0],
                    )
                    .await?)
            })
            .await;
        if requeued.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    first.kill();
    // Kill the attempt-1 tool process left behind by SIGKILL on lina-node so first_again is not blocked by host sweep.
    if let Ok(text) = fs::read_to_string(first_work.join("started.flag"))
        && let Ok(pid) = text.trim().parse::<i32>()
    {
        if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat"))
            && let Some(rest) = stat.rsplit_once(") ").map(|(_, r)| r)
            && let Some(pgid) = rest
                .split_whitespace()
                .nth(2)
                .and_then(|s| s.parse::<i32>().ok())
            && let Some(pgid) = rustix::process::Pid::from_raw(pgid)
        {
            let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
        } else if let Some(pid) = rustix::process::Pid::from_raw(pid) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        assert!(
            Instant::now() < deadline,
            "first node did not release task log lock"
        );
        let log = fs::File::open(h.task_dir("first", task).join("log.txt")).unwrap();
        if log.try_lock().is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Remove started.flag so the resumed run stays clean; mark evicted so claude finishes.
    let _ = fs::remove_file(first_work.join("started.flag"));
    fs::write(&evicted, b"1").unwrap();
    h.shared(async |tx| {
        assert_eq!(
            tx.execute(
                "UPDATE goals.runs SET not_before=now() WHERE run_id=$1",
                &[&run.0],
            )
            .await?,
            1
        );
        Ok(())
    })
    .await;

    let (_, second_key) = h.join("second").await;
    let started_second = Instant::now();
    let mut second = super::super::lina_node::Runner::start_live(
        &h.dir("second"),
        &h.core,
        &second_key,
        1,
        &h.bin,
        &[],
    );
    let second_log_path = h.task_dir("second", task).join("log.txt");
    let deadline = Instant::now() + Duration::from_secs(30);
    let (cause, checkout) = loop {
        assert!(
            Instant::now() < deadline,
            "second node did not fail setup and release run"
        );
        let failed =
            fs::read_to_string(&second_log_path).is_ok_and(|log| log.contains("the set-up failed"));
        if failed {
            let row = h
                .shared(async |tx| {
                    Ok(tx
                        .query_opt(
                            "SELECT cause, started_runtime->>'checkout'
                             FROM goals.runs WHERE run_id=$1 AND state='queued' AND node_id IS NULL",
                            &[&run.0],
                        )
                        .await?)
                })
                .await;
            if let Some(row) = row {
                break (
                    row.get::<_, Option<String>>(0).unwrap_or_default(),
                    row.get::<_, Option<String>>(1),
                );
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(
        cause.contains(&local_commit),
        "expected missing commit {local_commit} in cause, got: {cause:?}"
    );
    assert_eq!(
        checkout.as_deref(),
        Some(local_commit.as_str()),
        "pinned commit must not change"
    );

    let second_script = h.scripted(&second_key);
    let before_poll = Instant::now();
    let offer = prepare(&second_script, &capacity(8192)).await;
    if !offer.is_null() {
        let elapsed = before_poll.duration_since(started_second);
        assert!(
            elapsed >= Duration::from_secs(5),
            "second node re-claimed after only {elapsed:?} (< 5s backoff): {offer}"
        );
        // On a slow machine where >5s passed before this poll, release once to escalate to a 10s
        // backoff and assert the immediate next poll is refused.
        second_script
            .client
            .post(format!("{}/poll", second_script.base))
            .bearer_auth(&second_script.token)
            .json(&json!({
                "release": {"run": run.0, "claim": offer["claim"]},
                "missing_commit": local_commit,
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(
            prepare(&second_script, &capacity(8192)).await.is_null(),
            "second node must back off after escalated missing_commit release"
        );
    }

    // Start first node again (holding local_commit) while second is still running.
    let _first_again = super::super::lina_node::Runner::start_live(
        &h.dir("first"),
        &h.core,
        &first_key,
        1,
        &h.bin,
        &[],
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let (final_state, final_cause) = loop {
        if Instant::now() >= deadline {
            let row = h
                .shared(async |tx| {
                    Ok(tx
                        .query_opt(
                            "SELECT state, cause, node_id, start_accepted, claim_generation, started_runtime::text FROM goals.runs WHERE run_id=$1",
                            &[&run.0],
                        )
                        .await?
                        .map(|r| {
                            format!(
                                "state={} cause={:?} node={:?} started={} gen={} rt={:?}",
                                r.get::<_, String>(0),
                                r.get::<_, Option<String>>(1),
                                r.get::<_, Option<uuid::Uuid>>(2),
                                r.get::<_, bool>(3),
                                r.get::<_, i64>(4),
                                r.get::<_, Option<String>>(5),
                            )
                        }))
                })
                .await;
            let first_log =
                fs::read_to_string(h.task_dir("first", task).join("log.txt")).unwrap_or_default();
            let second_log = fs::read_to_string(&second_log_path).unwrap_or_default();
            panic!(
                "first node did not finish resumed run; row={row:?}\n--- first log ---\n{first_log}\n--- second log ---\n{second_log}"
            );
        }
        let row = h
            .shared(async |tx| {
                Ok(tx
                    .query_opt(
                        "SELECT state, cause FROM goals.runs
                         WHERE run_id=$1 AND state NOT IN ('queued','running','checking')",
                        &[&run.0],
                    )
                    .await?)
            })
            .await;
        if let Some(row) = row {
            break (row.get::<_, String>(0), row.get::<_, Option<String>>(1));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let second_lines = second.stopped().await;
    let second_log = fs::read_to_string(&second_log_path).unwrap_or_default();
    let failures = second_log.matches("the set-up failed").count();
    let elapsed = Instant::now().duration_since(started_second);
    let max_allowed = max_backoff_attempts(elapsed);
    assert!(
        (1..=max_allowed).contains(&failures),
        "second node looped ({failures} setup failures in {elapsed:?}, max allowed {max_allowed}):\n{second_log}\n{}",
        second_lines.join("\n")
    );
    assert_eq!(
        final_state, "unverified",
        "expected first node to resume and end unverified awaiting review, got cause: {final_cause:?}"
    );
    assert!(
        final_cause
            .as_deref()
            .is_some_and(|c| c.contains("needs review")),
        "expected review cause after resume, got: {final_cause:?}"
    );
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&origin)
            .args(["merge-base", "--is-ancestor", &local_commit, &branch])
            .status()
            .unwrap()
            .success(),
        "pushed branch on origin must include the local commit"
    );
    assert_eq!(
        run_git(&origin, &["show", &format!("{branch}:done.txt")]),
        "done"
    );
}

#[tokio::test]
async fn an_old_node_repeating_plain_releases_backs_off_while_another_node_claims() {
    let h = Harness::new("plain_release_backoff").await;
    let node_a = h.scripted(&h.join("node_a").await.1);
    let node_b = h.scripted(&h.join("node_b").await.1);
    let (_, _, run) = h.queue_one("Plain release loop", TaskOpts::default()).await;
    let release = async |node: &ScriptedRunner, claim: &serde_json::Value| {
        node.client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&node.token)
            .json(&json!({"release": {"run": run.0, "claim": claim}}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    };

    // First plain release (old node shape without missing_commit) still allows an immediate reclaim.
    let first = prepare(&node_a, &capacity(8192)).await;
    assert_eq!(first["run"], json!(run.0));
    release(&node_a, &first["claim"]).await;

    let second = prepare(&node_a, &capacity(8192)).await;
    assert_eq!(second["run"], json!(run.0));
    release(&node_a, &second["claim"]).await;

    // Second identical plain release backs off node_a while node_b claims immediately.
    assert!(
        prepare(&node_a, &capacity(8192)).await.is_null(),
        "node_a must back off after repeating the same plain release"
    );
    let taken = prepare(&node_b, &capacity(8192)).await;
    assert_eq!(taken["run"], json!(run.0));
}
