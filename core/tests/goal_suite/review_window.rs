use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::common::*;
use lina_core::{
    artifacts,
    goals::{self, CleanupOutcome, REVIEW_WINDOW, Verdict, verify},
};
use serde_json::{Value, json};

const DONE_NOTES: &str = "artifacts: notes.md\nresult: done\ntitle: Ship\nstands: It shipped.\nnext: Review it.\n\nNotes.";
const BLOCKED_NOTES: &str = "result: blocked\nstands: Waiting.\nnext: Unblock.\nneeds: access\n";
const CODE_HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

fn fake_clock() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn core_skills(home: &Path, names: &[&str]) {
    fs::create_dir_all(home.join("skills")).unwrap();
    for name in names {
        let copied = std::process::Command::new("cp")
            .arg("-R")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../toolbox/skills")
                    .join(name),
            )
            .arg(home.join("skills"))
            .status()
            .unwrap();
        assert!(copied.success());
    }
}

fn research_uploads(figure: &str) -> [(&'static str, Vec<u8>); 3] {
    let quote = format!("Rainfall in 2024 was {figure} mm");
    let sources = json!({
        "sources": [{"id": "s1", "title": "Harbor Town Water Report", "url": "https://reports.example/water",
            "published_on": null, "period_start": null, "period_end": null,
            "read_at": "2026-12-10T09:30:00+09:00", "capture": "page.html"}],
        "claims": [{"id": "c1", "evidence": [{"source": "s1", "quote": quote, "value": figure}]}]
    });
    [
        (
            "report.md",
            format!("{quote}.\n\n| Harbor Town Water Report | unknown | unknown | 2026-12-10 |\n")
                .into_bytes(),
        ),
        ("sources.json", sources.to_string().into_bytes()),
        (
            "page.html",
            b"<p>Rainfall in 2024 was 1,240 mm</p>".to_vec(),
        ),
    ]
}

fn operations_uploads() -> Vec<(&'static str, Vec<u8>)> {
    let before = json!({"taken_at": "2026-12-15T10:00:00+09:00", "checks": [
        {"service": "web", "check": "http", "healthy": true, "detail": "HTTP 200"},
        {"service": "db", "check": "tcp", "healthy": true}
    ]});
    let after = json!({"taken_at": "2026-12-15T10:05:00+09:00", "rolled_back": false, "checks": [
        {"service": "web", "check": "http", "healthy": true, "detail": "HTTP 200"},
        {"service": "db", "check": "tcp", "healthy": true}
    ]});
    vec![
        ("change.md", b"Moved web to the new release.\n".to_vec()),
        ("health-before.json", before.to_string().into_bytes()),
        ("health-after.json", after.to_string().into_bytes()),
    ]
}

async fn run_row(s: &Store, run: RunId) -> Value {
    q1(
        s,
        "SELECT to_jsonb(r) FROM goals.runs r WHERE run_id = $1",
        &[&run.0],
    )
    .await
}

async fn states(s: &Store, run: RunId) -> (String, String) {
    row2(
        s,
        "SELECT r.state, t.state FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE r.run_id = $1",
        &[&run.0],
    )
    .await
}

async fn review_deadline(s: &Store, run: RunId) -> Option<SystemTime> {
    shared(s, async |tx| goals::review_deadline(tx, run).await).await
}

async fn run_events(s: &Store, run: RunId) -> i64 {
    q1(
        s,
        "SELECT count(*) FROM public.events WHERE source = 'goals' AND kind = 'run' AND id = $1",
        &[&run.0.to_string()],
    )
    .await
}

async fn claim_tool(s: &Store, machine: MachineId, tool: &str) -> Claimed {
    let tools = [tool.to_owned()];
    shared(s, async |tx| {
        claim_started(tx, machine, &tools, Duration::from_secs(600)).await
    })
    .await
    .unwrap()
}

async fn pin_kit(s: &Store, home: &Path, run: RunId) {
    let folder = goals::run_skills::Folder::read(&home.join("skills")).unwrap();
    let sql = "UPDATE goals.runs SET started_runtime = started_runtime || jsonb_build_object('kit', $2::text) WHERE run_id = $1";
    assert_eq!(exec(s, sql, &[&run.0, &folder.version]).await, 1);
}

#[allow(clippy::too_many_arguments)]
async fn start_run(
    s: &Store,
    home: &Path,
    machine: MachineId,
    kind: TaskKind,
    tool: &str,
    skills: &[&str],
    done_when: &str,
    needs: goals::TaskNeeds,
    follow_on: bool,
    uploads: Vec<(&str, Vec<u8>)>,
) -> (GoalId, TaskId, Claimed) {
    let mut spec = new_task("Primary task", kind);
    spec.done_when = done_when.into();
    spec.tool = Some(tool.into());
    spec.skills = skills.iter().map(|s| (*s).to_owned()).collect();
    spec.needs = needs;
    let mut specs = vec![spec];
    if follow_on {
        let mut next = new_task("Follow-on task", other());
        next.after = vec![1];
        next.done_when = NOTES_CONDITION.into();
        specs.push(next);
    }
    let (goal, _, tasks) = open_goal(s, "alpha", "Review window goal", "Ship it", &specs).await;
    let nr = NewRun {
        brief: "do it",
        started_by: StartedBy::Plan,
        tool: Some(tool),
    };
    let run = shared(s, async |tx| {
        Ok(goals::run_queue(tx, tasks[0], nr).await?.unwrap())
    })
    .await;
    let claimed = claim_tool(s, machine, tool).await;
    assert_eq!(claimed.run, run);
    if !skills.is_empty() {
        pin_kit(s, home, run).await;
    }
    for (name, bytes) in uploads {
        assert!(
            artifacts::keep(s, home, run, claimed.claim, name, bytes)
                .await
                .unwrap()
        );
    }
    (goal, tasks[0], claimed)
}

#[tokio::test]
async fn done_report_opens_review_window_across_run_kinds_and_holds_side_effects_until_deadline() {
    let (_db, s) = store("review_window_all_kinds").await;
    let home = temp_dir("review-window-all-kinds");
    core_skills(&home, &["sourcechk", "operations-health"]);
    let (machine, _) =
        join_machine(&s, "box", &["lina-engine", "claude", "shell", "omo"], &[]).await;
    let t0 = fake_clock();

    // Non-done reports do not start a review deadline.
    for (label, report) in [("blocked", Some(BLOCKED_NOTES)), ("missing", None)] {
        let (_, _, cl) = start_run(
            &s,
            &home,
            machine,
            other(),
            "claude",
            &[],
            NOTES_CONDITION,
            Default::default(),
            false,
            vec![],
        )
        .await;
        let end = End {
            cause: "exit",
            exit_code: Some(0),
            result: report,
            head: None,
        };
        assert!(
            shared(&s, async |tx| goals::run_end_at(
                tx, cl.run, cl.claim, end, t0
            )
            .await)
            .await
        );
        assert_eq!(review_deadline(&s, cl.run).await, None, "{label}");
    }

    let research_files = research_uploads("1,240").to_vec();
    let ops_files = operations_uploads();
    let shell_needs: goals::TaskNeeds = serde_json::from_value(json!({"no_wake": true})).unwrap();
    let cases = [
        (
            "other",
            other(),
            "claude",
            &[][..],
            NOTES_CONDITION,
            goals::TaskNeeds::default(),
            true,
            vec![("notes.md", b"ok".to_vec())],
            DONE_NOTES.to_owned(),
            None,
        ),
        (
            "research",
            other(),
            "lina-engine",
            &["research-report"][..],
            r#"{"nonempty_files":["report.md","sources.json"]}"#,
            goals::TaskNeeds::default(),
            false,
            research_files,
            "artifacts: report.md, sources.json, page.html\nresult: done\nstands: Checked.\nnext: Review.\n".to_owned(),
            None,
        ),
        (
            "operations",
            other(),
            "lina-engine",
            &["operations-change"][..],
            r#"{"nonempty_files":["change.md","health-before.json","health-after.json"]}"#,
            goals::TaskNeeds::default(),
            false,
            ops_files,
            "artifacts: change.md, health-before.json, health-after.json\nresult: done\nstands: Healthy.\nnext: Review.\n".to_owned(),
            None,
        ),
        (
            "shell_no_wake",
            other(),
            "shell",
            &[][..],
            NOTES_CONDITION,
            shell_needs,
            false,
            vec![("notes.md", b"shell ok".to_vec())],
            DONE_NOTES.to_owned(),
            None,
        ),
        (
            "omo_external",
            other(),
            "omo",
            &[][..],
            NOTES_CONDITION,
            goals::TaskNeeds::default(),
            false,
            vec![("notes.md", b"ext ok".to_vec())],
            DONE_NOTES.to_owned(),
            None,
        ),
        (
            "code",
            TaskKind::Code {
                repo: "example/chairs".into(),
                base: None,
            },
            "omo",
            &[][..],
            "Branch review",
            goals::TaskNeeds::default(),
            false,
            vec![],
            "result: done\nstands: Pushed.\nnext: Review.\n".to_owned(),
            Some(CODE_HEAD),
        ),
    ];

    for (label, kind, tool, skills, done_when, needs, follow_on, uploads, report, head) in cases {
        let (goal, _, cl) = start_run(
            &s, &home, machine, kind, tool, skills, done_when, needs, follow_on, uploads,
        )
        .await;
        let end = End {
            cause: "exit",
            exit_code: Some(0),
            result: Some(&report),
            head,
        };
        assert!(
            shared(&s, async |tx| goals::run_end_at(
                tx, cl.run, cl.claim, end, t0
            )
            .await)
            .await,
            "{label}"
        );
        assert_eq!(
            review_deadline(&s, cl.run).await,
            Some(t0 + REVIEW_WINDOW),
            "{label}: expected stored deadline"
        );

        verify::one_at(&s, &home, cl.run, None, t0 + Duration::from_secs(10))
            .await
            .unwrap();
        let row = run_row(&s, cl.run).await;
        if label == "code" {
            assert_eq!(
                states(&s, cl.run).await,
                ("unverified".into(), "planned".into()),
                "{label}"
            );
            assert_eq!(row["verification_outcome"], json!("unverified"), "{label}");
            // Accepting before the deadline is refused.
            let early = shared(&s, async |tx| {
                goals::run_verdict_at(
                    tx,
                    cl.run,
                    &alpha(),
                    Verdict::Accepted,
                    "Looks good",
                    t0 + REVIEW_WINDOW - Duration::from_secs(1),
                )
                .await
            })
            .await;
            assert!(!early, "{label}: accept must wait for deadline");
            assert_eq!(
                states(&s, cl.run).await,
                ("unverified".into(), "planned".into()),
                "{label}"
            );

            let at_deadline = shared(&s, async |tx| {
                goals::run_verdict_at(
                    tx,
                    cl.run,
                    &alpha(),
                    Verdict::Accepted,
                    "Looks good",
                    t0 + REVIEW_WINDOW,
                )
                .await
            })
            .await;
            assert!(at_deadline, "{label}: accept should succeed at deadline");
            assert_eq!(
                states(&s, cl.run).await,
                ("accepted".into(), "done".into()),
                "{label}"
            );
            assert_eq!(
                run_row(&s, cl.run).await["verification_outcome"],
                json!("accepted")
            );
            continue;
        }

        // Automated verification passed, but run stays `checking` (task `planned`) during the window.
        assert_eq!(
            states(&s, cl.run).await,
            ("checking".into(), "planned".into()),
            "{label}"
        );
        assert_eq!(row["verification_outcome"], json!("proven"), "{label}");
        assert!(row["verified_by"].is_null(), "{label}");
        assert!(
            !shared(&s, async |tx| goals::goal_done(
                tx,
                goal,
                Some("done"),
                &[],
                &[]
            )
            .await)
            .await,
            "{label}"
        );
        assert_eq!(goal_state(&s, goal).await, "open", "{label}");
        if follow_on {
            let follow_runs: i64 = q1(
                &s,
                "SELECT count(*) FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = $1 AND t.n = 2",
                &[&goal.0],
            )
            .await;
            assert_eq!(
                follow_runs, 0,
                "follow-on task must stay blocked during review window"
            );
        }

        // Re-check 1s before the deadline keeps it `checking` and emits no redundant run event.
        let events_before = run_events(&s, cl.run).await;
        verify::one_at(
            &s,
            &home,
            cl.run,
            None,
            t0 + REVIEW_WINDOW - Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(
            states(&s, cl.run).await,
            ("checking".into(), "planned".into()),
            "{label}"
        );
        assert_eq!(
            run_events(&s, cl.run).await,
            events_before,
            "{label}: no duplicate event"
        );

        // At the deadline, re-verification succeeds and finalizes run + task.
        verify::one_at(&s, &home, cl.run, None, t0 + REVIEW_WINDOW)
            .await
            .unwrap();
        assert_eq!(
            states(&s, cl.run).await,
            ("proven".into(), "done".into()),
            "{label}"
        );
        let done_row = run_row(&s, cl.run).await;
        assert_eq!(done_row["verified_by"], json!("core"), "{label}");
        assert_eq!(done_row["verification_outcome"], json!("proven"), "{label}");
    }
}

#[tokio::test]
async fn objection_before_deadline_returns_run_to_not_done_with_reason() {
    let (_db, s) = store("review_window_objection").await;
    let home = temp_dir("review-window-objection");
    let (machine, _) = join_machine(&s, "box", &["claude", "omo"], &[]).await;
    let t0 = fake_clock();

    // 1. Objection on `checking` run after automated verification already passed.
    let (goal, _, cl) = start_run(
        &s,
        &home,
        machine,
        other(),
        "claude",
        &[],
        NOTES_CONDITION,
        Default::default(),
        true,
        vec![("notes.md", b"ok".to_vec())],
    )
    .await;
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(DONE_NOTES),
        head: None,
    };
    assert!(
        shared(&s, async |tx| goals::run_end_at(
            tx, cl.run, cl.claim, end, t0
        )
        .await)
        .await
    );
    verify::one_at(&s, &home, cl.run, None, t0 + Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        run_row(&s, cl.run).await["verification_outcome"],
        json!("proven")
    );

    let objected = shared(&s, async |tx| {
        goals::run_object_at(
            tx,
            cl.run,
            "reviewer",
            "missing totals reconciliation",
            t0 + Duration::from_secs(120),
        )
        .await
    })
    .await;
    assert!(objected);
    assert_eq!(
        states(&s, cl.run).await,
        ("rejected".into(), "planned".into())
    );
    let row = run_row(&s, cl.run).await;
    assert_eq!(row["cause"], json!("missing totals reconciliation"));
    assert_eq!(row["verified_by"], json!("reviewer"));
    assert_eq!(
        row["review_objection"],
        json!("missing totals reconciliation")
    );
    assert_eq!(row["review_objected_by"], json!("reviewer"));
    assert_eq!(row["verification_outcome"], json!("proven"));
    assert_eq!(goal_state(&s, goal).await, "open");

    // Duplicate objection and post-deadline verify pass cannot alter the rejected run.
    assert!(
        !shared(&s, async |tx| {
            goals::run_object_at(tx, cl.run, "other", "second", t0 + Duration::from_secs(130)).await
        })
        .await
    );
    verify::one_at(
        &s,
        &home,
        cl.run,
        None,
        t0 + REVIEW_WINDOW + Duration::from_secs(1),
    )
    .await
    .unwrap();
    assert_eq!(
        states(&s, cl.run).await,
        ("rejected".into(), "planned".into())
    );
    let follow_runs: i64 = q1(
        &s,
        "SELECT count(*) FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE t.goal_id = $1 AND t.n = 2",
        &[&goal.0],
    )
    .await;
    assert_eq!(follow_runs, 0);

    // 2. Objection on `unverified` code run before deadline returns it to rejected.
    let (_, _, code_cl) = start_run(
        &s,
        &home,
        machine,
        TaskKind::Code {
            repo: "example/chairs".into(),
            base: None,
        },
        "omo",
        &[],
        "Branch review",
        Default::default(),
        false,
        vec![],
    )
    .await;
    let code_end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("result: done\nstands: Pushed.\nnext: Review.\n"),
        head: Some(CODE_HEAD),
    };
    assert!(
        shared(&s, async |tx| goals::run_end_at(
            tx,
            code_cl.run,
            code_cl.claim,
            code_end,
            t0
        )
        .await)
        .await
    );
    verify::one_at(&s, &home, code_cl.run, None, t0 + Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(
        states(&s, code_cl.run).await,
        ("unverified".into(), "planned".into())
    );
    assert!(
        shared(&s, async |tx| {
            goals::run_object_at(
                tx,
                code_cl.run,
                "reviewer",
                "branch misses regression test",
                t0 + Duration::from_secs(60),
            )
            .await
        })
        .await
    );
    assert_eq!(
        states(&s, code_cl.run).await,
        ("rejected".into(), "planned".into())
    );
    assert_eq!(
        run_row(&s, code_cl.run).await["review_objection"],
        json!("branch misses regression test")
    );

    // 3. Objection at the exact deadline is refused and verification completes.
    let (_, _, late_cl) = start_run(
        &s,
        &home,
        machine,
        other(),
        "claude",
        &[],
        NOTES_CONDITION,
        Default::default(),
        false,
        vec![("notes.md", b"ok".to_vec())],
    )
    .await;
    assert!(
        shared(&s, async |tx| goals::run_end_at(
            tx,
            late_cl.run,
            late_cl.claim,
            end,
            t0
        )
        .await)
        .await
    );
    assert!(
        !shared(&s, async |tx| {
            goals::run_object_at(tx, late_cl.run, "reviewer", "too late", t0 + REVIEW_WINDOW).await
        })
        .await
    );
    verify::one_at(&s, &home, late_cl.run, None, t0 + REVIEW_WINDOW)
        .await
        .unwrap();
    assert_eq!(
        states(&s, late_cl.run).await,
        ("proven".into(), "done".into())
    );
}

#[tokio::test]
async fn failing_recheck_before_deadline_returns_run_to_not_done_with_reason() {
    let (_db, s) = store("review_window_recheck").await;
    let home = temp_dir("review-window-recheck");
    core_skills(&home, &["sourcechk"]);
    let (machine, _) = join_machine(&s, "box", &["lina-engine", "claude"], &[]).await;
    let t0 = fake_clock();

    // (a) Uploaded file shrinks to empty before deadline -> unverified with reason.
    let (_, _, cl_empty) = start_run(
        &s,
        &home,
        machine,
        other(),
        "claude",
        &[],
        NOTES_CONDITION,
        Default::default(),
        false,
        vec![("notes.md", b"ok".to_vec())],
    )
    .await;
    let end_notes = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(DONE_NOTES),
        head: None,
    };
    assert!(
        shared(&s, async |tx| goals::run_end_at(
            tx,
            cl_empty.run,
            cl_empty.claim,
            end_notes,
            t0
        )
        .await)
        .await
    );
    verify::one_at(&s, &home, cl_empty.run, None, t0 + Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        states(&s, cl_empty.run).await,
        ("checking".into(), "planned".into())
    );
    exec(
        &s,
        "UPDATE goals.artifacts SET bytes = 0 WHERE run_id = $1 AND name = 'notes.md'",
        &[&cl_empty.run.0],
    )
    .await;
    verify::one_at(&s, &home, cl_empty.run, None, t0 + Duration::from_secs(120))
        .await
        .unwrap();
    assert_eq!(
        states(&s, cl_empty.run).await,
        ("unverified".into(), "planned".into())
    );
    let empty_row = run_row(&s, cl_empty.run).await;
    assert_eq!(empty_row["verification_outcome"], json!("unverified"));
    assert!(
        empty_row["cause"].as_str().unwrap().contains("notes.md"),
        "{empty_row}"
    );

    // (b) Research kit rerun fails before deadline -> rejected with sourcechk reason.
    let (_, _, cl_res) = start_run(
        &s,
        &home,
        machine,
        other(),
        "lina-engine",
        &["research-report"],
        r#"{"nonempty_files":["report.md","sources.json"]}"#,
        Default::default(),
        false,
        research_uploads("1,240").to_vec(),
    )
    .await;
    let end_res = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(
            "artifacts: report.md, sources.json, page.html\nresult: done\nstands: ok\nnext: review\n",
        ),
        head: None,
    };
    assert!(
        shared(&s, async |tx| goals::run_end_at(
            tx,
            cl_res.run,
            cl_res.claim,
            end_res,
            t0
        )
        .await)
        .await
    );
    verify::one_at(&s, &home, cl_res.run, None, t0 + Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        run_row(&s, cl_res.run).await["verification_outcome"],
        json!("proven")
    );
    // Replace page.html with changed content on disk so the rerun fails.
    let altered = b"<p>Rainfall in 2024 was 9,999 mm</p>";
    let new_sha = artifacts::sha256(altered);
    fs::write(artifacts::blob(&home, cl_res.run, &new_sha), altered).unwrap();
    exec(
        &s,
        "UPDATE goals.artifacts SET sha256 = $2, bytes = $3 WHERE run_id = $1 AND name = 'page.html'",
        &[&cl_res.run.0, &&new_sha[..], &i64::try_from(altered.len()).unwrap()],
    )
    .await;
    verify::one_at(&s, &home, cl_res.run, None, t0 + Duration::from_secs(120))
        .await
        .unwrap();
    assert_eq!(
        states(&s, cl_res.run).await,
        ("rejected".into(), "planned".into())
    );
    let res_row = run_row(&s, cl_res.run).await;
    assert_eq!(res_row["verification_outcome"], json!("rejected"));
    assert!(
        res_row["cause"]
            .as_str()
            .unwrap()
            .contains("sourcechk/scripts/check.mjs failed"),
        "{res_row}"
    );

    // (c) Unread owner answer arrives before deadline -> rejected with the question named.
    let (goal_ans, task_ans, cl_ans) = start_run(
        &s,
        &home,
        machine,
        other(),
        "claude",
        &[],
        NOTES_CONDITION,
        Default::default(),
        false,
        vec![("notes.md", b"ok".to_vec())],
    )
    .await;
    assert!(
        shared(&s, async |tx| goals::run_end_at(
            tx,
            cl_ans.run,
            cl_ans.claim,
            end_notes,
            t0
        )
        .await)
        .await
    );
    verify::one_at(&s, &home, cl_ans.run, None, t0 + Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        run_row(&s, cl_ans.run).await["verification_outcome"],
        json!("proven")
    );
    let mut todo = new_todo(Some(goal_ans), "Use metric units?");
    todo.task = Some(task_ans);
    let todo_id = open_todo(&s, "alpha", todo).await;
    shared(&s, async |tx| {
        goals::todo_answer(tx, todo_id, goals::Answer::Text("yes, metric")).await
    })
    .await;
    verify::one_at(&s, &home, cl_ans.run, None, t0 + Duration::from_secs(120))
        .await
        .unwrap();
    assert_eq!(
        states(&s, cl_ans.run).await,
        ("rejected".into(), "planned".into())
    );
    let ans_row = run_row(&s, cl_ans.run).await;
    assert_eq!(ans_row["verification_outcome"], json!("rejected"));
    assert!(
        ans_row["cause"]
            .as_str()
            .unwrap()
            .contains("Use metric units?"),
        "{ans_row}"
    );
}

