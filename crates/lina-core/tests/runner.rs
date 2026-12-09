//! The runner protocol (lina#1152, check W3 of the build 3 design on lina#1306) through the real `lina-core serve`
//! with scripted clients: of two machines racing for one run one wins, a poll renews the holder's lease, once a silent
//! holder's hold is over the other machine's poll takes its task's next attempt, and an end report under a claim that
//! does not hold the run changes no row and no event. Then the real `lina-runner` against it: a lost machine's next attempt
//! starts from the branch it pushed, a code task starts from its base and its next run continues in its folder, a run
//! past its wall time times out, a stopped run ends its tool, and a note to a running run reaches its tool. The
//! runner's git on that checkout runs no hook and no program the checkout names, on a confined machine and on one joined
//! unconfined.

#[expect(
    dead_code,
    reason = "not every helper of the runner harness is called from this file"
)]
mod lina_runner;
use lina_mock_magpie as magpie;
#[expect(dead_code, reason = "this test starts its core with arguments only")]
mod server;
mod support;

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use lina_core::store::{AgentId, Store, StoreError, Transaction};
use lina_core::work::{
    self, Check, GoalId, MachineId, NewRun, NewTask, Noted, RunId, StartedBy, TaskId, TaskKind,
};
use lina_runner::{Scratch, git};
use magpie::Magpie;
use reqwest::StatusCode;
use rustix::process::{Pid, Signal, kill_process_group, test_kill_process};
use serde_json::{Value, json};
use server::Core;
use uuid::Uuid;

/// Short, so a silent holder's lease and, with `--hold 0`, its hold run out within seconds.
const LEASE: &str = "2";

/// Every table the work record has, and the events.
const TABLES: [&str; 11] = [
    "work.machines",
    "work.goals",
    "work.tasks",
    "work.runs",
    "work.artifacts",
    "work.todos",
    "work.corrections",
    "work.retros",
    "work.routines",
    "work.fires",
    "memory.events",
];

/// The cause the core gives an ended run of another kind than code that left no RESULT.md, after the end's own cause.
const UNREAD: &str = ": RESULT.md is missing or does not parse";

/// What the stand-in prints when the runner starts claude, and so the last line of a run that writes nothing else.
const CLAUDE_SAID: &str = "args: -p --permission-mode acceptEdits --allowedTools WebSearch,WebFetch --safe-mode --settings {\"ultracode\":false} --input-format stream-json --output-format stream-json --verbose";

/// What a scripted machine says it has.
fn facts() -> Value {
    json!({"os": "linux", "arch": "x86_64", "cpus": 32, "memory": 128000, "gpus": [], "permissions": [], "slots": 1, "gpu_slots": 1, "steady": true, "fast_link": true})
}

/// A scripted runner: one machine's token against the core's runner paths.
struct Runner {
    client: reqwest::Client,
    base: String,
    token: String,
}

impl Runner {
    /// The poll's answer, with each held claim as (run, claim).
    async fn poll(&self, room: u32, claims: &[(&str, &str)]) -> Value {
        self.poll_with(room, claims, &facts()).await
    }

