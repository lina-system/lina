use lina_core::goals::lessons::{self, LessonReceipt, Outcome};
use lina_core::goals::{self, GoalId, NewRun, NewTask, RunId, StartedBy, TaskKind, TaskNeeds};
use lina_core::store::AgentId;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

use super::{Harness, ScriptedRunner, facts, json, shared};

async fn open_goal_in_area(h: &Harness, agent: &str, title: &str, area: Option<&str>) -> GoalId {
    let owner = AgentId::new(agent);
    let conv: Uuid = h
        .store
        .scoped(&owner, async |tx| {
            let q =
                "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
                VALUES (gen_random_uuid(), $1, 'goal', 'You are a LINA agent.')
                RETURNING conversation_id";
            Ok(tx.query_one(q, &[&agent]).await?.get(0))
        })
        .await
        .unwrap();
    shared(&h.store, async |tx| {
        goals::goal_open(tx, &owner, conv, title, "do it", area, None).await
    })
    .await
}

async fn queue_in_goal(
    h: &Harness,
    goal: GoalId,
    kind: TaskKind,
    brief: &str,
    tool: Option<&str>,
) -> (goals::TaskId, RunId) {
    shared(&h.store, async |tx| {
        let nt = NewTask {
            title: "ship".into(),
            purpose: "ship".into(),
            done_when: "it is shipped".into(),
            kind,
            brief: brief.into(),
            skills: Vec::new(),
            tool: tool.map(str::to_owned),
            after: Vec::new(),
            needs: TaskNeeds::own(Default::default()),
            secrets: Vec::new(),
            proof: Vec::new(),
            outward: Vec::new(),
        };
        let task = goals::plan_change(tx, goal, &[nt], &[]).await?[0];
        let run = goals::run_queue(
            tx,
            task,
            NewRun {
                brief,
                started_by: StartedBy::Plan,
                tool,
            },
        )
        .await?
        .unwrap();
        Ok((task, run))
    })
    .await
}

async fn poll_run(runner: &ScriptedRunner, tools: &[&str]) -> (RunId, String) {
    let polled = runner
        .poll_and_start(json!({"room": 1, "tools": tools, "claims": [], "facts": facts()}))
        .await;
    let given = &polled["run"];
    assert!(!given.is_null(), "expected a claimed run: {polled}");
    let run = RunId(given["run"].as_str().unwrap().parse().unwrap());
    let brief = given["brief"].as_str().unwrap().to_owned();
    (run, brief)
}

