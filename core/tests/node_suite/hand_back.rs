use super::*;

fn command(id: &str, cmd: &str) -> Step {
    at_once(Reply::Asked(
        vec![call(id, "bash", json!({"command":cmd}))],
        usage(100, 20),
    ))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hand_back_preserves_the_pushed_input_across_a_wait() {
    for mode in ["first", "second", "taken"] {
        check_hand_back(mode).await;
    }
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hand_back_rejects_changed_input() {
    check_hand_back("changed").await;
}
async fn check_hand_back(mode: &str) {
    use lina_core::goals::{Moved, branch_hand_back, branch_take_over};
    let changed = mode == "changed";
    let mut steps = vec![
        command("one", "head -1 owner.txt; printf 1 >> scratch"),
        command("two", "printf 2 >> scratch"),
        command(
            "three",
            "printf 3 >> scratch; git add scratch; git -c user.name=Worker -c user.email=worker@example.invalid commit -qm progress",
        ),
        at_once(Reply::Limited(600)),
    ];
    for i in 4..8 {
        steps.push(command(
            &format!("step{i}"),
            &format!("printf {i} >> scratch"),
        ));
    }
    steps.push(command("eight", &format!("printf 8 >> scratch; {WRITE_REPORT}; git add scratch report.md; git -c user.name=Worker -c user.email=worker@example.invalid commit -qm finished")));
    steps.push(at_once(Reply::Stream(
        vec!["Done.".into()],
        Some(usage(180, 3)),
    )));
    let (h, _gate) = start(&format!("branch_{mode}"), steps).await;
    for name in ["follow-playbook", "principle-prove-it-works", "tdd"] {
        skill(&h, name);
    }
    let origin = lina_node::origin(&h.scratch.0);
    let (task, _) = queue_engine(
        &h,
        TaskOpts {
            brief: "Check the owner's changes.",
            kind: TaskKind::Code {
                repo: origin.display().to_string(),
                base: None,
            },
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        h.shared(async |tx| branch_take_over(tx, task).await).await,
        Moved::Moved
    );
    let seed = h.scratch.0.join("seed");
    fs::write(seed.join("owner.txt"), "from-owner\n").unwrap();
    git(&seed, &["add", "owner.txt"]);
    git(&seed, &["commit", "-qm", "owner"]);
    let at = git(&seed, &["rev-parse", "HEAD"]);
    git(
        &seed,
        &[
            "push",
            "-q",
            origin.to_str().unwrap(),
            &format!("HEAD:refs/heads/lina/{}-2", task.0),
        ],
    );
    assert_eq!(
        h.shared(async |tx| branch_hand_back(tx, task, &at).await)
            .await,
        Moved::Moved
    );
    let db = owner(&h).await;
    let run: Uuid = db
        .query_one(
            "SELECT run_id FROM goals.runs WHERE task_id=$1 AND state='queued'",
            &[&task.0],
        )
        .await
        .unwrap()
        .get(0);
    let attempt: i32 = db
        .query_one("SELECT attempt FROM goals.runs WHERE run_id=$1", &[&run])
        .await
        .unwrap()
        .get(0);
    let (_, key) = h.join("first").await;
    let node = h.runner("first", &key, 1, &[]);
    let row=wait("handed back",async ||db.query_opt("SELECT t.branch_holder,t.handed_head,t.branch_start,r.state,r.cause FROM goals.tasks t JOIN goals.runs r USING(task_id) WHERE run_id=$1 AND (limit_until IS NOT NULL OR r.state NOT IN ('queued','running'))",&[&run]).await.unwrap()).await;
    drop(node);
    assert_eq!(
        row.get::<_, String>(3),
        "queued",
        "{:?}",
        row.get::<_, Option<String>>(4)
    );
    assert_eq!(row.get::<_, String>(0), "run");
    assert_eq!(row.get::<_, Option<String>>(1), None);
    assert_eq!(row.get::<_, String>(2), at);
    assert_eq!(asks(&h).len(), 4);
    let work = h.task_dir("first", task).join("work");
    let progress = git(&work, &["rev-parse", "HEAD"]);
    assert_ne!(progress, at);
    assert_eq!(git(&work, &["rev-parse", "HEAD^"]), at);
    assert_eq!(
        fs::read_to_string(h.task_dir("first", task).join("work/scratch")).unwrap(),
        "123"
    );
    assert!(
        texts(&asks(&h)[1].body, &["tool"])
            .join(" ")
            .contains("from-owner")
    );
    if mode == "taken" {
        assert_eq!(
            h.shared(async |tx| branch_take_over(tx, task).await).await,
            Moved::Moved
        );
        assert_eq!(h.run_state(RunId(run)).await, "cancelled");
        let answer = h.scripted(&key).poll(1, &[]).await;
        assert!(answer["run"].is_null());
        assert_eq!(asks(&h).len(), 4);
        return;
    }
    if changed {
        db.execute(
            "UPDATE goals.tasks SET branch_start=repeat('a',40) WHERE task_id=$1",
            &[&task.0],
        )
        .await
        .unwrap();
    }
    let (dest, other) = if mode == "first" {
        ("first", key)
    } else {
        assert!(!h.task_dir("second", task).exists());
        ("second", h.join("second").await.1)
    };
    db.execute("UPDATE goals.runs SET state_at=now()-interval '7 minutes',limit_until=now()-interval '6 minutes',not_before=now()-interval '6 minutes' WHERE run_id=$1",&[&run]).await.unwrap();
    let _second = h.runner(dest, &other, 1, &[]);
    let result=wait("branch decision",async ||db.query_opt("SELECT r.state,r.cause,p.state,r.restored_claim IS NULL FROM goals.runs r JOIN goals.resume_points p USING(run_id) WHERE r.run_id=$1 AND r.state NOT IN ('running','queued','checking')",&[&run]).await.unwrap()).await;
    let requests = asks(&h);
    let saved = result.get::<_, String>(2);
    if changed {
        assert_eq!(saved, "invalid");
        assert_eq!(requests.len(), 4);
        assert!(result.get::<_, bool>(3));
    } else {
        assert_eq!(requests.len(), 10);
        assert_eq!(result.get::<_, String>(0), "unverified");
        assert!(result.get::<_, String>(1).contains("needs review"));
        for req in &requests[4..] {
            assert_eq!(
                texts(&req.body, &["user"])
                    .join(" ")
                    .matches("Check the owner's changes.")
                    .count(),
                1
            );
        }
        let after: i32 = db
            .query_one("SELECT attempt FROM goals.runs WHERE run_id=$1", &[&run])
            .await
            .unwrap()
            .get(0);
        assert_eq!(attempt, after);
        assert_eq!(
            git(&origin, &["rev-parse", &format!("lina/{}-2^", task.0)]),
            progress
        );
        let base: String = db
            .query_one(
                "SELECT started_runtime->>'checkout' FROM goals.runs WHERE run_id=$1",
                &[&run],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(base, at);
        assert_eq!(
            git(&origin, &["show", &format!("lina/{}-2:scratch", task.0)]),
            "12345678"
        );
    }
}