    async fn poll_with(&self, room: u32, claims: &[(&str, &str)], facts: &Value) -> Value {
        let claims: Vec<Value> = claims
            .iter()
            .map(|(run, claim)| json!({"run": run, "claim": claim}))
            .collect();
        let response = self
            .client
            .post(format!("{}/poll", self.base))
            .bearer_auth(&self.token)
            .json(&json!({"room": room, "tools": ["claude"], "claims": claims, "facts": facts}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    async fn end(&self, run: &str, claim: &str, run_result: &str) -> StatusCode {
        let report = json!({"claim": claim, "cause": "exit", "exit_code": 0, "result": run_result, "head": null});
        let response = self
            .client
            .post(format!("{}/runs/{run}/end", self.base))
            .bearer_auth(&self.token)
            .json(&report)
            .send()
            .await
            .unwrap();
        let status = response.status();
        if status == StatusCode::CONFLICT {
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["error"]["code"], "stale_claim");
        }
        status
    }
}

async fn shared<R>(
    store: &Store,
    work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
) -> R {
    store.shared(work).await.unwrap()
}

/// An open goal of alpha in a new conversation of kind goal, with one task of this kind and its queued run of the brief.
async fn queued_task(store: &Store, kind: TaskKind, brief: &str) -> (GoalId, TaskId, RunId) {
    let owner = AgentId::new("alpha");
    let conversation: Uuid = store
        .scoped(&owner, async |transaction| {
            Ok(transaction
                .query_one(
                    "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                     VALUES (gen_random_uuid(), 'alpha', 'goal', 'You are alpha, a LINA agent.')
                     RETURNING conversation_id",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    shared(store, async |transaction| {
        let goal: GoalId = work::goal_open(
            transaction,
            &owner,
            conversation,
            "ship",
            "do it",
            None,
            None,
        )
        .await?;
        let task = NewTask {
            title: "ship".to_owned(),
            purpose: "ship".to_owned(),
            done_when: "it is shipped".to_owned(),
            kind,
            brief: brief.to_owned(),
            skills: Vec::new(),
            tool: None,
            after: Vec::new(),
            needs: Default::default(),
            secrets: Vec::new(),
        };
        let task = work::plan_change(transaction, goal, &[task], &[]).await?[0];
        let new = NewRun {
            brief,
            started_by: StartedBy::Plan,
            tool: None,
        };
        let run = work::run_queue(transaction, task, new).await?.unwrap();
        Ok((goal, task, run))
    })
    .await
}

/// A joined machine and its token.
async fn machine(store: &Store, name: &str) -> (MachineId, String) {
    let token = format!("synthetic-token-{name}");
    let machine = shared(store, async |transaction| {
        let keeper = AgentId::new("alpha");
        work::machine_invite(transaction, name, &keeper, name, Duration::from_secs(600)).await?;
        work::machine_join(transaction, name, &token).await
    })
    .await
    .unwrap();
    (machine, token)
}

/// A digest of every row of the work record and of the events.
async fn snapshot(store: &Store) -> Vec<String> {
    shared(store, async |transaction| {
        let mut prints = Vec::new();
        for table in TABLES {
            let sql = format!(
                "SELECT md5(coalesce(string_agg(t::text, '|' ORDER BY t::text), '')) FROM {table} t"
            );
            prints.push(transaction.query_one(&sql, &[]).await?.get(0));
        }
        Ok(prints)
    })
    .await
}

/// The migration stamps the keep job due at `now()`, and the tick moves that `next_due` with no event.
async fn defer_job_routines(store: &Store) {
    shared(store, async |transaction| {
        transaction
            .execute(
                "UPDATE work.routines SET next_due = now() + interval '1 day' WHERE job IS NOT NULL",
                &[],
            )
            .await?;
        Ok(())
    })
    .await;
}

/// The run as (state, cause, machine, lease_until, result).
async fn run(
    store: &Store,
    run: Uuid,
) -> (
    String,
    String,
    Option<Uuid>,
    Option<SystemTime>,
    Option<String>,
) {
    shared(store, async |transaction| {
        let row = transaction
            .query_one(
                "SELECT state, cause, machine_id, lease_until, result FROM work.runs WHERE run_id = $1",
                &[&run],
            )
            .await?;
        Ok((row.get(0), row.get(1), row.get(2), row.get(3), row.get(4)))
    })
    .await
}

/// The run of attempt 2 of the task, if there is one.
async fn second_attempt(store: &Store, task: TaskId) -> Option<Uuid> {
    shared(store, async |transaction| {
        Ok(transaction
            .query_opt(
                "SELECT run_id FROM work.runs WHERE task_id = $1 AND attempt = 2",
                &[&task.0],
            )
            .await?
            .map(|row| row.get(0)))
    })
    .await
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

#[tokio::test]
async fn a_poll_stores_the_facts_and_appends_a_machine_event_only_when_they_change() {
    let database = support::database("runner_facts");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let (id, token) = machine(&store, "box").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let runner = Runner {
        client: reqwest::Client::new(),
        base: format!("{}/runner", core.agents.strip_suffix("/agents").unwrap()),
        token,
    };
    let mut changed = facts();
    changed["steady"] = json!(false);
    changed["gpus"] = json!([{"index": 0, "memory": 24000}]);

    for (sent, appended) in [(facts(), 1), (facts(), 0), (changed, 1)] {
        let cursor = store.last_event().await.unwrap();
        runner.poll_with(0, &[], &sent).await;
        let stored: Value = shared(&store, async |transaction| {
            let sql = "SELECT facts FROM work.machines WHERE machine_id = $1";
            Ok(transaction.query_one(sql, &[&id.0]).await?.get(0))
        })
        .await;
        assert_eq!(stored, sent);
        let events = store.events_after(cursor).await.unwrap();
        let events: Vec<_> = events
            .iter()
            .map(|event| (event.source.as_str(), event.kind.as_str(), event.id.clone()))
            .collect();
        assert_eq!(
            events,
            vec![("work", "machine", id.0.to_string()); appended]
        );
    }
}

#[tokio::test]
async fn a_poll_without_permissions_or_gpus_is_accepted_and_stores_none() {
    let database = support::database("runner_facts_none");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let (id, token) = machine(&store, "box").await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let runner = Runner {
        client: reqwest::Client::new(),
        base: format!("{}/runner", core.agents.strip_suffix("/agents").unwrap()),
        token,
    };
    let mut sent = facts();
    for absent in ["permissions", "gpus", "gpu_slots"] {
        sent.as_object_mut().unwrap().remove(absent);
    }

    runner.poll_with(0, &[], &sent).await;
    let stored: Value = shared(&store, async |transaction| {
        let sql = "SELECT facts FROM work.machines WHERE machine_id = $1";
        Ok(transaction.query_one(sql, &[&id.0]).await?.get(0))
    })
    .await;
    assert_eq!(stored["permissions"], json!([]));
    assert_eq!(
        (&stored["gpus"], &stored["gpu_slots"]),
        (&json!([]), &json!(1))
    );
}

#[tokio::test]
async fn one_of_two_racing_machines_holds_the_run_and_a_lost_holder_changes_nothing() {
    let database = support::database("runner_claim");
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    let (_, task, _) = queued_task(&store, TaskKind::Other { doer: None }, "ship it").await;
    let (first_machine, first_token) = machine(&store, "first").await;
    let (second_machine, second_token) = machine(&store, "second").await;
    defer_job_routines(&store).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE, "--hold", "0"]);
    let base = format!("{}/runner", core.agents.strip_suffix("/agents").unwrap());
    let client = reqwest::Client::new();
    let runner = |token: &str| Runner {
        client: client.clone(),
        base: base.clone(),
        token: token.to_owned(),
    };
    let (first, second) = (runner(&first_token), runner(&second_token));

    // A machine's first poll stores its facts and appends a machine event; both are in before the race.
    first.poll(0, &[]).await;
    second.poll(0, &[]).await;
    let cursor = store.last_event().await.unwrap();
    let (a, b) = tokio::join!(first.poll(1, &[]), second.poll(1, &[]));
    assert_eq!(a["lease"].as_f64(), Some(2.0));
    assert_ne!(a["run"].is_null(), b["run"].is_null(), "{a} {b}");
    let (holder, holder_machine, won, loser, lost) = if a["run"].is_null() {
        (&second, second_machine, &b, &first, &a)
    } else {
        (&first, first_machine, &a, &second, &b)
    };
    assert_eq!(
        (lost["run"].clone(), lost["stop"].clone()),
        (Value::Null, json!([]))
    );
    let given = &won["run"];
    assert_eq!(text(&given["task"]), task.0.to_string());
    assert_eq!(given["tool"], "claude");
    assert!(
        text(&given["brief"]).starts_with("ship it\n\nRules of this run:\n"),
        "{}",
        given["brief"]
    );
    assert_eq!(
        (given["repo"].clone(), given["base"].clone()),
        (Value::Null, Value::Null)
    );
    let (first_run, first_claim) = (text(&given["run"]), text(&given["claim"]));
    let first_id: Uuid = first_run.parse().unwrap();
    let (state, _, on, lease_until, _) = run(&store, first_id).await;
    assert_eq!((state.as_str(), on), ("running", Some(holder_machine.0)));
    let events = store.events_after(cursor).await.unwrap();
    let events: Vec<_> = events
        .iter()
        .map(|event| {
            (
                event.source.as_str(),
                event.kind.as_str(),
                event.id.as_str(),
            )
        })
        .collect();
    assert_eq!(events, [("work", "run", first_run)]);

    // A claim that never held the run ends nothing.
    let before = snapshot(&store).await;
    let never_held = Uuid::new_v4().to_string();
    assert_eq!(
        loser.end(first_run, &never_held, "not mine").await,
        StatusCode::CONFLICT
    );
    assert_eq!(snapshot(&store).await, before);

    // The holder's heartbeat renews its lease.
    let beat = holder.poll(0, &[(first_run, first_claim)]).await;
    assert_eq!(
        (beat["run"].clone(), beat["stop"].clone()),
        (Value::Null, json!([]))
    );
    let (_, _, _, renewed, _) = run(&store, first_id).await;
    assert!(renewed > lease_until, "{renewed:?} after {lease_until:?}");

    // The holder goes silent; once its hold is over, the other machine's poll takes the run.
    let deadline = Instant::now() + Duration::from_secs(30);
    let taken = loop {
        let taken = loser.poll(1, &[]).await;
        if !taken["run"].is_null() {
            break taken;
        }
        assert!(Instant::now() < deadline, "the run is not taken");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let (state, cause, _, _, _) = run(&store, first_id).await;
    assert_eq!((state.as_str(), cause.as_str()), ("rejected", "lost"));
    let given = &taken["run"];
    let next = second_attempt(&store, task).await.unwrap();
    assert_eq!(text(&given["run"]), next.to_string());
    assert_eq!(text(&given["task"]), task.0.to_string());
    let (next_run, next_claim) = (text(&given["run"]), text(&given["claim"]));

    // The lost holder's late report and poll change nothing.
    let before = snapshot(&store).await;
    assert_eq!(
        holder.end(first_run, first_claim, "late").await,
        StatusCode::CONFLICT
    );
    assert_eq!(snapshot(&store).await, before);
    let late = holder.poll(0, &[(first_run, first_claim)]).await;
    assert_eq!(late["stop"], json!([first_run]));

    assert_eq!(
        loser.end(next_run, next_claim, "shipped").await,
        StatusCode::NO_CONTENT
    );
    // The run result is not a RESULT.md the core can read, so it verifies the run as unverified at once.
    let (cause, _, run_result, _) = reaches(&store, RunId(next), "unverified").await;
    assert_eq!(
        (cause.as_str(), run_result.as_deref()),
        (format!("exit{UNREAD}").as_str(), Some("shipped"))
    );
}

/// The run's end as (cause, exit_code, run_result, head), once it is in `state`.
async fn reaches(
    store: &Store,
    run: RunId,
    state: &str,
) -> (String, Option<i32>, Option<String>, Option<String>) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let row = shared(store, async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT state, cause, exit_code, result, head FROM work.runs WHERE run_id = $1",
                    &[&run.0],
                )
                .await?)
        })
        .await;
        let now: String = row.get(0);
        if now == state {
            return (row.get(1), row.get(2), row.get(3), row.get(4));
        }
        assert!(Instant::now() < deadline, "the run is still {now}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// What `probe` finds, once it finds something.
async fn eventually<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "not found in time");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// The process the tool's brief wrote to tool.pid in its task folder.
async fn tool_pid(task_folder: &Path) -> Pid {
    let pid = eventually(|| {
        fs::read_to_string(task_folder.join("tool.pid"))
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    })
    .await;
    Pid::from_raw(pid.trim().parse().unwrap()).unwrap()
}

/// A store with alpha, and a core with the short lease.
async fn core_and_store(name: &str) -> (support::Database, Store, Magpie) {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    (database, store, Magpie::start(Vec::new()))
}

/// The first attempt commits first.txt and hangs; an attempt that finds first.txt commits second.txt and exits.
const RESUMED: &str = "if [ -f first.txt ]; then
  echo second > second.txt; git add second.txt; git commit -qm second
else
  echo $$ > ../tool.pid; echo first > first.txt; git add first.txt; git commit -qm first; sleep 20
fi
";

#[tokio::test]
async fn a_lost_machine_s_next_attempt_starts_from_the_branch_it_pushed() {
    let (database, store, magpie) = core_and_store("runner_lost").await;
    let scratch = Scratch::new("lost");
    let origin = lina_runner::origin(&scratch.0);
    let code = TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let (_, task, first) = queued_task(&store, code, RESUMED).await;
    let (_, first_token) = machine(&store, "first").await;
    let (_, second_token) = machine(&store, "second").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE, "--hold", "0"]);
    let bin = lina_runner::stand_in(&scratch.0);
    let start = |folder: &str, token: &str| {
        lina_runner::Runner::start(
            &scratch.0.join(folder),
            &core,
            token,
            1,
            &bin,
            &["--push-every", "1"],
        )
    };

    let holder = start("first", &first_token);
    let branch = format!("lina/{}", task.0);
    let pushed = eventually(|| lina_runner::tip(&origin, &branch)).await;
    // The machine is lost: its runner stops polling, and its tool is gone with it.
    let tool = tool_pid(&scratch.0.join(format!("first/tasks/{}", task.0))).await;
    drop(holder);
    kill_process_group(tool, Signal::KILL).unwrap();

    // The other machine's polls take the run once its hold is over.
    let _taker = start("second", &second_token);
    let deadline = Instant::now() + Duration::from_secs(30);
    let next = loop {
        if let Some(next) = second_attempt(&store, task).await {
            break RunId(next);
        }
        assert!(Instant::now() < deadline, "the run is not taken");
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let (state, cause, _, _, _) = run(&store, first.0).await;
    assert_eq!((state.as_str(), cause.as_str()), ("rejected", "lost"));

    let (cause, exit_code, _, head) = reaches(&store, next, "checking").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
    let head = head.unwrap();
    assert_eq!(lina_runner::tip(&origin, &branch).as_ref(), Some(&head));
    assert_eq!(git(&origin, &["rev-parse", &format!("{head}^")]), pushed);
}