#[tokio::test]
async fn cleanup_failure_is_recorded_separately_from_verification_outcome() {
    let (db, s) = store("review_window_cleanup").await;
    let home = temp_dir("review-window-cleanup");
    let (machine, tok) = join_machine(&s, "box", &["claude"], &[]).await;
    let (other_machine, _) = join_machine(&s, "other-box", &["claude"], &[]).await;
    let t0 = fake_clock();
    let core = Core::start_with(
        &db,
        &Magpie::start(Vec::new()),
        &[("LINA_HOME", home.to_str().unwrap())],
    );

    let (goal, task, cl) = start_run(
        &s,
        &home,
        machine,
        other(),
        "claude",
        &[],
        NOTES_CONDITION,
        Default::default(),
        false,
        vec![("notes.md", b"ok".to_vec())],
    )
    .await;
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some(DONE_NOTES),
        head: None,
    };
    assert!(
        shared(&s, async |tx| goals::run_end_at(
            tx, cl.run, cl.claim, end, t0
        )
        .await)
        .await
    );
    verify::one_at(&s, &home, cl.run, None, t0 + Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(
        states(&s, cl.run).await,
        ("checking".into(), "planned".into())
    );
    assert_eq!(
        run_row(&s, cl.run).await["verification_outcome"],
        json!("proven")
    );

    // Wrong node or wrong claim generation cannot record cleanup state.
    assert!(
        !shared(&s, async |tx| {
            goals::run_cleanup_at(
                tx,
                other_machine,
                cl.run,
                cl.claim_generation,
                CleanupOutcome::Failed("wrong node"),
                t0 + Duration::from_secs(20),
            )
            .await
        })
        .await
    );
    assert!(
        !shared(&s, async |tx| {
            goals::run_cleanup_at(
                tx,
                machine,
                cl.run,
                cl.claim_generation + 1,
                CleanupOutcome::Failed("stale generation"),
                t0 + Duration::from_secs(20),
            )
            .await
        })
        .await
    );

    // Report cleanup failure through the real node /poll endpoint.
    let poll_body = json!({
        "build": lina_core::VERSION,
        "tools": ["claude"],
        "free_gpus": [],
        "room": 0,
        "claims": [],
        "facts": {
            "os": "linux",
            "arch": "x86_64",
            "cpus": 4,
            "memory": 16000,
            "gpus": [],
            "permissions": [],
            "slots": 1,
            "gpu_slots": 1,
            "steady": true,
            "fast_link": true
        },
        "reclaims": [{
            "run_id": cl.run.0,
            "claim_generation": cl.claim_generation,
            "phase": "reclaiming",
            "remaining_ids": ["vol-1"],
            "reclaimed_bytes": 0,
            "last_checked_at": 1_800_000_020i64,
            "cleanup_error": "container busy"
        }]
    });
    let resp = http()
        .post(format!("{}/node/poll", api(&core)))
        .bearer_auth(&tok)
        .json(&poll_body)
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let body = resp.text().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::OK, "{body}");

    let during = run_row(&s, cl.run).await;
    assert_eq!(during["state"], json!("checking"));
    assert_eq!(during["verification_outcome"], json!("proven"));
    assert_eq!(during["cleanup_outcome"], json!("failed"));
    assert_eq!(during["cleanup_error"], json!("container busy"));
    assert!(during["unverified_cause"].is_null());

    // A pending report does not erase a recorded failure.
    assert!(
        !shared(&s, async |tx| {
            goals::run_cleanup_at(
                tx,
                machine,
                cl.run,
                cl.claim_generation,
                CleanupOutcome::Pending,
                t0 + Duration::from_secs(40),
            )
            .await
        })
        .await
    );
    assert_eq!(
        run_row(&s, cl.run).await["cleanup_outcome"],
        json!("failed")
    );

    // Finalizing at the deadline succeeds even with a failed cleanup outcome.
    verify::one_at(&s, &home, cl.run, None, t0 + REVIEW_WINDOW)
        .await
        .unwrap();
    assert_eq!(states(&s, cl.run).await, ("proven".into(), "done".into()));
    let task_item = item(&core, task.0).await;
    let shown = &task_item["task"]["runs"][0];
    assert_eq!(shown["state"], json!("proven"));
    assert_eq!(shown["verification_outcome"], json!("proven"));
    assert_eq!(shown["cleanup_outcome"], json!("failed"));
    assert_eq!(shown["cleanup_error"], json!("container busy"));
    let goal_item = item(&core, goal.0).await;
    assert_eq!(goal_item["goal"]["tasks_verified"], json!(1));
    assert_ne!(goal_item["goal"]["flag"], json!("check_left"));

    // Three wakes that change nothing leave the goal stuck.
    shared(&s, async |tx| {
        for _ in 0..3 {
            assert!(goals::goal_wake(tx, goal).await?);
        }
        Ok(())
    })
    .await;
    assert_eq!(stand(&s, goal).await.reading, Reading::Stuck);

    // Later clean reclaim clears cleanup_error without touching verification. It is no progress on the goal either.
    assert!(
        shared(&s, async |tx| {
            goals::run_cleanup_at(
                tx,
                machine,
                cl.run,
                cl.claim_generation,
                CleanupOutcome::Ok,
                t0 + REVIEW_WINDOW + Duration::from_secs(10),
            )
            .await
        })
        .await
    );
    let after = run_row(&s, cl.run).await;
    assert_eq!(after["state"], json!("proven"));
    assert_eq!(after["verification_outcome"], json!("proven"));
    assert_eq!(after["cleanup_outcome"], json!("ok"));
    assert!(after["cleanup_error"].is_null());
    assert_eq!(stand(&s, goal).await.reading, Reading::Stuck);

    // A new failure is something the goal can act on, so it is due another wake.
    assert!(
        shared(&s, async |tx| {
            goals::run_cleanup_at(
                tx,
                machine,
                cl.run,
                cl.claim_generation,
                CleanupOutcome::Failed("volume still mounted"),
                t0 + Duration::from_secs(50),
            )
            .await
        })
        .await
    );
    assert_eq!(stand(&s, goal).await.reading, Reading::Running);
}

