use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use lina_core::forge::jobs::{Job, Request, exchange};
use lina_core::goals::sizing::capacity::{Live, Pressure};
use std::io::Write;
use std::process::Stdio;

#[path = "checks/repository.rs"]
mod repository;

const POLICY: &str =
    r#"{"checks":[{"name":"compile","platform":"linux-x64","command":"rustc main.rs"}]}"#;

#[tokio::test]
async fn pending_push_is_visible_and_takeover_discards_its_pack() {
    let mut c = Ctx::setup("pending_push").await;
    let tip = c.push_branch(
        "origin/main",
        "main",
        "forge-checks.json",
        r#"{"checks":[{"name":"quick","platform":"linux-x64","command":"true","fast":true}]}"#,
    );
    let (run, _) = c.worker_push(&tip, "change", "new").await;
    let link = c.seen(run).await.pull_request.unwrap();
    let pr = c.pull_request(&link).await;
    assert!(
        pr.checks
            .iter()
            .any(|check| check.name == "quick" && !check.passed)
    );
    assert!(pr.reviews.is_empty());
    assert_eq!(c.seen(run).await.state, "checking");
    let job = c.slot(c.machine).await.unwrap();
    c.finish(job.claim, Some(false), "failure log").await;
    assert!(c.pull_request(&link).await.checks.iter().any(|check| {
        check
            .detail
            .as_deref()
            .is_some_and(|s| s.contains("failure log"))
    }));
    c.shared(async |tx| {
        let task = TaskId(
            tx.query_one("SELECT task_id FROM goals.runs WHERE run_id=$1", &[&run.0])
                .await?
                .get(0),
        );
        assert_eq!(
            goals::branch_take_over(tx, task).await?,
            goals::Moved::Moved
        );
        Ok(())
    })
    .await;
    c.drive().await;
    c.assert_released(run).await;
}

#[tokio::test]
async fn a_check_log_is_masked_before_it_is_stored_and_keeps_its_counts() {
    let mut c = Ctx::setup("masked_log").await;
    let tip = c.push_branch(
        "origin/main",
        "main",
        "forge-checks.json",
        r#"{"checks":[{"name":"tests","platform":"linux-x64","command":"true"}]}"#,
    );
    let (run, _) = c.worker_push(&tip, "change", "new").await;
    let link = c.seen(run).await.pull_request.unwrap();
    let token = format!("ghp_{}", "aB3d".repeat(9));
    // A node of an older version sends the last 16384 bytes as they were printed.
    let whole = format!("remote: {token}\ntest a ... FAILED\nLINA_TEST_COUNTS 1 1\n");
    let end = "\nLINA_TEST_COUNTS 1 1\n";
    let key = format!("{}\n-----END PRIVATE KEY-----", "Qk9s".repeat(16));
    let start = format!("{}\n{key}\n", &token[20..]);
    let cut = format!(
        "{start}{}{end}",
        "x".repeat(16384 - start.len() - end.len())
    );
    assert_eq!(cut.len(), 16384);
    for log in [&whole, &cut] {
        let job = c.slot(c.machine).await.unwrap();
        c.finish(job.claim, Some(false), log).await;
    }
    let pr = c.pull_request(&link).await;
    let check = pr.checks.iter().find(|c| c.name == "tests").unwrap();
    let detail = check.detail.as_deref().unwrap();
    assert!(!detail.contains(&token[token.len() - 8..]), "{detail}");
    assert!(!detail.contains("Qk9s"), "{detail}");
    assert!(detail.contains("test a ... FAILED") && detail.contains("xxx"));
    assert_eq!(
        detail.matches("passed 1, failed 1\n").count(),
        2,
        "{detail}"
    );
    assert_eq!(detail.matches(end).count(), 2, "{detail}");
}