#[tokio::test]
async fn a_code_task_starts_from_its_base_and_its_next_run_continues_in_its_folder() {
    let (database, store, magpie) = core_and_store("runner_code").await;
    let scratch = Scratch::new("code");
    let origin = lina_runner::origin(&scratch.0);
    let repo = origin.to_str().unwrap().to_owned();
    let based =
        "printf 'the run result' > RESULT.md; echo two > two.txt; git add -A; git commit -qm two";
    let on_feature = TaskKind::Code {
        repo: repo.clone(),
        base: Some("feature".to_owned()),
    };
    let (_, based_task, based_run) = queued_task(&store, on_feature, based).await;
    // The run result arrives without the NUL the store's text cannot hold.
    let failing = "echo left > left.txt; printf 'fai\\000led' > RESULT.md; exit 3";
    let on_main = TaskKind::Code { repo, base: None };
    let (_, failing_task, failing_run) = queued_task(&store, on_main, failing).await;
    let (_, token) = machine(&store, "only").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = lina_runner::Runner::start(&folder, &core, &token, 2, &bin, &[]);

    let (cause, exit_code, run_result, head) = reaches(&store, based_run, "checking").await;
    assert_eq!(
        (cause.as_str(), exit_code, run_result.as_deref()),
        ("exit", Some(0), Some("the run result"))
    );
    let head = head.unwrap();
    let branch = format!("lina/{}", based_task.0);
    assert_eq!(lina_runner::tip(&origin, &branch).as_ref(), Some(&head));
    assert_eq!(
        Some(git(&origin, &["rev-parse", &format!("{head}^")])),
        lina_runner::tip(&origin, "feature")
    );
    let files = git(&origin, &["ls-tree", "-r", "--name-only", &head]);
    assert_eq!(
        files.lines().collect::<Vec<_>>(),
        ["README.md", "feature.txt", "two.txt"]
    );
    let task_folder = folder.join("tasks").join(based_task.0.to_string());
    let mut entries: Vec<String> = fs::read_dir(&task_folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    entries.sort();
    assert_eq!(entries, ["brief.md", "log.txt", "work"]);
    let given = fs::read_to_string(task_folder.join("brief.md")).unwrap();
    assert!(
        given.starts_with(&format!("{based}\n\nRules of this run:\n")),
        "{given}"
    );

    let (cause, exit_code, run_result, head) = reaches(&store, failing_run, "checking").await;
    assert_eq!(
        (cause.as_str(), exit_code, run_result.as_deref(), head),
        ("exit", Some(3), Some("failed"), None)
    );

    // The task's next run on this machine finds what the last one left in work/, but not its run result.
    let continued = "test -f left.txt; test ! -f RESULT.md; printf continued > RESULT.md";
    let next = shared(&store, async |transaction| {
        let rejected = Check::Rejected("it exited with 3");
        assert!(work::run_check(transaction, failing_run, rejected).await?);
        let new = NewRun {
            brief: continued,
            started_by: StartedBy::Agent,
            tool: None,
        };
        Ok(work::run_queue(transaction, failing_task, new)
            .await?
            .unwrap())
    })
    .await;
    let (cause, exit_code, run_result, _) = reaches(&store, next, "checking").await;
    assert_eq!(
        (cause.as_str(), exit_code, run_result.as_deref()),
        ("exit", Some(0), Some("continued"))
    );
    let log = fs::read_to_string(folder.join(format!("tasks/{}/log.txt", failing_task.0))).unwrap();
    let starts: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("args: "))
        .collect();
    assert_eq!(
        starts,
        [
            "args: -p --permission-mode acceptEdits --allowedTools WebSearch,WebFetch --safe-mode --settings {\"ultracode\":false} --input-format stream-json --output-format stream-json --verbose",
            "args: -p --permission-mode acceptEdits --allowedTools WebSearch,WebFetch --safe-mode --settings {\"ultracode\":false} --continue --input-format stream-json --output-format stream-json --verbose"
        ]
    );
}