#[tokio::test]
async fn unverified_run_waits_for_review_deadline_before_becoming_actionable() {
    let (_db, s) = store("review_window_unverified_wait").await;
    let home = temp_dir("review-window-unverified-wait");
    let (machine, _) = join_machine(&s, "box", &["omo"], &[]).await;
    let (goal, _, cl) = start_run(
        &s,
        &home,
        machine,
        TaskKind::Code {
            repo: "example/chairs".into(),
            base: None,
        },
        "omo",
        &[],
        "Branch review",
        Default::default(),
        false,
        vec![],
    )
    .await;
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("result: done\nstands: Pushed.\nnext: Review.\n"),
        head: Some(CODE_HEAD),
    };
    assert!(
        shared(&s, async |tx| goals::run_end(tx, cl.run, cl.claim, end)
            .await)
        .await
    );
    verify::one(&s, &home, cl.run, None).await.unwrap();
    assert_eq!(
        states(&s, cl.run).await,
        ("unverified".into(), "planned".into())
    );

    let during = shared(&s, async |tx| goals::stand(tx, goal).await)
        .await
        .unwrap();
    assert_eq!(during.reading, Reading::Waiting);
    assert!(
        during.detail.iter().any(|d| d.starts_with("review until ")),
        "{during:?}"
    );
    let waits: Value = q1(
        &s,
        "SELECT waits::json FROM goals.goal_stand WHERE goal_id = $1",
        &[&goal.0],
    )
    .await;
    assert_eq!(waits[0]["kind"], json!("checks"));
    assert!(waits[0]["until"].is_i64(), "{waits}");
    assert_eq!(
        q1::<i32>(
            &s,
            "SELECT wake_tries FROM goals.goals WHERE goal_id = $1",
            &[&goal.0]
        )
        .await,
        0
    );

    // Once the deadline expires, the run becomes actionable without having consumed stuck wakes.
    exec(
        &s,
        "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1",
        &[&cl.run.0],
    )
    .await;
    let after = shared(&s, async |tx| goals::stand(tx, goal).await)
        .await
        .unwrap();
    assert_eq!(after.reading, Reading::Running);
    assert_eq!(after.detail, vec!["verify: Primary task".to_owned()]);
    assert_eq!(
        q1::<i32>(
            &s,
            "SELECT wake_tries FROM goals.goals WHERE goal_id = $1",
            &[&goal.0]
        )
        .await,
        0
    );
}