#[tokio::test]
async fn retro_lessons_carry_into_next_related_run_brief_and_record_versions() {
    let h = Harness::new("lessons_carry_rated").await;
    h.db.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let (_, token) = h.join("box").await;
    let runner = h.scripted(&token);

    let g1 = open_goal_in_area(&h, "alpha", "first album goal", Some("album")).await;
    assert!(
        h.shared(async |tx| {
            goals::goal_done(
                tx,
                g1,
                Some("finished"),
                &["Run focused tests".into()],
                &["Slow full workspace sweep".into()],
            )
            .await
        })
        .await
    );

    let retro_rows: Vec<(Uuid, i32, String, String, String)> = h
        .shared(async |tx| {
            Ok(tx
                .query(
                    "SELECT lesson_id, version, scope, text, outcome
                     FROM goals.lessons WHERE goal_id = $1 ORDER BY text",
                    &[&g1.0],
                )
                .await?
                .into_iter()
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
                .collect())
        })
        .await;
    assert_eq!(retro_rows.len(), 2, "expected retro lessons for g1");
    let avoid = retro_rows
        .iter()
        .find(|r| r.3.contains("Slow full workspace sweep"))
        .unwrap();
    let worked = retro_rows
        .iter()
        .find(|r| r.3.contains("Run focused tests"))
        .unwrap();
    assert_eq!(
        (avoid.1, avoid.2.as_str(), avoid.4.as_str()),
        (1, "area:album", "untested")
    );
    assert_eq!(
        (worked.1, worked.2.as_str(), worked.4.as_str()),
        (1, "area:album", "untested")
    );

    let worked_v2 = h
        .shared(async |tx| lessons::rate(tx, "alpha", worked.0, Outcome::Helpful).await)
        .await
        .unwrap();
    assert_eq!(
        (worked_v2.version, worked_v2.outcome),
        (2, Outcome::Helpful)
    );

    let unhelpful_v2 = h
        .shared(async |tx| {
            let l = lessons::record(
                tx,
                "alpha",
                None,
                "area:album",
                "Ignore failing checks",
                Outcome::Untested,
            )
            .await?;
            Ok(lessons::rate(tx, "alpha", l.id, Outcome::Unhelpful)
                .await?
                .unwrap())
        })
        .await;
    assert_eq!(
        (unhelpful_v2.version, unhelpful_v2.outcome),
        (2, Outcome::Unhelpful)
    );

    let billing_v1 = h
        .shared(async |tx| {
            lessons::record(
                tx,
                "alpha",
                None,
                "area:billing",
                "Check invoice currency",
                Outcome::Helpful,
            )
            .await
        })
        .await;
    let beta_v1 = h
        .shared(async |tx| {
            lessons::record(
                tx,
                "beta",
                None,
                "area:album",
                "Beta private lesson",
                Outcome::Helpful,
            )
            .await
        })
        .await;

    let g2 = open_goal_in_area(&h, "alpha", "second album goal", Some("album")).await;
    let (_, run2) = queue_in_goal(
        &h,
        g2,
        TaskKind::Other { doer: None },
        "do album work",
        Some("claude"),
    )
    .await;
    let (claimed2, brief2) = poll_run(&runner, &["claude"]).await;
    assert_eq!(claimed2, run2);
    assert!(brief2.contains("Run focused tests (helpful)"), "{brief2}");
    assert!(
        brief2.contains("Slow full workspace sweep (untested)"),
        "{brief2}"
    );
    assert!(!brief2.contains("Ignore failing checks"), "{brief2}");
    assert!(!brief2.contains("Check invoice currency"), "{brief2}");
    assert!(!brief2.contains("Beta private lesson"), "{brief2}");

    let mut received2 = h
        .shared(async |tx| lessons::received_by_run(tx, run2).await)
        .await;
    received2.sort_by_key(|r| (r.lesson_id, r.version));
    let mut expected2 = vec![
        LessonReceipt {
            lesson_id: worked.0,
            version: 2,
        },
        LessonReceipt {
            lesson_id: avoid.0,
            version: 1,
        },
    ];
    expected2.sort_by_key(|r| (r.lesson_id, r.version));
    assert_eq!(received2, expected2);
    assert_eq!(
        runner
            .end(
                &run2.0.to_string(),
                &h.shared(async |tx| {
                    Ok(tx
                        .query_one(
                            "SELECT claim::text FROM goals.runs WHERE run_id = $1",
                            &[&run2.0],
                        )
                        .await?
                        .get::<_, String>(0))
                })
                .await,
                "done"
            )
            .await,
        reqwest::StatusCode::NO_CONTENT
    );

    let worked_v3 = h
        .shared(async |tx| lessons::rate(tx, "alpha", worked.0, Outcome::Unhelpful).await)
        .await
        .unwrap();
    assert_eq!(
        (worked_v3.version, worked_v3.outcome),
        (3, Outcome::Unhelpful)
    );

    let g3 = open_goal_in_area(&h, "alpha", "third album goal", Some("album")).await;
    let (_, run3) = queue_in_goal(
        &h,
        g3,
        TaskKind::Other { doer: None },
        "more album work",
        Some("claude"),
    )
    .await;
    let (_, brief3) = poll_run(&runner, &["claude"]).await;
    assert!(!brief3.contains("Run focused tests"), "{brief3}");
    assert!(
        brief3.contains("Slow full workspace sweep (untested)"),
        "{brief3}"
    );
    assert_eq!(
        h.shared(async |tx| lessons::received_by_run(tx, run3).await)
            .await,
        vec![LessonReceipt {
            lesson_id: avoid.0,
            version: 1,
        }]
    );
    let mut got_after = h
        .shared(async |tx| lessons::received_by_run(tx, run2).await)
        .await;
    got_after.sort_by_key(|r| (r.lesson_id, r.version));
    assert_eq!(
        got_after, received2,
        "earlier run receipt must keep the version it received"
    );

    let g4 = open_goal_in_area(&h, "alpha", "billing goal", Some("billing")).await;
    let (_, run4) = queue_in_goal(
        &h,
        g4,
        TaskKind::Other { doer: None },
        "do billing",
        Some("claude"),
    )
    .await;
    let (_, brief4) = poll_run(&runner, &["claude"]).await;
    assert!(
        brief4.contains("Check invoice currency (helpful)"),
        "{brief4}"
    );
    assert!(!brief4.contains("Slow full workspace sweep"), "{brief4}");
    assert!(!brief4.contains("Beta private lesson"), "{brief4}");
    assert_eq!(
        h.shared(async |tx| lessons::received_by_run(tx, run4).await)
            .await,
        vec![LessonReceipt {
            lesson_id: billing_v1.id,
            version: 1,
        }]
    );
    assert_ne!(beta_v1.id, billing_v1.id);
}

