use super::*;

#[tokio::test]
async fn stopping_a_failed_save_releases_the_task_while_writes_still_fail() {
    failed_save("stop_with_check", true, true).await;
    failed_save("stop_plain", false, true).await;
}

#[tokio::test]
async fn restoring_writes_delivers_the_original_end_once() {
    failed_save("save_with_check", true, false).await;
    failed_save("save_plain", false, false).await;
}

async fn failed_save(name: &str, checks: bool, stop: bool) {
    let h = Harness::with_args(name, &["--lease", LEASE]).await;
    let (_, token) = h.join("worker").await;
    // Leave room on loaded macOS CI runners so make test does not time out before writing checks.
    let condition = r#"{"command":{"argv":["make","test"],"timeout_secs":45,"stdout":"ok"}}"#;
    let finish = if checks {
        "printf 'test:\\n\\t@echo checked >> checks\\n\\t@echo ok\\n' > Makefile; printf 'result: done\\nstands: The work is ready.\\nnext: Review it.\\n' > RESULT.md"
    } else {
        "exit 1"
    };
    let brief =
        format!("echo once >> started; until test -f proceed; do sleep 0.1; done; {finish}");
    let (_, task, run) = h
        .queue_one(
            "save",
            TaskOpts {
                brief: &brief,
                done_when: if checks { condition } else { "done" },
                ..Default::default()
            },
        )
        .await;
    let _runner = h.runner("worker", &token, 1, &[]);
    let work = h.task_dir("worker", task).join("work");
    eventually("worker did not start", async || {
        work.join("started").is_file().then_some(())
    })
    .await;
    let claim: Uuid = h
        .shared(async |tx| {
            Ok(tx
                .query_one("SELECT claim FROM goals.runs WHERE run_id=$1", &[&run.0])
                .await?
                .get(0))
        })
        .await;
    let dir = h.dir("worker").join("end-reports");
    let name = format!(
        "{}.{}.{}",
        run.0,
        task.0,
        goals::resume::hash(claim.as_bytes())
    );
    let blocked = dir.join(&name);
    // The final rename fails after the encrypted bytes reach disk.
    fs::create_dir_all(&blocked).unwrap();
    fs::write(work.join("proceed"), b"").unwrap();
    let original = eventually("report never reached the failed rename", async || {
        let key = goals::delivery::Key::open(&dir).ok()?;
        fs::read_dir(&dir).ok()?.flatten().find_map(|entry| {
            let path = entry.path();
            if path.extension()? != "tmp" {
                return None;
            }
            key.read(&name, &fs::read(path).ok()?).ok()
        })
    })
    .await;
    let envelope: Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(envelope["checks"], checks);
    let digest = goals::resume::hash(&original);
    let observation = if stop {
        assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
        let next = h
            .queue_run(task, "echo started > next; sleep 30", None)
            .await;
        h.reaches(next, "running").await;
        tokio::time::timeout(Duration::from_secs(12), async {
            while !work.join("next").is_file() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the previous save still holds the task");
        assert!(blocked.is_dir());
        let (state, _, _, result, _) = run_info(&h.store, run).await;
        assert_eq!(state, "cancelled");
        assert!(result.is_none());
        assert!(h.shared(async |tx| goals::run_cancel(tx, next).await).await);
        None
    } else {
        fs::remove_dir(&blocked).unwrap();
        let obs = eventually("saved report did not settle", async || {
            h.shared(async |tx| {
                Ok(tx
                    .query_opt(
                        "SELECT (SELECT c.observation FROM goals.run_checks c WHERE c.run_id=e.run_id) \
                         FROM goals.end_reports e \
                         WHERE run_id=$1 AND digest=$2 AND state='recorded' \
                         AND (NOT $3 OR EXISTS(SELECT FROM goals.run_checks c WHERE c.run_id=e.run_id AND observation IS NOT NULL))",
                        &[&run.0, &digest, &checks],
                    )
                    .await?
                    .map(|r| r.get::<_, Option<Value>>(0)))
            })
            .await
        })
        .await;
        assert_eq!(fs::read_to_string(work.join("started")).unwrap(), "once\n");
        obs
    };
    let counts=h.shared(async |tx| Ok(tx.query_one("SELECT (SELECT count(*) FROM goals.end_reports WHERE run_id=$1), (SELECT count(*) FROM goals.run_checks WHERE run_id=$1)",&[&run.0]).await?)).await;
    assert_eq!(
        (counts.get::<_, i64>(0), counts.get::<_, i64>(1)),
        (i64::from(!stop), i64::from(!stop && checks))
    );
    if checks && !stop {
        let log_path = h.task_dir("worker", task).join("log.txt");
        let count = fs::read_to_string(work.join("checks")).unwrap_or_else(|err| {
            let log = fs::read_to_string(&log_path).unwrap_or_default();
            panic!("missing checks ({err}); observation={observation:?}; log={log}");
        });
        assert!(
            count == "checked\n",
            "unexpected checks: got {count:?}, expected \"checked\\n\"; observation={observation:?}; log={}",
            fs::read_to_string(&log_path).unwrap_or_default()
        );
    } else {
        assert!(!work.join("checks").exists());
    }
}
