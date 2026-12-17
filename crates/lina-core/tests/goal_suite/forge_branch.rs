//! A code goal from its plan to its review on a Forge the core keeps (lina#1789): the runner pushes the branch after the
//! worker wrote its memo, so the review reads the push from the core's own record.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::common::*;
use reqwest::StatusCode;

const MEMO: &str = "result: done\nstands: The totals are fixed. The branch is not pushed.\nnext: The runner pushes the branch.\nproof 1: passed 3, failed 0, by make test\n";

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
    let library = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../library/skills");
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
