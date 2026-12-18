use super::*;

const TESTS: &str =
    r#"{"checks":[{"name":"tests","platform":"linux-x64","command":"sh verify.sh"}]}"#;
const VERIFY: &str = r#"set -e
rustc --test main.rs -o suite
if ./suite; then
    echo 'LINA_TEST_COUNTS 1 0'
else
    echo 'LINA_TEST_COUNTS 0 1'
    exit 1
fi
"#;

impl Ctx {
    fn test_base(&self) -> String {
        let checks = self.push_branch("origin/main", "main", "forge-checks.json", TESTS);
        let script = self.push_branch(&checks, "main", "verify.sh", VERIFY);
        let api = self.push_branch(&script, "main", "api.rs", "pub fn f() {}");
        self.push_branch(&api, "main", "main.rs", "mod api; #[test] fn smoke() {}")
    }

    async fn run_suite(&mut self, tree: &str, expected: bool) {
        let job = self.slot(self.machine).await.expect("required tests job");
        assert_eq!(job.command, "sh verify.sh");
        assert_eq!(job.tree, tree);
        let dir = self.home.join(job.claim.to_string());
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        let mut child = Command::new("git")
            .current_dir(&dir)
            .args(["unpack-objects", "-q"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&STANDARD.decode(job.pack).unwrap())
            .unwrap();
        assert!(child.wait().unwrap().success());
        git(&dir, &["read-tree", "--reset", "-u", &job.tree]);
        let result = Command::new("sh")
            .current_dir(&dir)
            .args(["-c", &job.command])
            .output()
            .unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&result.stderr),
            String::from_utf8_lossy(&result.stdout)
        );
        assert_eq!(result.status.success(), expected, "{log}");
        if !expected {
            assert!(
                log.contains("E0061") || log.contains("LINA_TEST_COUNTS 0 1"),
                "{log}"
            );
        }
        self.finish(job.claim, Some(result.status.success()), &log)
            .await;
        self.drive().await;
    }
}

#[tokio::test]
async fn tests_zero_exit_cannot_hide_failed_or_missing_counts() {
    let mut c = Ctx::setup("bad_summary").await;
    let tip = c.test_base();
    for (i, log) in ["LINA_TEST_COUNTS 2 1", "LINA_TEST_COUNTS 0 0", "no summary"]
        .iter()
        .enumerate()
    {
        let (run, _) = c.worker_push(&tip, "change", &i.to_string()).await;
        for _ in 0..2 {
            let job = c.slot(c.machine).await.unwrap();
            c.finish(job.claim, Some(true), log).await;
            c.drive().await;
        }
        assert_eq!(c.seen(run).await.state, "rejected", "{log}");
    }
    assert_eq!(c.main_tip(), tip);
}

#[tokio::test]
async fn tests_reuse_the_exact_tree_and_rebuild_the_next_candidate() {
    let mut c = Ctx::setup("tested_pair").await;
    let tip = c.test_base();
    let (first, a) = c.worker_push(&tip, "api.rs", "pub fn f(_: u8) {}").await;
    let tree_a = git(&c.work, &["rev-parse", "HEAD^{tree}"]);
    c.run_suite(&tree_a, true).await;
    let first_link = c.seen(first).await.pull_request.unwrap();
    let pr = c.pull_request(&first_link).await;
    assert!(pr.checks.iter().any(|k| {
        k.name == "tests"
            && k.passed
            && k.detail
                .as_deref()
                .is_some_and(|d| d.contains("passed 1, failed 0"))
    }));
    let (second, b) = c
        .worker_push(&tip, "main.rs", "mod api; #[test] fn smoke() { api::f(); }")
        .await;
    let tree_b = git(&c.work, &["rev-parse", "HEAD^{tree}"]);
    c.run_suite(&tree_b, true).await;
    c.accept(first).await;
    c.accept(second).await;
    git(&c.work, &["checkout", "--detach", &tip]);
    git(
        &c.work,
        &["commit", "--allow-empty", "-m", "Move only the target tip"],
    );
    git(&c.work, &["push", "origin", "HEAD:main"]);
    let tip = c.main_tip();
    c.drive().await;
    let main = c.main_tip();
    assert_eq!(c.parents(&main), [tip, a]);
    let combined = git(&c.work, &["merge-tree", "--write-tree", &main, &b]);
    assert_ne!(combined, tree_b);
    c.run_suite(&combined, false).await;
    c.run_suite(&combined, false).await;
    let link = c.seen(second).await.pull_request.unwrap();
    assert!(
        merges(&c.pull_request(&link).await)[0]
            .1
            .as_ref()
            .unwrap_err()
            .contains("tests")
    );
    assert_eq!(c.main_tip(), main);
    git(&c.work, &["checkout", "--detach", &main]);
    assert!(
        Command::new("sh")
            .current_dir(&c.work)
            .arg("verify.sh")
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn tests_changed_policy_requires_a_new_result_even_on_an_identical_tree() {
    let mut c = Ctx::setup("policy_change").await;
    let tip = c.test_base();
    let changed = TESTS.replace("sh verify.sh", "sh verify.sh --all");
    let (run, _) = c.worker_push(&tip, "forge-checks.json", &changed).await;
    let tree = git(&c.work, &["rev-parse", "HEAD^{tree}"]);
    c.run_suite(&tree, true).await;
    c.accept(run).await;
    git(&c.work, &["checkout", "--detach", &tip]);
    fs::write(c.work.join("forge-checks.json"), changed).unwrap();
    git(&c.work, &["commit", "-am", "Require the full suite"]);
    git(&c.work, &["push", "origin", "HEAD:main"]);
    let updated = c.main_tip();
    c.drive().await;
    let job = c.slot(c.machine).await.unwrap();
    assert_eq!(job.tree, tree);
    assert_eq!(job.command, "sh verify.sh --all");
    assert_eq!(c.main_tip(), updated);
}

#[tokio::test]
async fn tests_failure_outweighs_an_approved_unsupported_rebuttal() {
    let mut c = Ctx::setup("tested_red").await;
    let tip = c.test_base();
    let (run, head) = c
        .worker_push(&tip, "main.rs", "#[test] fn smoke() { panic!() }")
        .await;
    let tree = git(&c.work, &["rev-parse", "HEAD^{tree}"]);
    c.run_suite(&tree, false).await;
    c.run_suite(&tree, false).await;
    let seen = c.seen(run).await;
    assert_eq!(seen.state, "rejected");
    assert!(seen.cause.contains("tests"));
    let link = seen.pull_request.unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = c.reviewer(&magpie);
    decision(&core,&link,serde_json::json!({"run":run.0,"head":head,"approved":true,
        "findings":[{"priority":"P1","location":"main.rs:1","reason":"I think the test is wrong","resolved":true}]})).await;
    c.restart_merger().await;
    assert_eq!(c.seen(run).await.state, "rejected");
    assert_eq!(c.main_tip(), tip);
    let pr = c.pull_request(&link).await;
    assert!(pr.merges.is_empty());
    assert!(pr.checks.iter().any(|k| {
        k.name == "tests"
            && !k.passed
            && k.detail
                .as_deref()
                .is_some_and(|d| d.contains("passed 0, failed 1"))
    }));
}
