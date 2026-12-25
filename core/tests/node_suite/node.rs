//! Node protocol, leases, resume, timeouts, stops, notes, git isolation, and artifacts (lina#1152).

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use lina_core::goals::{self, NewRun, Noted, RunId, StartedBy, TaskId, TaskKind, Verdict};
use lina_core::nodes;
use lina_core::store::{AgentId, Store};
use reqwest::StatusCode;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process};
use serde_json::{Value, json};
use uuid::Uuid;

use super::lina_node::{self, Runner, Scratch, git};
use super::server::Core;
use super::{Harness, LEASE, ScriptedRunner, TaskOpts, eventually, run_info, run_lease, shared};

const TABLES: [&str; 10] = [
    "public.nodes",
    "goals.goals",
    "goals.tasks",
    "goals.runs",
    "goals.artifacts",
    "goals.todos",
    "goals.retros",
    "public.routines",
    "public.fires",
    "public.events",
];
const REVIEW: &str = "exit: the pushed branch needs review";
const UNREAD: &str = ": RESULT.md is missing or does not parse";
const CLAUDE_SAID: &str = "args: -p --permission-mode acceptEdits --allowedTools WebSearch,WebFetch --safe-mode --settings {\"ultracode\":false} --input-format stream-json --output-format stream-json --verbose";

async fn queued_task(
    h: &Harness,
    kind: TaskKind,
    brief: &str,
) -> (lina_core::goals::GoalId, TaskId, RunId) {
    h.queue_one(
        "ship",
        TaskOpts {
            kind,
            brief,
            ..Default::default()
        },
    )
    .await
}

async fn queued_files(h: &Harness, brief: &str, files: &[&str]) -> (TaskId, RunId) {
    let done_when = json!({"nonempty_files": files}).to_string();
    let opts = TaskOpts {
        brief,
        done_when: &done_when,
        ..Default::default()
    };
    let (_, task, run) = h.queue_one("ship", opts).await;
    (task, run)
}

fn other() -> TaskKind {
    TaskKind::Other { doer: None }
}

async fn snapshot(store: &Store) -> Vec<String> {
    shared(store, async |tx| {
        let mut prints = Vec::new();
        for t in TABLES {
            let sql = format!(
                "SELECT md5(coalesce(string_agg(t::text, '|' ORDER BY t::text), '')) FROM {t} t"
            );
            prints.push(tx.query_one(&sql, &[]).await?.get(0));
        }
        Ok(prints)
    })
    .await
}

async fn second_attempt(store: &Store, task: TaskId) -> Option<Uuid> {
    shared(store, async |tx| {
        Ok(tx
            .query_opt(
                "SELECT run_id FROM goals.runs WHERE task_id = $1 AND attempt = 2",
                &[&task.0],
            )
            .await?
            .map(|r| r.get(0)))
    })
    .await
}

async fn pid_from(path: &Path) -> Pid {
    let s = eventually("pid missing", async || {
        fs::read_to_string(path).ok().filter(|p| p.ends_with('\n'))
    })
    .await;
    Pid::from_raw(s.trim().parse().unwrap()).unwrap()
}

async fn stored_facts(h: &Harness, id: lina_core::nodes::MachineId) -> Value {
    h.shared(async |tx| {
        Ok(tx
            .query_one(
                "SELECT facts FROM public.nodes WHERE node_id = $1",
                &[&id.0],
            )
            .await?
            .get(0))
    })
    .await
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap()
}

#[tokio::test]
async fn a_poll_stores_the_facts_and_appends_a_machine_event_only_when_they_change() {
    let h = Harness::with_args("runner_facts", &["--lease", LEASE]).await;
    let (id, token) = h.join("box").await;
    let runner = h.scripted(&token);
    let mut changed = super::facts();
    changed["steady"] = json!(false);
    changed["gpus"] = json!([{"index": 0, "memory": 24000}]);

    for (sent, appended) in [(super::facts(), 1), (super::facts(), 0), (changed, 1)] {
        let cursor = h.store.last_event().await.unwrap();
        runner.poll_with(0, &[], &sent).await;
        assert_eq!(stored_facts(&h, id).await, sent);
        let events: Vec<_> = h
            .store
            .events_after(cursor)
            .await
            .unwrap()
            .into_iter()
            .map(|e| (e.source, e.kind, e.id))
            .collect();
        assert_eq!(
            events,
            vec![("goals".into(), "machine".into(), id.0.to_string()); appended]
        );
    }
}

#[tokio::test]
async fn a_poll_without_permissions_or_gpus_is_accepted_and_stores_none() {
    let h = Harness::with_args("runner_facts_none", &["--lease", LEASE]).await;
    let (id, token) = h.join("box").await;
    let runner = h.scripted(&token);
    let mut sent = super::facts();
    for absent in ["permissions", "gpus", "gpu_slots"] {
        sent.as_object_mut().unwrap().remove(absent);
    }
    runner.poll_with(0, &[], &sent).await;
    let stored = stored_facts(&h, id).await;
    assert_eq!(
        (
            &stored["permissions"],
            &stored["gpus"],
            &stored["gpu_slots"]
        ),
        (&json!([]), &json!([]), &json!(1))
    );
}

