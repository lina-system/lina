use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::common::*;
use lina_core::{artifacts, goals::verify};
use reqwest::StatusCode;

const RUN_RESULT: &str =
    "result: done\ntitle: Ship\nstands: It shipped.\nnext: Announce it.\n\nThe notes of the run.";

fn start(db: &Database, name: &str) -> (Core, PathBuf) {
    let home = temp_dir(&format!("verify-{name}"));
    (driver_home(db, &Magpie::start(Vec::new()), &home), home)
}
async fn queued_with(s: &Store, done_when: &str) -> (GoalId, TaskId, RunId) {
    let mut spec = new_task("Ship it", other());
    spec.done_when = done_when.into();
    spec.brief = "ship".into();
    spec.tool = None;
    queue_spec(s, spec).await
}
async fn queue_spec(s: &Store, spec: NewTask) -> (GoalId, TaskId, RunId) {
    let (goal, _, tasks) = open_goal(s, "alpha", "ship", "do it", &[spec]).await;
    let nr = NewRun {
        brief: "ship",
        started_by: StartedBy::Plan,
        tool: None,
    };
    let run = shared(s, async |tx| {
        Ok(goals::run_queue(tx, tasks[0], nr).await?.unwrap())
    })
    .await;
    (goal, tasks[0], run)
}
async fn try_claim(s: &Store, machine: MachineId, tool: &str) -> Option<Claimed> {
    let (tools, dur) = ([tool.into()], Duration::from_secs(600));
    shared(s, async |tx| claim_started(tx, machine, &tools, dur).await).await
}
async fn claim(s: &Store, machine: MachineId) -> Claimed {
    try_claim(s, machine, "claude").await.unwrap()
}
async fn end(s: &Store, claimed: &Claimed, result: &str) {
    assert!(end_run(s, claimed.run, claimed.claim, Some(result)).await);
}
async fn states(s: &Store, run: RunId) -> (String, String) {
    let sql = "SELECT r.state, t.state FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE r.run_id = $1";
    row2(s, sql, &[&run.0]).await
}
async fn wait_run_state(s: &Store, run: RunId, target: &str) {
    let msg = format!("the run is not {target}");
    until(&msg, async || states(s, run).await.0 == target).await;
}
async fn counts(core: &Core, goal: Uuid) -> (Option<i64>, Option<i64>) {
    let it = item(core, goal).await;
    let g = &it["goal"];
    (g["tasks_verified"].as_i64(), g["tasks_planned"].as_i64())
}
async fn get_art(core: &Core, run: RunId, name: &str) -> reqwest::Response {
    let u = format!("{}/runs/{}/artifacts/{name}", api(core), run.0);
    http()
        .get(u)
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap()
}
async fn err_code(resp: reqwest::Response) -> (StatusCode, Value) {
    let st = resp.status();
    let code = resp.json::<Value>().await.unwrap()["error"]["code"].clone();
    (st, code)
}

async fn finish_with_notes(
    s: &Store,
    machine: MachineId,
    home: &Path,
    cause: &str,
    exit_code: Option<i32>,
) -> (GoalId, RunId) {
    let (goal, _, run) = queued_with(s, NOTES_CONDITION).await;
    let cl = claim(s, machine).await;
    assert!(
        artifacts::keep(s, home, run, cl.claim, "notes.md", b"Shipped".to_vec())
            .await
            .unwrap()
    );
    let report = format!("artifacts: notes.md\n{RUN_RESULT}");
    let end = End {
        cause,
        exit_code,
        result: Some(&report),
        head: None,
    };
    let ended = shared(s, async |tx| {
        let ended = goals::run_end(tx, run, cl.claim, end).await?;
        if ended {
            tx.execute(
                "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1 AND review_deadline IS NOT NULL",
                &[&run.0],
            )
            .await?;
        }
        Ok(ended)
    })
    .await;
    assert!(ended);
    (goal, run)
}

#[tokio::test]
async fn a_run_that_ended_while_the_core_was_down_is_verified_once_whatever_the_restarts() {
    let (db, s) = store("verify_w5").await;
    let (machine, _) = invite_join(&s, "box").await;
    let home = temp_dir("verify-w5");
    let (goal, run) = finish_with_notes(&s, machine, &home, "exit", Some(0)).await;
    assert_eq!(states(&s, run).await, ("checking".into(), "planned".into()));

    let core = driver_home(&db, &Magpie::start(Vec::new()), &home);
    wait_run_state(&s, run, "proven").await;
    assert_eq!(states(&s, run).await, ("proven".into(), "done".into()));
    let one = (Some(1), Some(1));
    assert_eq!(counts(&core, goal.0).await, one);
    assert_eq!(pointing(&s, goal.0).await, 0);

    drop(core);
    let (second_goal, second_run) = finish_with_notes(&s, machine, &home, "exit", Some(0)).await;
    let core = driver_home(&db, &Magpie::start(Vec::new()), &home);
    wait_run_state(&s, second_run, "proven").await;
    assert_eq!(states(&s, run).await, ("proven".into(), "done".into()));
    assert_eq!(counts(&core, goal.0).await, one);
    assert_eq!(counts(&core, second_goal.0).await, one);
    assert_eq!(pointing(&s, second_goal.0).await, 0);
}

