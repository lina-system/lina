use super::*;
use lina_core::nodes::MachineId;

fn command(id: &str, cmd: &str) -> Step {
    at_once(Reply::Asked(
        vec![call(id, "bash", json!({"command":cmd}))],
        usage(100, 20),
    ))
}

async fn retry_changed_engine(h: &Harness, db: &Client, run: RunId, original: &str, other: &str) {
    let post = async |token: &str, body: Value| {
        let node = h.scripted(token);
        node.client
            .post(format!("{}/poll", node.base))
            .bearer_auth(token)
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
    let poll = json!({"build":lina_core::VERSION,"room":1,"tools":["lina-engine"],
        "claims":[],"facts":super::super::facts()});
    // Advance time relative to the reset, leaving each actual refusal's state_at intact.
    let elapsed = "UPDATE goals.runs SET limit_until=now()-make_interval(secs => $2),
        not_before=now()-make_interval(secs => $2) WHERE run_id=$1";
    for seconds in (0..=300).step_by(30) {
        db.execute(elapsed, &[&run.0, &f64::from(seconds)])
            .await
            .unwrap();
        let offer = post(original, poll.clone()).await;
        let p = &offer["prepare"];
        assert_eq!(p["run"], json!(run.0));
        let mut observed = p["pinned"].clone();
        observed["engine"] = json!("changed-engine");
        let start = json!({"start":{"run":run.0,"claim":p["claim"],"observed":observed}});
        let denied = post(original, start).await;
        for reply in [&offer, &denied] {
            assert!(reply["run"].is_null());
            let body = reply.to_string();
            assert!(!body.contains("pair-brief") && !body.contains("journal"));
        }
        let next = post(other, poll.clone()).await;
        if seconds < 300 {
            assert!(next["prepare"].is_null(), "early handoff at {seconds}s");
        } else {
            let ready = &next["prepare"];
            assert_eq!(ready["run"], json!(run.0), "no handoff at five minutes");
            // Return the reservation so the real worker on this node restores the pair.
            let release = json!({"release":{"run":run.0,"claim":ready["claim"]}});
            post(other, release).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_private_pair_is_restored_on_an_empty_node_and_mismatches_stop_before_retry() {
    for mode in ["empty", "file", "missing", "changed", "stored"] {
        let steps = vec![
            command(
                "three",
                "rm obsolete; printf 123 > items; echo three-finished",
            ),
            at_once(Reply::Limited(600)),
            command("eight", &format!("printf 45678 >> items; {WRITE_REPORT}")),
            at_once(Reply::Stream(vec!["Done.".into()], Some(usage(180, 3)))),
        ];
        let (h, _gate) = start(&format!("pair_{mode}"), steps).await;
        let (task, run) = queue_engine(
            &h,
            TaskOpts {
                brief: "Finish all eight. pair-brief.",
                done_when: r#"{"nonempty_files":["report.md"]}"#,
                ..Default::default()
            },
        )
        .await;
        let dir = h.task_dir("original", task);
        fs::create_dir_all(dir.join("work")).unwrap();
        fs::write(dir.join("work/obsolete"), "delete me").unwrap();
        let (_, key) = h.join("original").await;
        let node = h.runner("original", &key, 1, &[]);
        let db = owner(&h).await;
        let decision = "SELECT state,cause FROM goals.runs WHERE run_id=$1
            AND (limit_until IS NOT NULL OR state NOT IN ('queued','running'))";
        let state = wait("limit decision", async || {
            db.query_opt(decision, &[&run.0]).await.unwrap()
        })
        .await;
        assert_eq!(
            state.get::<_, String>(0),
            "queued",
            "{:?}",
            state.get::<_, String>(1)
        );
        drop(node);
        let journal = h.journal("original", task, run.0);
        assert_eq!(fs::read(dir.join("work/items")).unwrap(), b"123");
        assert_eq!(asks(&h).len(), 2);
        match mode {
            "file" => fs::write(dir.join("work/items"), "XYZ").unwrap(),
            "missing" => fs::remove_file(&journal).unwrap(),
            "changed" => fs::write(
                &journal,
                fs::read_to_string(&journal)
                    .unwrap()
                    .replace("three-finished", "three-modified"),
            )
            .unwrap(),
            "stored" => {
                db.execute(
                    "UPDATE goals.resume_points SET pair=pair-'journal' WHERE run_id=$1",
                    &[&run.0],
                )
                .await
                .unwrap();
            }
            _ => {}
        }
        let (folder, token) = if mode == "empty" {
            assert!(!h.task_dir("second", task).exists());
            let second = h.join("second").await.1;
            retry_changed_engine(&h, &db, run, &key, &second).await;
            ("second", second)
        } else {
            db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes',limit_until=now()-interval '6 minutes',not_before=now()-interval '6 minutes' WHERE run_id=$1",&[&run.0]).await.unwrap();
            ("original", key)
        };
        let _node = h.runner(folder, &token, 1, &[]);
        let result_sql="SELECT r.state,r.cause,r.attempt,p.state,p.pair->'deleted'
            FROM goals.runs r JOIN goals.resume_points p ON p.run_id=r.run_id AND p.revision=r.resume_revision
            WHERE r.run_id=$1 AND r.state NOT IN ('queued','running','checking')";
        let result = wait("resume result", async || {
            db.query_opt(result_sql, &[&run.0]).await.unwrap()
        })
        .await;
        let requests = asks(&h);
        assert_eq!(result.get::<_, i32>(2), 1);
        assert_eq!(result.get::<_, Value>(4), json!(["obsolete"]));
        if mode == "empty" {
            assert_eq!(
                result.get::<_, String>(0),
                "proven",
                "{} after {} requests",
                result.get::<_, String>(1),
                requests.len()
            );
            let work = h.task_dir(folder, task).join("work");
            assert_eq!(fs::read(work.join("items")).unwrap(), b"12345678");
            assert!(!work.join("obsolete").exists());
            assert_eq!(requests.len(), 4);
            assert_eq!(
                texts(&requests[2].body, &["user"])
                    .join(" ")
                    .matches("pair-brief")
                    .count(),
                1
            );
            assert!(
                texts(&requests[2].body, &["tool"])
                    .join(" ")
                    .contains("three-finished")
            );
        } else {
            assert_eq!(requests.len(), 2, "{mode}");
            assert_eq!(result.get::<_, String>(0), "unverified");
            assert_eq!(result.get::<_, String>(3), "invalid");
            assert!(result.get::<_, String>(1).contains(if mode == "file" {
                "workspace"
            } else {
                "journal"
            }));
        }
    }
}

/// Has the node report heavy pressure, and waits until it has given up the evicted claim.
async fn press(h: &Harness, db: &Client, key: &str, (task, run): (TaskId, RunId)) {
    // Pressure moves only a run with a reservation, which a node with a fixed room never gets.
    let size = json!({"memory_mib": 128, "parallelism": 1.0, "limit_mib": 4096, "disk_mib": 16384});
    let claim: Uuid = db
        .query_one(
            "UPDATE goals.runs SET reservation=$2 WHERE run_id=$1 RETURNING claim",
            &[&run.0, &size],
        )
        .await
        .unwrap()
        .get(0);
    let mut poll = crate::live::capacity(0);
    poll["claims"] = json!([{"run": run.0, "claim": claim}]);
    poll["live"]["pressure"] = json!("drain");
    poll["live"]["avail_cpus"] = json!(0);
    let node = h.scripted(key);
    let answer = node
        .client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&node.token)
        .json(&poll)
        .send()
        .await
        .unwrap();
    let (status, body) = (answer.status(), answer.text().await.unwrap());
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(answer["stop"], json!([run.0]), "{body}");
    let dir = h.task_dir("machine", task);
    // The node holds the log's lock until it is done with the claim.
    wait("the node still works on the evicted claim", async || {
        let log = fs::File::open(dir.join("log.txt")).unwrap();
        (engine_groups(&h.dir("machine")).is_empty() && log.try_lock().is_ok()).then_some(())
    })
    .await;
}

/// Evicts the run under pressure while its model request is open, and lets the same node take the run again.
async fn evict(
    h: &Harness,
    db: &Client,
    (machine, key): (MachineId, &str),
    (task, run): (TaskId, RunId),
    open: Sender<()>,
) {
    press(h, db, key, (task, run)).await;
    open.send(()).unwrap();
    // As if the node had stopped after the core kept the last usage report and before the journal said so.
    let journal = h.journal("machine", task, run.0);
    let text = fs::read_to_string(&journal).unwrap();
    let (before, last) = text.rsplit_once("{\"recorded\"").unwrap();
    let after = last.split_once('\n').unwrap().1;
    fs::write(&journal, format!("{before}{after}")).unwrap();
    let_back(db, machine, run).await;
}

async fn let_back(db: &Client, machine: MachineId, run: RunId) {
    // A node with a fixed room never takes back a run it lost. Live placement does when no other node fits, so name
    // another former node.
    let moved = db
        .execute(
            "UPDATE goals.runs SET not_before=now(),requeue_from=gen_random_uuid()
            WHERE run_id=$1 AND state='queued' AND requeue_reason='pressure' AND requeue_from=$2",
            &[&run.0, &machine.0],
        )
        .await
        .unwrap();
    assert_eq!(moved, 1);
}

async fn queue_code(h: &Harness, brief: &str) -> (TaskId, RunId) {
    let repo = lina_node::origin(&h.scratch.0).display().to_string();
    queue_code_on(h, repo, brief).await
}

async fn queue_code_on(h: &Harness, repo: String, brief: &str) -> (TaskId, RunId) {
    for name in ["follow-playbook", "principle-prove-it-works", "tdd"] {
        skill(h, name);
    }
    let kind = TaskKind::Code { repo, base: None };
    let opts = TaskOpts {
        brief,
        kind,
        ..Default::default()
    };
    queue_engine(h, opts).await
}

fn committed(id: &str, step: &str) -> Step {
    command(
        id,
        &format!(
            "echo {id}-output; printf {step} >> items; git add items; git -c user.name=Worker -c user.email=worker@example.invalid commit -qm {id}"
        ),
    )
}

/// Writes the report and commits it: a code run ends in a clean folder.
fn reported() -> Step {
    command(
        "report",
        &format!(
            "{WRITE_REPORT}; git add report.md; git -c user.name=Worker -c user.email=worker@example.invalid commit -qm report"
        ),
    )
}

/// Waits until the run is saved at its usage limit.
async fn saved_at_limit(db: &Client, run: RunId) {
    wait("the run did not wait at its limit", async || {
        db.query_opt("SELECT 1 FROM goals.runs WHERE run_id=$1 AND state='queued' AND limit_until IS NOT NULL", &[&run.0])
            .await
            .unwrap()
    })
    .await;
}

/// Lets the run's limit pass. Any node still running may take the run from here on, so end the one that must not first
/// (lina#3001).
async fn pass_limit(db: &Client, run: RunId) {
    db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes',limit_until=now()-interval '6 minutes',not_before=now()-interval '6 minutes' WHERE run_id=$1", &[&run.0]).await.unwrap();
}

/// The rows of the run's model requests, once the core has settled the one the eviction broke off.
async fn settled_calls(db: &Client, run: RunId) -> usize {
    wait("a request of the ended run has no row", async || {
        db.query_opt(
            "SELECT 1 FROM goals.runs WHERE run_id=$1 AND requests='{}'",
            &[&run.0],
        )
        .await
        .unwrap()
    })
    .await;
    calls_of(db, run).await.len()
}

/// The core has every usage report of the journal, the ones its own claim could no longer send included.
fn acknowledged(journal: &str) {
    let ids = |kind: &str| -> Vec<Value> {
        journal
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .filter_map(|mut change| Some(change.get_mut(kind)?.take()))
            .collect()
    };
    let sent: Vec<Value> = ids("usage")
        .iter()
        .map(|usage| usage["request_id"].clone())
        .collect();
    assert!(!sent.is_empty());
    assert_eq!(sent, ids("recorded"));
}

/// Waits until the run ended and answers the folder its evicted claim left.
async fn ended_after_eviction(
    h: &Harness,
    db: &Client,
    task: TaskId,
    run: RunId,
    generation: i64,
) -> PathBuf {
    let deadline = Instant::now() + WAIT;
    let (row, log) = loop {
        let row: Value = db
            .query_one(
                "SELECT to_jsonb(r) FROM (SELECT state,cause,attempt,claim_generation,requeue_reason,requeue_count,
                not_before FROM goals.runs WHERE run_id=$1) r",
                &[&run.0],
            )
            .await
            .unwrap()
            .get(0);
        let log = fs::read_to_string(h.task_dir("machine", task).join("log.txt")).unwrap();
        if !["queued", "running", "checking"].contains(&row["state"].as_str().unwrap()) {
            break (row, log);
        }
        let refused = log.matches("the set-up failed").count();
        assert!(
            refused < 2 && Instant::now() < deadline,
            "the reclaimed run does not end: {row}\n{log}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let work = h.task_dir("machine", task).join("work");
    let left = Command::new("git")
        .args(["status", "--porcelain", "--ignored"])
        .current_dir(work)
        .output()
        .unwrap();
    let log = format!("{log}\n{}", String::from_utf8_lossy(&left.stdout));
    assert_eq!(row["state"], "unverified", "{row}\n{log}");
    let cause = row["cause"].as_str().unwrap();
    assert!(cause.contains("needs review"), "{row}\n{log}");
    assert_eq!(row["attempt"], 1);
    assert_eq!(row["claim_generation"], generation);
    h.task_dir("machine", task)
        .join(format!("{}.before-{generation}", run.0))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evicted_code_run_starts_again_on_the_same_node_and_keeps_its_work() {
    starts_again("evicted_fresh", false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_evicted_code_run_starts_again_in_a_container_slot_of_the_same_node() {
    starts_again("evicted_slot", true).await;
}

async fn starts_again(name: &str, container: bool) {
    let (broken_off, open) = held(Reply::Stream(vec!["Late.".into()], Some(usage(1, 1))));
    let steps = vec![
        command("one", "echo one-output; printf 1 >> items"),
        broken_off,
        committed("two", "2"),
        reported(),
        at_once(Reply::Stream(vec!["Done.".into()], Some(usage(180, 3)))),
    ];
    let (h, _gate) = start(name, steps).await;
    let (task, run) = queue_code(&h, "Finish both. evicted-brief").await;
    let (node, key) = h.join("machine").await;
    let slots = h.dir("slots");
    fs::create_dir(&slots).unwrap();
    let runtime = crate::container_slot::fake_container_runtime(
        &slots,
        &slots.join("state"),
        &slots.join("log"),
    );
    let flags = [
        "--container-image",
        "lina-slot:test",
        "--container-runtime",
        runtime.to_str().unwrap(),
    ];
    let _node = h.runner("machine", &key, 1, if container { &flags } else { &[] });
    let db = owner(&h).await;
    wait("the second request did not come", async || {
        (asks(&h).len() == 2).then_some(())
    })
    .await;
    evict(&h, &db, (node, &key), (task, run), open).await;

    let left = ended_after_eviction(&h, &db, task, run, 2).await;
    let requests = asks(&h);
    assert_eq!(requests.len(), 5);
    let first = &requests[2].body;
    let briefs = texts(first, &["user"]).join(" ");
    assert_eq!(briefs.matches("evicted-brief").count(), 1);
    assert!(texts(first, &["tool"]).is_empty(), "a mixed session");
    let dir = h.task_dir("machine", task);
    assert_eq!(fs::read(dir.join("work/items")).unwrap(), b"12");
    assert!(left.is_dir());
    let journal = |run: String| fs::read_to_string(h.journal("machine", task, run)).unwrap();
    let (old, new) = (
        journal(format!("{}.before-2", run.0)),
        journal(run.0.to_string()),
    );
    assert!(old.contains("one-output") && !old.contains("two-output"));
    assert!(new.contains("two-output") && !new.contains("one-output"));
    acknowledged(&old);
    assert_eq!(settled_calls(&db, run).await, 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_run_evicted_on_the_same_node_goes_back_to_its_saved_revision() {
    goes_back("evicted_saved", false).await;
}

/// The new clone is made after the start was accepted, so the node still has to know that the core serves it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_run_on_an_area_repository_evicted_on_the_same_node_goes_back_too() {
    goes_back("evicted_saved_area", true).await;
}

async fn goes_back(name: &str, served: bool) {
    let (broken_off, open) = held(Reply::Stream(vec!["Late.".into()], Some(usage(1, 1))));
    let steps = vec![
        committed("one", "1"),
        at_once(Reply::Limited(600)),
        committed("two", "2"),
        broken_off,
        committed("three", "3"),
        reported(),
        at_once(Reply::Stream(vec!["Done.".into()], Some(usage(180, 3)))),
    ];
    let (h, _gate) = start(name, steps).await;
    let brief = "Finish all. evicted-brief";
    let (task, run) = if served {
        let origin = lina_node::origin(&h.scratch.0);
        let area = origin.file_stem().unwrap().to_str().unwrap().to_owned();
        let sql = "INSERT INTO goals.area_repos (area) VALUES ($1)";
        h.shared(async |tx| Ok(tx.execute(sql, &[&area]).await?))
            .await;
        queue_code_on(&h, area, brief).await
    } else {
        queue_code(&h, brief).await
    };
    let (node, key) = h.join("machine").await;
    let _node = h.runner("machine", &key, 1, &[]);
    let db = owner(&h).await;
    saved_at_limit(&db, run).await;
    pass_limit(&db, run).await;
    wait("the resumed run did not ask again", async || {
        (asks(&h).len() == 4).then_some(())
    })
    .await;
    evict(&h, &db, (node, &key), (task, run), open).await;
    let dir = h.task_dir("machine", task);
    crate::eventually(
        "the node made no new clone of the repository at the saved revision",
        async || (dir.join("kept-work").exists() && dir.join("work/items").is_file()).then_some(()),
    )
    .await;

    let left = ended_after_eviction(&h, &db, task, run, 3).await;
    let requests = asks(&h);
    assert_eq!(requests.len(), 7);
    let resumed = &requests[4].body;
    let briefs = texts(resumed, &["user"]).join(" ");
    assert_eq!(briefs.matches("evicted-brief").count(), 1);
    let tools = texts(resumed, &["tool"]).join(" ");
    assert!(tools.contains("one-output") && !tools.contains("two-output"));
    assert_eq!(fs::read(dir.join("work/items")).unwrap(), b"13");
    // What the evicted claim did after the saved revision stays beside the restored folder.
    let mut kept = fs::read_dir(dir.join("kept-work")).unwrap();
    let old_work = kept.next().unwrap().unwrap().path();
    assert_eq!(fs::read(old_work.join("items")).unwrap(), b"12");
    assert!(kept.next().is_none(), "more than one old work folder");
    assert!(left.is_dir());
    let old = h.journal("machine", task, format!("{}.before-3", run.0));
    let old = fs::read_to_string(old).unwrap();
    assert!(old.contains("two-output"));
    acknowledged(&old);
    let saved: String = db
        .query_one(
            "SELECT p.state FROM goals.resume_points p JOIN goals.runs r ON r.run_id=p.run_id AND r.resume_revision=p.revision WHERE r.run_id=$1",
            &[&run.0],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(saved, "committed");
    assert_eq!(settled_calls(&db, run).await, 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_evicted_after_its_clone_and_before_its_start_is_restored_by_the_same_node() {
    let steps = vec![
        committed("one", "1"),
        at_once(Reply::Limited(600)),
        reported(),
        at_once(Reply::Stream(vec!["Done.".into()], Some(usage(180, 3)))),
    ];
    let (h, _gate) = start("evicted_unstarted", steps).await;
    let (task, run) = queue_code(&h, "Finish it. evicted-brief").await;
    let (_, first) = h.join("first").await;
    let saving = h.runner("first", &first, 1, &[]);
    let db = owner(&h).await;
    saved_at_limit(&db, run).await;
    drop(saving);
    pass_limit(&db, run).await;
    let (node, key) = h.join("machine").await;
    let gate = h.gate().await;
    let mut starts = gate.hold_starts();
    let stopped = lina_node::Runner::start_at(&h.dir("machine"), &gate.base, &key, 1, &h.bin, &[]);
    tokio::time::timeout(WAIT, starts.recv())
        .await
        .expect("the node did not ask to start the run")
        .unwrap();
    let dir = h.task_dir("machine", task);
    assert!(dir.join("work/items").is_file() && !dir.join(run.0.to_string()).exists());
    press(&h, &db, &key, (task, run)).await;
    drop(stopped);
    let_back(&db, node, run).await;
    let _node = h.runner("machine", &key, 1, &[]);

    ended_after_eviction(&h, &db, task, run, 3).await;
    let requests = asks(&h);
    assert_eq!(requests.len(), 4);
    let tools = texts(&requests[2].body, &["tool"]).join(" ");
    assert!(tools.contains("one-output"));
    assert_eq!(fs::read(dir.join("work/items")).unwrap(), b"1");
    assert_eq!(settled_calls(&db, run).await, 4);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_that_could_not_clone_ends_the_run_with_that_cause_and_keeps_its_revision() {
    let steps = vec![committed("one", "1"), at_once(Reply::Limited(600))];
    let (h, _gate) = start("clone_gave_up", steps).await;
    let (_, run) = queue_code(&h, "Finish it.").await;
    let (_, key) = h.join("machine").await;
    let saving = h.runner("machine", &key, 1, &[]);
    let db = owner(&h).await;
    saved_at_limit(&db, run).await;
    drop(saving);
    pass_limit(&db, run).await;
    let node = h.scripted(&key);
    let post = async |path: String, body: Value| {
        let url = format!("{}/{path}", node.base);
        let sent = node.client.post(url).bearer_auth(&node.token).json(&body);
        let answer = sent.send().await.unwrap();
        (answer.status(), answer.text().await.unwrap())
    };
    let poll = json!({"build": lina_core::VERSION, "room": 1, "tools": ["lina-engine"],
        "claims": [], "facts": super::super::facts()});
    let (_, offer) = post("poll".into(), poll).await;
    let offer: Value = serde_json::from_str(&offer).unwrap();
    let p = &offer["prepare"];
    assert_eq!(p["run"], json!(run.0), "{offer}");
    let start = json!({"start": {"run": run.0, "claim": p["claim"], "observed": p["pinned"]}});
    let (_, given) = post("poll".into(), start).await;
    let given: Value = serde_json::from_str(&given).unwrap();
    assert_eq!(given["run"]["run"], json!(run.0), "{given}");
    let end = json!({"claim": p["claim"], "checks": false, "cause": "exit", "exit_code": null,
        "result": null, "head": null, "resume_error": "repository"});
    let (status, body) = post(format!("runs/{}/end", run.0), end).await;
    assert!(
        status.is_success(),
        "the core refused the end: {status} {body}"
    );
    let row = db
        .query_one(
            "SELECT r.state,r.cause,p.state FROM goals.runs r JOIN goals.resume_points p
             ON p.run_id=r.run_id AND p.revision=r.resume_revision WHERE r.run_id=$1",
            &[&run.0],
        )
        .await
        .unwrap();
    let row: [String; 3] = [0, 1, 2].map(|i| row.get(i));
    assert_eq!(
        row,
        [
            "unverified",
            "resume: could not clone the repository",
            "committed"
        ]
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn upstream_is_read_only_before_the_engine_resumes() {
    for mode in ["machine", "second", "store", "disk"] {
        check_upstream(mode).await;
    }
}

#[cfg(target_os = "linux")]
async fn check_upstream(mode: &str) {
    use lina_core::artifacts;
    let (h, _gate) = start(
        &format!("upstream_{mode}"),
        vec![
            command("first", "echo ok > regular"),
            at_once(Reply::Limited(600)),
            command("second", WRITE_REPORT),
            at_once(Reply::Stream(vec!["Done.".into()], Some(usage(180, 3)))),
        ],
    )
    .await;
    let mut r = super::super::research_with(h, Some("lina-engine")).await;
    drop(r._runner.take());
    let h = &r.h;
    let run = h
        .queue_run(r.report, "Write the report.", Some("lina-engine"))
        .await;
    let db = owner(h).await;
    let node = h.runner("machine", &r.token, 1, &[]);
    wait("upstream saved", async || {
        db.query_opt(
            "SELECT 1 FROM goals.runs r JOIN goals.resume_points p
             ON p.run_id=r.run_id AND p.revision=r.resume_revision
             WHERE r.run_id=$1 AND r.state='queued' AND r.limit_until IS NOT NULL
             AND p.state='committed'",
            &[&run.0],
        )
        .await
        .unwrap()
    })
    .await;
    drop(node);
    let original = h.task_dir("machine", r.report).join("work");
    let source = "after/1/lund.md";
    let expected = "Lund has 128000 people.\n";
    assert_eq!(fs::read_to_string(original.join(source)).unwrap(), expected);
    assert_eq!(
        fs::read_to_string(original.join("regular")).unwrap(),
        "ok\n"
    );
    assert_eq!(asks(h).len(), 2);
    if matches!(mode, "store" | "disk") {
        let bytes = b"Lund has 129000 people.\n";
        let digest = artifacts::sha256(bytes);
        let upstream = RunId(
            db.query_one(
                "SELECT run_id FROM goals.runs WHERE task_id=$1 AND state='proven'",
                &[&r.research.0],
            )
            .await
            .unwrap()
            .get(0),
        );
        if mode == "store" {
            // The run keeps the file recorded when it was queued, so it goes on with that one.
            fs::write(artifacts::blob(&h.core.home, upstream, &digest), bytes).unwrap();
            assert_eq!(
                db.execute(
                    "UPDATE goals.artifacts SET sha256=$2 WHERE run_id=$1 AND name='lund.md'",
                    &[&upstream.0, &&digest[..]]
                )
                .await
                .unwrap(),
                1
            );
        } else {
            // The recorded file itself holds other bytes now, so the run does not go on.
            let recorded = artifacts::sha256(expected.as_bytes());
            let kept = artifacts::blob(&h.core.home, upstream, &recorded);
            assert_eq!(fs::read_to_string(&kept).unwrap(), expected);
            fs::remove_file(&kept).unwrap();
            fs::write(&kept, bytes).unwrap();
        }
    }
    let (dest, key) = if mode != "machine" {
        assert!(!h.task_dir("second", r.report).exists());
        ("second", h.join("second").await.1)
    } else {
        ("machine", r.token.clone())
    };
    db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes',limit_until=now()-interval '6 minutes',not_before=now()-interval '6 minutes' WHERE run_id=$1",&[&run.0]).await.unwrap();
    let engine = h.bin.join("lina-agent-runtime");
    let files = h.dir(dest).join("files");
    fs::create_dir_all(&files).unwrap();
    let real = files.join("test-engine");
    assert!(
        Command::new("cp")
            .arg(engine.canonicalize().unwrap())
            .arg(&real)
            .status()
            .unwrap()
            .success()
    );
    fs::remove_file(&engine).unwrap();
    super::super::write_executable(
        &engine,
        &format!(
            r#"#!/bin/sh
if test -f regular && test -f after/1/lund.md; then
    f=after/1/lund.md
    printf '%s %s %s\n' "$(id -u)" "$(stat -c %u "$f")" "$(stat -c %a "$f")" > observation
    if (printf changed >> "$f") 2>/dev/null; then echo writable >> observation; else echo denied >> observation; fi
    cat "$f" >> observation
    echo resumed >> regular
fi
exec '{}' "$@"
"#,
            real.display()
        ),
    );
    let _node = h.runner(dest, &key, 1, &[]);
    if mode == "disk" {
        // The core refuses the file as it reads it, before the saved point is looked at, so that point stays as it is.
        wait("changed input rejected",async || db.query_opt("SELECT 1 FROM goals.runs WHERE run_id=$1 AND state='unverified' AND restored_claim IS NULL AND cause LIKE 'after: the file lund.md of task 1 was not read: its staged copy is not the file%'", &[&run.0]).await.unwrap()).await;
        assert_eq!(asks(h).len(), 2);
        return;
    }
    wait("resumed request", async || {
        let state = h.run_state(run).await;
        let requests = asks(h);
        assert!(
            requests.len() >= 3 || matches!(state.as_str(), "queued" | "running"),
            "{mode} stopped in {state}"
        );
        requests.get(2).cloned()
    })
    .await;
    let restored = h.task_dir(dest, r.report).join("work");
    let uid = rustix::process::getuid().as_raw();
    assert_ne!(uid, 0);
    assert_eq!(
        fs::read_to_string(restored.join("observation")).unwrap(),
        format!("{uid} {uid} 444\ndenied\n{expected}")
    );
    assert_eq!(
        fs::read_to_string(restored.join("regular")).unwrap(),
        "ok\nresumed\n"
    );
    assert_eq!(fs::read_to_string(restored.join(source)).unwrap(), expected);
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relocated_worker_reads_the_answer_given_during_the_wait() {
    let (send, receive) = mpsc::channel::<String>();
    let mut request = 0;
    let gateway = Magpie::answering(move |req| {
        if !is_worker_ask(req) {
            return Reply::Status(500, "unexpected request".into());
        }
        request += 1;
        match request {
            1 => command("first", "echo before-wait").1,
            2 => Reply::Limited(600),
            3 => match receive.recv_timeout(WAIT) {
                Ok(cmd) => command("answers", &cmd).1,
                Err(_) => Reply::Status(500, "missing answers path".into()),
            },
            _ => Reply::Stream(vec!["Done.".into()], Some(usage(180, 3))),
        }
    });
    let (h, _gate) = start_on("relocated_answers", gateway).await;
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Read the delivery answer. relocation-brief",
            ..Default::default()
        },
    )
    .await;
    let (_, first) = h.join("original").await;
    let node = h.runner("original", &first, 1, &[]);
    let db = owner(&h).await;
    wait("the worker did not wait", async || {
        db.query_opt(
            "SELECT 1 FROM goals.runs WHERE run_id=$1 AND limit_until IS NOT NULL",
            &[&run.0],
        )
        .await
        .unwrap()
    })
    .await;
    drop(node);
    let old = h
        .dir("original")
        .join(format!("runs/{}/answers/answers.md", run.0));
    let journal = h.journal("original", task, run.0);
    assert!(journal.is_file());
    assert!(
        texts(&asks(&h)[0].body, &["user"])
            .join("\n")
            .contains(old.to_str().unwrap())
    );
    fs::create_dir_all(old.parent().unwrap()).unwrap();
    if !old.exists() {
        fs::write(&old, "old answer").unwrap();
    }
    super::super::node::person_answers(&h, task, "Which city?", "Deliver to Bergen.").await;
    let (_, second) = h.join("second").await;
    assert!(!h.task_dir("second", task).exists());
    db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes', limit_until=now()-interval '6 minutes', not_before=now()-interval '6 minutes' WHERE run_id=$1", &[&run.0]).await.unwrap();
    let _node = h.runner("second", &second, 1, &[]);
    let resumed = wait("no retry on the new node", async || {
        asks(&h).get(2).cloned()
    })
    .await;
    assert_eq!(resumed.body["model"], MODEL);
    assert_eq!(
        resumed.body.to_string().matches("relocation-brief").count(),
        1
    );
    assert!(
        texts(&resumed.body, &["tool"])
            .join("\n")
            .contains("before-wait")
    );
    let row = db.query_one("SELECT attempt, NOT EXISTS (SELECT FROM goals.run_answers WHERE run_id=$1 AND read_at IS NOT NULL) FROM goals.runs WHERE run_id=$1", &[&run.0]).await.unwrap();
    assert_eq!(row.get::<_, i32>(0), 1);
    assert!(row.get::<_, bool>(1));
    let system = texts(&resumed.body, &["system", "developer"]).join("\n");
    let path = system
        .lines()
        .find_map(|line| line.strip_prefix("Answers file: "))
        .expect("the resumed request must name the current answers file");
    assert_eq!(
        Path::new(path),
        h.dir("second")
            .join(format!("runs/{}/answers/answers.md", run.0))
    );
    assert!(!resumed.body.to_string().contains("Deliver to Bergen."));
    send.send(format!("if ( : < {old:?} ) || ( : < {journal:?} ); then echo unexpected-access; exit 1; fi; cat {path:?}")).unwrap();
    let result = wait("no tool result", async || asks(&h).get(3).cloned()).await;
    let tool = texts(&result.body, &["tool"]).join("\n");
    assert!(tool.contains("Deliver to Bergen."));
    assert!(!tool.contains("unexpected-access"));
}

fn session_tool(id: &str, tool: &str, args: Value) -> Step {
    at_once(Reply::Asked(vec![call(id, tool, args)], usage(100, 20)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relocating_a_worker_preserves_local_notes_and_spill_ids() {
    let steps = vec![
        session_tool(
            "note",
            "write",
            json!({"path":"local://note.md","content":"private delivery note"}),
        ),
        command("first", "echo ORIGINAL-OUTPUT; seq 1 20000"),
        at_once(Reply::Limited(600)),
        session_tool("read-note", "read", json!({"path":"local://note.md"})),
        session_tool("read-first", "read", json!({"path":"local://0.log:1-3"})),
        command("second", "echo SECOND-OUTPUT; seq 1 20000"),
        session_tool("read-again", "read", json!({"path":"local://0.log:1-3"})),
        command("report", WRITE_REPORT),
        at_once(Reply::Stream(vec!["Done.".into()], Some(usage(180, 3)))),
    ];
    let (h, _gate) = start("local_resume", steps).await;
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Keep the local records. local-brief",
            done_when: r#"{"nonempty_files":["report.md"]}"#,
            ..Default::default()
        },
    )
    .await;
    let (_, key) = h.join("original").await;
    let node = h.runner("original", &key, 1, &[]);
    let db = owner(&h).await;
    wait("quota wait", async || {
        db.query_opt(
            "SELECT 1 FROM goals.runs WHERE run_id=$1 AND limit_until IS NOT NULL",
            &[&run.0],
        )
        .await
        .unwrap()
    })
    .await;
    drop(node);
    let local = |name| {
        h.task_dir(name, task)
            .join(run.0.to_string())
            .join("home/sessions")
            .join(run.0.to_string())
            .join("local")
    };
    let original = local("original");
    let note = fs::read_to_string(original.join("note.md")).unwrap();
    let first = fs::read_to_string(original.join("0.log")).unwrap();
    assert!(note.contains("private delivery note") && first.contains("ORIGINAL-OUTPUT"));
    assert_eq!(asks(&h).len(), 3);
    let (_, key) = h.join("second").await;
    assert!(!h.task_dir("second", task).exists());
    db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes',limit_until=now()-interval '6 minutes',not_before=now()-interval '6 minutes' WHERE run_id=$1",&[&run.0]).await.unwrap();
    let _node = h.runner("second", &key, 1, &[]);
    let result=wait("relocation",async || db.query_opt("SELECT state,cause,attempt FROM goals.runs WHERE run_id=$1 AND state NOT IN ('checking','running','queued')",&[&run.0]).await.unwrap()).await;
    let requests = asks(&h);
    assert_eq!(
        result.get::<_, String>(0),
        "proven",
        "{}",
        result.get::<_, String>(1)
    );
    assert_eq!(result.get::<_, i32>(2), 1);
    assert_eq!(requests.len(), 9);
    assert_eq!(
        requests[3].body.to_string().matches("local-brief").count(),
        1
    );
    let last = |i: usize| texts(&requests[i].body, &["tool"]).pop().unwrap();
    let checks = [
        last(4).contains("private delivery note"),
        last(5).contains("ORIGINAL-OUTPUT"),
        last(6).contains("local://1.log"),
        last(7).contains("ORIGINAL-OUTPUT"),
    ];
    assert_eq!(
        checks, [true; 4],
        "read note, read spill, advance ID, reread original"
    );
    let restored = local("second");
    assert_eq!(fs::read_to_string(restored.join("note.md")).unwrap(), note);
    assert_eq!(fs::read_to_string(restored.join("0.log")).unwrap(), first);
    assert!(
        fs::read_to_string(restored.join("1.log"))
            .unwrap()
            .contains("SECOND-OUTPUT")
    );
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetched_files_survive_relocation() {
    for case in ["hash", "pointer", "shared", "replaced"] {
        fetch_case(case).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_recovery_rejects_untrusted_links_and_records_the_cause() {
    for case in [
        "alias",
        "escape",
        "existing",
        "missing",
        "target_link",
        "download",
    ] {
        fetch_case(case).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn continued_workspaces_recover_only_evicted_cache_entries() {
    for case in ["evicted", "redirected", "unavailable"] {
        fetch_case(case).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetched_files_survive_relative_node_paths() {
    fetch_case("alias_root").await;
    fetch_case("relative").await;
    fetch_case("cache_link").await;
}

#[cfg(target_os = "linux")]
async fn fetch_case(case: &str) {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let fake = support::s3::Fake::start().await;
    let mib = if case == "shared" { 33 } else { 9 };
    let data = vec![b'K'; mib * 1024 * 1024];
    let digest = lina_core::goals::resume::hash(&data);
    fake.put("files", &digest, &data);
    let under = if matches!(case, "pointer" | "shared") {
        "clips/input.dat"
    } else {
        &digest
    };
    let check = format!(
        "sha256sum < large/{}",
        if case == "shared" { &digest } else { under }
    );
    let (read, send) = held(command("read", &check).1);
    let steps = vec![
        command("prepare", "echo ready > ready"),
        read,
        at_once(Reply::Limited(600)),
        command("again", &format!("{check}\n{WRITE_REPORT}")),
        at_once(Reply::Stream(vec!["Done.".into()], Some(usage(180, 3)))),
    ];
    let (h, _gate) =
        start_with_files(&format!("fetch_resume_{case}"), model(steps), Some(&fake)).await;
    let (task, run) = queue_engine(
        &h,
        TaskOpts {
            brief: "Use the large input.",
            done_when: r#"{"nonempty_files":["report.md"]}"#,
            ..Default::default()
        },
    )
    .await;
    let db = owner(&h).await;
    let (_, key) = h.join("first").await;
    let work = h.task_dir("first", task).join("work");
    fs::create_dir_all(h.dir("first").join("files")).unwrap();
    let runner = |name: &str, token: &str| {
        if case == "alias_root" {
            return lina_node::Runner::start(
                &h.dir(name).join("..").join(name),
                &h.core,
                token,
                1,
                &h.bin,
                &[],
            );
        }
        if !matches!(case, "relative" | "cache_link") {
            return h.runner(name, token, 1, &[]);
        }
        let cwd = std::env::current_dir().unwrap();
        let mut relative: PathBuf = cwd.components().skip(1).map(|_| "..").collect();
        relative.push(h.dir(name).strip_prefix("/").unwrap());
        assert!(relative.is_relative());
        lina_node::Runner::start(&relative, &h.core, token, 1, &h.bin, &[])
    };
    let node = runner("first", &key);
    wait("worker started", async || {
        work.join("ready").exists().then_some(())
    })
    .await;
    if matches!(case, "pointer" | "shared") {
        fs::create_dir_all(work.join("clips")).unwrap();
        fs::write(
            work.join(under),
            lina_core::large_files::Pointer {
                sha256: digest.parse().unwrap(),
                size: data.len() as u64,
            }
            .bytes(),
        )
        .unwrap();
    }
    let fetched = tokio::process::Command::new(crate::support::sibling_bin("lina-node"))
        .current_dir(&work)
        .args(["fetch", under])
        .output()
        .await
        .unwrap();
    assert!(
        fetched.status.success(),
        "{}",
        String::from_utf8_lossy(&fetched.stderr)
    );
    let attempt: i32 = db
        .query_one("SELECT attempt FROM goals.runs WHERE run_id=$1", &[&run.0])
        .await
        .unwrap()
        .get(0);
    if case == "shared" {
        assert!(
            tokio::process::Command::new(crate::support::sibling_bin("lina-node"))
                .current_dir(&work)
                .args(["fetch", &digest])
                .status()
                .await
                .unwrap()
                .success()
        );
    }
    let link = work.join("large").join(under);
    assert!(link.is_symlink());
    assert_eq!(fs::read(&link).unwrap(), data);
    if case == "existing" {
        fs::write(work.join("large/plain"), "ordinary").unwrap();
    }
    if case == "alias" {
        symlink(fs::read_link(&link).unwrap(), link.with_file_name("other")).unwrap();
    }
    if case == "escape" {
        symlink("../ready", link.with_file_name("escape")).unwrap();
    }
    send.send(()).unwrap();
    let row=wait("large save",async || db.query_opt("SELECT state,cause FROM goals.runs WHERE run_id=$1 AND (limit_until IS NOT NULL OR state NOT IN ('queued','running'))",&[&run.0]).await.unwrap()).await;
    drop(node);
    let before = texts(&asks(&h)[2].body, &["tool"]).pop().unwrap();
    assert!(before.contains(&digest), "{before}");
    if matches!(case, "alias" | "escape") {
        assert_eq!(row.get::<_, String>(0), "unverified");
        assert!(
            db.query_opt(
                "SELECT 1 FROM goals.resume_points WHERE run_id=$1 AND state='committed'",
                &[&run.0]
            )
            .await
            .unwrap()
            .is_none()
        );
        return;
    }
    assert_eq!(
        row.get::<_, String>(0),
        "queued",
        "{:?}",
        row.get::<_, Option<String>>(1)
    );
    let (dest, other) = if matches!(case, "evicted" | "redirected" | "unavailable") {
        fs::remove_file(h.dir("first").join("files").join(&digest)).unwrap();
        assert!(link.is_symlink() && !link.exists());
        if case == "redirected" {
            fs::remove_file(&link).unwrap();
            symlink("../ready", &link).unwrap();
        }
        ("first", key)
    } else {
        ("second", h.join("second").await.1)
    };
    let cache = h.dir(dest).join("files");
    if dest == "second" {
        assert!(!cache.exists());
    }
    if case == "cache_link" {
        fs::create_dir_all(h.dir(dest)).unwrap();
        symlink(h.dir("first").join("files"), &cache).unwrap();
    }
    if case == "existing" {
        let dir = h.task_dir("second", task).join("work/large");
        fs::create_dir_all(&dir).unwrap();
        symlink("../ready", dir.join("plain")).unwrap();
    }
    if matches!(case, "missing" | "unavailable") {
        fake.objects.lock().unwrap().clear();
    }
    if case == "download" {
        fake.put("files", &digest, b"wrong");
    }
    if matches!(case, "replaced" | "target_link") {
        fs::create_dir_all(&cache).unwrap();
        let target = cache.join(&digest);
        if case == "replaced" {
            fs::write(&target, vec![b'Q'; data.len()]).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o444)).unwrap();
        } else {
            symlink(fs::read_link(&link).unwrap(), target).unwrap();
        }
    }
    db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes',limit_until=now()-interval '6 minutes',not_before=now()-interval '6 minutes' WHERE run_id=$1",&[&run.0]).await.unwrap();
    let _resumed = runner(dest, &other);
    let final_row=wait("large resume",async || db.query_opt("SELECT state,cause FROM goals.runs WHERE run_id=$1 AND state NOT IN ('queued','running','checking')",&[&run.0]).await.unwrap()).await;
    if matches!(
        case,
        "download"
            | "target_link"
            | "existing"
            | "missing"
            | "redirected"
            | "cache_link"
            | "unavailable"
    ) {
        let cause = final_row.get::<_, String>(1);
        if case == "redirected" {
            assert!(!cache.join(&digest).exists());
            assert_eq!(fs::read_link(&link).unwrap(), Path::new("../ready"));
        }
        if matches!(case, "missing" | "unavailable" | "cache_link") {
            assert_eq!(cause, "resume: could not retrieve the large file");
        } else if case != "existing" {
            assert_eq!(cause, "resume: large file failed integrity verification");
        }
        assert_eq!(final_row.get::<_, String>(0), "unverified");
        assert_eq!(asks(&h).len(), 3);
        assert!(db.query_one("SELECT r.restored_claim IS NULL AND p.state='invalid' FROM goals.runs r JOIN goals.resume_points p USING(run_id) WHERE run_id=$1",&[&run.0]).await.unwrap().get::<_,bool>(0));
        return;
    }
    assert_eq!(
        final_row.get::<_, String>(0),
        "proven",
        "{:?}",
        final_row.get::<_, Option<String>>(1)
    );
    let read = texts(&asks(&h)[4].body, &["tool"]).pop().unwrap();
    assert!(read.contains(&digest), "{read}");
    let restored = h.task_dir(dest, task).join("work/large").join(under);
    assert_eq!(
        fs::read_link(&restored).unwrap(),
        h.dir(dest)
            .canonicalize()
            .unwrap()
            .join("files")
            .join(&digest)
    );
    assert_eq!(fs::read(&restored).unwrap(), data);
    if matches!(case, "shared" | "evicted") {
        let after: i32 = db
            .query_one("SELECT attempt FROM goals.runs WHERE run_id=$1", &[&run.0])
            .await
            .unwrap()
            .get(0);
        assert_eq!(attempt, after);
    }
    if case == "shared" {
        for dest in ["first", "second"] {
            let root = h.task_dir(dest, task).join("work/large");
            assert_eq!(
                fs::read_link(root.join(under)).unwrap(),
                fs::read_link(root.join(&digest)).unwrap()
            );
            assert_eq!(fs::read_dir(h.dir(dest).join("files")).unwrap().count(), 1);
        }
        let meta=db.query_one("SELECT (SELECT count(*)::int FROM jsonb_object_keys(pair->'large')), octet_length(pair::text) FROM goals.resume_points WHERE run_id=$1",&[&run.0]).await.unwrap();
        assert_eq!(meta.get::<_, i32>(0), 2);
        assert!(meta.get::<_, i32>(1) < 1024 * 1024);
    }
}