#[tokio::test]
async fn one_of_two_racing_machines_holds_the_run_and_a_lost_holder_changes_nothing() {
    let h = Harness::with_args("runner_claim", &["--lease", LEASE, "--hold", "0"]).await;
    let (_, task, _) = queued_task(&h, other(), "ship it").await;
    let (first_machine, first_token) = h.join("first").await;
    let (second_machine, second_token) = h.join("second").await;
    h.shared(async |tx| {
        tx.execute(
            "UPDATE public.routines SET next_due = now() + interval '1 day' WHERE job IS NOT NULL",
            &[],
        )
        .await?;
        Ok(())
    })
    .await;
    let (first, second) = (h.scripted(&first_token), h.scripted(&second_token));

    first.poll(0, &[]).await;
    second.poll(0, &[]).await;
    let cursor = h.store.last_event().await.unwrap();
    let (a, b) = tokio::join!(first.poll(1, &[]), second.poll(1, &[]));
    assert_eq!(a["lease"].as_f64(), Some(2.0));
    assert_ne!(a["run"].is_null(), b["run"].is_null(), "{a} {b}");
    let (holder, holder_machine, won, loser, lost) = if a["run"].is_null() {
        (&second, second_machine, &b, &first, &a)
    } else {
        (&first, first_machine, &a, &second, &b)
    };
    assert_eq!((&lost["run"], &lost["stop"]), (&Value::Null, &json!([])));
    let given = &won["run"];
    assert_eq!(
        (text(&given["task"]), &given["tool"]),
        (task.0.to_string().as_str(), &json!("claude"))
    );
    assert!(
        text(&given["brief"]).starts_with("Kind of work: other\nWhat to reach: ship\nDone when: it is shipped\nProof to bring: none named\nOutward steps allowed: none\n\nship it\n\nRules of this run:\n"),
        "{}",
        given["brief"]
    );
    // `task` is the worker engine's tool, and this run is another tool's.
    assert!(
        !text(&given["brief"]).contains("`task`"),
        "{}",
        given["brief"]
    );
    assert_eq!(
        (&given["repo"], &given["base"]),
        (&Value::Null, &Value::Null)
    );
    let (first_run, first_claim) = (text(&given["run"]), text(&given["claim"]));
    let first_id: Uuid = first_run.parse().unwrap();
    let (state, _, on, lease_until, _) = run_lease(&h.store, RunId(first_id)).await;
    assert_eq!((state.as_str(), on), ("running", Some(holder_machine.0)));
    let events: Vec<_> = h
        .store
        .events_after(cursor)
        .await
        .unwrap()
        .into_iter()
        .map(|e| (e.source, e.kind, e.id))
        .collect();
    assert_eq!(events, [("goals".into(), "run".into(), first_run.into())]);

    let before = snapshot(&h.store).await;
    assert_eq!(
        loser
            .end(first_run, &Uuid::new_v4().to_string(), "not mine")
            .await,
        StatusCode::CONFLICT
    );
    assert_eq!(snapshot(&h.store).await, before);

    let beat = holder.poll(0, &[(first_run, first_claim)]).await;
    assert_eq!((&beat["run"], &beat["stop"]), (&Value::Null, &json!([])));
    assert!(run_lease(&h.store, RunId(first_id)).await.3 > lease_until);

    let dl = Instant::now() + Duration::from_secs(30);
    let taken = loop {
        let t = loser.poll(1, &[]).await;
        if !t["run"].is_null() {
            break t;
        }
        assert!(Instant::now() < dl, "the run is not taken");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let (state, cause, _, _, _) = run_info(&h.store, RunId(first_id)).await;
    assert_eq!((state.as_str(), cause.as_str()), ("cancelled", "lost"));
    let next = second_attempt(&h.store, task).await.unwrap();
    let (next_run, next_claim) = (text(&taken["run"]["run"]), text(&taken["run"]["claim"]));
    assert_eq!(
        (next_run, text(&taken["run"]["task"])),
        (next.to_string().as_str(), task.0.to_string().as_str())
    );

    let before = snapshot(&h.store).await;
    assert_eq!(
        holder.end(first_run, first_claim, "late").await,
        StatusCode::CONFLICT
    );
    assert_eq!(snapshot(&h.store).await, before);
    assert_eq!(
        holder.poll(0, &[(first_run, first_claim)]).await["stop"],
        json!([first_run])
    );
    assert_eq!(
        loser.end(next_run, next_claim, "shipped").await,
        StatusCode::NO_CONTENT
    );
    let (cause, _, res, _) = h.reaches(RunId(next), "unverified").await;
    assert_eq!(
        (cause.as_str(), res.as_deref()),
        (format!("exit{UNREAD}").as_str(), Some("shipped"))
    );
}

#[tokio::test]
async fn a_lost_machine_s_next_attempt_starts_from_the_branch_it_pushed() {
    const RESUMED: &str = "if [ -f first.txt ]; then\n  echo second > second.txt; git add second.txt; git commit -qm second\nelse\n  echo $$ > ../tool.pid; echo first > first.txt; git add first.txt; git commit -qm first; sleep 20\nfi\n";
    let h = Harness::with_args("runner_lost", &["--lease", LEASE, "--hold", "0"]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let kind = TaskKind::Code {
        repo: origin.to_str().unwrap().into(),
        base: None,
    };
    let (_, task, first) = queued_task(&h, kind, RESUMED).await;
    let (_, first_token) = h.join("first").await;
    let (_, second_token) = h.join("second").await;
    let holder = h.runner("first", &first_token, 1, &["--push-every", "1"]);
    let branch = format!("lina/{}", task.0);
    let pushed = eventually("branch not pushed", async || {
        lina_node::tip(&origin, &branch)
    })
    .await;
    let tool = pid_from(&h.task_dir("first", task).join("tool.pid")).await;
    drop(holder);
    kill_process_group(tool, Signal::KILL).unwrap();

    let _taker = h.runner("second", &second_token, 1, &["--push-every", "1"]);
    let dl = Instant::now() + Duration::from_secs(30);
    let next = loop {
        if let Some(n) = second_attempt(&h.store, task).await {
            break RunId(n);
        }
        assert!(Instant::now() < dl, "the run is not taken");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let (st, c, _, _, _) = run_info(&h.store, first).await;
    assert_eq!((st.as_str(), c.as_str()), ("cancelled", "lost"));
    let (cause, exit_code, _, head) = h.reaches(next, "unverified").await;
    assert_eq!((cause.as_str(), exit_code), (REVIEW, Some(0)));
    let head = head.unwrap();
    assert_eq!(lina_node::tip(&origin, &branch).as_ref(), Some(&head));
    assert_eq!(git(&origin, &["rev-parse", &format!("{head}^")]), pushed);
}

#[tokio::test]
async fn only_a_clean_checkout_reaches_forge_review_for_the_same_pushed_tree() {
    let local = Scratch::new("checkout_forge");
    let origin = lina_node::origin(&local.0);
    let url = format!("file://{}/{{repo}}.git", local.0.display());
    let forge = lina_core::forge::Git::new(&url, &local.0);
    let h = Harness::with_args("checkout_review", &["--lease", LEASE, "--forge", &url]).await;
    h.shared(async |tx| {
        Ok(tx
            .execute("INSERT INTO goals.area_repos (area) VALUES ('origin')", &[])
            .await?)
    })
    .await;
    let (_, token) = h.join("here").await;
    let gate = h.gate().await;
    gate.open();
    let _runner = Runner::start_at(&h.dir("here"), &gate.base, &token, 1, &h.bin, &[]);
    let mut tree = None;
    for (name, edit) in [
        ("tracked", "echo edit >> work.txt"),
        ("untracked", "echo loose > loose.txt"),
        ("clean", "true"),
    ] {
        let dirty = name != "clean";
        let script = format!(
            "set -e; echo same > work.txt; git add work.txt; git commit -qm {name}; {edit}; printf 'result: done\\nstands: It is written.\\nnext: Read the files.\\n\\nSee the branch.' > RESULT.md"
        );
        let kind = TaskKind::Code {
            repo: format!("file://{}", origin.display()),
            base: Some("main".into()),
        };
        let report = gate.reject_next_end();
        let (_, task, run) = queued_task(&h, kind, &script).await;
        let bytes = tokio::time::timeout(Duration::from_secs(30), report)
            .await
            .unwrap()
            .unwrap();
        let sent: Value = serde_json::from_slice(&bytes).unwrap();
        let head = lina_node::tip(&origin, &format!("lina/{}", task.0)).unwrap();
        let pushed = git(&origin, &["rev-parse", &format!("{head}^{{tree}}")]);
        assert_eq!(tree.get_or_insert_with(|| pushed.clone()), &pushed);
        assert_eq!(sent["head"], head);
        assert_eq!(sent["exit_code"], 0);
        assert_eq!(sent["cause"], if dirty { "stopped" } else { "exit" });
        assert_eq!(
            sent.get("incomplete_checkout"),
            dirty.then_some(&Value::Bool(true))
        );
        let mut failed = std::collections::HashMap::new();
        let info = eventually("no Forge verdict", async || {
            lina_core::forge::pulls::drive(&h.store, &forge, &mut failed).await;
            let info = run_info(&h.store, run).await;
            matches!(info.0.as_str(), "rejected" | "unverified").then_some(info)
        })
        .await;
        assert_eq!(info.2, Some(0));
        assert_eq!(info.4.as_ref(), Some(&head));
        if dirty {
            assert_eq!(info.0, "rejected");
            assert_eq!(
                info.1,
                "could not verify a clean task folder at the pushed commit"
            );
            let reviewer = AgentId::new("alpha");
            assert!(
                !h.shared(async |tx| goals::run_verdict(
                    tx,
                    run,
                    &reviewer,
                    Verdict::Accepted,
                    "review"
                )
                .await)
                    .await
            );
            assert_eq!(run_info(&h.store, run).await, info);
        } else {
            assert_eq!(info.0, "unverified");
            assert_eq!(
                info.1,
                "exit: the pushed branch passed its checks and needs review"
            );
        }
    }
}

#[tokio::test]
async fn a_pushed_commit_cannot_cover_work_left_in_the_task_folder() {
    let h = Harness::with_args("runner_leftover", &["--lease", LEASE]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let (_, token) = h.join("here").await;
    let _runner = h.runner("here", &token, 1, &[]);
    for leftover in [
        "echo edited >> work.txt; printf 'result: blocked\\nstands: Ready\\nnext: Ask\\nneeds: help\\n' > RESULT.md",
        "echo staged >> work.txt; git add work.txt",
        "git checkout -q --detach; echo local >> work.txt; git commit -qam local",
    ] {
        let script = format!(
            "set -e; git branch --show-current > work.txt; git add work.txt; git commit -qm work; {leftover}"
        );
        let kind = TaskKind::Code {
            repo: origin.to_str().unwrap().into(),
            base: None,
        };
        let (_, task, run) = queued_task(&h, kind, &script).await;
        let (state, cause, code, _, _) = eventually("no verdict", async || {
            let info = run_info(&h.store, run).await;
            matches!(info.0.as_str(), "rejected" | "unverified").then_some(info)
        })
        .await;
        assert_eq!(code, Some(0), "{leftover}: {cause}");
        assert!(
            lina_node::tip(&origin, &format!("lina/{}", task.0)).is_some(),
            "{leftover}: {cause}"
        );
        assert_eq!(state, "rejected", "{leftover}: {cause}");
        assert!(cause.contains("clean task folder"), "{cause}");
    }
}

#[tokio::test]
async fn a_blocked_run_without_a_push_needs_a_clean_base_for_review() {
    let h = Harness::new("runner_blocked_base").await;
    let origin = lina_node::origin(&h.scratch.0);
    let (_, token) = h.join("here").await;
    let gate = h.gate().await;
    gate.open();
    let runner = Runner::start_at(&h.dir("here"), &gate.base, &token, 1, &h.bin, &[]);
    let mut rejected = None;
    for (action, state) in [
        ("true", "unverified"),
        ("echo loose > loose.txt", "rejected"),
    ] {
        let script = format!(
            "{action}; printf 'result: blocked\\nstands: Ready\\nnext: Ask\\nneeds: help\\n' > RESULT.md"
        );
        let kind = TaskKind::Code {
            repo: origin.to_str().unwrap().into(),
            base: None,
        };
        let refused = (state == "rejected").then(|| gate.reject_next_end());
        let (_, task, run) = queued_task(&h, kind, &script).await;
        if let Some(report) = refused {
            let bytes = tokio::time::timeout(Duration::from_secs(30), report)
                .await
                .unwrap()
                .unwrap();
            let sent: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(sent["cause"], "stopped");
            assert_eq!(sent["exit_code"], 0);
            assert_eq!(sent["incomplete_checkout"], true);
            rejected = Some(task);
        }
        let (cause, code, _, head) = h.reaches(run, state).await;
        assert_eq!((code, head), (Some(0), None), "{cause}");
        assert!(
            cause.contains(if state == "rejected" {
                "clean task folder"
            } else {
                "blocked"
            }),
            "{cause}"
        );
    }
    drop(runner);
    drop(h.core);
    let _driver = Core::start_with_args(&h.db, &h.magpie, super::server::GOAL_DRIVER_ON);
    let task = rejected.unwrap();
    eventually("no follow-up", async || {
        second_attempt(&h.store, task).await
    })
    .await;
    let attempts = shared(&h.store, async |tx| {
        Ok(tx
            .query_one(
                "SELECT count(*) FROM goals.runs WHERE task_id=$1",
                &[&task.0],
            )
            .await?
            .get::<_, i64>(0))
    })
    .await;
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn a_code_task_starts_from_its_base_and_its_next_run_continues_in_its_folder() {
    let h = Harness::with_args("runner_code", &["--lease", LEASE]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let repo = origin.to_str().unwrap().to_owned();
    let based =
        "printf 'the run result' > RESULT.md; echo two > two.txt; git add -A; git commit -qm two";
    let (_, based_task, based_run) = queued_task(
        &h,
        TaskKind::Code {
            repo: repo.clone(),
            base: Some("feature".into()),
        },
        based,
    )
    .await;
    let failing = "echo left > left.txt; printf 'fai\\000led' > RESULT.md; exit 3";
    let (_, failing_task, failing_run) =
        queued_task(&h, TaskKind::Code { repo, base: None }, failing).await;
    let (_, token) = h.join("only").await;
    let _runner = h.runner("machine", &token, 2, &[]);

    let (cause, exit_code, run_result, head) = h.reaches(based_run, "unverified").await;
    assert_eq!(
        (cause.as_str(), exit_code, run_result.as_deref()),
        (REVIEW, Some(0), Some("the run result"))
    );
    let head = head.unwrap();
    assert_eq!(
        lina_node::tip(&origin, &format!("lina/{}", based_task.0)).as_ref(),
        Some(&head)
    );
    assert_eq!(
        Some(git(&origin, &["rev-parse", &format!("{head}^")])),
        lina_node::tip(&origin, "feature")
    );
    assert_eq!(
        git(&origin, &["ls-tree", "-r", "--name-only", &head])
            .lines()
            .collect::<Vec<_>>(),
        ["README.md", "feature.txt", "two.txt"]
    );
    let tf = h.task_dir("machine", based_task);
    let mut entries: Vec<String> = fs::read_dir(&tf)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    entries.sort();
    assert_eq!(entries, ["brief.md", "log.txt", "work"]);
    let given = fs::read_to_string(tf.join("brief.md")).unwrap();
    assert!(
        given.starts_with("Kind of work: code\n")
            && given.contains(&format!("\n\n{based}\n\nRules of this run:\n")),
        "{given}"
    );

    let (cause, exit_code, run_result, head) = h.reaches(failing_run, "rejected").await;
    assert_eq!(
        (cause.as_str(), exit_code, run_result.as_deref(), head),
        (
            "exit: the run exited with code 3",
            Some(3),
            Some("failed"),
            None
        )
    );

    let continued = "test -f left.txt; test ! -f RESULT.md; printf continued > RESULT.md";
    let next = h
        .shared(async |tx| {
            let nr = NewRun {
                brief: continued,
                started_by: StartedBy::Agent,
                tool: None,
            };
            Ok(goals::run_queue(tx, failing_task, nr).await?.unwrap())
        })
        .await;
    let (cause, exit_code, run_result, _) = h.reaches(next, "rejected").await;
    assert_eq!(
        (cause.as_str(), exit_code, run_result.as_deref()),
        (
            "exit: no branch head was pushed",
            Some(0),
            Some("continued")
        )
    );
    let log = fs::read_to_string(h.task_dir("machine", failing_task).join("log.txt")).unwrap();
    let starts: Vec<&str> = log.lines().filter(|l| l.starts_with("args: ")).collect();
    let second = "args: -p --permission-mode acceptEdits --allowedTools WebSearch,WebFetch --safe-mode --settings {\"ultracode\":false} --continue --input-format stream-json --output-format stream-json --verbose";
    assert_eq!(starts, [CLAUDE_SAID, second]);
}

fn install_group(h: &Harness) {
    let script = lina_node::STAND_IN.replace(
        "marker=\n",
        r#"case "$brief" in *hold-group*)
exec perl -e '
  sub mark { open my $f, ">", "../$_[0]" or die; print $f "$$\n" }
  $SIG{TERM} = "IGNORE";
  alarm 20;
  if (!fork) { mark("child"); sleep; exit }
  $SIG{TERM} = sub { mark("stopping") };
  $SIG{USR1} = sub { exit };
  mark("parent");
  while (1) { sleep }
' ;;
esac
marker=
"#,
    );
    h.install("claude", &script);
}

#[tokio::test]
async fn cancelled_worker_exit_after_reboot_before_receipt() {
    let h = Harness::with_args("exit_reboot", &["--lease", LEASE]).await;
    install_group(&h);
    let (_, task, run) = queued_task(&h, other(), "hold-group").await;
    let (_, token) = h.join("only").await;
    let gate = h.gate().await;
    let slot = h.dir("slot");
    let start = || Runner::start_at(&slot, &gate.base, &token, 1, &h.bin, &[]);
    let (mut polls, _answer) = gate.lose_poll(lina_node::PollLoss::Request, None);
    let runner = start();
    let dir = h.task_dir("slot", task);
    let parent = pid_from(&dir.join("parent")).await;
    let child = pid_from(&dir.join("child")).await;
    let claim = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let poll = polls.recv().await.unwrap();
            if let Some(claim) = poll["claims"][0]["claim"].as_str() {
                break claim.to_owned();
            }
        }
    })
    .await
    .unwrap();
    assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
    drop(runner);
    rustix::process::kill_process(parent, Signal::USR1).unwrap();
    let next = async |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Value>| {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap()
    };
    let (mut polls, _answer) = gate.lose_poll(lina_node::PollLoss::Request, None);
    let restarted = start();
    assert_eq!(next(&mut polls).await["exited"], json!([]));
    test_kill_process(child).unwrap();
    assert_eq!(exit_record(&h, task).await, false);
    drop(restarted);
    rustix::process::kill_process(child, Signal::KILL).unwrap();

    // Simulate the previous boot without giving the daemon a boot-id override.
    let launches = slot.join("runs/worker-launches.json");
    let bytes = fs::read_to_string(&launches).unwrap();
    assert!(!bytes.contains(&claim));
    let mut saved: Value = serde_json::from_str(&bytes).unwrap();
    assert!(saved[0]["boot"].is_string());
    saved[0]["boot"] = json!(Uuid::new_v4());
    fs::write(&launches, saved.to_string()).unwrap();
    let (mut polls, lost) = gate.lose_poll(lina_node::PollLoss::Response, None);
    let rebooted = start();
    let receipt = next(&mut polls).await;
    assert_eq!(receipt["exited"][0]["run"], json!(run.0));
    eventually("missing reboot exit", async || {
        (exit_record(&h, task).await == json!(true)).then_some(())
    })
    .await;
    drop(rebooted);
    drop(lost);
    let node = h.scripted(&token);
    assert_eq!(
        node.end(&run.0.to_string(), &claim, "late").await,
        StatusCode::CONFLICT
    );
    let newer = h.queue_run(task, "next", None).await;
    assert_eq!(node.poll(1, &[]).await["run"]["run"], json!(newer.0));
    let _replay = start();
    assert_eq!(next(&mut polls).await["exited"], receipt["exited"]);
    eventually("receipt not acknowledged", async || {
        (!slot.join("worker-exits.json").exists()).then_some(())
    })
    .await;
    assert!(!launches.exists());
    assert_eq!(h.run_state(newer).await, "running");
    assert_eq!(h.run_state(run).await, "cancelled");
}

#[tokio::test]
async fn cancelled_worker_exit_holds_room_until_the_group_ends() {
    let h = Harness::with_args("exit_room", &["--lease", LEASE]).await;
    install_group(&h);
    let (_, task, run) = queued_task(&h, other(), "hold-group").await;
    let (_, token) = h.join("only").await;
    let gate = h.gate().await;
    let (mut polls, withheld) = gate.lose_poll(lina_node::PollLoss::Request, None);
    let start = || Runner::start_at(&h.dir("slot"), &gate.base, &token, 1, &h.bin, &[]);
    let runner = start();
    let dir = h.task_dir("slot", task);
    let parent = pid_from(&dir.join("parent")).await;
    let child = pid_from(&dir.join("child")).await;
    // Force the first atomic rename to fail while the network is also unavailable.
    let blocked = h.dir("slot").join("worker-exits.json");
    fs::create_dir(&blocked).unwrap();
    assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
    assert_eq!(pid_from(&dir.join("stopping")).await, parent);
    let next = async |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Value>| {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap()
            .unwrap()
    };
    while polls.try_recv().is_ok() {}
    let stopping = next(&mut polls).await;
    test_kill_process(child).unwrap();
    rustix::process::kill_process(parent, Signal::USR1).unwrap();
    assert_eq!(stopping["room"], 0);
    assert_eq!(stopping["claims"], json!([]));
    let free = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let poll = next(&mut polls).await;
            if poll["room"] == 1 {
                break poll;
            }
        }
    })
    .await
    .unwrap();
    assert!(test_kill_process(parent).is_err());
    assert!(test_kill_process(child).is_err());
    assert_eq!(free["exited"][0]["run"], json!(run.0));
    fs::remove_dir(&blocked).unwrap();
    let (mut polls, offline) = gate.lose_poll(lina_node::PollLoss::Request, None);
    withheld.send(()).unwrap();
    assert_eq!(next(&mut polls).await["exited"], free["exited"]);
    drop(runner);
    drop(offline);
    assert_eq!(exit_record(&h, task).await, false);
    let _restarted = start();
    let replay = next(&mut polls).await;
    assert_eq!(replay["exited"], free["exited"]);
    assert_eq!(replay["room"], 1);
    eventually("missing exit", async || {
        (exit_record(&h, task).await == json!(true)).then_some(())
    })
    .await;
}

async fn exit_record(h: &Harness, task: TaskId) -> Value {
    let item = h
        .shared(async |tx| goals::item(tx, task.0, Duration::ZERO).await)
        .await
        .unwrap();
    serde_json::to_value(item).unwrap()["task"]["runs"][0]["exit_confirmed"].take()
}