#[tokio::test]
async fn a_run_past_its_wall_time_times_out_and_a_stopped_run_ends_its_tool() {
    let (database, store, magpie) = core_and_store("runner_stop").await;
    let scratch = Scratch::new("stop");
    let (_, timed_token) = machine(&store, "timed").await;
    let (_, stopped_token) = machine(&store, "stopped").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let other = || TaskKind::Other { doer: None };

    let (_, timed_task, timed) = queued_task(&store, other(), "sleep 20").await;
    let timed_runner = lina_runner::Runner::start(
        &scratch.0.join("timed"),
        &core,
        &timed_token,
        1,
        &bin,
        &["--wall", "1"],
    );
    // The core verifies an ended run of this kind at once; with no RESULT.md it is unverified, its end's cause kept.
    let ending = reaches(&store, timed, "unverified").await;
    assert_eq!(
        ending,
        (format!("timeout: {CLAUDE_SAID}{UNREAD}"), None, None, None)
    );
    let work = scratch.0.join(format!("timed/tasks/{}/work", timed_task.0));
    assert!(work.is_dir() && !work.join(".git").exists());
    drop(timed_runner);

    let (goal, stopped_task, stopped) =
        queued_task(&store, other(), "echo $$ > ../tool.pid; sleep 20").await;
    let _runner = lina_runner::Runner::start(
        &scratch.0.join("stopped"),
        &core,
        &stopped_token,
        1,
        &bin,
        &[],
    );
    let tool = tool_pid(&scratch.0.join(format!("stopped/tasks/{}", stopped_task.0))).await;
    let stop = async |transaction: &Transaction<'_>| work::goal_stop(transaction, goal, "no").await;
    assert!(shared(&store, stop).await);
    let stopping = Instant::now();
    eventually(|| test_kill_process(tool).is_err().then_some(())).await;
    assert!(stopping.elapsed() < Duration::from_secs(10));
    // Polls go on, and the run stays cancelled: a stopped run is not reported.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (state, _, _, _, _) = run(&store, stopped.0).await;
    assert_eq!(state, "cancelled");
}