#[tokio::test]
async fn cancelled_ticket_releases_the_candidate_pack_and_claim() {
    let mut c = Ctx::setup("cancel_pack").await;
    let tip = c.push_branch("origin/main", "main", "forge-checks.json", POLICY);
    let (run, head) = c.worker_push(&tip, "change", "new").await;
    let link = c.seen(run).await.pull_request.unwrap();
    c.accept(run).await;
    c.drive().await;
    let job = c.slot(c.machine).await.unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = c.reviewer(&magpie);
    decision(
        &core,
        &link,
        serde_json::json!({"run":run.0,"head":head,"cancel":true}),
    )
    .await;
    c.restart_merger().await;
    c.assert_released(run).await;
    c.finish(job.claim, Some(true), "late").await;
    c.drive().await;
    assert_eq!(c.main_tip(), tip);
}

#[tokio::test]
async fn fast_check_queue_time_does_not_expire_verification() {
    let mut c = Ctx::setup("queue_wait").await;
    let tip = c.push_branch(
        "origin/main",
        "main",
        "forge-checks.json",
        r#"{"checks":[{"name":"quick","platform":"linux-x64","command":"true","fast":true}]}"#,
    );
    let (run, _) = c.worker_push(&tip, "change", "new").await;
    c.shared(async |tx| {
        tx.execute("UPDATE goals.tasks SET done_when=$2 WHERE task_id=(SELECT task_id FROM goals.runs WHERE run_id=$1)",
            &[&run.0,&r#"{"forge_checks":["quick"]}"#]).await?;
        tx.execute(
            "UPDATE goals.runs SET state_at=now()-interval '7 minutes' WHERE run_id=$1",
            &[&run.0],
        )
        .await?;
        tx.execute(
            "UPDATE goals.forge_jobs SET queued_at=now()-interval '6 minutes' WHERE run_id=$1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    verify::one(&c.store, &c.home, run, Some(&c.forge))
        .await
        .unwrap();
    assert_eq!(c.seen(run).await.state, "checking");
    let job = c.slot(c.machine).await.unwrap();
    c.finish(job.claim, Some(true), "ok").await;
    c.drive().await;
    assert_eq!(c.seen(run).await.state, "unverified");
    assert_eq!(c.seen(run).await.cause, REVIEW);
}

fn offer() -> Request {
    Request::Offer {
        platform: "linux-x64".into(),
        memory: 4096,
        cpus: 2.0,
        live: Live {
            warm: Vec::new(),
            pressure: Pressure::Ok,
            avail_memory_mib: 8192,
            avail_cpus: 4.0,
            free_gpus: vec![],
            disk_mib: Some(32768),
            idle_memory_mib: None,
            cap: None,
            build_runs: 0,
            unrealized_memory_mib: 0,
        },
    }
}

/// The regular poll of the node `box`, as a node of `build` with no free memory.
async fn poll_as(base: &str, build: &str) -> reqwest::Response {
    lina_core::http_client::new().post(format!("{base}/node/poll"))
        .bearer_auth("synthetic-token-box")
        .json(&serde_json::json!({
            "build":build,"room":0,"claims":[],"tools":["claude"],
            "live":{"avail_memory_mib":0,"avail_cpus":2,"pressure":"ok","free_gpus":[],
                "disk_mib":32768,"build_runs":0,"unrealized_memory_mib":0},
            "facts":{"os":"linux","arch":"x86_64","cpus":4,"memory":16384,"slots":1,"steady":true,"fast_link":true}
        })).send().await.unwrap()
}

#[tokio::test]
async fn a_node_that_gets_no_new_work_ends_its_check_and_offers_for_no_other() {
    let mut c = Ctx::setup("limited").await;
    let tip = c.push_branch("origin/main", "main", "forge-checks.json", POLICY);
    let (run, _) = c.worker_push(&tip, "change", "new").await;
    c.accept(run).await;
    c.drive().await;
    let job = c.slot(c.machine).await.unwrap();
    let magpie = Magpie::start(Vec::new());
    let core = c.reviewer(&magpie);
    let base = core.agents.strip_suffix("/agents").unwrap();
    let check = async |request: &Request| {
        let sent = lina_core::http_client::new()
            .post(format!("{base}/node/forge/check"))
            .bearer_auth("synthetic-token-box")
            .json(request)
            .send()
            .await
            .unwrap();
        sent.error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    // The Forge waits for a node that offered lately, so an offer that gets no check must not count.
    let offered = async || {
        c.shared(async |tx| {
            let sql = "SELECT seen_at FROM goals.forge_offers WHERE node_id = $1";
            Ok(tx
                .query_one(sql, &[&c.machine.0])
                .await?
                .get::<_, std::time::SystemTime>(0))
        })
        .await
    };
    let before = offered().await;
    // After a start the core knows no version until the node polls.
    assert!(check(&offer()).await.is_null());
    assert_eq!(offered().await, before);
    let refused = poll_as(base, "0.0.1-alpha.1").await;
    assert_eq!(refused.status(), StatusCode::UPGRADE_REQUIRED);
    let end = Request::End {
        claim: job.claim,
        passed: None,
        log: String::new(),
    };
    assert!(check(&end).await.is_null());
    assert!(check(&offer()).await.is_null());
    let older = poll_as(base, &releases::previous()).await;
    assert_eq!(older.status(), StatusCode::OK);
    assert!(check(&offer()).await.is_null());
    assert_eq!(offered().await, before);

    // The ended check waits again, and the node gets it once it is upgraded.
    assert!(
        poll_as(base, lina_core::VERSION)
            .await
            .status()
            .is_success()
    );
    assert_eq!(check(&offer()).await["tree"], serde_json::json!(job.tree));
    assert!(offered().await > before);
}

#[tokio::test]
async fn queued_agent_reclaims_the_check_even_when_no_memory_is_free() {
    let mut c = Ctx::setup("reclaim").await;
    let tip = c.push_branch("origin/main", "main", "forge-checks.json", POLICY);
    let (run, _) = c.worker_push(&tip, "change", "new").await;
    c.accept(run).await;
    c.drive().await;
    let job = c.slot(c.machine).await.unwrap();
    let task = c.code_task(&c.repo_url("album"), None).await;
    c.shared(async |tx| {
        goals::run_queue(
            tx,
            task,
            NewRun {
                brief: "agent",
                started_by: StartedBy::Plan,
                tool: Some("claude"),
            },
        )
        .await?
        .unwrap();
        Ok(())
    })
    .await;
    let magpie = Magpie::start(Vec::new());
    let core = c.reviewer(&magpie);
    let base = core.agents.strip_suffix("/agents").unwrap();
    let poll = async || {
        let answer = poll_as(base, lina_core::VERSION).await.error_for_status();
        answer.unwrap().json::<Value>().await.unwrap()
    };
    let response = poll().await;
    assert!(response["prepare"].is_null());
    assert_eq!(response["reclaim_check"], true, "{response}");
    let older = poll_as(base, &releases::previous()).await;
    assert!(older.json::<Value>().await.unwrap()["reclaim_check"].is_null());
    c.shared(async |tx| {
        tx.execute(
            "WITH hold AS (INSERT INTO goals.todos(todo_id,keeper,task_id,what,opened_by,state)
            VALUES(gen_random_uuid(),'alpha',$1,'wait','agent','open') RETURNING todo_id)
            UPDATE goals.tasks SET held_by=ARRAY(SELECT todo_id FROM hold) WHERE task_id=$1",
            &[&task.0],
        )
        .await?;
        Ok(())
    })
    .await;
    assert!(poll().await["reclaim_check"].is_null());
    c.shared(async |tx| {
        tx.execute(
            "UPDATE goals.tasks SET held_by='{}' WHERE task_id=$1",
            &[&task.0],
        )
        .await?;
        Ok(())
    })
    .await;
    assert_eq!(poll().await["reclaim_check"], true);
    // A run the claim holds for the person's words on a vault item takes no check's place either.
    let names = async |secrets: Value| {
        c.shared(async |tx| {
            tx.execute(
                "UPDATE goals.tasks SET secrets=$2 WHERE task_id=$1",
                &[&task.0, &secrets],
            )
            .await?;
            Ok(())
        })
        .await;
    };
    names(serde_json::json!([{"item":"mail","field":"password","env":"MAIL_PASSWORD"}])).await;
    let held = poll().await;
    assert!(
        held["prepare"].is_null() && held["reclaim_check"].is_null(),
        "{held}"
    );
    names(serde_json::json!([])).await;
    assert_eq!(poll().await["reclaim_check"], true);
    // Nor does a run after a step whose act nobody has confirmed.
    c.shared(async |tx| {
        let mailed: Uuid = tx
            .query_one(
                "INSERT INTO goals.tasks(task_id,goal_id,n,title,done_when,kind,brief,state)
                SELECT gen_random_uuid(),goal_id,90,'Send mail','sent','other','send','done'
                FROM goals.tasks WHERE task_id=$1 RETURNING task_id",
                &[&task.0],
            )
            .await?
            .get(0);
        tx.execute(
            "INSERT INTO goals.acts(act_id,task_id,run_id,key,kind,summary,floor,state)
            VALUES(gen_random_uuid(),$1,$2,repeat('a',64),'mail','Mail the vendors',false,'outcome_unknown')",
            &[&mailed, &run.0],
        )
        .await?;
        tx.execute(
            "UPDATE goals.tasks SET after='{90}' WHERE task_id=$1",
            &[&task.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let held = poll().await;
    assert!(
        held["prepare"].is_null() && held["reclaim_check"].is_null(),
        "{held}"
    );
    c.shared(async |tx| {
        tx.execute(
            "UPDATE goals.acts SET state='done' WHERE summary='Mail the vendors'",
            &[],
        )
        .await?;
        Ok(())
    })
    .await;
    assert_eq!(poll().await["reclaim_check"], true);
    c.shared(async |tx| {
        use lina_core::permissions::write_grant::{self, Write};
        let owner = AgentId::new("alpha");
        nodes::machine_invite(tx, "other", &owner, "second", Duration::from_secs(60)).await?;
        let other = nodes::machine_join(tx, "second", "synthetic-second")
            .await?
            .unwrap();
        let todo = Uuid::new_v4();
        tx.execute(
            "INSERT INTO goals.todos(todo_id,keeper,task_id,what,opened_by,state)
            VALUES($1,'alpha',$2,'write','agent','open')",
            &[&todo, &task.0],
        )
        .await?;
        write_grant::ask(
            tx,
            &owner,
            todo,
            task.0,
            &Write {
                node: other.0,
                target: "/output".into(),
            },
        )
        .await?;
        write_grant::card_ended(tx, todo, true).await?;
        Ok(())
    })
    .await;
    assert!(poll().await["reclaim_check"].is_null());
    c.finish(job.claim, None, "").await;
    assert_eq!(c.main_tip(), tip);
}

#[tokio::test]
async fn a_core_that_only_reports_takes_no_check_and_offers_no_platform() {
    use lina_core::nodes::roster::{self, Edit, Written};
    let mut c = Ctx::setup("reporting_core").await;
    let tip = c.push_branch("origin/main", "main", "forge-checks.json", POLICY);
    let (run, _) = c.worker_push(&tip, "change", "new").await;
    c.accept(run).await;
    c.drive().await;
    let hold = async |role: &str| {
        let machines = serde_json::json!([{"name": "box", "roles": [role], "lifecycle": "joined"}]);
        c.shared(async |tx| {
            let base = roster::current(tx).await?.rev;
            let by = serde_json::json!({"kind": "cli"});
            let written = roster::edit(tx, base, Edit::Replace(&machines), &by, "Role").await?;
            assert!(matches!(written, Written::Written(_)), "{written:?}");
            Ok(())
        })
        .await;
    };
    hold("main_core").await;
    assert!(c.slot(c.machine).await.is_none());
    let offers: i64 = c
        .shared(async |tx| {
            let sql = "SELECT count(*) FROM goals.forge_offers";
            Ok(tx.query_one(sql, &[]).await?.get(0))
        })
        .await;
    assert_eq!(offers, 0);
    hold("linux_build_server").await;
    assert!(c.slot(c.machine).await.is_some());
}

#[tokio::test]
async fn vanished_platform_returns_to_waiting_without_another_offer() {
    let mut c = Ctx::setup("vanished").await;
    let tip = c.push_branch("origin/main", "main", "forge-checks.json", POLICY);
    let (run, _) = c.worker_push(&tip, "change", "new").await;
    c.accept(run).await;
    c.drive().await;
    let job = c.slot(c.machine).await.unwrap();
    c.shared(async |tx| {
        tx.execute(
            "UPDATE goals.forge_jobs SET deadline=now()-interval '1 second' WHERE claim=$1",
            &[&job.claim],
        )
        .await?;
        Ok(())
    })
    .await;
    c.drive().await;
    let pr = c
        .pull_request(&c.seen(run).await.pull_request.unwrap())
        .await;
    assert!(pr.checks.iter().any(|check| {
        check
            .detail
            .as_deref()
            .is_some_and(|d| d.contains("linux-x64 waiting"))
    }));
    assert_eq!(c.main_tip(), tip);
}

#[tokio::test]
async fn outside_head_cannot_take_a_slot_even_with_a_local_check_name() {
    let mut c = Ctx::setup("outside").await;
    c.forge = Git::new(&forge_url(&c.forge_dir), &c.forge_dir).with_checks(
        OutsideSync::new(
            Some("https://github.com/example/{repo}.git"),
            vec!["album".into()],
            true,
        )
        .unwrap()
        .unwrap()
        .checks(),
    );
    let tip = c.push_branch("origin/main", "main", "forge-checks.json", POLICY);
    let (run, _, _) = c.checked_run(&tip, "labels", "owner trusted compile").await;
    c.accept(run).await;
    c.drive().await;
    assert!(c.slot(c.machine).await.is_none());
    assert_eq!(c.main_tip(), tip);
}

#[tokio::test]
async fn only_the_exact_external_tree_releases_the_missing_platform() {
    use axum::{Json, Router, routing::get};
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let mut c = Ctx::setup("exact").await;
    let tip = c.push_branch("origin/main","main","forge-checks.json",
        r#"{"checks":[{"name":"build","platform":"macos","command":"make","github_app":"builder"}]}"#);
    let (run, head, link) = c.checked_run(&tip, "change", "new").await;
    let tree = git(&c.work, &["rev-parse", "HEAD^{tree}"]);
    let stale = git(&c.work, &["rev-parse", "HEAD~1^{tree}"]);
    let current = Arc::new(AtomicBool::new(false));
    let state = current.clone();
    let sha = head.clone();
    let routes = Router::new()
        .route("/commits/{sha}",get(move || {
            let value = json!({"sha":sha,"commit":{"tree":{"sha":if state.load(Ordering::SeqCst){&tree}else{&stale}}}});
            async move {Json(value)}
        }))
        .route("/commits/{sha}/check-runs",get(move || {
            let value = json!({"total_count":1,"check_runs":[{"id":19,"name":"build","head_sha":head,
                "status":"completed","conclusion":"success","app":{"slug":"builder"}}]});
            async move {Json(value)}
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    c.forge = Git::new(&forge_url(&c.forge_dir), &c.forge_dir)
        .with_checks(HashMap::from([("album".into(), api)]));
    c.accept(run).await;
    c.drive().await;
    c.drive().await;
    assert_eq!(c.main_tip(), tip);
    assert!(
        c.pull_request(&link)
            .await
            .checks
            .iter()
            .any(|check| !check.passed && check.name == "build")
    );
    current.store(true, Ordering::SeqCst);
    c.drive().await;
    assert_ne!(c.main_tip(), tip);
    assert_eq!(c.main_file("change"), "new");
    server.abort();
}

impl Ctx {
    async fn assert_released(&self, run: RunId) {
        self.shared(async |tx|{
            let row = tx.query_one("SELECT status,pack IS NULL AND claim IS NULL FROM goals.forge_jobs WHERE run_id=$1",&[&run.0]).await?;
            assert_eq!(row.get::<_,&str>(0),"obsolete");
            assert!(row.get::<_,bool>(1));
            Ok(())
        }).await;
    }

    pub(super) async fn worker_push(
        &mut self,
        start: &str,
        file: &str,
        text: &str,
    ) -> (RunId, String) {
        let task = self.code_task(&self.repo_url("album"), None).await;
        let head = self.push_branch(start, &format!("lina/{}", task.0), file, text);
        let run = self
            .shared(async |tx| {
                let new = NewRun {
                    brief: "change",
                    started_by: StartedBy::Plan,
                    tool: None,
                };
                let run = goals::run_queue(tx, task, new).await?.unwrap();
                let claimed = goals::run_claim(
                    tx,
                    self.machine,
                    &["claude".into()],
                    &[],
                    Duration::from_secs(600),
                )
                .await?
                .unwrap();
                assert_eq!(claimed.run, run);
                assert!(goals::run_may_push(tx, run, claimed.claim, None, Some(&head)).await?);
                assert!(
                    goals::run_end(
                        tx,
                        run,
                        claimed.claim,
                        End {
                            cause: "exit",
                            exit_code: Some(0),
                            result: Some(RESULT),
                            head: Some(&head)
                        }
                    )
                    .await?
                );
                tx.execute(
                    "UPDATE goals.runs SET review_deadline = now() - interval '1 second' WHERE run_id = $1 AND review_deadline IS NOT NULL",
                    &[&run.0],
                )
                .await?;
                Ok(run)
            })
            .await;
        self.drive().await;
        (run, head)
    }

    async fn slot(&self, node: MachineId) -> Option<Job> {
        self.shared(async |tx| exchange(tx, node, &offer()).await)
            .await
    }

    async fn finish(&self, claim: Uuid, passed: Option<bool>, log: &str) {
        let request = Request::End {
            claim,
            passed,
            log: log.to_owned(),
        };
        self.shared(async |tx| exchange(tx, self.machine, &request).await)
            .await;
    }

    async fn compile_candidate(&mut self, expected: bool) {
        let job = self.slot(self.machine).await.unwrap();
        assert_eq!(job.command, "rustc main.rs");
        let dir = self.work.join("candidate");
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        let mut unpack = Command::new("git")
            .current_dir(&dir)
            .args(["unpack-objects", "-q"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        unpack
            .stdin
            .take()
            .unwrap()
            .write_all(&STANDARD.decode(job.pack).unwrap())
            .unwrap();
        assert!(unpack.wait().unwrap().success());
        git(&dir, &["read-tree", "--reset", "-u", &job.tree]);
        assert_eq!(git(&dir, &["write-tree"]), job.tree);
        let build = Command::new("rustc")
            .current_dir(dir)
            .arg("main.rs")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&build.stderr);
        assert_eq!(build.status.success(), expected, "{log}");
        if !expected {
            assert!(log.contains("E0061"), "{log}");
        }
        self.finish(job.claim, Some(build.status.success()), &log)
            .await;
        self.drive().await;
    }
}

#[tokio::test]
async fn queue_builds_the_combination_and_keeps_the_last_green_tree() {
    let mut c = Ctx::setup("signature").await;
    let base = c.push_branch("origin/main", "main", "forge-checks.json", POLICY);
    let api = c.push_branch(&base, "main", "api.rs", "pub fn f() {}");
    let tip = c.push_branch(&api, "main", "main.rs", "mod api; fn main() {}");
    let (a, first) = c.worker_push(&tip, "api.rs", "pub fn f(_: u8) {}").await;
    let (b, _) = c
        .worker_push(&tip, "main.rs", "mod api; fn main() { api::f(); }")
        .await;
    let link = c.seen(b).await.pull_request.unwrap();
    assert!(
        Command::new("rustc")
            .current_dir(&c.work)
            .arg("main.rs")
            .status()
            .unwrap()
            .success()
    );
    c.accept(a).await;
    c.accept(b).await;
    c.drive().await;
    c.compile_candidate(true).await;
    let updated = c.main_tip();
    assert_eq!(c.parents(&updated), [tip, first]);
    c.compile_candidate(false).await;
    c.compile_candidate(false).await;
    assert_eq!(c.main_tip(), updated);
    let pr = c.pull_request(&link).await;
    assert!(merges(&pr)[0].1.as_ref().unwrap_err().contains("compile"));
    git(&c.work, &["checkout", "--detach", &updated]);
    assert!(
        Command::new("rustc")
            .current_dir(&c.work)
            .arg("main.rs")
            .status()
            .unwrap()
            .success()
    );
}

#[tokio::test]
async fn lost_and_preempted_claims_do_not_spend_the_flaky_retry() {
    let mut c = Ctx::setup("flaky").await;
    let tip = c.push_branch("origin/main", "main", "forge-checks.json", POLICY);
    let (run, _) = c.worker_push(&tip, "main.rs", "fn main() {}").await;
    let link = c.seen(run).await.pull_request.unwrap();
    c.accept(run).await;
    c.drive().await;
    let other = c
        .shared(async |tx| {
            let owner = AgentId::new("alpha");
            nodes::machine_invite(tx, "other", &owner, "second", Duration::from_secs(60)).await?;
            nodes::machine_join(tx, "second", "synthetic-second").await
        })
        .await
        .unwrap();
    let lost = c.slot(other).await.unwrap();
    assert!(c.slot(c.machine).await.is_none());
    c.shared(async |tx| {
        tx.execute(
            "UPDATE goals.forge_jobs SET deadline=now()-interval '1 second' WHERE claim=$1",
            &[&lost.claim],
        )
        .await?;
        Ok(())
    })
    .await;
    let replacement = c.slot(c.machine).await.unwrap();
    assert_eq!(lost.tree, replacement.tree);
    c.shared(async |tx| {
        exchange(
            tx,
            other,
            &Request::End {
                claim: lost.claim,
                passed: Some(false),
                log: "stale".into(),
            },
        )
        .await
    })
    .await;
    c.finish(replacement.claim, None, "preempted").await;
    let first = c.slot(c.machine).await.unwrap();
    c.finish(first.claim, Some(false), "first failed").await;
    let retry = c.slot(c.machine).await.unwrap();
    assert_eq!(first.tree, retry.tree);
    c.finish(retry.claim, Some(true), "second passed").await;
    c.drive().await;
    let pr = c.pull_request(&link).await;
    let log = pr
        .checks
        .iter()
        .find(|c| c.name == "compile")
        .unwrap()
        .detail
        .as_deref()
        .unwrap();
    assert!(
        log.contains("flaky") && log.contains("first failed") && log.contains("second passed"),
        "{log}"
    );
    assert!(!log.contains("stale"));
    assert_eq!(c.main_tip(), tip);
    assert!(c.slot(c.machine).await.is_none());
    assert!(
        c.shared(async |tx| Ok(tx
            .query_opt(
                "SELECT FROM goals.todos WHERE what LIKE '%compile%' AND state='open'",
                &[]
            )
            .await?
            .is_some()))
            .await
    );
}
