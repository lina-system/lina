//! A code goal from its plan to its review on a Forge the core keeps (lina#1789): the runner pushes the branch after the
//! worker wrote its memo, so the review reads the push from the core's own record.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::common::*;
use reqwest::StatusCode;

const MEMO: &str = "result: done\nstands: The totals are fixed. The branch is not pushed.\nnext: The runner pushes the branch.\nproof 1: passed 3, failed 0, by make test\n";

#[tokio::test]
async fn a_stopped_implementation_reports_the_step_failure_and_the_review_route() {
    let (db, s) = store("review_step").await;
    let (_, token) = invite_join(&s, "box").await;
    let task = new_task(
        "Totals",
        TaskKind::Code {
            repo: "example/chairs".into(),
            base: None,
        },
    );
    open_goal(&s, "alpha", "Totals", "Check totals", &[task]).await;
    let m = keyed(vec![]);
    let core = driver(&db, &m);
    let runner = Runner::new(&core, &token);
    let first = runner.take().await;
    let report =
        json!({"cause":"stopped","exit_code":0,"line":"invalid playbook skip","result":MEMO});
    assert_eq!(runner.end(&first, report).await, StatusCode::NO_CONTENT);
    wait_runs(&s, first.task, 2).await;
    let attempts = runs(&s, first.task).await;
    assert_eq!(attempts[0].state, "rejected");
    assert_contains_all(&attempts[0].cause, &["invalid playbook skip", "review_of"]);
    assert!(attempts[1].brief.contains(&attempts[0].cause));
}

#[tokio::test]
async fn the_cause_of_a_run_keeps_its_workers_last_line_and_playbook_entry_masked() {
    let (db, s) = store("cause_masked").await;
    let (_, token) = invite_join(&s, "box").await;
    let secret = format!("ghp_{}", "a1B2c3".repeat(6));
    let line =
        |words: &str| json!({"cause": "stopped", "exit_code": 1, "line": words, "result": null});
    // The entry is cut at 160 characters, inside the invented token.
    let entry = format!("Ran debloat: {}{secret}", "removed ".repeat(17));
    let memo = format!("{MEMO}\nSteps\n- {entry}\n");
    let playbook = json!({"cause": "stopped", "exit_code": 0, "line": "missing step or detail", "result": memo});
    let code = TaskKind::Code {
        repo: "example/chairs".into(),
        base: None,
    };
    let cases = [
        (
            other(),
            line("The page was not read"),
            "stopped 1: The page was not read",
        ),
        (
            other(),
            line(&format!("Refused: {secret}")),
            "stopped 1: Refused: ",
        ),
        (
            code,
            playbook,
            "invalid playbook evidence (exit 0): missing step or detail: Ran debloat: removed",
        ),
    ];
    let mut handed = Vec::new();
    for (n, (kind, report, begins)) in cases.into_iter().enumerate() {
        let title = format!("Totals {n}");
        let (_, _, tasks) = open_goal(
            &s,
            "alpha",
            &title,
            "Check totals",
            &[new_task(&title, kind)],
        )
        .await;
        handed.push((tasks[0], report, begins));
    }
    let m = keyed(vec![]);
    let core = Core::start(&db, &m);
    let runner = Runner::new(&core, &token);
    for (task, _, _) in &handed {
        shared(&s, async |tx| {
            let new = NewRun {
                brief: "Check the totals",
                started_by: StartedBy::Plan,
                tool: None,
            };
            goals::run_queue(tx, *task, new).await
        })
        .await;
    }
    for _ in 0..handed.len() {
        let given = runner.take().await;
        let (_, report, begins) = handed
            .iter()
            .find(|(task, _, _)| *task == given.task)
            .unwrap();
        assert_eq!(
            runner.end(&given, report.clone()).await,
            StatusCode::NO_CONTENT
        );
        let cause = runs(&s, given.task).await.swap_remove(0).cause;
        // The check of the run may already have added its own words after a colon.
        assert!(cause.starts_with(begins), "{begins}: {cause}");
        if !report.to_string().contains("a1B2") {
            let added = &cause[begins.len()..];
            assert!(added.is_empty() || added.starts_with(": "), "{cause}");
        }
        assert!(!cause.contains("a1B2"), "{cause}");
    }
}