/// Commits, then hangs. The push stalls in the repository it is sent to, not in a hook the checkout planted.
const STALLED_PUSH: &str = "echo $$ > ../tool.pid
echo a > a.txt; git add a.txt; git commit -qm a; sleep 20
";

#[tokio::test]
async fn a_push_that_stalls_does_not_hold_back_the_stop() {
    let (database, store, magpie) = core_and_store("runner_stalled_push").await;
    let scratch = Scratch::new("stalled");
    let origin = lina_runner::origin(&scratch.0);
    let code = TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let (goal, task, run_id) = queued_task(&store, code, STALLED_PUSH).await;
    let (_, token) = machine(&store, "stalled").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner = lina_runner::Runner::start(
        &scratch.0.join("machine"),
        &core,
        &token,
        1,
        &bin,
        &["--push-every", "1"],
    );
    let folder = scratch.0.join(format!("machine/tasks/{}", task.0));
    // The repository's own hook stalls the push. A hook in the checkout is not run.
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
    let tool = tool_pid(&folder).await;
    let hook = eventually(|| {
        fs::read_to_string(folder.join("hook.pid"))
            .ok()
            .filter(|pid| pid.ends_with('\n'))
    })
    .await;
    let hook = Pid::from_raw(hook.trim().parse().unwrap()).unwrap();

    let stop = async |transaction: &Transaction<'_>| work::goal_stop(transaction, goal, "no").await;
    assert!(shared(&store, stop).await);
    let stopping = Instant::now();
    eventually(|| test_kill_process(tool).is_err().then_some(())).await;
    // The push that was under way ends with what it started.
    eventually(|| test_kill_process(hook).is_err().then_some(())).await;
    assert!(stopping.elapsed() < Duration::from_secs(10));
    let (state, _, _, _, _) = run(&store, run_id.0).await;
    assert_eq!(state, "cancelled");
}

/// Leaves a process running and exits.
const LEFT_RUNNING: &str = "sleep 20 &
echo $! > ../tool.pid
";

#[tokio::test]
async fn a_slow_end_report_holds_back_no_poll_and_an_ended_tool_leaves_nothing_running() {
    let (database, store, magpie) = core_and_store("runner_slow_report").await;
    let scratch = Scratch::new("slow");
    let other = TaskKind::Other { doer: None };
    let (_, task, run_id) = queued_task(&store, other, LEFT_RUNNING).await;
    let (_, token) = machine(&store, "slow").await;
    // A longer lease than the other tests': this one asserts that no lease runs out.
    let core = Core::start_with_args(&database, &magpie, &["--lease", "4"]);
    let gate = lina_runner::Gate::start(&core).await;
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner =
        lina_runner::Runner::start_at(&scratch.0.join("machine"), &gate.base, &token, 1, &bin, &[]);
    let left = tool_pid(&scratch.0.join(format!("machine/tasks/{}", task.0))).await;
    gate.waiting().await;
    let ended = Instant::now();
    eventually(|| test_kill_process(left).is_err().then_some(())).await;
    assert!(ended.elapsed() < Duration::from_secs(5));

    // The report waits past the lease and a tick of the core. The polls go on beside it, so the run is not lost.
    tokio::time::sleep(Duration::from_secs(16)).await;
    let (state, _, _, _, _) = run(&store, run_id.0).await;
    assert_eq!(state, "running");
    assert_eq!(second_attempt(&store, task).await, None);

    gate.open();
    let (cause, exit_code, _, _) = reaches(&store, run_id, "unverified").await;
    assert_eq!(
        (cause, exit_code),
        (format!("exit 0: done{UNREAD}"), Some(0))
    );
}

/// Names itself, then stays in one command long enough for several polls, then writes a file and a RESULT.md for it.
const BUSY: &str = "echo $$ > ../tool.pid
sleep 8
echo notes > notes.md
printf 'result: done\\nstands: It is written.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nSee the file.\\n' > RESULT.md
";

