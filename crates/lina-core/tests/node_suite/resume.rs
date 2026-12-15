use super::*;

fn command(id: &str, cmd: &str) -> Step {
    at_once(Reply::Asked(
        vec![call(id, "bash", json!({"command":cmd}))],
        usage(100, 20),
    ))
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
        let journal = dir.join(run.0.to_string()).join("session.jsonl");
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
            ("second", h.join("second").await.1)
        } else {
            ("original", key)
        };
        db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes',limit_until=now()-interval '6 minutes',not_before=now()-interval '6 minutes' WHERE run_id=$1",&[&run.0]).await.unwrap();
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
    let journal = h
        .task_dir("original", task)
        .join(run.0.to_string())
        .join("session.jsonl");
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