#[tokio::test]
async fn verify_tool_refuses_accept_while_review_window_is_open() {
    let (db, s) = store("review_window_verify_tool").await;
    let home = temp_dir("review-window-verify-tool");
    let (machine, _) = join_machine(&s, "box", &["omo"], &[]).await;
    let (goal, _, cl) = start_run(
        &s,
        &home,
        machine,
        TaskKind::Code {
            repo: "example/chairs".into(),
            base: None,
        },
        "omo",
        &[],
        "Branch review",
        Default::default(),
        false,
        vec![],
    )
    .await;
    let end = End {
        cause: "exit",
        exit_code: Some(0),
        result: Some("result: done\nstands: Pushed.\nnext: Review.\n"),
        head: Some(CODE_HEAD),
    };
    // Real time with default 5-minute review window (no LINA_REVIEW_WINDOW_SECS override).
    assert!(
        shared(&s, async |tx| goals::run_end(tx, cl.run, cl.claim, end)
            .await)
        .await
    );
    verify::one(&s, &home, cl.run, None).await.unwrap();
    assert_eq!(
        states(&s, cl.run).await,
        ("unverified".into(), "planned".into())
    );
    let during = shared(&s, async |tx| goals::stand(tx, goal).await)
        .await
        .unwrap();
    assert_eq!(during.reading, Reading::Waiting);

    let m = keyed(vec![
        ("goal", ver(1, "accept", "Looks good.")),
        ("goal", text("Waiting for the review window.")),
    ]);
    let core = Core::launch(
        &db,
        &m,
        &[
            ("LINA_HOME", home.to_str().unwrap()),
            ("LINA_REVIEW_WINDOW_SECS", "300"),
        ],
        GOAL_DRIVER_ON,
    );
    // Owner input wakes the goal turn even while the unverified run waits for its review deadline.
    talk_item(&core, goal.0, "Can you accept it yet?").await;
    wait_asked(&m, "goal", 2).await;
    assert!(
        content(&tool_refusal(&asked(&m, "goal")[1])).contains("still in its review window"),
        "{:?}",
        asked(&m, "goal")[1]
    );
    assert_eq!(
        states(&s, cl.run).await,
        ("unverified".into(), "planned".into())
    );
    assert_eq!(
        q1::<i32>(
            &s,
            "SELECT wake_tries FROM goals.goals WHERE goal_id = $1",
            &[&goal.0]
        )
        .await,
        0
    );
}