#[tokio::test]
async fn the_files_of_a_run_go_up_with_their_hash_and_the_run_result_that_names_one_not_uploaded_is_rejected()
 {
    let (db, s) = store("verify_artifacts").await;
    let (machine, tok) = invite_join(&s, "box").await;
    let (core, home) = start(&db, "artifacts");
    let put = async |run: RunId, name: &str, cl: &str, sha: &str, body: &'static [u8]| {
        let u = format!("{}/node/runs/{}/artifacts/{name}", api(&core), run.0);
        let q = http().put(u).bearer_auth(&tok).header("x-lina-claim", cl);
        q.header("x-lina-sha256", sha)
            .body(body)
            .send()
            .await
            .unwrap()
    };
    let named = "result: done\nstands: It shipped.\nnext: Announce it.\nartifacts: notes.md\n\nSee the file.";

    let (_, task, run) = queued_with(&s, NOTES_CONDITION).await;
    end(&s, &claim(&s, machine).await, named).await;
    wait_run_state(&s, run, "rejected").await;
    let csql = "SELECT cause FROM goals.runs WHERE run_id = $1";
    assert_eq!(
        q1::<String>(&s, csql, &[&run.0]).await,
        "exit: notes.md was not uploaded"
    );

    let fsql = "SELECT run_id FROM goals.runs WHERE task_id = $1 AND state = 'queued'";
    let run = RunId(wait_id(&s, "the rejected run has no follow-up", fsql, task.0).await);
    let claimed = claim(&s, machine).await;
    assert_eq!(claimed.run, run);
    let ctok = claimed.claim.0.to_string();
    let bytes: &'static [u8] = b"the notes of the run";
    let wrong = Uuid::new_v4().to_string();
    let (bad_sha, ok_sha) = (sha256_hex(b"other"), sha256_hex(bytes));
    let bads = [
        (
            "notes.md",
            ctok.as_str(),
            &bad_sha,
            StatusCode::UNPROCESSABLE_ENTITY,
            "hash_mismatch",
        ),
        (
            "a//b",
            ctok.as_str(),
            &ok_sha,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_name",
        ),
        (
            "notes.md",
            wrong.as_str(),
            &ok_sha,
            StatusCode::CONFLICT,
            "stale_claim",
        ),
    ];
    for (name, c, hash, status, code) in bads {
        assert_eq!(
            err_code(put(run, name, c, hash, bytes).await).await,
            (status, json!(code))
        );
        if code == "hash_mismatch" {
            let missing = get_art(&core, run, "notes.md").await;
            assert_eq!(
                err_code(missing).await,
                (StatusCode::NOT_FOUND, json!("unknown_artifact"))
            );
        }
    }

    assert_eq!(
        put(run, "notes.md", &ctok, &ok_sha, bytes).await.status(),
        StatusCode::NO_CONTENT
    );
    let read = get_art(&core, run, "notes.md").await;
    assert_eq!(read.status(), StatusCode::OK);
    assert_eq!(read.headers()["content-type"], "application/octet-stream");
    assert_eq!(read.bytes().await.unwrap(), bytes);

    let other_b: &'static [u8] = b"other bytes";
    let o_put = put(run, "notes.md", &ctok, &sha256_hex(other_b), other_b).await;
    assert_eq!(o_put.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        get_art(&core, run, "notes.md").await.bytes().await.unwrap(),
        other_b
    );
    for kept in [bytes, other_b] {
        let p = lina_core::artifacts::blob(&home, run, &lina_core::artifacts::sha256(kept));
        assert_eq!(fs::read(p).unwrap(), kept);
    }
    let stored = lina_core::artifacts::blob(&home, run, &lina_core::artifacts::sha256(other_b));
    fs::write(&stored, b"changed on disk").unwrap();
    assert_eq!(
        err_code(get_art(&core, run, "notes.md").await).await,
        (StatusCode::INTERNAL_SERVER_ERROR, json!("changed_artifact"))
    );
    fs::write(&stored, other_b).unwrap();

    end(&s, &claimed, named).await;
    wait_run_state(&s, run, "proven").await;
    let runs = item(&core, task.0).await["task"]["runs"].clone();
    assert_eq!(runs[1]["state"], json!("proven"), "{runs}");
    assert_eq!(runs[1]["artifacts"], json!(["notes.md"]), "{runs}");
}

async fn run_verify_with_end(name: &str, cause: &str, exit_code: Option<i32>) -> (String, String) {
    let (db, s) = store(name).await;
    let (machine, _) = invite_join(&s, "box").await;
    let home = temp_dir(name);
    let (_, run) = finish_with_notes(&s, machine, &home, cause, exit_code).await;
    verify::one(&s, &home, run, None).await.unwrap();
    let st = states(&s, run).await;
    drop(db);
    st
}

#[tokio::test]
async fn a_timed_out_run_with_done_result_is_not_proven() {
    assert_eq!(
        run_verify_with_end("verify_timeout_not_proven", "timeout", None).await,
        ("unverified".into(), "planned".into())
    );
}

#[tokio::test]
async fn a_non_zero_exit_run_with_done_result_is_not_proven() {
    assert_eq!(
        run_verify_with_end("verify_nonzero_not_proven", "exit", Some(1)).await,
        ("unverified".into(), "planned".into())
    );
}