#[tokio::test]
async fn repo_scoped_retro_and_shell_runs_skip_lessons() {
    let h = Harness::new("lessons_repo_shell").await;
    let (_, token) = h.join("box").await;
    let runner = h.scripted(&token);

    let g1 = open_goal_in_area(&h, "alpha", "repo a done", None).await;
    let (t1, r1) = queue_in_goal(
        &h,
        g1,
        TaskKind::Code {
            repo: "org/repo-a".into(),
            base: Some("main".into()),
        },
        "fix repo a",
        Some("claude"),
    )
    .await;
    let _ = t1;
    let claimed = h
        .shared(async |tx| {
            let m = tx
                .query_one("SELECT node_id FROM public.nodes WHERE name = 'box'", &[])
                .await?
                .get::<_, Uuid>(0);
            goals::run_claim(
                tx,
                lina_core::nodes::MachineId(m),
                &["claude".into()],
                &[],
                std::time::Duration::from_secs(60),
            )
            .await
        })
        .await
        .unwrap();
    assert_eq!(claimed.run, r1);
    assert!(
        h.shared(async |tx| {
            goals::run_end(
                tx,
                r1,
                claimed.claim,
                goals::End {
                    cause: "exit",
                    exit_code: Some(0),
                    result: Some("done"),
                    head: None,
                },
            )
            .await
        })
        .await
    );
    assert!(
        h.shared(async |tx| { goals::run_check(tx, r1, goals::Check::Proven).await })
            .await
    );
    assert!(
        h.shared(async |tx| {
            goals::goal_done(tx, g1, Some("done"), &["Check repo-a lint".into()], &[]).await
        })
        .await
    );

    let g_shell = open_goal_in_area(&h, "alpha", "shell repo a", None).await;
    let (_, run_shell) = queue_in_goal(
        &h,
        g_shell,
        TaskKind::Code {
            repo: "org/repo-a".into(),
            base: Some("main".into()),
        },
        "printf 'ok\\n'",
        Some(goals::node_tools::SHELL),
    )
    .await;
    let (claimed_shell, shell_brief) = poll_run(&runner, &[goals::node_tools::SHELL]).await;
    assert_eq!(claimed_shell, run_shell);
    assert_eq!(shell_brief, "printf 'ok\\n'");
    assert!(
        h.shared(async |tx| lessons::received_by_run(tx, run_shell).await)
            .await
            .is_empty()
    );

    let g_b = open_goal_in_area(&h, "alpha", "repo b work", None).await;
    let (_, run_b) = queue_in_goal(
        &h,
        g_b,
        TaskKind::Code {
            repo: "org/repo-b".into(),
            base: Some("main".into()),
        },
        "work repo b",
        Some("claude"),
    )
    .await;
    let (_, brief_b) = poll_run(&runner, &["claude"]).await;
    assert!(!brief_b.contains("Check repo-a lint"), "{brief_b}");
    assert!(
        h.shared(async |tx| lessons::received_by_run(tx, run_b).await)
            .await
            .is_empty()
    );

    let g_a2 = open_goal_in_area(&h, "alpha", "repo a next", None).await;
    let (_, run_a2) = queue_in_goal(
        &h,
        g_a2,
        TaskKind::Code {
            repo: "org/repo-a".into(),
            base: Some("main".into()),
        },
        "work repo a again",
        Some("claude"),
    )
    .await;
    let (_, brief_a2) = poll_run(&runner, &["claude"]).await;
    assert!(
        brief_a2.contains("Check repo-a lint (untested)"),
        "{brief_a2}"
    );
    assert_eq!(
        h.shared(async |tx| lessons::received_by_run(tx, run_a2).await)
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn lessons_deduplicate_recompleted_retro_and_enforce_constraints_and_append_only() {
    let h = Harness::new("lessons_constraints").await;
    let g1 = open_goal_in_area(&h, "alpha", "dedup goal", Some("album")).await;
    assert!(
        h.shared(async |tx| {
            goals::goal_done(tx, g1, Some("done"), &["Run focused tests".into()], &[]).await
        })
        .await
    );
    // Re-calling goal_done on an already-done goal returns false and writes no duplicate lesson.
    assert!(
        !h.shared(async |tx| {
            goals::goal_done(tx, g1, Some("done"), &["Run focused tests".into()], &[]).await
        })
        .await
    );
    let count: i64 = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT count(*) FROM goals.lessons WHERE goal_id = $1",
                    &[&g1.0],
                )
                .await?
                .get(0))
        })
        .await;
    assert_eq!(count, 1);

    let err_code = |err: lina_core::store::StoreError| match err {
        lina_core::store::StoreError::Postgres(e) => e.code().cloned(),
        other => panic!("expected postgres error, got {other:?}"),
    };

    let bad_outcome = h
        .store
        .shared(async |tx| {
            tx.execute(
                "INSERT INTO goals.lessons (lesson_id, version, agent, scope, text, outcome)
                 VALUES (gen_random_uuid(), 1, 'alpha', 'area:album', 'text', 'maybe')",
                &[],
            )
            .await?;
            Ok(())
        })
        .await;
    assert_eq!(
        err_code(bad_outcome.unwrap_err()),
        Some(SqlState::CHECK_VIOLATION)
    );

    let bad_scope = h
        .store
        .shared(async |tx| {
            tx.execute(
                "INSERT INTO goals.lessons (lesson_id, version, agent, scope, text, outcome)
                 VALUES (gen_random_uuid(), 1, 'alpha', '   ', 'text', 'untested')",
                &[],
            )
            .await?;
            Ok(())
        })
        .await;
    assert_eq!(
        err_code(bad_scope.unwrap_err()),
        Some(SqlState::CHECK_VIOLATION)
    );

    let bad_update = h
        .store
        .shared(async |tx| {
            tx.execute("UPDATE goals.lessons SET outcome = 'helpful'", &[])
                .await?;
            Ok(())
        })
        .await;
    assert_eq!(
        err_code(bad_update.unwrap_err()),
        Some(SqlState::INSUFFICIENT_PRIVILEGE)
    );

    let bad_delete = h
        .store
        .shared(async |tx| {
            tx.execute("DELETE FROM goals.lessons", &[]).await?;
            Ok(())
        })
        .await;
    assert_eq!(
        err_code(bad_delete.unwrap_err()),
        Some(SqlState::INSUFFICIENT_PRIVILEGE)
    );
}