#[tokio::test]
async fn cancelled_worker_exit_survives_a_stale_end_before_stop() {
    let h = Harness::new("exit_before_stop").await;
    let (_, task, run) = queued_task(&h, other(), "expired").await;
    let (_, token) = h.join("worker").await;
    let node = h.scripted(&token);
    let mut poll =
        json!({"room":1,"claims":[],"facts":super::facts(),"tools":["claude"],"exited":[]});
    let given = node.poll_and_start(poll.clone()).await;
    let claim: Uuid = text(&given["run"]["claim"]).parse().unwrap();
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET lease_until=now()-interval '1 second' WHERE run_id=$1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let stale = node
        .client
        .post(format!("{}/runs/{}/end-report", node.base, run.0))
        .bearer_auth(&token)
        .header("x-lina-claim", claim.to_string())
        .json(&json!({"claim":claim,"cause":"exit","exit_code":3}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    poll["exited"] = json!([{"run":run.0,"claim_hash":goals::resume::hash(claim.as_bytes())}]);
    node.poll_and_start(poll).await;
    assert_eq!(h.run_state(run).await, "running");
    assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
    assert_eq!(exit_record(&h, task).await, true);
    let next = h.queue_run(task, "next", None).await;
    assert_eq!(node.poll(1, &[]).await["run"]["run"], json!(next.0));
}

#[tokio::test]
async fn cancelled_worker_exit_needs_the_original_assignment_even_after_restart() {
    let mut h = Harness::new("exit_replay").await;
    let (_, task, run) = queued_task(&h, other(), "first").await;
    let (_, token) = h.join("only").await;
    let node = h.scripted(&token);
    let given = node
        .poll_and_start(json!({
            "room":1,"claims":[],"facts":super::facts(),"tools":["claude"],"exited":[]
        }))
        .await;
    let id = text(&given["run"]["run"]);
    let claim = text(&given["run"]["claim"]);
    assert!(h.shared(async |tx| goals::run_cancel(tx, run).await).await);
    assert_eq!(node.end(id, claim, "late").await, StatusCode::CONFLICT);
    node.poll(0, &[]).await;
    assert_eq!(node.poll(0, &[(id, claim)]).await["stop"], json!([run.0]));
    assert_eq!(exit_record(&h, task).await, false);
    let receipt = |claim: Uuid| {
        json!({"room":0,"claims":[],"facts":super::facts(),"tools":[],
        "exited":[{"run":run.0,"claim_hash":goals::resume::hash(claim.as_bytes())}]})
    };
    let valid = receipt(claim.parse().unwrap());
    node.poll_and_start(receipt(Uuid::new_v4())).await;
    let (_, other_token) = h.join("other").await;
    h.scripted(&other_token).poll_and_start(valid.clone()).await;
    assert_eq!(exit_record(&h, task).await, false);
    assert_eq!(second_attempt(&h.store, task).await, None);
    let newer = h.queue_run(task, "next", None).await;
    assert!(node.poll(1, &[]).await["run"].is_null());
    node.poll_and_start(valid.clone()).await;
    assert_eq!(exit_record(&h, task).await, true);
    h.core = {
        drop(h.core);
        Core::start(&h.db, &h.magpie)
    };
    let node = h.scripted(&token);
    assert_eq!(node.poll(1, &[]).await["run"]["run"], json!(newer.0));
    let cursor = h.store.last_event().await.unwrap();
    node.poll_and_start(valid).await;
    assert_eq!(h.store.last_event().await.unwrap(), cursor);
    assert_eq!(h.run_state(newer).await, "running");
    assert_eq!(h.run_state(run).await, "cancelled");
    assert_eq!(exit_record(&h, task).await, true);
    let (goal, queued, _) = queued_task(&h, other(), "never started").await;
    assert!(
        h.shared(async |tx| goals::goal_stop(tx, goal, "stop").await)
            .await
    );
    assert!(exit_record(&h, queued).await.is_null());
    let (_, legacy_task, legacy) = queued_task(&h, other(), "legacy").await;
    let old = h.scripted(&other_token);
    assert_eq!(old.poll(1, &[]).await["run"]["run"], json!(legacy.0));
    assert!(
        h.shared(async |tx| goals::run_cancel(tx, legacy).await)
            .await
    );
    old.poll(1, &[]).await;
    assert_eq!(exit_record(&h, legacy_task).await, false);
}

#[tokio::test]
async fn pause_over_node_poll_reports_done_only_after_matching_generation_exits() {
    let h = Harness::new("pause_poll_confirm").await;
    let (goal, task, run) = queued_task(&h, other(), "pause me").await;
    let (_, token) = h.join("only").await;
    let node = h.scripted(&token);
    let given = node
        .poll_and_start(json!({
            "room":1,"claims":[],"facts":super::facts(),"tools":["claude"],"exited":[]
        }))
        .await;
    let claim1: Uuid = text(&given["run"]["claim"]).parse().unwrap();
    let t0 = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_760_002_000);
    // Requeue once via run_waits so generation 2 owns the paused run.
    assert!(
        h.shared(async |tx| {
            goals::run_waits(
                tx,
                run,
                goals::Claim(claim1),
                std::time::SystemTime::now() - Duration::from_secs(1),
                goals::Wait::Unstarted("retry"),
            )
            .await
        })
        .await
    );
    let given2 = node
        .poll_and_start(json!({
            "room":1,"claims":[],"facts":super::facts(),"tools":["claude"],"exited":[]
        }))
        .await;
    assert_eq!(given2["run"]["run"], json!(run.0));
    let claim2: Uuid = text(&given2["run"]["claim"]).parse().unwrap();
    assert!(
        h.shared(async |tx| goals::goal_stop_at(tx, goal, "pause", Some(t0)).await)
            .await
    );
    let read_goal = async || {
        serde_json::to_value(
            h.shared(async |tx| goals::item(tx, goal.0, Duration::ZERO).await)
                .await
                .unwrap(),
        )
        .unwrap()
    };
    let read_task = async || {
        serde_json::to_value(
            h.shared(async |tx| goals::item(tx, task.0, Duration::ZERO).await)
                .await
                .unwrap(),
        )
        .unwrap()
    };
    assert_eq!(
        read_goal().await["goal"]["pause"],
        json!({"wanted":"stopped","observed":"running","done":false,"pending_runs":1,"untracked_runs":0})
    );
    assert_eq!(
        read_task().await["task"]["runs"][0]["pause"]["claim_generation"],
        json!(2)
    );
    // Late receipt from generation 1 over HTTP /poll changes nothing.
    let stale_poll = json!({
        "room":0,"claims":[],"facts":super::facts(),"tools":[],
        "exited":[{"run":run.0,"claim_hash":goals::resume::hash(claim1.as_bytes())}]
    });
    node.poll_and_start(stale_poll).await;
    assert_eq!(read_goal().await["goal"]["pause"]["done"], json!(false));
    assert_eq!(
        read_task().await["task"]["runs"][0]["pause"]["observed"],
        json!("running")
    );
    // Receipt from generation 2 over HTTP /poll confirms pause done.
    let ok_poll = json!({
        "room":0,"claims":[],"facts":super::facts(),"tools":[],
        "exited":[{"run":run.0,"claim_hash":goals::resume::hash(claim2.as_bytes())}]
    });
    node.poll_and_start(ok_poll).await;
    assert_eq!(
        read_goal().await["goal"]["pause"],
        json!({"wanted":"stopped","observed":"stopped","done":true,"pending_runs":0,"untracked_runs":0})
    );
    assert_eq!(
        read_task().await["task"]["runs"][0]["pause"]["observed"],
        json!("stopped")
    );
    assert_eq!(
        read_task().await["task"]["runs"][0]["pause"]["done"],
        json!(true)
    );
    assert!(
        read_task().await["task"]["runs"][0]["pause"]["confirmed_at"]
            .as_i64()
            .is_some()
    );
}

#[tokio::test]
async fn a_run_past_its_wall_time_times_out_and_a_stopped_run_ends_its_tool() {
    let h = Harness::with_args("runner_stop", &["--lease", LEASE]).await;
    let (_, timed_token) = h.join("timed").await;
    let (_, stopped_token) = h.join("stopped").await;

    let (_, timed_task, timed) = queued_task(&h, other(), "sleep 20").await;
    let timed_runner = h.runner("timed", &timed_token, 1, &["--wall", "1"]);
    assert_eq!(
        h.reaches(timed, "unverified").await,
        (format!("timeout: {CLAUDE_SAID}{UNREAD}"), None, None, None)
    );
    let work = h.task_dir("timed", timed_task).join("work");
    assert!(work.is_dir() && !work.join(".git").exists());
    drop(timed_runner);

    let (goal, stopped_task, stopped) =
        queued_task(&h, other(), "echo $$ > ../tool.pid; sleep 20").await;
    let _runner = h.runner("stopped", &stopped_token, 1, &[]);
    let tool = pid_from(&h.task_dir("stopped", stopped_task).join("tool.pid")).await;
    assert!(
        h.shared(async |tx| goals::goal_stop(tx, goal, "no").await)
            .await
    );
    let stopping = Instant::now();
    eventually("tool still alive", async || {
        test_kill_process(tool).is_err().then_some(())
    })
    .await;
    assert!(stopping.elapsed() < Duration::from_secs(10));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(run_info(&h.store, stopped).await.0, "cancelled");
}

#[tokio::test]
async fn a_push_that_stalls_does_not_hold_back_the_stop() {
    const STALLED: &str =
        "echo $$ > ../tool.pid\necho a > a.txt; git add a.txt; git commit -qm a; sleep 20\n";
    let h = Harness::with_args("runner_stalled_push", &["--lease", LEASE]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let kind = TaskKind::Code {
        repo: origin.to_str().unwrap().into(),
        base: None,
    };
    let (goal, task, run_id) = queued_task(&h, kind, STALLED).await;
    let (_, token) = h.join("stalled").await;
    let _runner = h.runner("machine", &token, 1, &["--push-every", "1"]);
    let folder = h.task_dir("machine", task);
    let receive = origin.join("hooks/pre-receive");
    fs::write(
        &receive,
        format!(
            "#!/bin/sh\necho $$ > '{}'\nsleep 20\n",
            folder.join("hook.pid").display()
        ),
    )
    .unwrap();
    fs::set_permissions(&receive, fs::Permissions::from_mode(0o755)).unwrap();
    let tool = pid_from(&folder.join("tool.pid")).await;
    let hook = pid_from(&folder.join("hook.pid")).await;

    assert!(
        h.shared(async |tx| goals::goal_stop(tx, goal, "no").await)
            .await
    );
    let stopping = Instant::now();
    eventually("tool alive", async || {
        test_kill_process(tool).is_err().then_some(())
    })
    .await;
    eventually("hook alive", async || {
        test_kill_process(hook).is_err().then_some(())
    })
    .await;
    assert!(stopping.elapsed() < Duration::from_secs(10));
    assert_eq!(run_info(&h.store, run_id).await.0, "cancelled");
}

#[tokio::test]
async fn a_slow_end_report_holds_back_no_poll_and_an_ended_tool_leaves_nothing_running() {
    let h = Harness::with_args("runner_slow_report", &["--lease", "4"]).await;
    let (_, task, run_id) = queued_task(&h, other(), "sleep 20 &\necho $! > ../tool.pid\n").await;
    let (_, token) = h.join("slow").await;
    let gate = h.gate().await;
    let _runner = Runner::start_at(&h.dir("machine"), &gate.base, &token, 1, &h.bin, &[]);
    let left = pid_from(&h.task_dir("machine", task).join("tool.pid")).await;
    gate.waiting().await;
    let ended = Instant::now();
    eventually("left alive", async || {
        test_kill_process(left).is_err().then_some(())
    })
    .await;
    assert!(ended.elapsed() < Duration::from_secs(5));

    tokio::time::sleep(Duration::from_secs(16)).await;
    assert_eq!(run_info(&h.store, run_id).await.0, "running");
    assert_eq!(second_attempt(&h.store, task).await, None);

    gate.open();
    let (cause, exit_code, _, _) = h.reaches(run_id, "unverified").await;
    assert_eq!(
        (cause, exit_code),
        (format!("exit 0: done{UNREAD}"), Some(0))
    );
}

#[tokio::test]
async fn a_note_to_a_running_run_reaches_its_tool_without_stopping_it() {
    const BUSY: &str = "echo $$ > ../tool.pid\nsleep 8\necho notes > notes.md\nprintf 'result: done\\nstands: It is written.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nSee the file.\\n' > RESULT.md\n";
    let h = Harness::with_args("runner_note", &["--lease", LEASE]).await;
    let (task, run_id) = queued_files(&h, BUSY, &["notes.md"]).await;
    let (_, token) = h.join("noted").await;
    let _runner = h.runner("machine", &token, 1, &[]);
    let folder = h.task_dir("machine", task);
    let tool = pid_from(&folder.join("tool.pid")).await;
    let claim = async || -> Option<Uuid> {
        h.shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT claim FROM goals.runs WHERE run_id = $1",
                    &[&run_id.0],
                )
                .await?
                .get(0))
        })
        .await
    };
    let held = claim().await;
    assert!(held.is_some());
    assert_eq!(
        h.shared(async |tx| goals::run_note(tx, run_id, "Use the new list.").await)
            .await,
        Noted::Left
    );

    let notes = eventually("notes missing", async || {
        fs::read_to_string(folder.join("notes.txt"))
            .ok()
            .filter(|n| n.ends_with('\n'))
    })
    .await;
    assert_eq!(notes, "Use the new list.\n");
    assert!(
        test_kill_process(tool).is_ok()
            && !folder.join("work/RESULT.md").exists()
            && claim().await == held
    );

    let (cause, exit_code, _, _) = h.reaches(run_id, "proven").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
    assert_eq!(
        fs::read_to_string(folder.join("notes.txt")).unwrap(),
        "Use the new list.\n"
    );
    let rows: (i64, i64) = h
        .shared(async |tx| {
            let r = tx
                .query_one(
                    "SELECT count(*), count(handed_at) FROM goals.run_notes WHERE run_id = $1",
                    &[&run_id.0],
                )
                .await?;
            Ok((r.get(0), r.get(1)))
        })
        .await;
    assert_eq!(rows, (1, 1), "the note is stored once and was handed");
}

/// The person answers a to-do of `task` while its run runs.
pub(super) async fn person_answers(h: &Harness, task: TaskId, what: &str, answer: &str) {
    h.shared(async |tx| {
        let goal = "SELECT goal_id FROM goals.tasks WHERE task_id = $1";
        let goal: Uuid = tx.query_one(goal, &[&task.0]).await?.get(0);
        let new = goals::NewTodo {
            goal: Some(goals::GoalId(goal)),
            task: Some(task),
            what,
            why: "the vendors need it",
            recommend: "",
            material: "",
            once_key: None,
            options: &[],
            due: None,
            judgement: true,
            held: false,
            opened_by: goals::OpenedBy::Agent,
        };
        let todo = goals::todo_open(tx, &AgentId::new("alpha"), new)
            .await?
            .unwrap();
        let person = goals::EndedBy::Person;
        goals::todo_close(tx, todo, Some(answer), person, None).await?;
        Ok(())
    })
    .await;
}

#[tokio::test]
async fn an_answer_given_while_a_run_runs_is_in_its_answers_file_before_the_note_reaches_the_tool()
{
    const WAITS: &str = "f=$(tail -n 1 ../brief.md | sed 's/^Answers file: //')\n\
        echo \"$f\" > ../answers.path\n\
        until grep -q 'Deliver to Berlin' \"$f\"; do sleep 0.2; done\n\
        cp \"$f\" notes.md\n\
        printf 'result: done\\nstands: ok\\nnext: none\\nartifacts: notes.md\\n\\nDone.\\n' > RESULT.md\n";
    let h = Harness::with_args("runner_answer_note", &["--lease", LEASE]).await;
    let (task, run_id) = queued_files(&h, WAITS, &["notes.md"]).await;
    let (_, token) = h.join("answered").await;
    let _runner = h.runner("machine", &token, 1, &[]);
    let folder = h.task_dir("machine", task);
    let path = eventually("the run read no answers file", async || {
        fs::read_to_string(folder.join("answers.path"))
            .ok()
            .filter(|p| p.ends_with('\n'))
    })
    .await;
    let before = fs::read_to_string(path.trim()).unwrap();
    assert!(before.contains("has not answered anything"), "{before}");

    person_answers(&h, task, "Which city?", "Deliver to Berlin.").await;
    let (cause, exit_code, _, _) = h.reaches(run_id, "proven").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
    let file = fs::read_to_string(folder.join("work/notes.md")).unwrap();
    assert!(
        file.contains("\n- Which city? -> Deliver to Berlin.\n"),
        "{file}"
    );
    let notes = fs::read_to_string(folder.join("notes.txt")).unwrap();
    assert!(
        notes.contains("The answers file now holds the answer"),
        "{notes}"
    );
    assert!(!notes.contains("Berlin"), "{notes}");
}

#[tokio::test]
async fn a_runner_uploads_the_files_its_run_result_names_before_the_end_report() {
    const WITH_FILES: &str = "mkdir out; echo notes > notes.md; echo '1,2' > out/data.csv\nprintf 'result: done\\nstands: It is written.\\nnext: Read the notes.\\nartifacts: notes.md, out/data.csv\\n\\nSee the files.\\n' > RESULT.md\n";
    let h = Harness::with_args("runner_artifacts", &["--lease", LEASE]).await;
    let (task, run_id) = queued_files(&h, WITH_FILES, &["notes.md", "out/data.csv"]).await;
    let (_, token) = h.join("uploader").await;
    let _runner = h.runner("machine", &token, 1, &[]);

    h.reaches(run_id, "proven").await;
    let work = h.task_dir("machine", task).join("work");
    for name in ["notes.md", "out/data.csv"] {
        let bytes = fs::read(work.join(name)).unwrap();
        let stored = h
            .shared(async |tx| goals::artifact(tx, run_id, name).await)
            .await
            .unwrap();
        assert_eq!(
            (stored.sha256, stored.bytes),
            (
                lina_core::artifacts::sha256(&bytes).to_vec(),
                i64::try_from(bytes.len()).unwrap()
            )
        );
    }
}

#[tokio::test]
async fn authentication_beats_429_without_copying_the_refusal_or_waiting_for_quota() {
    let h = Harness::with_args("runner_auth", &["--lease", LEASE]).await;
    let brief = "if test -f tried; then echo repeated; exit 2; fi\ntouch tried\necho 'authentication failed: synthetic-value (429), resets at 2020-01-01T00:00:00Z'\nexit 1\n";
    let (goal, _, run) = queued_task(&h, other(), brief).await;
    let (_, token) = h.join("runner_auth").await;
    let _runner = h.runner("machine", &token, 1, &[]);
    let (cause, code, _, _) = h.reaches(run, "unverified").await;
    assert_eq!(code, Some(1), "the node ran the same brief again");
    assert!(cause.starts_with("authentication") && !cause.contains("synthetic-value"));
    let line: String = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT line FROM goals.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0))
        })
        .await;
    assert!(line.contains("authentication") && !line.contains("synthetic-value"));
}