#[tokio::test]
async fn the_file_name_of_a_leak_is_masked_in_the_cause() {
    let (db, s) = store("leak_name_masked").await;
    let (_, token) = invite_join(&s, "box").await;
    let core = Core::start(&db, &keyed(vec![]));
    let runner = Runner::new(&core, &token);
    let secret = format!("ghp_{}.txt", "a1B2c3".repeat(6));
    for (title, file) in [("Plain", "notes.txt"), ("Like a key", secret.as_str())] {
        let (_, _, tasks) = open_goal(
            &s,
            "alpha",
            title,
            "Check totals",
            &[new_task(title, other())],
        )
        .await;
        shared(&s, async |tx| {
            let new = NewRun {
                brief: "Check the totals",
                started_by: StartedBy::Plan,
                tool: None,
            };
            goals::run_queue(tx, tasks[0], new).await
        })
        .await;
        let given = runner.take().await;
        let report = json!({"cause": "exit", "exit_code": 0, "result": null, "leak": {"item": "API_KEY", "file": file}});
        assert_eq!(runner.end(&given, report).await, StatusCode::NO_CONTENT);
        let cause = runs(&s, given.task).await.swap_remove(0).cause;
        assert!(
            cause.starts_with("secrets: the value of \"API_KEY\" was in "),
            "{cause}"
        );
        assert!(!cause.contains("a1B2c3"), "{cause}");
        assert_eq!(
            cause.ends_with(" was in notes.txt"),
            file == "notes.txt",
            "{cause}"
        );
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=Someone"])
        .args(["-c", "user.email=someone@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A Forge with the area repository `chairs`, its `main` at one commit, and a clone to push from.
fn forge(root: &Path) -> (String, PathBuf) {
    for repo in ["brain", "chairs", "inbox"] {
        let name = format!("{repo}.git");
        git(
            root,
            &["init", "--quiet", "--bare", "--initial-branch=main", &name],
        );
    }
    git(root, &["clone", "--quiet", "chairs.git", "work"]);
    let work = root.join("work");
    git(&work, &["checkout", "--quiet", "-B", "main"]);
    commit(&work, "main", "one\n");
    (format!("file://{}/{{repo}}.git", root.display()), work)
}

/// Commits `text` on what is checked out and pushes it as `branch`, as the runner does after the memo is written.
fn commit(work: &Path, branch: &str, text: &str) -> String {
    std::fs::write(work.join("totals.txt"), text).unwrap();
    git(work, &["add", "--all"]);
    git(work, &["commit", "--quiet", "--message", "Fix the totals"]);
    let refspec = format!("HEAD:refs/heads/{branch}");
    git(work, &["push", "--quiet", "origin", &refspec]);
    git(work, &["rev-parse", "HEAD"])
}

#[tokio::test]
async fn a_pushed_branch_is_reviewed_by_its_forge_record_though_the_memo_says_it_is_not_pushed() {
    let (db, s) = store("forge_branch").await;
    let (_, token) = invite_join(&s, "box").await;
    let home = temp_dir("forge_branch");
    let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills");
    std::os::unix::fs::symlink(library, home.join("skills")).unwrap();
    let root = home.join("repositories");
    std::fs::create_dir(&root).unwrap();
    let (url, work) = forge(&root);
    let (goal, conv, _) = open_goal(&s, "alpha", "Fix the totals", "Push a branch", &[]).await;
    assert!(shared(&s, async |tx| goals::goal_area(tx, goal, "chairs").await).await);
    let proof = json!([
        {"kind": "test", "what": "the totals tests pass"},
        {"kind": "branch", "what": "the fix is on the task's branch"},
    ]);
    let plan = json!({"add": [{
        "title": "Fix the totals", "purpose": "Right totals", "kind": "code",
        "repo": url.replace("{repo}", "chairs"), "base": "main", "brief": "Fix totals.txt.",
        "done_when": r#"{"command":{"argv":["make","test"],"timeout_secs":30}}"#,
        "proof": proof, "outward": ["push", "pull_request"],
    }]});
    let retry = json!({"task": 1, "verdict": "retry", "note": "No test was observed.", "brief": "Run the tests."});
    let m = keyed(vec![
        ("goal", call("plan", plan)),
        ("goal", text("One task is planned.")),
        ("goal", ver(1, "accept", "The memo says the tests passed.")),
        ("goal", call("verify", retry)),
        ("goal", text("I asked for the test.")),
        ("goal", ver(1, "accept", "The test and the branch hold.")),
        ("goal", done("The totals are fixed.")),
        ("goal", text("The goal is done.")),
    ]);
    let env = [("LINA_HOME", home.to_str().unwrap())];
    let core = Core::launch(
        &db,
        &m,
        &env,
        &[GOAL_DRIVER_ON, &["--forge", &url]].concat(),
    );
    let runner = Runner::engine(&core, &token);

    // The branch is there, but the core saw no test pass.
    let first = runner.take().await;
    let branch = format!("lina/{}", first.task.0);
    let old = commit(&work, &branch, "two\n");
    let report = json!({"cause": "exit", "exit_code": 0, "result": MEMO, "head": old});
    assert_eq!(runner.end(&first, report).await, StatusCode::NO_CONTENT);
    wait_asked(&m, "goal", 4).await;
    let refusal = content(&tool_refusal(&asked(&m, "goal")[3]));
    assert!(refusal.contains("proof 1 (test: "), "{refusal}");
    assert!(!refusal.contains("branch"), "{refusal}");

    let second = runner.take().await;
    let head = commit(&work, &branch, "three\n");
    let post = |path: &str, body: &Value| {
        let path = format!("/runs/{}/{path}", second.run.0);
        runner.req(reqwest::Method::POST, &path).json(body).send()
    };
    let report = json!({"claim": second.claim, "checks": true, "cause": "exit", "exit_code": 0,
        "result": MEMO, "head": head});
    let asks: Value = post("end", &report).await.unwrap().json().await.unwrap();
    let seen = json!({"check_id": asks["check_id"], "head": asks["head"], "fingerprint": asks["fingerprint"],
        "observation": {"kind": "command", "exit_code": 0, "stdout_matches": true}});
    let kept = post("check", &seen).await.unwrap().status();
    assert_eq!(kept, StatusCode::NO_CONTENT);
    until("the branch was not accepted", async || {
        goal_state(&s, goal).await == "done"
    })
    .await;
    wait_settled(&s, conv).await;

    let link: String = q1(
        &s,
        "SELECT pull_request FROM goals.runs WHERE run_id = $1",
        &[&second.run.0],
    )
    .await;
    let review = joined(&asked(&m, "goal")[5]);
    let record = format!(
        "branch at {head}, pull request {link}, checks: changes passed, merges passed, pushed passed"
    );
    assert_contains_all(&review, &["The branch is not pushed.", &record]);
    // The first run's head is no longer the pull request's.
    let stale = format!("branch at {old}, pull request {link}, which is now at {head}");
    assert!(review.contains(&stale), "{stale}: {review}");
    let states: Vec<_> = runs(&s, second.task).await;
    let states: Vec<_> = states.iter().map(|run| run.state.as_str()).collect();
    assert_eq!(states, ["rejected", "accepted"]);
}

/// Only a Forge on the core's own machine is served to nodes, so an area's name leads a node nowhere on another one.
#[tokio::test]
async fn an_area_s_name_is_no_repository_when_its_forge_is_on_another_machine() {
    let (db, s) = store("forge_elsewhere").await;
    let home = temp_dir("forge_elsewhere");
    let (goal, ..) = open_goal(&s, "alpha", "Totals", "Fix the totals", &[]).await;
    assert!(shared(&s, async |tx| goals::goal_area(tx, goal, "chairs").await).await);
    let plan = json!({"add": [{"kind": "code", "repo": "chairs", "title": "Fix", "purpose": "Fix totals",
        "brief": "Fix totals.txt", "done_when": r#"{"command":{"argv":["make","test"],"timeout_secs":30}}"#,
        "proof": [{"kind": "test", "what": "the totals"}]}]});
    let m = keyed(vec![
        ("goal", call("plan", plan)),
        ("goal", text("It is refused.")),
    ]);
    let env = [("LINA_HOME", home.to_str().unwrap())];
    let forge = ["--forge", "http://127.0.0.1:1/{repo}.git"];
    let _core = Core::launch(&db, &m, &env, &[GOAL_DRIVER_ON, &forge].concat());
    wait_asked(&m, "goal", 2).await;
    let refusal = content(&tool_refusal(&asked(&m, "goal")[1]));
    assert!(
        refusal.contains("give the repository's address"),
        "{refusal}"
    );
}

#[tokio::test]
async fn a_replacement_reviews_the_accepted_diff_even_after_the_base_advances() {
    let (db, s) = store("review_diff").await;
    let (_, token) = invite_join(&s, "box").await;
    let home = temp_dir("review_diff");
    let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../toolbox/skills");
    std::os::unix::fs::symlink(library, home.join("skills")).unwrap();
    let root = home.join("repositories");
    std::fs::create_dir(&root).unwrap();
    let (url, work) = forge(&root);
    let base = git(&work, &["rev-parse", "HEAD"]);
    let (goal, conv, _) = open_goal(&s, "alpha", "Totals", "Push and review", &[]).await;
    assert!(shared(&s, async |tx| goals::goal_area(tx, goal, "chairs").await).await);
    let code = json!({"add":[{"kind":"code","repo":url.replace("{repo}", "chairs"),
        "base":"main","title":"Fix","purpose":"Fix totals","brief":"Fix totals.txt",
        "done_when":"Pushed fix","proof":[{"kind":"branch","what":"the fix"}],"outward":["push"]}]});
    let review = json!({"add":[{"kind":"other","review_of":1,"title":"Review",
        "purpose":"Check totals","brief":"Review only. Report the change.",
        "done_when":r#"{"nonempty_files":["review.md"]}"#,
        "proof":[{"kind":"file","what":"review.md with findings"}]}]});
    let mut replacement = review.clone();
    replacement["add"][0]["replaces"] = json!(2);
    let m = keyed(vec![
        ("goal", call("plan", code)),
        ("goal", text("Planned.")),
        ("goal", ver(1, "accept", "The branch holds.")),
        ("goal", call("plan", review.clone())),
        (
            "goal",
            call("plan", json!({"drop":[{"task":2,"why":"Change reviewer"}]})),
        ),
        ("goal", done("Done without review.")),
        ("goal", call("plan", review)),
        ("goal", call("plan", replacement)),
        ("goal", text("Review requested.")),
        ("goal", done("Reviewed.")),
        ("goal", text("Done.")),
    ]);
    let env = [("LINA_HOME", home.to_str().unwrap())];
    let core = Core::launch(
        &db,
        &m,
        &env,
        &[GOAL_DRIVER_ON, &["--forge", &url]].concat(),
    );
    let runner = Runner::engine(&core, &token);
    let first = runner.take().await;
    assert_eq!(first.verify_steps, Some(true));
    let head = commit(&work, &format!("lina/{}", first.task.0), "two\n");
    let report = json!({"cause":"exit","exit_code":0,"head":head,
        "result":"result: done\nstands: Fixed.\nnext: Review.\n"});
    assert_eq!(runner.end(&first, report).await, StatusCode::NO_CONTENT);
    wait_asked(&m, "goal", 5).await;
    let planned = content(messages(&asked(&m, "goal")[4]).last().unwrap());
    assert!(planned.contains("Review"), "{planned}");
    wait_asked(&m, "goal", 9).await;
    let requests = asked(&m, "goal");
    let missing = content(messages(&requests[6]).last().unwrap());
    assert!(missing.contains("Missing proof for task 2"), "{missing}");
    let unlinked = content(messages(&requests[7]).last().unwrap());
    assert!(
        unlinked.contains("replaces") && unlinked.contains('2'),
        "{unlinked}"
    );
    git(&work, &["checkout", "--detach", &base]);
    commit(&work, "main", "later\n");
    let given = runner.take().await;
    assert!(given.repo.is_none());
    assert_eq!(given.verify_steps, Some(false));
    assert_contains_all(&given.brief, &[&base, &head, "after/1/review.diff"]);
    let [file] = given.after.as_slice() else {
        panic!("{:?}", given.after)
    };
    assert_eq!(file.path(), "after/1/review.diff");
    let diff = std::str::from_utf8(&file.content).unwrap();
    assert_contains_all(diff, &["-one\n", "+two\n"]);
    assert!(!diff.contains("later"));
    runner
        .upload(&given, "review.md", b"totals.txt: one became two")
        .await;
    runner.exit(&given, "result: done\nstands: Reviewed.\nnext: Finish.\nartifacts: review.md\nproof 1: review.md\n").await;
    until("review not proven", async || {
        goal_state(&s, goal).await == "done"
    })
    .await;
    wait_settled(&s, conv).await;
    assert_eq!(runs(&s, first.task).await[0].state, "accepted");
    assert_eq!(runs(&s, given.task).await[0].state, "proven");
}