#[tokio::test]
async fn a_note_to_a_running_run_reaches_its_tool_without_stopping_it() {
    let (database, store, magpie) = core_and_store("runner_note").await;
    let scratch = Scratch::new("note");
    let (_, task, run_id) = queued_task(&store, TaskKind::Other { doer: None }, BUSY).await;
    let (_, token) = machine(&store, "noted").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner =
        lina_runner::Runner::start(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);
    let folder = scratch.0.join(format!("machine/tasks/{}", task.0));
    let tool = tool_pid(&folder).await;
    let claim = async || -> Option<Uuid> {
        shared(&store, async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT claim FROM work.runs WHERE run_id = $1",
                    &[&run_id.0],
                )
                .await?
                .get(0))
        })
        .await
    };
    let held = claim().await;
    assert!(held.is_some());

    let noted = shared(&store, async |transaction| {
        work::run_note(transaction, run_id, "Use the new list.").await
    })
    .await;
    assert_eq!(noted, Noted::Left);

    let notes = eventually(|| {
        fs::read_to_string(folder.join("notes.txt"))
            .ok()
            .filter(|notes| notes.ends_with('\n'))
    })
    .await;
    assert_eq!(notes, "Use the new list.\n");
    // The note came while the tool's one command was still under way, and the run is held as before.
    assert!(test_kill_process(tool).is_ok());
    assert!(!folder.join("work/RESULT.md").exists());
    assert_eq!(claim().await, held);

    // The command ran to its end: a cut one would have ended the script before its RESULT.md.
    let (cause, exit_code, _, _) = reaches(&store, run_id, "proven").await;
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
    assert_eq!(
        fs::read_to_string(folder.join("notes.txt")).unwrap(),
        "Use the new list.\n"
    );
    let rows: (i64, i64) = shared(&store, async |transaction| {
        let row = transaction
            .query_one(
                "SELECT count(*), count(handed_at) FROM work.run_notes WHERE run_id = $1",
                &[&run_id.0],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    })
    .await;
    assert_eq!(rows, (1, 1), "the note is stored once and was handed");
}

/// Writes two files, one in a folder, and a RESULT.md that names both.
const WITH_FILES: &str = "mkdir out; echo notes > notes.md; echo '1,2' > out/data.csv
printf 'result: done\\nstands: It is written.\\nnext: Read the notes.\\nartifacts: notes.md, out/data.csv\\n\\nSee the files.\\n' > RESULT.md
";

#[tokio::test]
async fn a_runner_uploads_the_files_its_run_result_names_before_the_end_report() {
    let (database, store, magpie) = core_and_store("runner_artifacts").await;
    let scratch = Scratch::new("artifacts");
    let (_, task, run_id) = queued_task(&store, TaskKind::Other { doer: None }, WITH_FILES).await;
    let (_, token) = machine(&store, "uploader").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner =
        lina_runner::Runner::start(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);

    // The run is proven only when both files reached the core before its end report.
    reaches(&store, run_id, "proven").await;
    let work = scratch.0.join(format!("machine/tasks/{}/work", task.0));
    for name in ["notes.md", "out/data.csv"] {
        let bytes = fs::read(work.join(name)).unwrap();
        let stored = shared(&store, async |transaction| {
            work::artifact(transaction, run_id, name).await
        })
        .await
        .unwrap();
        let sha256 = lina_core::artifacts::sha256(&bytes).to_vec();
        assert_eq!(
            (stored.sha256, stored.bytes),
            (sha256, i64::try_from(bytes.len()).unwrap())
        );
    }
}

const RESUMED_FILE: &str = "\
if test -f notes.md; then
  printf 'fresh\\n' > notes.md
  printf 'result: done\\nstands: The file is current.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nFresh.\\n' > RESULT.md
  exit 0
fi
printf 'stale\\n' > notes.md
printf 'result: done\\nstands: Stopped at the limit.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nStale.\\n' > RESULT.md
echo 'usage limit reached. Your limit resets at 2020-01-01T00:00:00Z'
exit 1
";

const RESUMED_FILE_GONE: &str = "\
if test -f notes.md; then
  rm -f notes.md
  printf 'result: done\\nstands: The file is gone.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nGone.\\n' > RESULT.md
  exit 0
fi
printf 'stale\\n' > notes.md
printf 'result: done\\nstands: Stopped at the limit.\\nnext: Read the notes.\\nartifacts: notes.md\\n\\nStale.\\n' > RESULT.md
echo 'usage limit reached. Your limit resets at 2020-01-01T00:00:00Z'
exit 1
";

async fn resumed(
    name: &str,
    brief: &str,
    state: &str,
) -> (
    support::Database,
    Store,
    RunId,
    (String, Option<i32>, Option<String>, Option<String>),
) {
    let (database, store, magpie) = core_and_store(name).await;
    let scratch = Scratch::new(name);
    let (_, _, run_id) = queued_task(&store, TaskKind::Other { doer: None }, brief).await;
    let (_, token) = machine(&store, name).await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner =
        lina_runner::Runner::start(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);
    let ended = reaches(&store, run_id, state).await;
    let attempt: i32 = shared(&store, async |transaction| {
        Ok(transaction
            .query_one(
                "SELECT attempt FROM work.runs WHERE run_id = $1",
                &[&run_id.0],
            )
            .await?
            .get(0))
    })
    .await;
    assert_eq!(attempt, 1, "a usage limit resumes the same run");
    (database, store, run_id, ended)
}

