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
async fn upstream_is_read_only_before_the_engine_resumes() {
    for mode in ["machine", "second", "changed"] {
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
            "SELECT 1 FROM goals.runs WHERE run_id=$1 AND limit_until IS NOT NULL",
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
    if mode == "changed" {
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
    }
    let (dest, key) = if mode != "machine" {
        assert!(!h.task_dir("second", r.report).exists());
        ("second", h.join("second").await.1)
    } else {
        ("machine", r.token.clone())
    };
    db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes',limit_until=now()-interval '6 minutes',not_before=now()-interval '6 minutes' WHERE run_id=$1",&[&run.0]).await.unwrap();
    let engine = h.bin.join("lina-engine");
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
    if mode == "changed" {
        wait("changed input rejected",async || db.query_opt("SELECT 1 FROM goals.runs r JOIN goals.resume_points p USING(run_id) WHERE run_id=$1 AND p.state='invalid' AND restored_claim IS NULL AND cause LIKE 'resume: inputs%'", &[&run.0]).await.unwrap()).await;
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