#[tokio::test]
async fn failed_handoff_records_no_lesson_receipts() {
    let h = Harness::new("lessons_failed_handoff").await;
    let (_, token) = h.join("box").await;
    let runner = h.scripted(&token);

    h.shared(async |tx| {
        lessons::record(
            tx,
            "alpha",
            None,
            "area:album",
            "Keep checks focused",
            Outcome::Helpful,
        )
        .await
    })
    .await;

    let goal = open_goal_in_area(&h, "alpha", "secret handoff failure", Some("album")).await;
    let run = shared(&h.store, async |tx| {
        let entry = lina_core::permissions::secrets::Entry {
            item: "api-key".into(),
            field: "value".into(),
            env: "API_KEY".into(),
            file: false,
        };
        super::person_names(tx, goal, std::slice::from_ref(&entry.item)).await?;
        let nt = NewTask {
            title: "ship".into(),
            purpose: "ship".into(),
            done_when: "it is shipped".into(),
            kind: TaskKind::Other { doer: None },
            brief: "use api key".into(),
            skills: Vec::new(),
            tool: Some("claude".into()),
            after: Vec::new(),
            needs: TaskNeeds::own(Default::default()),
            secrets: vec![entry],
            proof: Vec::new(),
            outward: Vec::new(),
        };
        let task = goals::plan_change(tx, goal, &[nt], &[]).await?[0];
        Ok(goals::run_queue(
            tx,
            task,
            NewRun {
                brief: "use api key",
                started_by: StartedBy::Plan,
                tool: Some("claude"),
            },
        )
        .await?
        .unwrap())
    })
    .await;

    let polled = runner
        .poll_and_start(json!({"room": 1, "tools": ["claude"], "claims": [], "facts": facts()}))
        .await;
    assert!(polled["run"].is_null(), "expected failed handoff: {polled}");
    assert!(
        h.shared(async |tx| lessons::received_by_run(tx, run).await)
            .await
            .is_empty(),
        "run that failed handoff must record no lesson receipts"
    );
}