#[tokio::test]
async fn a_run_resumed_after_a_usage_limit_is_not_proved_by_a_file_from_before_it() {
    let (_database, _store, _run, ended) =
        resumed("runner_limit_stale", RESUMED_FILE_GONE, "rejected").await;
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
    let (_database, store, run_id, ended) =
        resumed("runner_limit_fresh", RESUMED_FILE, "proven").await;
    assert_eq!((ended.0.as_str(), ended.1), ("exit", Some(0)));
    assert_eq!(
        ended.2.as_deref(),
        Some(
            "result: done\nstands: The file is current.\nnext: Read the notes.\nartifacts: notes.md\n\nFresh.\n"
        )
    );
    let stored = shared(&store, async |transaction| {
        work::artifact(transaction, run_id, "notes.md").await
    })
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
async fn a_core_that_was_down_past_the_lease_loses_no_run_whose_runner_polls_again() {
    let (database, store, magpie) = core_and_store("runner_core_down").await;
    let other = TaskKind::Other { doer: None };
    let (_, task, run_id) = queued_task(&store, other, "go").await;
    let (_, token) = machine(&store, "patient").await;
    let (_, other_token) = machine(&store, "eager").await;
    let scripted = |core: &Core, token: &str| Runner {
        client: reqwest::Client::new(),
        base: format!("{}/api/lina/runner", lina_runner::base(core)),
        token: token.to_owned(),
    };
    let args = ["--lease", "4", "--hold", "0"];
    let core = Core::start_with_args(&database, &magpie, &args);
    let given = scripted(&core, &token).poll(1, &[]).await;
    let (run_text, claim) = (text(&given["run"]["run"]), text(&given["run"]["claim"]));
    assert_eq!(run_text, run_id.0.to_string());

    // Past the lease and then the hold, which is the 4 seconds the run had been running.
    drop(core);
    tokio::time::sleep(Duration::from_secs(9)).await;
    let core = Core::start_with_args(&database, &magpie, &args);
    // Long enough for a tick at the start to have run, well inside the lease.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let eager = scripted(&core, &other_token).poll(1, &[]).await;
    assert_eq!(eager["run"], Value::Null);
    let answer = scripted(&core, &token).poll(0, &[(run_text, claim)]).await;
    assert_eq!(answer["stop"], json!([]));
    let (state, _, _, _, _) = run(&store, run_id.0).await;
    assert_eq!(state, "running");
    assert_eq!(second_attempt(&store, task).await, None);
}

/// Commits one more file than the checkout holds.
const ONE_MORE: &str = "n=$(ls f*.txt 2>/dev/null | wc -l | tr -d ' ')
echo $n > f$n.txt; git add f$n.txt; git commit -qm f$n
";

#[tokio::test]
async fn a_machine_that_gets_a_task_back_starts_from_what_another_machine_pushed() {
    let (database, store, magpie) = core_and_store("runner_back").await;
    let scratch = Scratch::new("back");
    let origin = lina_runner::origin(&scratch.0);
    let code = TaskKind::Code {
        repo: origin.to_str().unwrap().to_owned(),
        base: None,
    };
    let (_, task, first) = queued_task(&store, code, ONE_MORE).await;
    let (_, here_token) = machine(&store, "here").await;
    let (_, there_token) = machine(&store, "there").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let start = |folder: &str, token: &str| {
        lina_runner::Runner::start(&scratch.0.join(folder), &core, token, 1, &bin, &[])
    };
    let again = async |run: RunId| {
        shared(&store, async |transaction| {
            assert!(work::run_check(transaction, run, Check::Rejected("once more")).await?);
            let new = NewRun {
                brief: ONE_MORE,
                started_by: StartedBy::Agent,
                tool: None,
            };
            Ok(work::run_queue(transaction, task, new).await?.unwrap())
        })
        .await
    };
    // A run that ends otherwise shows its log.txt, which says whether its set-up failed or its tool was ended: the
    // scratch folder that holds it is gone once the test fails.
    let pushed = async |run: RunId, folder: &str| {
        let (cause, exit_code, _, head) = reaches(&store, run, "checking").await;
        let log = scratch
            .0
            .join(folder)
            .join("tasks")
            .join(task.0.to_string())
            .join("log.txt");
        assert_eq!(
            (cause.as_str(), exit_code),
            ("exit", Some(0)),
            "log.txt of the run:\n{}",
            fs::read_to_string(log).unwrap_or_default()
        );
        head.unwrap()
    };

    let here = start("here", &here_token);
    let first_head = pushed(first, "here").await;
    drop(here);
    let second = again(first).await;
    let there = start("there", &there_token);
    let second_head = pushed(second, "there").await;
    drop(there);
    let third = again(second).await;
    // The folder of the first run is one commit behind origin now.
    let _here = start("here", &here_token);
    let third_head = pushed(third, "here").await;

    let parent = |head: &str| git(&origin, &["rev-parse", &format!("{head}^")]);
    assert_eq!(parent(&second_head), first_head);
    assert_eq!(parent(&third_head), second_head);
    let branch = format!("lina/{}", task.0);
    assert_eq!(lina_runner::tip(&origin, &branch), Some(third_head));
}

/// Aside's stand-in. The brief is the argument after `exec`. `--version` and `update` succeed, so its proof can pass.
const ASIDE: &str = "#!/bin/sh\n[ \"$1\" = --version ] && { echo 1; exit 0; }\n[ \"$1\" = update ] && exit 0\nbrief=$2\nexec /bin/sh -ec \"${brief%%Rules of this run:*}\"\n";

#[tokio::test]
async fn a_user_instruction_does_not_reach_the_run_and_a_tool_with_no_switch_is_named() {
    let (database, store, magpie) = core_and_store("runner_user_setup").await;
    let scratch = Scratch::new("user-setup");
    let bin = lina_runner::stand_in(&scratch.0);
    lina_runner::install(&bin, "aside", ASIDE);
    let home = scratch.0.join("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".claude/CLAUDE.md"), "brindle\n").unwrap();

    // Without the switch the stand-in writes the marker the user file names, so a run that lacks it is the switch.
    let bare = scratch.0.join("bare");
    fs::create_dir_all(&bare).unwrap();
    let mut child = std::process::Command::new(bin.join("claude"))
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

    let (_, _, run) = queued_task(
        &store,
        TaskKind::Other { doer: None },
        "printf done > RESULT.md",
    )
    .await;
    // The run is claude's, so only that start can put the user file's marker in the result.
    shared(&store, async |transaction| {
        transaction
            .execute(
                "UPDATE work.runs SET tool = 'claude' WHERE run_id = $1",
                &[&run.0],
            )
            .await?;
        Ok(())
    })
    .await;
    let (_, token) = machine(&store, "only").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let folder = scratch.0.join("machine");
    let runner_home = lina_runner::home(&folder);
    fs::create_dir_all(runner_home.join(".claude")).unwrap();
    fs::write(runner_home.join(".claude/CLAUDE.md"), "brindle\n").unwrap();
    let _runner = lina_runner::Runner::start(&folder, &core, &token, 1, &bin, &[]);

    let (cause, exit_code, run_result, _) = reaches(&store, run, "unverified").await;
    assert_eq!(
        (cause.as_str(), exit_code, run_result.as_deref()),
        (
            format!("exit 0: done{UNREAD}").as_str(),
            Some(0),
            Some("done")
        )
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    let named = loop {
        let setup = shared(&store, async |transaction| {
            let machines = work::machines(transaction).await?;
            Ok(machines
                .into_iter()
                .find(|machine| machine.name == "only")
                .unwrap()
                .user_setup)
        })
        .await;
        if setup.iter().any(|tool| tool == "aside") {
            break setup;
        }
        assert!(
            Instant::now() < deadline,
            "aside is not named in the machine's facts: {setup:?}"
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(named, ["aside"]);
}

/// The stand-in commits, then leaves a pre-push hook and a `core.sshCommand` that each write a marker, points
/// origin at an ssh URL so the command would run, and hides the commit behind a graft and a replacement object.
/// The push still lands the file, and neither marker is written.
const PLANTED: &str = r#"echo planted > planted.txt
git add planted.txt
git commit -qm planted
sha=$(git rev-parse HEAD)
blob=$(git rev-parse HEAD:planted.txt)
mkdir -p .git/info
printf '%s %s\n' "$sha" aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa > .git/info/grafts
git update-ref "refs/replace/$sha" "$blob"
url=$(git remote get-url origin)
mkdir -p .git/hooks
printf '%s\n' '#!/bin/sh' 'touch ../hook-marker' > .git/hooks/pre-push
chmod +x .git/hooks/pre-push
printf '%s\n' '#!/bin/sh' 'touch ../ssh-marker' "exec git-receive-pack '$url'" > ../ssh-stand-in
chmod +x ../ssh-stand-in
git config core.sshCommand "$PWD/../ssh-stand-in"
git remote set-url origin ssh://127.0.0.1/not-a-repo
printf planted > RESULT.md
"#;

async fn planted_git_is_not_run(name: &str, unconfined: bool) {
    let (database, store, magpie) = core_and_store(name).await;
    let scratch = Scratch::new(name);
    let origin = lina_runner::origin(&scratch.0);
    let repo = origin.to_str().unwrap().to_owned();
    let (_, task, run) = queued_task(&store, TaskKind::Code { repo, base: None }, PLANTED).await;
    let (_, token) = machine(&store, name).await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let folder = scratch.0.join("machine");
    let _runner = if unconfined {
        lina_runner::Runner::start_unconfined(&folder, &core, &token, &bin)
    } else {
        lina_runner::Runner::start(&folder, &core, &token, 1, &bin, &[])
    };

    let (cause, exit_code, _, head) = reaches(&store, run, "checking").await;
    let task_folder = folder.join("tasks").join(task.0.to_string());
    let hook = task_folder.join("hook-marker");
    let ssh = task_folder.join("ssh-marker");
    assert!(
        !hook.exists() && !ssh.exists(),
        "hook {} ssh {}\n{}",
        hook.exists(),
        ssh.exists(),
        fs::read_to_string(task_folder.join("log.txt")).unwrap_or_default()
    );
    assert_eq!((cause.as_str(), exit_code), ("exit", Some(0)));
    let head = head.expect("the push did not land");
    let branch = format!("lina/{}", task.0);
    assert_eq!(lina_runner::tip(&origin, &branch).as_ref(), Some(&head));
    assert_eq!(
        git(&origin, &["show", &format!("{head}:planted.txt")]),
        "planted"
    );
    let seals: Vec<_> = fs::read_dir(&task_folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("seal-"))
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

/// Writes a notes file and a RESULT.md that names itself beside it.
const NAMING_RESULT: &str = "echo notes > notes.md
printf 'result: done\\nstands: It is written.\\nnext: Read the notes.\\nartifacts: RESULT.md, notes.md\\n\\nSee the file.\\n' > RESULT.md
";

#[tokio::test]
async fn a_run_that_names_its_result_as_an_artifact_keeps_no_artifact_of_that_name() {
    let (database, store, magpie) = core_and_store("runner_result_artifact").await;
    let scratch = Scratch::new("result-artifact");
    let (_, _, run_id) = queued_task(&store, TaskKind::Other { doer: None }, NAMING_RESULT).await;
    let (_, token) = machine(&store, "namer").await;
    let core = Core::start_with_args(&database, &magpie, &["--lease", LEASE]);
    let bin = lina_runner::stand_in(&scratch.0);
    let _runner =
        lina_runner::Runner::start(&scratch.0.join("machine"), &core, &token, 1, &bin, &[]);

    // The core rejects a result that names a file it never got, so the run says why.
    let (cause, _, _, _) = reaches(&store, run_id, "rejected").await;
    assert_eq!(cause, "exit: RESULT.md was not uploaded");
    for (name, kept) in [("notes.md", true), ("RESULT.md", false)] {
        let stored = shared(&store, async |transaction| {
            work::artifact(transaction, run_id, name).await
        })
        .await;
        assert_eq!(stored.is_some(), kept, "{name}");
    }
}