#[tokio::test]
async fn evidence_requires_every_file_in_the_stored_condition() {
    let (_db, s) = store("verify_files").await;
    let home = temp_dir("verify-files");
    let (machine, _) = invite_join(&s, "box").await;
    let both = r#"{"nonempty_files":["notes.md","prices.csv"]}"#;
    let named = "notes.md, prices.csv";
    for (condition, files, prices, expected) in [
        (both, named, "10", "proven"),
        (both, named, "", "unverified"),
        (both, "notes.md", "10", "unverified"),
        (both, "", "10", "unverified"),
        ("Check each price", named, "10", "unverified"),
        (r#"{"nonempty_files":[]}"#, named, "10", "unverified"),
        (
            r#"{"nonempty_files":["notes.md"],"rows":50}"#,
            named,
            "10",
            "unverified",
        ),
    ] {
        let (_, _, run) = queued_with(&s, condition).await;
        let cl = claim(&s, machine).await;
        for (name, body) in [("notes.md", "Notes"), ("prices.csv", prices)] {
            assert!(
                artifacts::keep(&s, &home, run, cl.claim, name, body.into())
                    .await
                    .unwrap()
            );
        }
        end(&s, &cl, &format!("artifacts: {files}\n{RUN_RESULT}")).await;
        verify::one_at(
            &s,
            &home,
            run,
            None,
            SystemTime::now() + goals::REVIEW_WINDOW,
        )
        .await
        .unwrap();
        assert_eq!(
            states(&s, run).await.0,
            expected,
            "{condition}, {files}, {prices}"
        );
    }
}

#[tokio::test]
async fn a_claimed_test_pass_cannot_prove_a_task_or_allow_acceptance() {
    let (_db, s) = store("typed_proof").await;
    let home = temp_dir("typed-proof");
    let (machine, _) = invite_join(&s, "box").await;
    for condition in [
        r#"{"nonempty_files":["notes.md"]}"#,
        r#"{"command":{"argv":["make","test"],"timeout_secs":30}}"#,
    ] {
        let mut spec = new_task("Check totals", other());
        spec.done_when = condition.into();
        spec.proof.push(goals::Proof {
            kind: goals::ProofKind::Test,
            what: "the totals test passes".into(),
        });
        let (_, _, run) = queue_spec(&s, spec).await;
        let cl = claim(&s, machine).await;
        assert_eq!(cl.run, run);
        assert!(
            artifacts::keep(&s, &home, run, cl.claim, "notes.md", "totals".into())
                .await
                .unwrap()
        );
        end(
            &s,
            &cl,
            &format!(
                "artifacts: notes.md\nproof 1: passed 1, failed 0, by make test\n{RUN_RESULT}"
            ),
        )
        .await;
        verify::one_at(
            &s,
            &home,
            run,
            None,
            SystemTime::now() + goals::REVIEW_WINDOW,
        )
        .await
        .unwrap();
        assert_eq!(
            states(&s, run).await,
            ("unverified".into(), "planned".into())
        );
        let missing = shared(&s, async |tx| goals::proof_missing(tx, run).await).await;
        assert_eq!(missing.len(), 1);
        assert!(missing[0].contains("no matching command"));
    }
}

#[tokio::test]
async fn a_passing_file_check_does_not_prove_a_task_whose_named_source_or_picture_is_missing() {
    let (_db, s) = store("named_proof").await;
    let home = temp_dir("named-proof");
    let (machine, _) = invite_join(&s, "box").await;
    let source = "proof 1: read 2026-12-01, at https://example.org/totals\n";
    let picture = "proof 2: chart.png\n";
    for (given, missing) in [
        (picture, Some("proof 1 (source: published totals)")),
        (source, Some("proof 2 (picture: chart)")),
        ("", Some("proof 1 (source: published totals)")),
        (&format!("{source}{picture}") as &str, None),
    ] {
        let mut spec = new_task("Check totals", other());
        spec.done_when = r#"{"nonempty_files":["notes.md"]}"#.into();
        spec.proof = vec![
            goals::Proof {
                kind: goals::ProofKind::Source,
                what: "published totals".into(),
            },
            goals::Proof {
                kind: goals::ProofKind::Picture,
                what: "chart".into(),
            },
        ];
        let (goal, _, run) = queue_spec(&s, spec).await;
        let cl = claim(&s, machine).await;
        assert_eq!(cl.run, run);
        for (name, bytes) in [("notes.md", "totals"), ("chart.png", "png")] {
            let kept = artifacts::keep(&s, &home, run, cl.claim, name, bytes.into()).await;
            assert!(kept.unwrap());
        }
        let report = format!("artifacts: notes.md, chart.png\n{given}{RUN_RESULT}");
        end(&s, &cl, &report).await;
        verify::one_at(
            &s,
            &home,
            run,
            None,
            SystemTime::now() + goals::REVIEW_WINDOW,
        )
        .await
        .unwrap();
        let cause: String = q1(
            &s,
            "SELECT cause FROM goals.runs WHERE run_id = $1",
            &[&run.0],
        )
        .await;
        match missing {
            Some(first) => {
                assert_eq!(
                    states(&s, run).await,
                    ("unverified".into(), "planned".into()),
                    "{given:?}"
                );
                assert!(
                    cause.contains(&format!("{first} is not in the result")),
                    "{cause}"
                );
                assert_ne!(goal_state(&s, goal).await, "done");
            }
            None => assert_eq!(
                states(&s, run).await,
                ("proven".into(), "done".into()),
                "{cause}"
            ),
        }
    }
}

#[tokio::test]
async fn evidence_a_done_report_without_the_vendor_csv_cannot_finish_the_goal() {
    let (db, s) = store("verify_vendor_csv").await;
    let (_, token) = invite_join(&s, "box").await;
    let title = "A CSV of fifty vendors with checked prices";
    let mut spec = new_task(title, other());
    spec.done_when = r#"{"nonempty_files":["vendors.csv"]}"#.into();
    let (goal, _, _) = open_goal(&s, "alpha", title, title, &[spec]).await;
    let m = keyed(vec![
        ("goal", done("The CSV is ready.")),
        ("goal", text("Checking.")),
    ]);
    let core = driver(&db, &m);
    let run = Runner::new(&core, &token)
        .take_exit("result: done\nstands: All fifty prices checked.\nnext: Read the CSV.")
        .await;
    wait_asked(&m, "goal", 2).await;
    assert_eq!(
        states(&s, run.run).await,
        ("unverified".into(), "planned".into())
    );
    assert_eq!(goal_state(&s, goal).await, "open");
    assert!(content(&tool_refusal(&asked(&m, "goal")[1])).contains("unverified"));
}

#[tokio::test]
async fn evidence_the_session_cannot_end_an_empty_or_discarded_plan_but_the_person_can() {
    for dropped in [false, true] {
        let tag = if dropped {
            "verify_dropped"
        } else {
            "verify_empty"
        };
        let (db, s) = store(tag).await;
        let (goal, _, _) = open_goal(&s, "alpha", "Paint the shed", "Paint", &[]).await;
        if dropped {
            shared(&s, async |tx| {
                let tasks =
                    goals::plan_change(tx, goal, &[new_task("Paint", other())], &[]).await?;
                goals::plan_change(tx, goal, &[], &[(tasks[0], "No paint")]).await
            })
            .await;
        }
        let m = keyed(vec![
            ("goal", done("Painted.")),
            ("goal", text("Checking.")),
        ]);
        let core = owner_core(&db, &m, tag, true);
        wait_asked(&m, "goal", 2).await;
        assert_eq!(goal_state(&s, goal).await, "open");
        assert!(
            content(&tool_refusal(&asked(&m, "goal")[1])).contains("no proven or accepted run")
        );
        let url = format!("/goals/items/{}/done", goal.0);
        assert_eq!(post_json(&core, &url, None, true).await.0, 200);
        assert_eq!(goal_state(&s, goal).await, "done");
    }
}

/// The research kit's uploads: a report, its sources file and the kept copy of its one source, quoting `figure`.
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

/// The core's own copy of the library skills `names`, as the kits' checks read them.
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

/// Leave an engine run with its named uploads ready for the core's verification pass.
async fn checking_run(
    s: &Store,
    home: &Path,
    machine: MachineId,
    skills: &[&str],
    done_when: &str,
    uploads: Vec<(&str, Vec<u8>)>,
) -> (GoalId, RunId) {
    let mut spec = new_task("Do the work", other());
    spec.done_when = done_when.into();
    spec.skills = skills.iter().map(|s| (*s).to_owned()).collect();
    spec.tool = Some("lina-engine".into());
    let (goal, _, tasks) = open_goal(s, "alpha", "Work", "Do it", &[spec]).await;
    let nr = NewRun {
        brief: "do the work",
        started_by: StartedBy::Plan,
        tool: Some("lina-engine"),
    };
    let run = shared(s, async |tx| {
        Ok(goals::run_queue(tx, tasks[0], nr).await?.unwrap())
    })
    .await;
    let cl = try_claim(s, machine, "lina-engine").await.unwrap();
    assert_eq!(cl.run, run);
    // These direct claims predate checker snapshots but still pin the installed kit.
    let folder = goals::run_skills::Folder::read(&home.join("skills")).unwrap();
    let pin = "UPDATE goals.runs SET started_runtime=started_runtime ||
        jsonb_build_object('kit', $2::text) WHERE run_id=$1";
    assert_eq!(exec(s, pin, &[&run.0, &folder.version]).await, 1);
    let names: Vec<&str> = uploads.iter().map(|(name, _)| *name).collect();
    let named = format!("artifacts: {}\n{RUN_RESULT}", names.join(", "));
    for (name, bytes) in uploads {
        assert!(
            artifacts::keep(s, home, run, cl.claim, name, bytes)
                .await
                .unwrap()
        );
    }
    end(s, &cl, &named).await;
    (goal, run)
}

async fn verified_run(
    s: &Store,
    home: &Path,
    machine: MachineId,
    skills: &[&str],
    done_when: &str,
    uploads: Vec<(&str, Vec<u8>)>,
) -> (String, String, Option<String>) {
    let (_, run) = checking_run(s, home, machine, skills, done_when, uploads).await;
    verify::one_at(s, home, run, None, SystemTime::now() + goals::REVIEW_WINDOW)
        .await
        .unwrap();
    shared(s, async |tx| {
        let sql = "SELECT state, cause, verified_by FROM goals.runs WHERE run_id = $1";
        let r = tx.query_one(sql, &[&run.0]).await?;
        Ok((r.get(0), r.get(1), r.get(2)))
    })
    .await
}

#[tokio::test]
async fn research_review_keeps_the_unavailable_source_check_after_reopening() {
    for (decision, state) in [("reject", "rejected"), ("accept", "accepted")] {
        let name = format!("research_review_{decision}");
        let (db, s) = store(&name).await;
        let home = temp_dir(&name);
        core_skills(&home, &["sourcechk"]);
        fs::write(
            home.join("skills/sourcechk/scripts/check.mjs"),
            "process.exit(7)",
        )
        .unwrap();
        let (machine, _) = join_machine(&s, "box", &["lina-engine"], &[]).await;
        let (goal, run) = checking_run(
            &s,
            &home,
            machine,
            &["research-report"],
            r#"{"nonempty_files":["report.md","sources.json"]}"#,
            research_uploads("1,240").to_vec(),
        )
        .await;
        verify::one_at(
            &s,
            &home,
            run,
            None,
            SystemTime::now() + goals::REVIEW_WINDOW,
        )
        .await
        .unwrap();
        let sql = "SELECT to_jsonb(r) FROM goals.runs r WHERE run_id=$1";
        let before: Value = q1(&s, sql, &[&run.0]).await;
        assert_eq!(before["state"], "unverified");
        assert_eq!(
            before["cause"],
            "exit: sourcechk/scripts/check.mjs did not run: the check exited 7 with no result that agrees"
        );
        let note = format!("I {decision} the rainfall report after reading the page.");
        let m = keyed(vec![
            ("goal", ver(1, decision, &note)),
            ("goal", text("Reviewed.")),
        ]);
        let core = driver_home(&db, &m, &home);
        wait_run_state(&s, run, state).await;
        assert_eq!(counts(&core, goal.0).await, (Some(0), Some(1)));
        drop(core);
        drop(s);
        let reopened = Store::connect(&db.app_dsn(), 2).await.unwrap();
        verify::one(&reopened, &home, run, None).await.unwrap();
        let after: Value = q1(&reopened, sql, &[&run.0]).await;
        assert_eq!(after["state"], state);
        assert_eq!(after["verified_by"], "alpha");
        assert_eq!(after["cause"], note);
        assert_eq!(after["unverified_cause"], before["cause"]);
    }
}

#[tokio::test]
async fn the_research_kits_source_check_decides_a_research_run_the_upload_check_proves() {
    let (_db, s) = store("verify_research").await;
    let home = temp_dir("verify-research");
    core_skills(&home, &["sourcechk"]);
    let (machine, _) = join_machine(&s, "box", &["lina-engine"], &[]).await;
    for (skills, figure, state, cause) in [
        (
            &["research-report"][..],
            "1,420",
            "rejected",
            "exit: sourcechk/scripts/check.mjs failed: c1 on s1: the quote is not in the source",
        ),
        (
            &["research-report"][..],
            "1,240",
            "proven",
            "exit: sourcechk/scripts/check.mjs passed: 1 claim verified against 1 source in page.html, report.md, sources.json",
        ),
        // A task that names no research skill is not the kit's: its upload check alone proves it.
        (&[][..], "1,420", "proven", "exit"),
    ] {
        let stored = verified_run(
            &s,
            &home,
            machine,
            skills,
            r#"{"nonempty_files":["report.md","sources.json"]}"#,
            research_uploads(figure).to_vec(),
        )
        .await;
        assert_eq!(
            (stored.0.as_str(), stored.1.as_str(), stored.2.as_deref()),
            (state, cause, Some("core")),
            "{skills:?} {figure}"
        );
    }
}

#[tokio::test]
async fn kit_proof_check_uses_pinned_settings_revision_and_fails_closed_when_missing_or_invalid() {
    use lina_core::settings::{self, SettingsEdit, SettingsWrite};

    let (db, s) = store("verify_pinned_kit_settings").await;
    let home = temp_dir("verify-pinned-kit-settings");
    core_skills(&home, &["sourcechk"]);
    let (machine, _) = join_machine(&s, "box", &["lina-engine"], &[]).await;
    let by = json!({"kind": "app", "principal": "owner@example.com", "device": "desk"});
    let r1 = json!({"kits": {"research": {"sources": {"preferred": ["Harbor Town Digest"]}}}});
    let r2 = json!({"kits": {"research": {"sources": {"preferred": ["Brookfield Archive"]}}}});
    for patch in [&r1, &r2] {
        let written = shared(&s, async |tx| {
            let cur = settings::settings_revision(tx, None).await?.unwrap();
            settings::settings_write(tx, &cur.etag(), SettingsEdit::Patch(patch), &by, false).await
        })
        .await;
        assert!(matches!(written, SettingsWrite::Written { .. }));
    }

    let (owner, conn) = tokio_postgres::connect(&db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let done_when = r#"{"nonempty_files":["report.md","sources.json"]}"#;

    // Run pinned to r1 still passes against r1 even when r2 is corrupted.
    let (_, run_ok) = checking_run(
        &s,
        &home,
        machine,
        &["research-report"],
        done_when,
        research_uploads("1,240").to_vec(),
    )
    .await;
    exec(
        &s,
        "UPDATE goals.runs SET started_scope = jsonb_build_object('write', null, 'hosts', '[]'::jsonb, 'kit_settings_rev', 1) WHERE run_id = $1",
        &[&run_ok.0],
    )
    .await;
    owner
        .execute(
            "UPDATE public.settings SET settings = $1 WHERE rev = 2",
            &[&json!({"kits": {"research": {"sources": {"preferred": []}, "outbound": ["evil.example"]}}})],
        )
        .await
        .unwrap();
    verify::one_at(
        &s,
        &home,
        run_ok,
        None,
        SystemTime::now() + goals::REVIEW_WINDOW,
    )
    .await
    .unwrap();
    let (state, cause): (String, String) = shared(&s, async |tx| {
        let r = tx
            .query_one(
                "SELECT state, cause FROM goals.runs WHERE run_id = $1",
                &[&run_ok.0],
            )
            .await?;
        Ok((r.get(0), r.get(1)))
    })
    .await;
    assert_eq!(state, "proven", "{cause}");
    assert!(
        cause.contains("sourcechk/scripts/check.mjs passed (settings r1):"),
        "{cause}"
    );

    // Run pinned to a corrupted r2 fails closed even when r1 is valid.
    let (_, run_corrupt) = checking_run(
        &s,
        &home,
        machine,
        &["research-report"],
        done_when,
        research_uploads("1,240").to_vec(),
    )
    .await;
    exec(
        &s,
        "UPDATE goals.runs SET started_scope = jsonb_build_object('write', null, 'hosts', '[]'::jsonb, 'kit_settings_rev', 2) WHERE run_id = $1",
        &[&run_corrupt.0],
    )
    .await;
    verify::one(&s, &home, run_corrupt, None).await.unwrap();
    let (state, cause): (String, String) = shared(&s, async |tx| {
        let r = tx
            .query_one(
                "SELECT state, cause FROM goals.runs WHERE run_id = $1",
                &[&run_corrupt.0],
            )
            .await?;
        Ok((r.get(0), r.get(1)))
    })
    .await;
    assert_eq!(state, "unverified", "{cause}");
    assert!(
        cause.contains("kit settings revision r2 is invalid"),
        "{cause}"
    );

    // Run pinned to a missing revision fails closed instead of falling back to newest.
    let (_, run_missing) = checking_run(
        &s,
        &home,
        machine,
        &["research-report"],
        done_when,
        research_uploads("1,240").to_vec(),
    )
    .await;
    exec(
        &s,
        "UPDATE goals.runs SET started_scope = jsonb_build_object('write', null, 'hosts', '[]'::jsonb, 'kit_settings_rev', 99) WHERE run_id = $1",
        &[&run_missing.0],
    )
    .await;
    verify::one(&s, &home, run_missing, None).await.unwrap();
    let (state, cause): (String, String) = shared(&s, async |tx| {
        let r = tx
            .query_one(
                "SELECT state, cause FROM goals.runs WHERE run_id = $1",
                &[&run_missing.0],
            )
            .await?;
        Ok((r.get(0), r.get(1)))
    })
    .await;
    assert_eq!(state, "unverified", "{cause}");
    assert!(
        cause.contains("kit settings revision r99 is unavailable"),
        "{cause}"
    );
}

/// The operations kit's uploads: a change record and the health of `web` and `db` before and after it. After the
/// change, `web` is checked by `web_check` and answers `web_healthy`.
fn operations_uploads(
    web_healthy: bool,
    rolled_back: bool,
    web_check: &str,
) -> Vec<(&'static str, Vec<u8>)> {
    let before = json!({"taken_at": "2026-12-15T10:00:00+09:00", "checks": [
        {"service": "web", "check": "http", "healthy": true, "detail": "HTTP 200"},
        {"service": "db", "check": "tcp", "healthy": true}
    ]});
    let after = json!({"taken_at": "2026-12-15T10:05:00+09:00", "rolled_back": rolled_back, "checks": [
        {"service": "web", "check": web_check, "healthy": web_healthy,
            "detail": if web_healthy { "HTTP 200" } else { "HTTP 503" }},
        {"service": "db", "check": "tcp", "healthy": true}
    ]});
    vec![
        ("change.md", b"Moved web to the new release.\n".to_vec()),
        ("health-before.json", before.to_string().into_bytes()),
        ("health-after.json", after.to_string().into_bytes()),
    ]
}

#[tokio::test]
async fn the_operations_kits_health_check_decides_an_operations_run_the_upload_check_proves() {
    let (_db, s) = store("verify_operations").await;
    let home = temp_dir("verify-operations");
    core_skills(&home, &["operations-health"]);
    let (machine, _) = join_machine(&s, "box", &["lina-engine"], &[]).await;
    let done_when = r#"{"nonempty_files":["change.md","health-before.json","health-after.json"]}"#;
    let checker = "exit: operations-health/scripts/check.mjs";
    for (skills, (web_healthy, rolled_back, web_check), state, cause) in [
        (
            &["operations-change"][..],
            (false, false, "http"),
            "rejected",
            format!("{checker} failed: web/http: not healthy after the change: HTTP 503"),
        ),
        (
            &["operations-change"][..],
            (true, true, "http"),
            "rejected",
            format!("{checker} failed: the change was rolled back, so it is not proven"),
        ),
        (
            &["operations-change"][..],
            (true, false, "https"),
            "rejected",
            format!(
                "{checker} refused the uploads: web/http is in health-before.json and not in health-after.json; \
                 web/https is in health-after.json and not in health-before.json"
            ),
        ),
        (
            &["operations-change"][..],
            (true, false, "http"),
            "proven",
            format!(
                "{checker} passed: 2 health checks of 2 services healthy after the change in change.md, \
                 health-after.json, health-before.json"
            ),
        ),
        // A task that names no operations skill is not the kit's: its upload check alone proves it.
        (&[][..], (false, true, "http"), "proven", "exit".to_owned()),
    ] {
        let stored = verified_run(
            &s,
            &home,
            machine,
            skills,
            done_when,
            operations_uploads(web_healthy, rolled_back, web_check),
        )
        .await;
        assert_eq!(
            (stored.0.as_str(), stored.1.as_str(), stored.2.as_deref()),
            (state, cause.as_str(), Some("core")),
            "{skills:?} {web_healthy} {rolled_back} {web_check}"
        );
    }
    // The run's own text in a reason is stored without the NUL a JSON escape decodes to, and the counts of a pass
    // read a health file the way the check does, past a byte order mark.
    let edit = |name: &str, bytes: Vec<u8>| -> Vec<u8> {
        if name != "health-after.json" {
            return bytes;
        }
        let text = String::from_utf8(bytes).unwrap();
        if text.contains("HTTP 503") {
            text.replace("HTTP 503", "HTTP 503\\u0000").into_bytes()
        } else {
            [&b"\xEF\xBB\xBF"[..], text.as_bytes()].concat()
        }
    };
    for (web_healthy, state, cause) in [
        (
            false,
            "rejected",
            format!("{checker} failed: web/http: not healthy after the change: HTTP 503"),
        ),
        (
            true,
            "proven",
            format!(
                "{checker} passed: 2 health checks of 2 services healthy after the change in change.md, \
                 health-after.json, health-before.json"
            ),
        ),
    ] {
        let uploads = operations_uploads(web_healthy, false, "http")
            .into_iter()
            .map(|(name, bytes)| (name, edit(name, bytes)))
            .collect();
        let stored = verified_run(
            &s,
            &home,
            machine,
            &["operations-change"],
            done_when,
            uploads,
        )
        .await;
        assert_eq!(
            (stored.0.as_str(), stored.1.as_str(), stored.2.as_deref()),
            (state, cause.as_str(), Some("core")),
            "{web_healthy}"
        );
    }
    // A check the core cannot run never proves a run, even one whose health files pass.
    fs::remove_dir_all(home.join("skills/operations-health")).unwrap();
    let (state, cause, verified_by) = verified_run(
        &s,
        &home,
        machine,
        &["operations-change"],
        done_when,
        operations_uploads(true, false, "http"),
    )
    .await;
    assert_eq!(
        (state.as_str(), verified_by),
        ("unverified", None),
        "{cause}"
    );
    assert!(
        cause.starts_with(&format!(
            "{checker} did not run: the check's skill is not read"
        )),
        "{cause}"
    );
}

#[tokio::test]
async fn the_browser_kits_record_check_decides_a_browser_run_the_upload_check_proves() {
    let (_db, s) = store("verify_browser").await;
    let home = temp_dir("verify-browser");
    core_skills(&home, &["browser-record"]);
    let (machine, _) = join_machine(&s, "box", &["lina-engine"], &[]).await;
    let checker = "exit: browser-record/scripts/check.mjs";
    for (sent, receipt, state, cause) in [
        (
            1,
            json!("order"),
            "proven",
            format!("{checker} passed: 1 read, 0 choices and 1 change settled in record.json"),
        ),
        (
            2,
            json!("order"),
            "rejected",
            format!("{checker} failed: order a mug: sent 2 times"),
        ),
        (
            1,
            json!(null),
            "rejected",
            format!(
                "{checker} failed: order a mug: no receipt was found, so its outcome is unknown"
            ),
        ),
    ] {
        let page = "https://shop.example/orders";
        let record = json!({
            "reads": [{"id": "order", "at": "2026-12-15T10:02:00+09:00", "page": page, "saw": "A-17"}],
            "choices": [],
            "changes": [{"what": "order a mug", "to": page, "at": "2026-12-15T10:01:00+09:00", "sent": sent, "receipt": receipt}],
        });
        let stored = verified_run(
            &s,
            &home,
            machine,
            &["browser-work"],
            r#"{"nonempty_files":["record.json"]}"#,
            vec![("record.json", record.to_string().into_bytes())],
        )
        .await;
        assert_eq!(
            (stored.0.as_str(), stored.1.as_str(), stored.2.as_deref()),
            (state, cause.as_str(), Some("core")),
        );
    }
}

/// A report that claims success says nothing on a run its proof did not prove: the line is the core's own reason.
#[tokio::test]
async fn an_unverified_run_shows_the_proof_that_is_missing_and_never_the_worker_s_claim() {
    let (db, s) = store("unverified_line").await;
    let home = temp_dir("unverified-line");
    let (machine, _) = invite_join(&s, "box").await;
    let m = keyed(Vec::new());
    let mut core = Core::start(&db, &m);
    let both = "proof 1: notes.md\nproof 2: read 2026-12-01, at https://example.org/totals\n";
    for (given, said, line) in [
        ("proof 1: notes.md\n", "", "Proof 2 is missing."),
        (
            "proof 1: notes.md\n",
            "Everything passed.",
            "Proof 2 is missing.",
        ),
        (
            &format!("{both}proof 9: notes.md\n") as &str,
            "Everything passed.",
            "The report names a proof the task does not have.",
        ),
    ] {
        let mut spec = new_task("Check totals", other());
        spec.done_when = r#"{"nonempty_files":["notes.md"]}"#.into();
        spec.proof = [
            (goals::ProofKind::File, "the notes"),
            (goals::ProofKind::Source, "published totals"),
        ]
        .map(|(kind, what)| goals::Proof {
            kind,
            what: what.into(),
        })
        .into();
        let (goal, task, run) = queue_spec(&s, spec).await;
        let cl = claim(&s, machine).await;
        assert!(
            artifacts::keep(&s, &home, run, cl.claim, "notes.md", "totals".into())
                .await
                .unwrap()
        );
        let sql = "UPDATE goals.runs SET line = $2 WHERE run_id = $1";
        exec(&s, sql, &[&run.0, &said]).await;
        end(
            &s,
            &cl,
            &format!("artifacts: notes.md\n{given}{RUN_RESULT}"),
        )
        .await;
        verify::one_at(
            &s,
            &home,
            run,
            None,
            SystemTime::now() + goals::REVIEW_WINDOW,
        )
        .await
        .unwrap();

        let read = item(&core, task.0).await;
        let shown = &read["task"]["runs"][0];
        assert_eq!(
            (&shown["state"], &shown["line"]),
            (&json!("unverified"), &json!(line)),
            "{read}"
        );
        assert!(shown.get("cause").is_none(), "{read}");
        assert_eq!(counts(&core, goal.0).await, (Some(0), Some(1)));
        drop(core);
        core = Core::start(&db, &m);
        assert_eq!(item(&core, task.0).await["task"]["runs"][0]["line"], line);
    }
}

#[tokio::test]
async fn a_follow_up_after_a_rejected_private_kit_run_keeps_its_pinned_version() {
    use lina_core::goals::private_kits::{self, Approval, CandidateDraft, RunKitPin};
    use lina_core::goals::run_skills::{Skill, SkillFile};

    let (db, s) = store("verify_private_follow_up").await;
    let (machine, _) = join_machine(&s, "box", &["lina-engine"], &[]).await;
    let home = temp_dir("verify-private-follow-up");
    // Seed a bundled skills folder so the test catches accidental overwrites of task.needs.skills.
    fs::create_dir_all(home.join("skills/bundled")).unwrap();
    fs::write(home.join("skills/bundled/SKILL.md"), "# Bundled\n").unwrap();

    let alpha = AgentId::new("alpha");
    let yaml = "kind: follow-kit\n\
        skills: {entry: [workflow], listed: [], on_request: [], never: []}\n\
        tools: [read]\n\
        machine: {}\n\
        outbound: []\n\
        secrets: []\n\
        spend_limit: none\n\
        paid_tools: []\n\
        ask_first: []\n\
        checks: {proof: [{rerun: workflow/scripts/check.mjs}], judged: []}\n\
        result: {artifacts: [out.txt]}\n\
        origin: {source: private, commit: private, approval: owner, sandbox: true}\n";
    let check_mjs = "import fs from 'node:fs';\n\
        const ok = fs.existsSync('out.txt') && fs.readFileSync('out.txt', 'utf8').trim() === 'good';\n\
        process.stdout.write(JSON.stringify({ result: ok ? 'passed' : 'failed', problems: ok ? [] : ['bad output'] }));\n\
        process.exit(ok ? 0 : 1);\n";
    let make_skills = |note: &str| {
        vec![Skill {
            name: "workflow".to_owned(),
            files: vec![
                SkillFile {
                    path: "SKILL.md".to_owned(),
                    executable: false,
                    content: format!("---\nname: workflow\n---\n# Workflow\n{note}\n").into_bytes(),
                },
                SkillFile {
                    path: "scripts/check.mjs".to_owned(),
                    executable: false,
                    content: check_mjs.as_bytes().to_vec(),
                },
            ],
        }]
    };
    let v1_skills = make_skills("v1");
    let v2_skills = make_skills("v2");
    let v1 = s
        .scoped(&alpha, async |tx| {
            Ok(private_kits::create_kit(tx, "follow-kit", yaml, &v1_skills)
                .await
                .unwrap())
        })
        .await
        .unwrap();

    let mut spec = new_task("Follow up private kit", other());
    spec.done_when = r#"{"nonempty_files":["out.txt"]}"#.into();
    spec.brief = "Produce out.txt".into();
    spec.tool = Some("lina-engine".into());
    let (_, _, tasks) = open_goal(&s, "alpha", "private", "do it", &[spec]).await;
    let task = tasks[0];
    let run1 = shared(&s, async |tx| {
        Ok(goals::run_queue(
            tx,
            task,
            NewRun {
                brief: "Produce out.txt",
                started_by: StartedBy::Plan,
                tool: Some("lina-engine"),
            },
        )
        .await?
        .unwrap())
    })
    .await;
    let expected_pin = RunKitPin::Private {
        kit_id: v1.kit_id,
        version: 1,
        content_hash: v1.content_hash.clone(),
    };
    let pin1 = s
        .scoped(&alpha, async |tx| {
            Ok(private_kits::pin_run(tx, run1, v1.kit_id, None)
                .await
                .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(pin1, expected_pin);
    let skills_before: Option<String> = q1(
        &s,
        "SELECT needs->>'skills' FROM goals.tasks WHERE task_id = $1",
        &[&task.0],
    )
    .await;

    // Promote v2 before run1 is rejected so the follow-up must keep v1, not drift to active v2 or bundled.
    let cand = s
        .scoped(&alpha, async |tx| {
            Ok(private_kits::draft_candidate(
                tx,
                CandidateDraft {
                    kit_id: v1.kit_id,
                    base_version: 1,
                    manifest_yaml: yaml,
                    skills: &v2_skills,
                    source_run_id: None,
                    source_finding_id: None,
                    learning_summary: "Upgrade to v2",
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    let fixture = std::collections::BTreeMap::from([("out.txt".to_owned(), b"good\n".to_vec())]);
    let evidence = private_kits::verify_snapshot(
        "follow-kit",
        yaml,
        &v2_skills,
        &fixture,
        Duration::from_secs(5),
    )
    .await;
    assert!(evidence.passed, "{evidence:?}");
    let v2 = s
        .scoped(&alpha, async |tx| {
            assert!(
                private_kits::record_verification(tx, cand.candidate_id, &evidence)
                    .await
                    .unwrap()
            );
            Ok(private_kits::approve_candidate(
                tx,
                cand.candidate_id,
                Approval {
                    explicit_user_approval: true,
                    confirm_escalations: false,
                },
            )
            .await
            .unwrap())
        })
        .await
        .unwrap();
    assert_eq!(v2.version, 2);

    let claimed = try_claim(&s, machine, "lina-engine").await.unwrap();
    assert_eq!(claimed.run, run1);
    assert!(
        artifacts::keep(&s, &home, run1, claimed.claim, "out.txt", b"bad\n".to_vec())
            .await
            .unwrap()
    );
    end(
        &s,
        &claimed,
        "result: done\nstands: done\nnext: none\nartifacts: out.txt\n\nBad output.\n",
    )
    .await;
    let core = driver_home(&db, &Magpie::start(Vec::new()), &home);
    wait_run_state(&s, run1, "rejected").await;

    let fsql = "SELECT run_id FROM goals.runs WHERE task_id = $1 AND attempt = 2";
    let run2 = RunId(
        wait_id(
            &s,
            "the rejected private-kit run has no follow-up",
            fsql,
            task.0,
        )
        .await,
    );
    let pin2 = s
        .scoped(&alpha, async |tx| {
            Ok(private_kits::run_kit_pin(tx, run2).await.unwrap().unwrap())
        })
        .await
        .unwrap();
    assert_eq!(pin2, expected_pin);
    let skills_after: Option<String> = q1(
        &s,
        "SELECT needs->>'skills' FROM goals.tasks WHERE task_id = $1",
        &[&task.0],
    )
    .await;
    assert_eq!(skills_after, skills_before);
    drop(core);
}