async fn resumed(
    name: &str,
    brief: &str,
    state: &str,
) -> (
    Harness,
    RunId,
    (String, Option<i32>, Option<String>, Option<String>),
) {
    let h = Harness::with_args(name, &["--lease", LEASE]).await;
    let (_, run_id) = queued_files(&h, brief, &["notes.md"]).await;
    let (_, token) = h.join(name).await;
    let _runner = h.runner("machine", &token, 1, &[]);
    let ended = h.reaches(run_id, state).await;
    let attempt: i32 = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT attempt FROM goals.runs WHERE run_id = $1",
                    &[&run_id.0],
                )
                .await?
                .get(0))
        })
        .await;
    assert_eq!(attempt, 1, "a usage limit resumes the same run");
    (h, run_id, ended)
}

#[tokio::test]
async fn a_run_resumed_after_a_usage_limit_is_not_proved_by_a_file_from_before_it() {
    const BRIEF: &str = "if test -f notes.md; then\n  rm -f notes.md\n  printf 'result: done\\nstands: The file is gone.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nGone.\\n' > RESULT.md\n  exit 0\nfi\nprintf 'stale\\n' > notes.md\nprintf 'result: done\\nstands: Stopped at the limit.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nStale.\\n' > RESULT.md\necho 'usage limit reached. Your limit resets at 2020-01-01T00:00:00Z'\nexit 1\n";
    let (_, _, ended) = resumed("runner_limit_stale", BRIEF, "rejected").await;
    assert_eq!(
        (ended.0.as_str(), ended.1, ended.2.as_deref()),
        (
            "exit: notes.md was not uploaded",
            Some(0),
            Some(
                "result: done\nstands: The file is gone.\nnext: Read the notes.\nartifacts: notes.md\n\nGone.\n"
            )
        )
    );
}

#[tokio::test]
async fn a_run_resumed_after_a_usage_limit_is_verified_on_the_files_it_uploads() {
    const BRIEF: &str = "if test -f notes.md; then\n  printf 'fresh\\n' > notes.md\n  printf 'result: done\\nstands: The file is current.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nFresh.\\n' > RESULT.md\n  exit 0\nfi\nprintf 'stale\\n' > notes.md\nprintf 'result: done\\nstands: Stopped at the limit.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nStale.\\n' > RESULT.md\necho 'usage limit reached. Your limit resets at 2020-01-01T00:00:00Z'\nexit 1\n";
    let (h, run_id, ended) = resumed("runner_limit_fresh", BRIEF, "proven").await;
    assert_eq!(
        (ended.0.as_str(), ended.1, ended.2.as_deref()),
        (
            "exit",
            Some(0),
            Some(
                "result: done\nstands: The file is current.\nnext: Read the notes.\nartifacts: notes.md\n\nFresh.\n"
            )
        )
    );
    let stored = h
        .shared(async |tx| goals::artifact(tx, run_id, "notes.md").await)
        .await
        .unwrap();
    let fresh = b"fresh\n";
    assert_eq!(
        (stored.sha256, stored.bytes),
        (
            lina_core::artifacts::sha256(fresh).to_vec(),
            i64::try_from(fresh.len()).unwrap()
        )
    );
}

#[tokio::test]
async fn a_usage_limit_that_names_no_reset_time_waits_the_set_backoff() {
    const BRIEF: &str = "echo 'usage limit reached'\nexit 1\n";
    let h = Harness::new("runner_limit_no_reset").await;
    let (_, _, run_id) = queued_task(&h, other(), BRIEF).await;
    let (_, token) = h.join("runner_limit_no_reset").await;
    let _runner = h.runner("machine", &token, 1, &[]);
    let waits = "SELECT state, attempt, extract(epoch FROM limit_until - now())::float8 FROM goals.runs WHERE run_id = $1 AND limit_until IS NOT NULL";
    let (state, attempt, ahead): (String, i32, f64) =
        eventually("the run does not wait", async || {
            h.shared(async |tx| {
                let row = tx.query_opt(waits, &[&run_id.0]).await?;
                Ok(row.map(|r| (r.get(0), r.get(1), r.get(2))))
            })
            .await
        })
        .await;
    assert_eq!((state.as_str(), attempt), ("queued", 1));
    assert!((3500.0..=3600.0).contains(&ahead), "{ahead}");
}

async fn ends_at_a_limit(node: &ScriptedRunner, given: &Value) -> StatusCode {
    let mut report = json!({"claim": given["claim"], "cause": "exit", "exit_code": 1, "result": null, "head": null, "limit_until": 0});
    if given["engine"].is_object() {
        report["checkpoint"] = checkpoint(given);
    }
    let run = given["run"].as_str().unwrap();
    let end = node.client.post(format!("{}/runs/{run}/end", node.base));
    end.bearer_auth(&node.token)
        .json(&report)
        .send()
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn a_run_resumed_after_a_usage_limit_holds_the_skills_version_it_started_on() {
    let home = Scratch::new("runner_limit_skills_home");
    let skill = home.0.join("skills/alpha/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(&skill, "---\nname: alpha\n---\nAlpha.\n").unwrap();
    let vars = [("LINA_HOME", home.0.to_str().unwrap())];
    let h = Harness::with_env("runner_limit_skills", &vars).await;
    let opts = TaskOpts {
        skills: &["alpha"],
        ..Default::default()
    };
    let (_, task, run_id) = h.queue_one("ship", opts).await;
    let (_, token) = h.join("only").await;
    let node = h.scripted(&token);

    let first = node.poll(1, &[]).await["run"].take();
    assert_eq!(first["run"], json!(run_id.0));
    assert!(first["skills"]["version"].is_string(), "{first}");
    assert_eq!(ends_at_a_limit(&node, &first).await, StatusCode::NO_CONTENT);
    let again = node.poll(1, &[]).await["run"].take();
    for same in ["run", "skills", "brief", "tool"] {
        assert_eq!(again[same], first[same], "{same}");
    }
    assert_ne!(again["claim"], first["claim"]);

    assert_eq!(ends_at_a_limit(&node, &again).await, StatusCode::NO_CONTENT);
    fs::write(&skill, "---\nname: alpha\n---\nAlpha, changed.\n").unwrap();
    assert!(node.poll(1, &[]).await["run"].is_null());
    let (state, cause, ..) = run_info(&h.store, run_id).await;
    assert_eq!(
        (state.as_str(), cause.as_str()),
        (
            "unverified",
            "skills: the skills folder changed while the run waited at a usage limit"
        )
    );
    let attempts: Vec<i32> = h
        .shared(async |tx| {
            let rows = tx
                .query(
                    "SELECT attempt FROM goals.runs WHERE task_id = $1",
                    &[&task.0],
                )
                .await?;
            Ok(rows.iter().map(|r| r.get(0)).collect())
        })
        .await;
    assert_eq!(
        attempts,
        [1],
        "the run is not started again on other skills"
    );
}

fn checkpoint(given: &Value) -> Value {
    use goals::resume::{Pair, Save, SavedFile, hash};
    let generation = given["checkpoint"]["generation"].as_i64().unwrap();
    let journal = format!("{{\"line\":\"{{\\\"step\\\":{generation}}}\"}}\n");
    let bytes = generation.to_string().into_bytes();
    let files = [(
        "step".to_string(),
        SavedFile {
            executable: false,
            size: bytes.len(),
            sha256: hash(&bytes),
            bytes,
        },
    )]
    .into_iter()
    .collect();
    let pair = Pair {
        run: serde_json::from_value(given["run"].clone()).unwrap(),
        workspace_head: None,
        generation,
        parent: given["checkpoint"]["revision"].as_i64(),
        files,
        local: Default::default(),
        large: Default::default(),
        deleted: vec![],
        journal_size: journal.len(),
        journal_digest: hash(journal.as_bytes()),
        journal,
    };
    json!(Save {
        digest: pair.digest(),
        pair
    })
}

async fn confirm_pair(node: &ScriptedRunner, given: &Value) {
    let run = given["run"].as_str().unwrap();
    let point = &given["checkpoint"];
    let ack = json!({"claim":given["claim"],"lines":[],"restored":{"revision":point["revision"],"digest":point["restore"]["digest"]}});
    let res = node
        .client
        .post(format!("{}/runs/{run}/activity", node.base))
        .bearer_auth(&node.token)
        .json(&ack)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
}

async fn engine_run(node: &ScriptedRunner) -> Value {
    let answer = node
        .poll_and_start(
            json!({"room":1,"tools":["lina-engine"],"claims":[],"facts":super::facts()}),
        )
        .await;
    answer["run"].clone()
}

#[tokio::test]
async fn engine_notes_taken_by_a_lost_node_stay_unknown_after_a_late_receipt() {
    let h = Harness::new("engine_note_lost").await;
    let (_, _, run) = h
        .queue_one(
            "ship",
            TaskOpts {
                tool: Some("lina-engine"),
                ..Default::default()
            },
        )
        .await;
    let (_, token) = h.join("notes").await;
    let node = h.scripted(&token);
    let given = engine_run(&node).await;
    let id = text(&given["run"]);
    let claim = text(&given["claim"]);
    assert_eq!(
        h.shared(async |tx| goals::run_note(tx, run, "Check totals").await)
            .await,
        Noted::Left
    );
    let poll = node.poll(0, &[(id, claim)]).await;
    let note = text(&poll["notes"][0]["note_id"]);
    assert!(
        h.shared(async |tx| {
            tx.execute(
                "UPDATE goals.runs SET lease_until = now() - interval '1 second' WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
            goals::run_lost(tx, run).await
        })
        .await
    );
    let late = node
        .client
        .post(format!("{}/runs/{id}/activity", node.base))
        .bearer_auth(&node.token)
        .json(
            &json!({"claim":claim,"lines":[{"seq":1,"at":123,"kind":"text",
            "data":{"message":format!("run_note:{note}"),"text":"taken"}}]}),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(late.status(), StatusCode::CONFLICT);
    let outcome: String = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT outcome FROM goals.run_notes WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .get(0))
        })
        .await;
    assert_eq!(outcome, "not_known");
}

#[tokio::test]
async fn engine_notes_distinguish_acknowledgement_disconnect_and_end_before_poll() {
    let h = Harness::with_args("engine_notes", &["--lease", LEASE]).await;
    let (_, _, run) = h
        .queue_one(
            "ship",
            TaskOpts {
                tool: Some("lina-engine"),
                ..Default::default()
            },
        )
        .await;
    let (_, token) = h.join("notes").await;
    let node = h.scripted(&token);
    let given = engine_run(&node).await;
    let id = given["run"].as_str().unwrap();
    let claim = given["claim"].as_str().unwrap();
    for words in ["first", "disconnected"] {
        assert_eq!(
            h.shared(async |tx| goals::run_note(tx, run, words).await)
                .await,
            goals::Noted::Left
        );
    }
    let poll = node.poll(0, &[(id, claim)]).await;
    let notes = poll["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 2);
    let first = notes[0]["note_id"].as_str().unwrap();
    let receipt = json!({"claim":claim,"lines":[{"seq":1,"at":123,"kind":"text",
        "data":{"message":format!("run_note:{first}"),"text":"taken"}}]});
    for _ in 0..2 {
        let posted = node
            .client
            .post(format!("{}/runs/{id}/activity", node.base))
            .bearer_auth(&node.token)
            .json(&receipt)
            .send()
            .await
            .unwrap();
        assert_eq!(posted.status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(
        h.shared(async |tx| goals::run_note(tx, run, "before end").await)
            .await,
        goals::Noted::Left
    );
    assert_eq!(node.end(id, claim, "done").await, StatusCode::NO_CONTENT);
    assert_eq!(
        h.shared(async |tx| goals::run_note(tx, run, "too late").await)
            .await,
        goals::Noted::NotRunning
    );
    let outcomes: Vec<(String, String)> = h.shared(async |tx| {
        Ok(tx.query("SELECT n.outcome, a.data->>'text' FROM goals.run_notes n
            JOIN goals.run_activity a ON a.run_id = n.run_id AND a.data->>'message' = 'run_note:' || n.note_id
            WHERE n.run_id = $1 ORDER BY n.at", &[&run.0]).await?.into_iter()
            .map(|row| (row.get(0), row.get(1))).collect())
    }).await;
    assert_eq!(
        outcomes,
        ["taken", "not_known", "refused"].map(|s| (s.to_owned(), s.to_owned()))
    );
}

#[tokio::test]
async fn a_worker_resumed_after_a_usage_limit_holds_the_kit_version_it_started_on() {
    let home = Scratch::new("runner_limit_kit_home");
    let skill = home.0.join("skills/technical-writing/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(
        &skill,
        "---\nname: technical-writing\n---\nWrite plainly.\n",
    )
    .unwrap();
    let vars = [("LINA_HOME", home.0.to_str().unwrap())];
    let h = Harness::with_env("runner_limit_kit", &vars).await;
    let opts = TaskOpts {
        tool: Some("lina-engine"),
        ..Default::default()
    };
    let (_, task, run_id) = h.queue_one("ship", opts).await;
    let (_, token) = h.join("only").await;
    let node = h.scripted(&token);

    let first = engine_run(&node).await;
    assert_eq!(first["run"], json!(run_id.0));
    assert!(first["worker"]["kit"]["version"].is_string(), "{first}");
    assert_eq!(first["engine"]["resume"], false);
    assert_eq!(ends_at_a_limit(&node, &first).await, StatusCode::NO_CONTENT);
    let again = engine_run(&node).await;
    assert_eq!(again["run"], first["run"]);
    assert_eq!(again["worker"]["kit"], first["worker"]["kit"]);
    assert_eq!(again["engine"]["resume"], true);
    confirm_pair(&node, &again).await;

    assert_eq!(ends_at_a_limit(&node, &again).await, StatusCode::NO_CONTENT);
    fs::write(
        &skill,
        "---\nname: technical-writing\n---\nWrite plainly, changed.\n",
    )
    .unwrap();
    assert!(engine_run(&node).await.is_null());
    let (state, cause, ..) = run_info(&h.store, run_id).await;
    assert_eq!(
        (state.as_str(), cause.as_str()),
        (
            "unverified",
            "skills: the skills folder changed while the run waited at a usage limit"
        )
    );
    let attempts: Vec<i32> = h
        .shared(async |tx| {
            let rows = tx
                .query(
                    "SELECT attempt FROM goals.runs WHERE task_id = $1",
                    &[&task.0],
                )
                .await?;
            Ok(rows.iter().map(|r| r.get(0)).collect())
        })
        .await;
    assert_eq!(attempts, [1], "the run is not started again on another kit");
}

#[tokio::test]
async fn a_core_that_was_down_past_the_lease_loses_no_run_whose_runner_polls_again() {
    let args = ["--lease", "4", "--hold", "0"];
    let mut h = Harness::with_args("runner_core_down", &args).await;
    let (_, task, run_id) = queued_task(&h, other(), "go").await;
    let (_, token) = h.join("patient").await;
    let (_, other_token) = h.join("eager").await;
    let given = h.scripted(&token).poll(1, &[]).await;
    let (run_text, claim) = (text(&given["run"]["run"]), text(&given["run"]["claim"]));
    assert_eq!(run_text, run_id.0.to_string());

    h.core = {
        drop(h.core);
        tokio::time::sleep(Duration::from_secs(9)).await;
        Core::start_with_args(&h.db, &h.magpie, &args)
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        h.scripted(&other_token).poll(1, &[]).await["run"],
        Value::Null
    );
    assert_eq!(
        h.scripted(&token).poll(0, &[(run_text, claim)]).await["stop"],
        json!([])
    );
    assert_eq!(run_info(&h.store, run_id).await.0, "running");
    assert_eq!(second_attempt(&h.store, task).await, None);
}

#[tokio::test]
async fn a_machine_that_gets_a_task_back_starts_from_what_another_machine_pushed() {
    const ONE_MORE: &str = "n=$(ls f*.txt 2>/dev/null | wc -l | tr -d ' ')\necho $n > f$n.txt; git add f$n.txt; git commit -qm f$n\n";
    let h = Harness::new("runner_back").await;
    let origin = lina_node::origin(&h.scratch.0);
    let kind = TaskKind::Code {
        repo: origin.to_str().unwrap().into(),
        base: None,
    };
    let (_, task, first) = queued_task(&h, kind, ONE_MORE).await;
    let (_, here_token) = h.join("here").await;
    let (_, there_token) = h.join("there").await;
    let again = async |run: RunId, head: &str| {
        let brief = format!("test \"$(git rev-parse HEAD)\" = '{head}' || exit 1\n{ONE_MORE}");
        h.shared(async |tx| {
            assert!(
                goals::run_verdict(
                    tx,
                    run,
                    &AgentId::new("alpha"),
                    Verdict::Rejected,
                    "once more"
                )
                .await?
            );
            Ok(goals::run_queue(
                tx,
                task,
                NewRun {
                    brief: &brief,
                    started_by: StartedBy::Agent,
                    tool: None,
                },
            )
            .await?
            .unwrap())
        })
        .await
    };
    let pushed = async |run: RunId, folder: &str| {
        let (cause, exit_code, _, head) = h.reaches(run, "unverified").await;
        let log = h.task_dir(folder, task).join("log.txt");
        assert_eq!(
            (cause.as_str(), exit_code),
            (REVIEW, Some(0)),
            "log.txt:\n{}",
            fs::read_to_string(log).unwrap_or_default()
        );
        head.unwrap()
    };

    let here = h.runner("here", &here_token, 1, &[]);
    let first_head = pushed(first, "here").await;
    drop(here);
    let second = again(first, &first_head).await;
    let there = h.runner("there", &there_token, 1, &[]);
    let second_head = pushed(second, "there").await;
    drop(there);
    let third = again(second, &second_head).await;
    let _here = h.runner("here", &here_token, 1, &[]);
    let third_head = pushed(third, "here").await;

    let parent = |head: &str| git(&origin, &["rev-parse", &format!("{head}^")]);
    assert_eq!(
        (parent(&second_head), parent(&third_head)),
        (first_head, second_head)
    );
    assert_eq!(
        lina_node::tip(&origin, &format!("lina/{}", task.0)),
        Some(third_head)
    );
}

#[tokio::test]
async fn a_user_instruction_does_not_reach_the_run_and_a_tool_with_no_switch_is_named() {
    const CODEX: &str = "#!/bin/sh\n[ \"$1\" = --version ] && { echo 1; exit 0; }\n[ \"$1\" = update ] && exit 0\nbrief=$(cat)\nnl='\n'\nscript=${brief#*\"$nl$nl\"}\nexec /bin/sh -ec \"${script%%Rules of this run:*}\"\n";
    let h = Harness::with_args("runner_user_setup", &["--lease", LEASE]).await;
    h.install("codex", CODEX);
    let home = h.dir("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".claude/CLAUDE.md"), "brindle\n").unwrap();

    let bare = h.dir("bare");
    fs::create_dir_all(&bare).unwrap();
    let mut child = std::process::Command::new(h.bin.join("claude"))
        .current_dir(&bare)
        .env("HOME", &home)
        .arg("-p")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"printf done > RESULT.md\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
    let leaked = fs::read_to_string(bare.join("RESULT.md")).unwrap();
    assert!(leaked.contains("brindle"), "{leaked}");

    let (_, _, run) = queued_task(&h, other(), "printf done > RESULT.md").await;
    h.shared(async |tx| {
        tx.execute(
            "UPDATE goals.runs SET tool = 'claude' WHERE run_id = $1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;
    let (_, token) = h.join("only").await;
    let folder = h.dir("machine");
    let runner_home = lina_node::home(&folder);
    fs::create_dir_all(runner_home.join(".claude")).unwrap();
    fs::write(runner_home.join(".claude/CLAUDE.md"), "brindle\n").unwrap();
    let _runner = h.runner("machine", &token, 1, &[]);

    let (cause, exit_code, run_result, _) = h.reaches(run, "unverified").await;
    assert_eq!(
        (cause.as_str(), exit_code, run_result.as_deref()),
        (
            format!("exit 0: done{UNREAD}").as_str(),
            Some(0),
            Some("done")
        )
    );

    let named = eventually("codex is not named in the machine's facts", async || {
        let setup = h
            .shared(async |tx| {
                Ok(nodes::machines(tx)
                    .await?
                    .into_iter()
                    .find(|m| m.name == "only")
                    .unwrap()
                    .user_setup)
            })
            .await;
        setup.iter().any(|t| t == "codex").then_some(setup)
    })
    .await;
    assert_eq!(named, ["codex"]);
}

async fn planted_git_is_not_run(name: &str, unconfined: bool) {
    const PLANTED: &str = "echo planted > planted.txt\ngit add planted.txt\ngit commit -qm planted\nsha=$(git rev-parse HEAD)\nblob=$(git rev-parse HEAD:planted.txt)\nmkdir -p .git/info\nprintf '%s %s\\n' \"$sha\" aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa > .git/info/grafts\ngit update-ref \"refs/replace/$sha\" \"$blob\"\nurl=$(git remote get-url origin)\nmkdir -p .git/hooks\nprintf '%s\\n' '#!/bin/sh' 'touch ../hook-marker' > .git/hooks/pre-push\nchmod +x .git/hooks/pre-push\nprintf '%s\\n' '#!/bin/sh' 'touch ../ssh-marker' \"exec git-receive-pack '$url'\" > ../ssh-stand-in\nchmod +x ../ssh-stand-in\ngit config core.sshCommand \"$PWD/../ssh-stand-in\"\ngit remote set-url origin ssh://127.0.0.1/not-a-repo\nprintf planted > RESULT.md\n";
    let h = Harness::with_args(name, &["--lease", LEASE]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let (_, task, run) = queued_task(
        &h,
        TaskKind::Code {
            repo: origin.to_str().unwrap().into(),
            base: None,
        },
        PLANTED,
    )
    .await;
    let (_, token) = h.join(name).await;
    let _runner = if unconfined {
        Runner::start_unconfined(&h.dir("machine"), &h.core, &token, &h.bin)
    } else {
        h.runner("machine", &token, 1, &[])
    };

    let (cause, exit_code, _, head) = h.reaches(run, "unverified").await;
    let tf = h.task_dir("machine", task);
    let (hook, ssh) = (tf.join("hook-marker"), tf.join("ssh-marker"));
    assert!(
        !hook.exists() && !ssh.exists(),
        "hook {} ssh {}\n{}",
        hook.exists(),
        ssh.exists(),
        fs::read_to_string(tf.join("log.txt")).unwrap_or_default()
    );
    assert_eq!((cause.as_str(), exit_code), (REVIEW, Some(0)));
    let head = head.expect("the push did not land");
    assert_eq!(
        lina_node::tip(&origin, &format!("lina/{}", task.0)).as_ref(),
        Some(&head)
    );
    assert_eq!(
        git(&origin, &["show", &format!("{head}:planted.txt")]),
        "planted"
    );
    let seals: Vec<_> = fs::read_dir(h.dir("machine").join("seals"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(seals.is_empty(), "{seals:?}");
}

#[tokio::test]
async fn the_runners_git_runs_nothing_a_checkout_names() {
    planted_git_is_not_run("runner_planted", false).await;
}

#[tokio::test]
async fn an_unconfined_machine_runs_nothing_a_checkout_names() {
    planted_git_is_not_run("runner_planted_open", true).await;
}

#[tokio::test]
async fn a_run_that_names_its_result_as_an_artifact_keeps_no_artifact_of_that_name() {
    const NAMING: &str = "echo notes > notes.md\nprintf 'result: done\\nstands: It is written.\\nnext: Read the notes.\\nartifacts: RESULT.md, notes.md\\n\\nSee the file.\\n' > RESULT.md\n";
    let h = Harness::with_args("runner_result_artifact", &["--lease", LEASE]).await;
    let (_, run_id) = queued_files(&h, NAMING, &["notes.md"]).await;
    let (_, token) = h.join("namer").await;
    let _runner = h.runner("machine", &token, 1, &[]);

    h.reaches(run_id, "proven").await;
    for (name, kept) in [("notes.md", true), ("RESULT.md", false)] {
        let stored = h
            .shared(async |tx| goals::artifact(tx, run_id, name).await)
            .await;
        assert_eq!(stored.is_some(), kept, "{name}");
    }
}

#[tokio::test]
async fn a_quiet_node_s_long_run_is_requeued_once_by_the_core_with_no_other_machine_polling() {
    let h = Harness::with_args(
        "runner_quiet_node",
        &["--goal-driver", "on", "--lease", "1", "--hold", "1800"],
    )
    .await;
    let (goal, task, run) = queued_task(&h, other(), "a long job").await;
    let (node, token) = h.join("quiet").await;
    let (_, spare_token) = h.join("spare").await;
    let (quiet, spare) = (h.scripted(&token), h.scripted(&spare_token));

    let given = quiet.poll(1, &[]).await;
    let (run_text, claim) = (text(&given["run"]["run"]), text(&given["run"]["claim"]));
    assert_eq!(run_text, run.0.to_string());
    h.shared(async |tx| {
        tx.execute(
            "UPDATE public.nodes SET seen_at = now() - interval '2000 seconds' WHERE node_id = $1",
            &[&node.0],
        )
        .await?;
        tx.execute(
            "UPDATE goals.runs SET state_at = now() - interval '3 hours',
                 lease_until = now() - interval '2000 seconds' WHERE run_id = $1",
            &[&run.0],
        )
        .await?;
        Ok(())
    })
    .await;

    let next = RunId(
        eventually("the quiet node's run is not recovered", async || {
            second_attempt(&h.store, task).await
        })
        .await,
    );
    let (state, cause, ..) = run_info(&h.store, run).await;
    assert_eq!((state.as_str(), cause.as_str()), ("cancelled", "lost"));
    assert_ne!(next, run);
    assert_eq!(super::run_state(&h.store, next).await, "queued");

    let decision: Value = h
        .shared(async |tx| {
            let row = tx
                .query_one(
                    "SELECT data, origin = 'default' AND todo_id IS NULL,
                NOT EXISTS (SELECT FROM goals.todos),
                EXISTS (SELECT FROM goals.runs WHERE run_id = $2 AND node_id = $3
                    AND claim IS NULL AND lease_until IS NULL)
             FROM goals.decisions WHERE goal_id = $1",
                    &[&goal.0, &run.0, &node.0],
                )
                .await?;
            assert!(row.get::<_, bool>(1), "the decision was automatic");
            assert!(row.get::<_, bool>(2), "the move opened a to-do");
            assert!(row.get::<_, bool>(3), "the old node lost its claim");
            Ok(row.get(0))
        })
        .await;
    let quiet_seconds = decision["quiet_seconds"].as_i64().unwrap();
    assert!((2000..2120).contains(&quiet_seconds), "{quiet_seconds}");
    assert_eq!(
        decision,
        json!({
            "kind": "node_quiet", "choice": "requeue", "node_id": node.0,
            "task_id": task.0, "run_id": run.0,
            "next_run_id": next.0,
            "quiet_seconds": quiet_seconds,
        })
    );

    assert_eq!(
        quiet.end(run_text, claim, "late").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        quiet.poll(0, &[(run_text, claim)]).await["stop"],
        json!([run_text])
    );
    let retry = spare.poll(1, &[]).await;
    assert_eq!(
        (text(&retry["run"]["run"]), text(&retry["run"]["task"])),
        (next.0.to_string().as_str(), task.0.to_string().as_str())
    );
    let runs: i64 = h
        .shared(async |tx| {
            let q = "SELECT count(*) FROM goals.runs WHERE task_id = $1";
            Ok(tx.query_one(q, &[&task.0]).await?.get(0))
        })
        .await;
    assert_eq!(runs, 2, "the run was requeued more than once");
}

#[tokio::test]
async fn a_late_write_of_a_run_never_reaches_the_person_s_branch_and_the_run_after_starts_from_their_push()
 {
    const WORK: &str = "if [ -f owner.txt ]; then\n  test ! -f late.txt; echo two > two.txt; git add two.txt; git commit -qm two\nelse\n  echo first > first.txt; git add first.txt; git commit -qm first; sleep 20\nfi\n";
    let h = Harness::with_args("runner_branch_held", &["--lease", LEASE]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let kind = TaskKind::Code {
        repo: origin.to_str().unwrap().into(),
        base: None,
    };
    let (_, task, first) = queued_task(&h, kind, WORK).await;
    let (_, token) = h.join("here").await;
    let _runner = h.runner("here", &token, 1, &["--push-every", "1"]);
    let (old, mine) = (format!("lina/{}", task.0), format!("lina/{}-2", task.0));
    let pushed = eventually("branch not pushed", async || lina_node::tip(&origin, &old)).await;
    let item = async || {
        let item = h
            .shared(async |tx| goals::item(tx, task.0, Duration::ZERO).await)
            .await
            .unwrap();
        serde_json::to_value(item).unwrap()
    };
    eventually("the push not reported", async || {
        (item().await["task"]["runs"][0]["branch"]["head"] == json!(pushed)).then_some(())
    })
    .await;

    let take = h
        .shared(async |tx| goals::branch_take_over(tx, task).await)
        .await;
    assert_eq!(take, goals::Moved::Moved);
    eventually("the run goes on", async || {
        (run_info(&h.store, first).await.0 == "cancelled").then_some(())
    })
    .await;
    // A write of the stopped run that reaches the origin late, as from a node killed mid-push: only its own branch.
    let work = h.task_dir("here", task).join("work");
    fs::write(work.join("late.txt"), "late\n").unwrap();
    git(&work, &["add", "late.txt"]);
    git(&work, &["commit", "-qm", "late"]);
    git(&work, &["push", "-q", "origin", &format!("HEAD:{old}")]);
    let late = git(&work, &["rev-parse", "HEAD"]);
    assert_eq!(
        (
            lina_node::tip(&origin, &old),
            lina_node::tip(&origin, &mine)
        ),
        (Some(late), None)
    );

    let owner = item().await["task"]["owner_branch"].clone();
    assert_eq!(
        (&owner["name"], &owner["start"], &owner["unconfirmed"]),
        (&json!(mine), &json!(pushed), &Value::Null)
    );
    git(
        &h.scratch.0,
        &["clone", "-q", origin.to_str().unwrap(), "clone"],
    );
    let clone = h.dir("clone");
    let started = std::process::Command::new("sh")
        .arg("-c")
        .arg(owner["start_command"].as_str().unwrap())
        .current_dir(&clone)
        .status()
        .unwrap();
    assert!(started.success());
    assert_eq!(
        lina_node::tip(&origin, &mine),
        None,
        "the start command writes nothing to the origin"
    );
    let theirs = clone
        .parent()
        .unwrap()
        .join(format!("lina-{}-2", &task.0.simple().to_string()[..8]));
    assert_eq!(git(&theirs, &["rev-parse", "HEAD"]), pushed);
    fs::write(theirs.join("owner.txt"), "owner\n").unwrap();
    git(&theirs, &["add", "owner.txt"]);
    git(&theirs, &["commit", "-qm", "owner"]);
    git(&theirs, &["push", "-q", "origin", &mine]);
    let owners = git(&theirs, &["rev-parse", "HEAD"]);

    let back = h
        .shared(async |tx| goals::branch_hand_back(tx, task, &owners).await)
        .await;
    assert_eq!(back, goals::Moved::Moved);
    let next = RunId(
        eventually("no run after the hand-back", async || {
            second_attempt(&h.store, task).await
        })
        .await,
    );
    let (cause, exit_code, _, head) = h.reaches(next, "unverified").await;
    assert_eq!(item().await["task"]["branch_holder"], json!("run"));
    let log = fs::read_to_string(h.task_dir("here", task).join("log.txt")).unwrap_or_default();
    assert_eq!(
        (cause.as_str(), exit_code),
        (REVIEW, Some(0)),
        "log.txt:\n{log}"
    );
    let head = head.unwrap();
    assert_eq!(git(&origin, &["rev-parse", &format!("{head}^")]), owners);
    assert_eq!(lina_node::tip(&origin, &mine), Some(head.clone()));
    assert_eq!(
        git(&origin, &["ls-tree", "-r", "--name-only", &head])
            .lines()
            .collect::<Vec<_>>(),
        ["README.md", "first.txt", "owner.txt", "two.txt"]
    );
}

#[tokio::test]
async fn a_hand_back_starts_nothing_until_origin_holds_the_person_s_branch_at_their_commit() {
    let h = Harness::with_args("runner_branch_unpushed", &["--lease", LEASE]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let kind = TaskKind::Code {
        repo: origin.to_str().unwrap().into(),
        base: None,
    };
    let (_, task, first) = queued_task(
        &h,
        kind,
        "echo first > first.txt; git add first.txt; git commit -qm first; sleep 20",
    )
    .await;
    let (_, token) = h.join("here").await;
    let _runner = h.runner("here", &token, 1, &["--push-every", "1"]);
    let (old, mine) = (format!("lina/{}", task.0), format!("lina/{}-2", task.0));
    let pushed = eventually("branch not pushed", async || lina_node::tip(&origin, &old)).await;
    assert_eq!(
        h.shared(async |tx| goals::branch_take_over(tx, task).await)
            .await,
        goals::Moved::Moved
    );
    eventually("the run goes on", async || {
        (run_info(&h.store, first).await.0 == "cancelled").then_some(())
    })
    .await;
    // Someone else made the person's branch name on origin, at a commit the person's would fast-forward from.
    git(
        &h.scratch.0,
        &["clone", "-q", origin.to_str().unwrap(), "other"],
    );
    let other = h.dir("other");
    git(
        &other,
        &[
            "push",
            "-q",
            "origin",
            &format!("{pushed}:refs/heads/{mine}"),
        ],
    );
    git(&other, &["checkout", "-q", "-b", "theirs", &pushed]);
    fs::write(other.join("owner.txt"), "owner\n").unwrap();
    git(&other, &["add", "owner.txt"]);
    git(&other, &["commit", "-qm", "owner"]);
    let owners = git(&other, &["rev-parse", "HEAD"]);
    let log = h.task_dir("here", task).join("log.txt");
    let holder = async || {
        let item = h
            .shared(async |tx| goals::item(tx, task.0, Duration::ZERO).await)
            .await;
        serde_json::to_value(item).unwrap()["task"]["branch_holder"].clone()
    };

    // Handed back before the person pushed: the run finds another commit there and the branch stays theirs.
    assert_eq!(
        h.shared(async |tx| goals::branch_hand_back(tx, task, &owners).await)
            .await,
        goals::Moved::Moved
    );
    let next = RunId(
        eventually("no run after the hand-back", async || {
            second_attempt(&h.store, task).await
        })
        .await,
    );
    eventually("the run of the hand-back goes on", async || {
        (run_info(&h.store, next).await.0 == "cancelled").then_some(())
    })
    .await;
    let said = format!(
        "the set-up failed: the branch {mine} is not on origin at {owners}, the commit the person handed it back at"
    );
    assert!(fs::read_to_string(&log).unwrap().contains(&said));
    let (_, cause, exit_code, _, head) = run_info(&h.store, next).await;
    assert_eq!(
        (cause.as_str(), exit_code, head),
        (
            "the core did not record the person's branch on origin at the commit they handed it back at",
            None,
            None
        )
    );
    assert_eq!(
        (holder().await, lina_node::tip(&origin, &mine)),
        (json!("owner"), Some(pushed))
    );

    // Pushed and handed back again: the run starts from exactly their commit and the branch is the runs' again.
    git(&other, &["push", "-q", "origin", &format!("HEAD:{mine}")]);
    assert_eq!(
        h.shared(async |tx| goals::branch_hand_back(tx, task, &owners).await)
            .await,
        goals::Moved::Moved
    );
    eventually("the branch is not the runs' again", async || {
        (holder().await == json!("run")).then_some(())
    })
    .await;
    let work = h.task_dir("here", task).join("work");
    git(&work, &["merge-base", "--is-ancestor", &owners, "HEAD"]);
}

/// When origin takes the last push the core let through before the take-over, which the node never reported.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lands {
    BeforeTheTakeOver,
    BeforeTheStartCommand,
    AfterTheStartCommand,
}

#[tokio::test]
async fn the_person_starts_from_a_push_origin_took_before_the_take_over_and_never_from_a_write_after_it()
 {
    let h = Harness::with_args("runner_branch_unreported", &["--lease", LEASE]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let (machine, token) = h.join("here").await;
    h.scripted(&token).poll(0, &[]).await;
    for lands in [
        Lands::BeforeTheTakeOver,
        Lands::BeforeTheStartCommand,
        Lands::AfterTheStartCommand,
    ] {
        let kind = TaskKind::Code {
            repo: origin.to_str().unwrap().into(),
            base: None,
        };
        let (_, task, run) = queued_task(&h, kind, "build").await;
        let tools = ["claude".to_owned()];
        let claimed = h
            .shared(async |tx| {
                goals::run_claim(tx, machine, &tools, &[], Duration::from_secs(600)).await
            })
            .await
            .unwrap();
        let (old, mine) = (format!("lina/{}", task.0), format!("lina/{}-2", task.0));
        assert_eq!(
            (claimed.run, claimed.branch.as_deref()),
            (run, Some(old.as_str()))
        );
        let claim = claimed.claim;
        let work = h.dir(&format!("node-{lands:?}"));
        git(
            &h.scratch.0,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        let commit = |name: &str| {
            fs::write(work.join(name), name).unwrap();
            git(&work, &["add", name]);
            git(&work, &["commit", "-qm", name]);
            git(&work, &["rev-parse", "HEAD"])
        };
        let push = || git(&work, &["push", "-q", "origin", &format!("HEAD:{old}")]);
        let may_push = async |head: &str, pushing: Option<&str>| {
            h.shared(async |tx| goals::run_may_push(tx, run, claim, Some(head), pushing).await)
                .await
        };
        let reported = commit("reported.txt");
        assert!(may_push(reported.as_str(), Some(reported.as_str())).await);
        push();
        assert!(may_push(reported.as_str(), None).await);
        let unreported = commit("unreported.txt");
        assert!(may_push(reported.as_str(), Some(unreported.as_str())).await);
        if lands == Lands::BeforeTheTakeOver {
            push();
        }
        assert_eq!(
            h.shared(async |tx| goals::branch_take_over(tx, task).await)
                .await,
            goals::Moved::Moved
        );
        // After the take-over the core lets nothing through, the same push asked again included.
        assert!(!may_push(reported.as_str(), Some(unreported.as_str())).await);
        if lands == Lands::BeforeTheStartCommand {
            push();
        }
        if lands != Lands::AfterTheStartCommand {
            // A write the core never let through that reaches origin anyway is not where the person starts.
            let late = commit("late.txt");
            assert!(!may_push(unreported.as_str(), Some(late.as_str())).await);
            push();
            assert_eq!(
                (
                    lina_node::tip(&origin, &old),
                    lina_node::tip(&origin, &mine)
                ),
                (Some(late), None)
            );
        }

        let item = h
            .shared(async |tx| goals::item(tx, task.0, Duration::ZERO).await)
            .await;
        let owner = serde_json::to_value(item).unwrap()["task"]["owner_branch"].clone();
        assert_eq!(
            (&owner["start"], &owner["unconfirmed"]),
            (&json!(reported), &json!(unreported))
        );
        let clone = h.dir(&format!("clone-{lands:?}"));
        git(
            &h.scratch.0,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        let command = owner["start_command"].as_str().unwrap();
        let started = std::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .current_dir(&clone)
            .status()
            .unwrap();
        assert!(started.success(), "{command}");
        let theirs = h.dir(&format!("lina-{}-2", &task.0.simple().to_string()[..8]));
        let at = if lands == Lands::AfterTheStartCommand {
            &reported
        } else {
            &unreported
        };
        let made = (
            git(&theirs, &["rev-parse", "HEAD"]),
            git(&theirs, &["symbolic-ref", "--short", "HEAD"]),
        );
        assert_eq!(made, (at.clone(), mine.clone()), "{lands:?}");
        if lands == Lands::AfterTheStartCommand {
            // Origin took it after the person started: it is on the earlier branch only, and theirs stays where it began.
            push();
            assert_eq!(lina_node::tip(&origin, &old), Some(unreported.clone()));
            assert_eq!(git(&theirs, &["rev-parse", "HEAD"]), reported);
        }
        assert_eq!(
            lina_node::tip(&origin, &mine),
            None,
            "the start command writes nothing to the origin"
        );
    }
}

#[tokio::test]
async fn the_run_of_a_hand_back_starts_its_tool_only_once_the_core_recorded_its_find_whichever_answer_is_lost()
 {
    const WORK: &str =
        "echo the tool started; echo two > two.txt; git add two.txt; git commit -qm two";
    let h = Harness::new("runner_branch_find").await;
    let origin = lina_node::origin(&h.scratch.0);
    let kind = TaskKind::Code {
        repo: origin.to_str().unwrap().into(),
        base: None,
    };
    let (_, task, _) = queued_task(&h, kind, WORK).await;
    assert_eq!(
        h.shared(async |tx| goals::branch_take_over(tx, task).await)
            .await,
        goals::Moved::Moved
    );
    let mine = format!("lina/{}-2", task.0);
    git(
        &h.scratch.0,
        &["clone", "-q", origin.to_str().unwrap(), "mine"],
    );
    let theirs = h.dir("mine");
    git(&theirs, &["checkout", "-q", "-b", &mine]);
    fs::write(theirs.join("owner.txt"), "owner\n").unwrap();
    git(&theirs, &["add", "owner.txt"]);
    git(&theirs, &["commit", "-qm", "owner"]);
    git(&theirs, &["push", "-q", "origin", &mine]);
    let owners = git(&theirs, &["rev-parse", "HEAD"]);
    assert_eq!(
        h.shared(async |tx| goals::branch_hand_back(tx, task, &owners).await)
            .await,
        goals::Moved::Moved
    );
    let next = RunId(
        eventually("no run after the hand-back", async || {
            second_attempt(&h.store, task).await
        })
        .await,
    );

    // The first ask never reaches the core; the core records the second and its answer is lost.
    let gate = h.gate().await;
    gate.open();
    gate.lose_pushes(1, 1);
    let (_, token) = h.join("here").await;
    let _runner = Runner::start_at(&h.dir("here"), &gate.base, &token, 1, &h.bin, &[]);
    let (cause, exit_code, _, head) = h.reaches(next, "unverified").await;
    let log = fs::read_to_string(h.task_dir("here", task).join("log.txt")).unwrap_or_default();
    assert_eq!(
        (cause.as_str(), exit_code),
        (REVIEW, Some(0)),
        "log.txt:\n{log}"
    );
    let asked = log
        .matches("the core did not answer that the branch was found; asked again")
        .count();
    let (found, started) = (log.find("runs hold it again"), log.find("the tool started"));
    assert!(
        asked == 2 && found.is_some() && found < started,
        "log.txt:\n{log}"
    );
    let runs: i64 = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT count(*) FROM goals.runs WHERE task_id = $1",
                    &[&task.0],
                )
                .await?
                .get(0))
        })
        .await;
    let holder = h
        .shared(async |tx| goals::item(tx, task.0, Duration::ZERO).await)
        .await;
    assert_eq!(
        (
            runs,
            serde_json::to_value(holder).unwrap()["task"]["branch_holder"].clone()
        ),
        (2, json!("run"))
    );
    let head = head.unwrap();
    assert_eq!(
        (
            git(&origin, &["rev-parse", &format!("{head}^")]),
            lina_node::tip(&origin, &mine)
        ),
        (owners, Some(head))
    );
}

#[tokio::test]
async fn a_pair_survives_rollback_and_repeated_end_reports_without_extending_the_wait() {
    let h = Harness::with_args("pair_commit", &["--lease", "90"]).await;
    let (_, _, run) = h
        .queue_one(
            "ship",
            TaskOpts {
                tool: Some("lina-engine"),
                ..Default::default()
            },
        )
        .await;
    let (_, token) = h.join("first").await;
    let node = h.scripted(&token);
    let first = engine_run(&node).await;
    assert_eq!(ends_at_a_limit(&node, &first).await, StatusCode::NO_CONTENT);
    let second = engine_run(&node).await;
    assert_eq!(second["checkpoint"]["restore"], checkpoint(&first));
    confirm_pair(&node, &second).await;
    let (db, conn) = tokio_postgres::connect(&h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let read = async || {
        db.query_one("SELECT jsonb_build_array(r.state,r.claim,r.resume_revision,r.limit_until,r.limit_waited,r.not_before,p.pair) FROM goals.runs r JOIN goals.resume_points p ON p.run_id=r.run_id AND p.revision=r.resume_revision WHERE r.run_id=$1 AND p.state='committed'",&[&run.0]).await.unwrap().get::<_,Value>(0)
    };
    let previous = read().await;
    db.batch_execute("CREATE FUNCTION public.interrupt_pair() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'interrupted'; END $$; CREATE CONSTRAINT TRIGGER interrupt_pair AFTER UPDATE ON goals.resume_points DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION public.interrupt_pair()").await.unwrap();
    assert!(ends_at_a_limit(&node, &second).await.is_server_error());
    assert_eq!(read().await, previous);
    db.batch_execute("DROP TRIGGER interrupt_pair ON goals.resume_points")
        .await
        .unwrap();
    assert_eq!(
        ends_at_a_limit(&node, &second).await,
        StatusCode::NO_CONTENT
    );
    let current = read().await;
    assert_eq!(current[2], 2);
    assert_eq!(current[6], checkpoint(&second)["pair"]);
    for report in [&second, &first] {
        assert_eq!(ends_at_a_limit(&node, report).await, StatusCode::CONFLICT);
        assert_eq!(read().await, current);
    }
}

#[tokio::test]
async fn an_unconfirmed_revision_cannot_relay_a_request_or_claim_success() {
    let h = Harness::with_args("pair_confirm", &["--lease", "90"]).await;
    let (_, _, run) = h
        .queue_one(
            "ship",
            TaskOpts {
                tool: Some("lina-engine"),
                ..Default::default()
            },
        )
        .await;
    let (_, token) = h.join("first").await;
    let node = h.scripted(&token);
    let first = engine_run(&node).await;
    assert_eq!(ends_at_a_limit(&node, &first).await, StatusCode::NO_CONTENT);
    let again = engine_run(&node).await;
    let base = format!("{}/runs/{}", node.base, run.0);
    let claim = again["claim"].as_str().unwrap();
    let wrong = json!({"claim":claim,"lines":[],"restored":{"revision":2,"digest":again["checkpoint"]["restore"]["digest"]}});
    let ack = node
        .client
        .post(format!("{base}/activity"))
        .bearer_auth(&node.token)
        .json(&wrong)
        .send()
        .await
        .unwrap();
    assert_eq!(ack.status(), StatusCode::CONFLICT);
    let request = node
        .client
        .post(format!("{base}/model/chat/completions"))
        .bearer_auth(claim)
        .json(&json!({"model":again["engine"]["model"],"messages":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(request.status(), StatusCode::CONFLICT);
    let end = json!({"claim":claim,"cause":"exit","exit_code":0,"result":"result: done\nstands: Complete.\nnext: Nothing.\n","head":null});
    let res = node
        .client
        .post(format!("{base}/end"))
        .bearer_auth(&node.token)
        .json(&end)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let (state, cause, ..) = run_info(&h.store, run).await;
    assert_eq!(state, "unverified");
    assert_eq!(cause, "resume: restoration not confirmed");
}

#[tokio::test]
async fn a_rejected_snapshot_does_not_replace_the_previous_pair() {
    let h = Harness::with_args("pair_rejected", &["--lease", "90"]).await;
    let (_, _, run) = h
        .queue_one(
            "ship",
            TaskOpts {
                tool: Some("lina-engine"),
                ..Default::default()
            },
        )
        .await;
    let (_, key) = h.join("first").await;
    let node = h.scripted(&key);
    let first = engine_run(&node).await;
    assert_eq!(ends_at_a_limit(&node, &first).await, StatusCode::NO_CONTENT);
    let second = engine_run(&node).await;
    confirm_pair(&node, &second).await;
    let mut mixed = checkpoint(&second);
    mixed["pair"]["journal"] = checkpoint(&first)["pair"]["journal"].clone();
    let report = json!({"claim":second["claim"],"cause":"exit","exit_code":1,"limit_until":0,"result":null,"head":null,"checkpoint":mixed});
    let res = node
        .client
        .post(format!("{}/runs/{}/end", node.base, run.0))
        .bearer_auth(&node.token)
        .json(&report)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    let rows = h
        .shared(async |tx| {
            Ok(tx
                .query(
                    "SELECT state,pair FROM goals.resume_points WHERE run_id=$1 ORDER BY revision",
                    &[&run.0],
                )
                .await?)
        })
        .await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].get::<_, String>(0), "committed");
    assert_eq!(rows[0].get::<_, Value>(1), checkpoint(&first)["pair"]);
    assert_eq!(rows[1].get::<_, String>(0), "discarded");
    assert!(rows[1].get::<_, Option<Value>>(1).is_none());
    assert_eq!(h.run_state(run).await, "unverified");
}

#[tokio::test]
async fn lost_release_request_stops_renewal_and_recovers_the_slot() {
    recover_preparation("lost_request", lina_node::PollLoss::Request).await;
}

#[tokio::test]
async fn lost_release_response_leaves_the_replacement_claim_intact() {
    recover_preparation("lost_response", lina_node::PollLoss::Response).await;
}

#[tokio::test]
async fn a_slow_setup_save_renews_the_lease_during_a_sweep_and_starts_the_run() {
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{HeaderMap, Method, Uri};
    use std::sync::{Arc, Mutex};
    use tokio::sync::oneshot;

    #[derive(Clone)]
    struct LockOnPrepare {
        core: String,
        client: reqwest::Client,
        ledger_path: std::path::PathBuf,
        held: Arc<Mutex<Option<fs::File>>>,
        locked: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    }

    async fn forward(
        State(state): State<LockOnPrepare>,
        method: Method,
        uri: Uri,
        headers: HeaderMap,
        body: Bytes,
    ) -> (StatusCode, HeaderMap, Bytes) {
        let mut reply = state
            .client
            .request(method, format!("{}{uri}", state.core))
            .headers(headers)
            .body(body)
            .send()
            .await
            .unwrap();
        let status = reply.status();
        let resp_headers = std::mem::take(reply.headers_mut());
        let bytes = reply.bytes().await.unwrap();
        if uri.path().ends_with("/poll")
            && status.is_success()
            && let Ok(parsed) = serde_json::from_slice::<Value>(&bytes)
            && parsed["prepare"].is_object()
        {
            let mut tx_guard = state.locked.lock().unwrap();
            if let Some(tx) = tx_guard.take() {
                fs::create_dir_all(state.ledger_path.parent().unwrap()).unwrap();
                let file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&state.ledger_path)
                    .unwrap();
                file.lock().unwrap();
                *state.held.lock().unwrap() = Some(file);
                let _ = tx.send(());
            }
        }
        (status, resp_headers, bytes)
    }

    let h = Harness::with_args("slow_setup_save", &["--lease", LEASE]).await;
    let (_, token) = h.join("slow-save").await;
    let (_, _, run) = h
        .queue_one(
            "slow setup save",
            TaskOpts {
                kind: other(),
                done_when: r#"{"nonempty_files": ["done.txt"]}"#,
                brief: "echo ok > done.txt\nprintf 'result: done\\nstands: ok\\nnext: none\\nartifacts: done.txt\\n\\nDone.\\n' > RESULT.md",
                ..Default::default()
            },
        )
        .await;
    let node_dir = h.dir("slow-save-node");
    let held_lock = Arc::new(Mutex::new(None));
    let (locked_tx, locked_rx) = oneshot::channel();
    let proxy_state = LockOnPrepare {
        core: lina_node::base(&h.core).to_owned(),
        client: lina_core::http_client::new(),
        ledger_path: node_dir.join("ledger.jsonl"),
        held: Arc::clone(&held_lock),
        locked: Arc::new(Mutex::new(Some(locked_tx))),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", listener.local_addr().unwrap());
    let router = axum::Router::new()
        .fallback(forward)
        .with_state(proxy_state);
    tokio::spawn(async move { axum::serve(listener, router).await });

    let _runner = Runner::start_at(&node_dir, &proxy_url, &token, 1, &h.bin, &[]);
    tokio::time::timeout(Duration::from_secs(30), locked_rx)
        .await
        .expect("node did not receive prepare")
        .unwrap();

    let initial_lease: std::time::SystemTime = h
        .shared(async |tx| {
            Ok(tx
                .query_one(
                    "SELECT lease_until FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?
                .get(0))
        })
        .await;
    eventually(
        "lease window did not elapse while ledger was locked",
        async || {
            h.shared(async |tx| {
                Ok(tx
                    .query_one("SELECT clock_timestamp() > $1", &[&initial_lease])
                    .await?
                    .get::<_, bool>(0))
            })
            .await
            .then_some(())
        },
    )
    .await;

    drop(held_lock.lock().unwrap().take());
    h.reaches(run, "proven").await;
    let (claim_generation, cause): (i64, String) = h
        .shared(async |tx| {
            let row = tx
                .query_one(
                    "SELECT claim_generation, cause FROM goals.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        })
        .await;
    assert_eq!(
        (claim_generation, cause.as_str()),
        (1, "exit"),
        "expected run to start and finish on its first claim after slow setup save"
    );
}

async fn recover_preparation(name: &str, loss: lina_node::PollLoss) {
    let h = Harness::with_args(name, &["--lease", LEASE, "--hold", "0"]).await;
    let count = h.dir("starts");
    let (_, task, run) = queued_task(
        &h,
        other(),
        &format!("echo started >> '{}'; echo finished", count.display()),
    )
    .await;
    let (_, token) = h.join("only").await;
    let blocked = h.task_dir("slot", task);
    fs::create_dir_all(blocked.parent().unwrap()).unwrap();
    fs::write(&blocked, b"blocked").unwrap();
    let gate = h.gate().await;
    let request_lost = matches!(loss, lina_node::PollLoss::Request);
    let (mut polls, answer) = gate.lose_poll(loss, Some(blocked));
    let mut runner = Runner::start_at(&h.dir("slot"), &gate.base, &token, 1, &h.bin, &[]);
    let next = async |rx: &mut tokio::sync::mpsc::UnboundedReceiver<Value>| {
        tokio::time::timeout(Duration::from_secs(15), rx.recv())
            .await
            .unwrap()
            .unwrap()
    };
    let old = loop {
        let body = next(&mut polls).await;
        assert!(body.get("start").is_none());
        if body.get("release").is_some() {
            break body;
        }
    };
    let abandoned = &old["release"];
    assert_eq!(abandoned["run"], json!(run.0));
    let is_free = |body: &Value| body["claims"] == json!([]) && body["room"] == 1;
    let mut free = false;
    // The node still waits for the answer, so its drive has not ended. A lost request is answered after a
    // poll renews the old claim, a lost response after the same run is held under its replacement.
    let held = loop {
        let body = next(&mut polls).await;
        assert!(body.get("start").is_none());
        free |= is_free(&body);
        if let Some(claim) = body["claims"].as_array().unwrap().first()
            && (claim == abandoned) == request_lost
        {
            break claim.clone();
        }
    };
    answer.send(()).unwrap();
    let line = format!("finished run {}", run.0);
    let ended = tokio::time::timeout(Duration::from_secs(15), runner.logged(&line)).await;
    assert!(
        ended.is_ok(),
        "the node never let go of the run and polled {} more times",
        polls.len()
    );
    // The node polls and handles a drive's end in one loop: a poll sent before the line is already here.
    let mut before = polls.len();
    let started = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let body = next(&mut polls).await;
            if let Some(start) = body.get("start") {
                break start.clone();
            }
            free |= is_free(&body);
            if before > 0 {
                before -= 1;
                continue;
            }
            let claims = body["claims"].as_array().unwrap();
            assert!(!claims.contains(abandoned), "renewed after the drive ended");
            assert!(
                request_lost || claims.contains(&held),
                "lost the replacement"
            );
        }
    })
    .await
    .unwrap();
    assert!(free);
    assert_ne!(started["claim"], abandoned["claim"]);
    assert_eq!(started["claim"] == held["claim"], !request_lost);
    assert_eq!(started["run"] != json!(run.0), request_lost);
    let node = h.scripted(&token);
    node.client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&token)
        .json(&old)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let replacement = RunId(text(&started["run"]).parse().unwrap());
    tokio::time::timeout(Duration::from_secs(15), gate.waiting())
        .await
        .unwrap();
    assert_eq!(h.run_state(replacement).await, "running");
    gate.open();
    h.reaches(replacement, "unverified").await;
    assert_eq!(fs::read_to_string(count).unwrap(), "started\n");
}

#[tokio::test]
async fn runtime652_released_preparation_keeps_the_approved_write_on_its_node() {
    let h = Harness::with_args("runtime652_write", &["--lease", "90"]).await;
    let (_, task, id) = queued_task(&h, other(), "approved").await;
    let (machine, token) = h.join("approved").await;
    let (_, other_token) = h.join("other").await;
    let node = h.scripted(&token);
    super::upkeep::allowed_write(&h.store, machine, task, "/tmp/runtime652-write").await;
    let poll = async |body: Value| {
        node.client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let pending=poll(json!({"build":lina_core::VERSION,"room":1,"claims":[],"facts":super::facts(),"tools":["claude"]})).await;
    let p = &pending["prepare"];
    assert_eq!(p["run"], json!(id.0));
    poll(json!({"release":{"run":p["run"],"claim":p["claim"]}})).await;
    assert!(h.scripted(&other_token).poll(1, &[]).await["run"].is_null());
    let granted = node.poll(1, &[]).await;
    assert_eq!(granted["run"]["run"], json!(id.0));
    assert_eq!(granted["run"]["write"], "/tmp/runtime652-write");
}

#[tokio::test]
async fn runtime652_a_missing_base_ends_a_fresh_checkout_without_starting_the_tool() {
    let h = Harness::with_args("runtime652_base", &["--lease", LEASE]).await;
    let origin = lina_node::origin(&h.scratch.0);
    let (_, _, run) = queued_task(
        &h,
        TaskKind::Code {
            repo: origin.to_str().unwrap().into(),
            base: Some("missing-base".into()),
        },
        "echo wrong > RESULT.md",
    )
    .await;
    let (_, token) = h.join("only").await;
    let _runner = h.runner("machine", &token, 1, &[]);
    let (cause, exit, result, head) = h.reaches(run, "unverified").await;
    assert!(cause.contains("checkout"), "{cause}");
    assert_eq!((exit, result, head), (None, None, None));
}

#[tokio::test]
async fn runtime652_only_the_live_pre_upgrade_claim_can_finish_without_an_offer() {
    let h = Harness::with_args("runtime652_live", &["--lease", "90"]).await;
    let (machine, token) = h.join("old").await;
    let node = h.scripted(&token);
    let live = async |tool: &str| {
        let (_, _, id) = queued_task(&h, other(), "already running").await;
        let claim = Uuid::new_v4();
        h.shared(async |tx| {
            tx.execute(
                "UPDATE goals.runs SET state='running', node_id=$2, claim=$3,
                lease_until=now()+interval '90 seconds', tool=$4 WHERE run_id=$1",
                &[&id.0, &machine.0, &claim, &tool],
            )
            .await?;
            Ok(())
        })
        .await;
        (id, claim)
    };
    let (id, claim) = live("claude").await;
    let run = id.0.to_string();
    assert_eq!(
        node.end(&run, &Uuid::new_v4().to_string(), "stale").await,
        StatusCode::CONFLICT
    );
    assert_eq!(
        node.end(&run, &claim.to_string(), "finished before upgrade")
            .await,
        StatusCode::NO_CONTENT
    );
    let ended: bool = h.shared(async |tx| Ok(tx.query_one("SELECT state <> 'running' AND claim IS NULL AND started_runtime IS NULL AND NOT start_accepted AND result='finished before upgrade' FROM goals.runs WHERE run_id=$1", &[&id.0]).await?.get(0))).await;
    assert!(ended);

    let (engine, claim) = live("lina-engine").await;
    let response=node.client.post(format!("{}/runs/{}/end", node.base,engine.0)).bearer_auth(&token)
        .json(&json!({"claim":claim,"cause":"exit","exit_code":1,"limit_until":0,"result":null,"head":null}))
        .send().await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(h.run_state(engine).await, "unverified");
}

#[tokio::test]
async fn runtime652_start_once_and_protect() {
    let mut h = Harness::with_args("runtime652", &["--lease", "90"]).await;
    let (_, _, id) = queued_task(&h, other(), "marker652").await;
    let (_, token) = h.join("runtime").await;
    let runner = h.scripted(&token);
    let post = async |body: Value| {
        let response = runner
            .client
            .post(format!("{}/poll", runner.base))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Value>().await.unwrap()
    };
    let poll = |build: &str| json!({"build":build,"room":1,"claims":[],"facts":super::facts(),"tools":["claude"]});
    let old = runner
        .client
        .post(format!("{}/poll", runner.base))
        .bearer_auth(&token)
        .json(&poll("obsolete"))
        .send()
        .await
        .unwrap();
    assert_eq!(old.status(), StatusCode::UPGRADE_REQUIRED);
    assert!(!old.text().await.unwrap().contains("marker652"));
    let pending = post(poll(lina_core::VERSION)).await;
    let p = &pending["prepare"];
    assert_eq!(p["run"], id.0.to_string());
    assert!(!pending.to_string().contains("marker652"));
    assert!(pending["run"].is_null());
    assert_eq!(pending["protected"], "unknown");
    assert_eq!(
        runner
            .end(
                p["run"].as_str().unwrap(),
                p["claim"].as_str().unwrap(),
                "premature"
            )
            .await,
        StatusCode::CONFLICT
    );
    let progress = runner
        .client
        .post(format!("{}/runs/{}/activity", runner.base, id.0))
        .bearer_auth(&token)
        .json(&json!({"claim":p["claim"],"lines":[]}))
        .send()
        .await
        .unwrap();
    assert_eq!(progress.status(), StatusCode::CONFLICT);
    // A node of an older version sends the version line as its tool printed it, and earlier cores stored it so.
    let line = format!("2.1.4 ghp_{}", "aB3d".repeat(9));
    let start = json!({"start":{"run":p["run"],"claim":p["claim"],"observed":{"node":lina_core::VERSION,"setup":p["setup"],"kit":p["kit"],"tool_version":line}}});
    let mut stale = start.clone();
    stale["start"]["claim"] = json!(Uuid::new_v4());
    assert!(post(stale).await["run"].is_null());
    let first = post(start.clone()).await;
    let again = post(start.clone()).await;
    assert_eq!(first["run"], again["run"]);
    assert!(
        first["run"]["brief"]
            .as_str()
            .unwrap()
            .contains("marker652")
    );
    let stored = async |sql: &str| -> Option<String> {
        h.shared(async |tx| Ok(tx.query_one(sql, &[&id.0]).await?.get(0)))
            .await
    };
    let read = "SELECT started_runtime->>'tool_version' FROM goals.runs WHERE run_id=$1";
    assert_eq!(
        stored(read).await.as_deref(),
        Some("2.1.4 «redacted:ghp_…»")
    );
    let earlier = format!(
        "UPDATE goals.runs SET started_runtime=started_runtime||'{{\"tool_version\":\"{line}\"}}' WHERE run_id=$1 RETURNING started_runtime->>'tool_version'"
    );
    assert_eq!(stored(&earlier).await, Some(line.clone()));
    assert_eq!(post(start.clone()).await["run"], first["run"]);
    let mut mismatch = start.clone();
    mismatch["start"]["observed"]["node"] = json!("other");
    assert!(post(mismatch).await["run"].is_null());
    let protected = post(poll(lina_core::VERSION)).await;
    assert_eq!(
        protected["protected"]["complete"][0]["node"],
        lina_core::VERSION
    );
    eprintln!(
        "START652 replay=true conflict_blocked=true protected={}",
        protected["protected"]
    );
    h.core = {
        drop(h.core);
        Core::start_with_args(&h.db, &h.magpie, &["--lease", "90"])
    };
    let restarted = h.scripted(&token);
    let recovered = restarted
        .client
        .post(format!("{}/poll", restarted.base))
        .bearer_auth(&token)
        .json(&start)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(recovered["run"], first["run"]);
    assert_eq!(recovered["protected"], protected["protected"]);
    let (_, _, another) = queued_task(&h, other(), "also652").await;
    let second = restarted.poll(1, &[]).await;
    assert_eq!(second["run"]["run"], json!(another.0));
    for (run, remaining) in [(id, true), (another, false)] {
        h.shared(async |tx|{
            assert_eq!(tx.execute("UPDATE goals.runs SET state='rejected',claim=NULL,lease_until=NULL,verified_by='core',cause='fixture',start_accepted=false,runtime_offer=NULL WHERE run_id=$1",&[&run.0]).await?,1);
            Ok(())
        }).await;
        let answer = restarted.poll(0, &[]).await;
        let refs: lina_core::goals::runtime::ProtectedVersions =
            serde_json::from_value(answer["protected"].clone()).unwrap();
        assert_eq!(refs.permits_collection(lina_core::VERSION), !remaining);
    }
    eprintln!("RESTART652 replay_after_restart=true two_refs=true release_after_last=true");
}

/// lina#2036: another hand-back would end the same way, so the run keeps the reason and the branch stays the person's.
#[tokio::test]
async fn a_hand_back_refused_for_the_version_of_its_tool_keeps_the_reason() {
    let h = Harness::with_args("hand_back_off_pin", &["--lease", "90"]).await;
    let opts = TaskOpts {
        kind: TaskKind::Code {
            repo: lina_node::origin(&h.scratch.0).to_str().unwrap().into(),
            base: None,
        },
        tool: Some("pinned-stand-in"),
        ..Default::default()
    };
    let (_, task, _) = h.queue_one("agent", opts).await;
    let head = "a".repeat(40);
    h.shared(async |tx| {
        assert_eq!(
            goals::branch_take_over(tx, task).await?,
            goals::Moved::Moved
        );
        assert_eq!(
            goals::branch_hand_back(tx, task, &head).await?,
            goals::Moved::Moved
        );
        Ok(())
    })
    .await;
    let (_, token) = h.join("agent-box").await;
    let node = h.scripted(&token);
    let post = async |body: Value| {
        node.client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let poll = json!({"build":lina_core::VERSION,"room":1,"tools":["pinned-stand-in"],"claims":[],"facts":super::facts()});
    let p = post(poll).await["prepare"].take();
    let run = RunId(serde_json::from_value(p["run"].clone()).unwrap());
    let start = json!({"start":{"run":p["run"],"claim":p["claim"],"observed":{"node":lina_core::VERSION,"kit":p["kit"],"setup":p["setup"],"checkout":head,"tool_version":"pinned-stand-in 0.9.0"}}});
    assert!(post(start).await["run"].is_null());
    let (state, cause, ..) = super::run_info(&h.store, run).await;
    assert_eq!(
        (state.as_str(), cause.as_str()),
        (
            "cancelled",
            "pinned-stand-in: installed pinned-stand-in 0.9.0, pinned pinned-stand-in 1.0.0"
        )
    );
    let item = h
        .shared(async |tx| goals::item(tx, task.0, Duration::ZERO).await)
        .await;
    assert_eq!(
        serde_json::to_value(item).unwrap()["task"]["branch_holder"],
        json!("owner")
    );
}

/// A node of an older version sends what the tool printed, and an earlier core stored it so.
#[tokio::test]
async fn a_pinned_tools_version_is_compared_and_named_masked() {
    let h = Harness::with_args("pin_masked", &["--lease", "90"]).await;
    let opts = TaskOpts {
        tool: Some("pinned-stand-in"),
        ..Default::default()
    };
    let (_, _, id) = h.queue_one("agent", opts).await;
    let (_, token) = h.join("agent-box").await;
    let node = h.scripted(&token);
    let start_at = async |version: &str| {
        let post = async |body: Value| {
            let request = node.client.post(format!("{}/poll", node.base));
            let answer = request.bearer_auth(&token).json(&body).send().await;
            let answer = answer.unwrap().error_for_status().unwrap();
            answer.json::<Value>().await.unwrap()
        };
        let p = post(json!({"build":lina_core::VERSION,"room":1,"tools":["pinned-stand-in"],"claims":[],"facts":super::facts()})).await["prepare"].take();
        assert_eq!(p["run"], json!(id.0));
        post(json!({"start":{"run":p["run"],"claim":p["claim"],"observed":{"node":lina_core::VERSION,"kit":p["kit"],"setup":p["setup"],"tool_version":version}}})).await["run"].take()
    };
    let first = start_at("pinned-stand-in 1.0.0").await;
    assert_eq!(ends_at_a_limit(&node, &first).await, StatusCode::NO_CONTENT);
    let printed = |version: &str| {
        let token = "aB3d".repeat(9);
        format!("pinned-stand-in {version} ghp_{token}\n-----BEGIN PRIVATE KEY-----\nQk9sQk9s")
    };
    let line = printed("0.9.0");
    h.shared(async |tx| {
        let sql = "UPDATE goals.runs SET started_runtime=started_runtime || jsonb_build_object('tool_version',$2::text) WHERE run_id=$1";
        assert_eq!(tx.execute(sql, &[&id.0, &line]).await?, 1);
        Ok(())
    })
    .await;
    let masked =
        "pinned-stand-in 0.9.0 «redacted:ghp_…»\n[REDACTED PRIVATE KEY]\n[REDACTED PRIVATE KEY]";
    for sent in [line.as_str(), masked] {
        let resumed = start_at(sent).await;
        assert_eq!(resumed["run"], json!(id.0), "{sent}");
        assert_eq!(
            ends_at_a_limit(&node, &resumed).await,
            StatusCode::NO_CONTENT
        );
    }
    assert!(start_at(&printed("0.8.0")).await.is_null());
    let (state, cause, ..) = super::run_info(&h.store, id).await;
    assert_eq!(state, "unverified");
    assert!(
        cause.contains("0.8.0") && cause.contains("0.9.0"),
        "{cause}"
    );
    assert!(
        !cause.contains("aB3d") && !cause.contains("Qk9s"),
        "{cause}"
    );
}

/// lina#2036: a run keeps the version of its first start, so a core whose pin moved since still resumes it, at that
/// version only.
#[tokio::test]
async fn a_waiting_run_resumes_at_its_own_version_after_the_pin_moved() {
    let h = Harness::with_args("pin_moved", &["--lease", "90"]).await;
    let opts = TaskOpts {
        tool: Some("pinned-stand-in"),
        ..Default::default()
    };
    let (_, _, id) = h.queue_one("agent", opts).await;
    let (_, token) = h.join("agent-box").await;
    let node = h.scripted(&token);
    let post = async |body: Value| {
        node.client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let start_at = async |version: &str| {
        let poll = json!({"build":lina_core::VERSION,"room":1,"tools":["pinned-stand-in"],"claims":[],"facts":super::facts()});
        let p = post(poll).await["prepare"].take();
        assert_eq!(p["run"], json!(id.0));
        post(json!({"start":{"run":p["run"],"claim":p["claim"],"observed":{"node":lina_core::VERSION,"kit":p["kit"],"setup":p["setup"],"tool_version":version}}})).await["run"].take()
    };
    let first = start_at("pinned-stand-in 1.0.0").await;
    assert_eq!(ends_at_a_limit(&node, &first).await, StatusCode::NO_CONTENT);
    // As if the first start had recorded no version: the run resumes at the pin and is not queued again without end.
    h.shared(async |tx| {
        let sql = "UPDATE goals.runs SET started_runtime=started_runtime - 'tool_version' WHERE run_id=$1";
        assert_eq!(tx.execute(sql, &[&id.0]).await?, 1);
        Ok(())
    })
    .await;
    let unrecorded = start_at("pinned-stand-in 1.0.0").await;
    assert_eq!(
        unrecorded["run"],
        json!(id.0),
        "the run without a record resumes"
    );
    assert_eq!(
        ends_at_a_limit(&node, &unrecorded).await,
        StatusCode::NO_CONTENT
    );
    // As if the run had started before the pin moved to the version of this build.
    h.shared(async |tx| {
        let sql = "UPDATE goals.runs SET started_runtime=started_runtime || jsonb_build_object('tool_version','pinned-stand-in 0.9.0') WHERE run_id=$1";
        assert_eq!(tx.execute(sql, &[&id.0]).await?, 1);
        Ok(())
    })
    .await;
    let resumed = start_at("pinned-stand-in 0.9.0").await;
    assert_eq!(resumed["run"], json!(id.0), "the run resumes");
    assert_eq!(
        ends_at_a_limit(&node, &resumed).await,
        StatusCode::NO_CONTENT
    );
    assert!(start_at("pinned-stand-in 1.0.0").await.is_null());
    let (state, cause, ..) = super::run_info(&h.store, id).await;
    assert_eq!(
        (state.as_str(), cause.as_str()),
        (
            "unverified",
            "pinned-stand-in: installed pinned-stand-in 1.0.0, pinned pinned-stand-in 0.9.0"
        )
    );
}

#[tokio::test]
async fn runtime652_upgrade_keeps_the_committed_pair_and_drops_revoked_access() {
    use lina_core::goals::runtime::ProtectedVersions;
    let h = Harness::with_args("runtime652_upgrade", &["--lease", "90"]).await;
    let opts = || TaskOpts {
        tool: Some("lina-engine"),
        ..Default::default()
    };
    let (_, task, id) = h.queue_one("old", opts()).await;
    let (machine, token) = h.join("image").await;
    super::upkeep::allowed_write(&h.store, machine, task, "/tmp/runtime652-test").await;
    let node = h.scripted(&token);
    let post = async |body: Value| {
        node.client
            .post(format!("{}/poll", node.base))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let poll = |build: &str| json!({"build":build,"room":1,"tools":["lina-engine"],"claims":[],"facts":super::facts()});
    let start = |p: &Value, build: &str, engine: &str, protocol: i32, digest: char| json!({"start":{"run":p["run"],"claim":p["claim"],"observed":{"node":build,"engine":engine,"protocol":protocol,"kit":p["kit"],"setup":p["setup"],"image":format!("sha256:{}",digest.to_string().repeat(64))}}});
    let pending = post(poll(lina_core::VERSION)).await;
    let unknown: ProtectedVersions = serde_json::from_value(pending["protected"].clone()).unwrap();
    let staging = Scratch::new("protected-runtime");
    let candidate = staging.0.join("unused");
    fs::write(&candidate, b"keep").unwrap();
    let collect = |versions: &ProtectedVersions| {
        if versions.permits_collection("unused") {
            fs::remove_file(&candidate).unwrap()
        }
    };
    collect(&unknown);
    collect(&ProtectedVersions::default());
    assert_eq!(fs::read(&candidate).unwrap(), b"keep");
    assert!(!unknown.permits_collection("unused"));
    assert!(!ProtectedVersions::default().permits_collection("unused"));
    let req = start(&pending["prepare"], lina_core::VERSION, "engine-A", 1, 'a');
    let first = post(req.clone()).await["run"].clone();
    assert_eq!(first["write"], "/tmp/runtime652-test");
    assert_eq!(ends_at_a_limit(&node, &first).await, StatusCode::NO_CONTENT);
    let (db, conn) = tokio_postgres::connect(&h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    assert_eq!(
        db.execute(
            "DELETE FROM permissions.write_grants WHERE run_id=$1",
            &[&id.0]
        )
        .await
        .unwrap(),
        1
    );
    // Simulate the previous node release in the database opened by the upgraded core.
    let node_a = super::releases::previous();
    let node_a = node_a.as_str();
    db.execute("UPDATE goals.runs SET started_runtime=started_runtime || jsonb_build_object('node',$2::text) WHERE run_id=$1",&[&id.0,&node_a]).await.unwrap();
    let saved: Value = db
        .query_one(
            "SELECT started_runtime FROM goals.runs WHERE run_id=$1",
            &[&id.0],
        )
        .await
        .unwrap()
        .get(0);
    let waiting = post(poll(lina_core::VERSION)).await;
    assert!(waiting["prepare"].is_null());
    let refs: ProtectedVersions = serde_json::from_value(waiting["protected"].clone()).unwrap();
    assert!(
        !refs.permits_collection(node_a)
            && !refs.permits_collection("engine-A")
            && refs.permits_collection("unused")
    );
    collect(&refs);
    assert!(!candidate.exists());
    for (engine, protocol, image) in [
        ("engine-A", 2, 'a'),
        ("engine-A", 1, 'b'),
        ("engine-B", 1, 'a'),
    ] {
        let pending = post(poll(node_a)).await;
        assert_eq!(pending["prepare"]["pinned"], saved);
        assert!(pending["run"].is_null() && !pending.to_string().contains("journal"));
        let denied = post(start(&pending["prepare"], node_a, engine, protocol, image)).await;
        assert!(denied["run"].is_null() && !denied.to_string().contains("journal"));
    }
    let p = post(poll(node_a)).await;
    let resumed = post(start(&p["prepare"], node_a, "engine-A", 1, 'a')).await["run"].clone();
    assert_eq!(resumed["checkpoint"]["restore"], checkpoint(&first));
    assert!(resumed["write"].is_null());
    confirm_pair(&node, &resumed).await;
    assert_eq!(
        node.end(
            resumed["run"].as_str().unwrap(),
            resumed["claim"].as_str().unwrap(),
            "shipped"
        )
        .await,
        StatusCode::NO_CONTENT
    );
    let fresh = Store::connect(&h.db.app_dsn(), 2).await.unwrap();
    let report = json!(
        shared(&fresh, async |tx| goals::item(tx, task.0, Duration::ZERO)
            .await)
        .await
        .unwrap()
    );
    assert_eq!(
        report["task"]["runs"][0]["started_runtime"], saved,
        "{report}"
    );
    let (_, _, next) = h.queue_one("new", opts()).await;
    assert!(post(poll(node_a)).await["prepare"].is_null());
    let new = post(poll(lina_core::VERSION)).await;
    let receipt = post(start(
        &new["prepare"],
        lina_core::VERSION,
        "engine-B",
        1,
        'b',
    ))
    .await;
    assert_eq!(receipt["run"]["run"], json!(next.0));
    eprintln!(
        "UPGRADE652 old=A new=B rejected=3 journal=0 revoked=true fresh_report=true unknown_deletions=0"
    );
}
