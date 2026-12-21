//! Runs that write no activity while their node keeps the lease (lina#1194). Every check reads the thresholds on a clock
//! the test gives, so no test waits for them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::common::*;
use lina_core::goals::{EndedBy, STALL, Stall, Wait};
use reqwest::StatusCode;

const LEASE: Duration = Duration::from_secs(24 * 60 * 60);
const MIN: Duration = Duration::from_secs(60);

struct Quiet {
    db: Database,
    s: Store,
    machine: MachineId,
    token: String,
    goal: GoalId,
    task: TaskId,
    run: RunId,
    claim: Claim,
    /// The clock every threshold is read on: the time the run last wrote activity, plus the test's minutes.
    at: SystemTime,
}

impl Quiet {
    async fn new(name: &str) -> Self {
        let (db, s) = store(name).await;
        let (machine, token) = join_machine(&s, "m1", &["claude"], &[]).await;
        let (goal, _, tasks) = open_goal(
            &s,
            "alpha",
            "Fix the build",
            "Fix it.",
            &[new_task("Fix", other())],
        )
        .await;
        let claimed = claim(&s, machine, tasks[0]).await;
        let mut q = Self {
            db,
            s,
            machine,
            token,
            goal,
            task: tasks[0],
            run: claimed.run,
            claim: claimed.claim,
            at: SystemTime::now(),
        };
        q.wrote().await;
        q
    }

    /// The run writes activity now, as an append does.
    async fn wrote(&mut self) {
        let sql =
            "UPDATE goals.runs SET activity_at = now() WHERE run_id = $1 RETURNING activity_at";
        self.at = q1(&self.s, sql, &[&self.run.0]).await;
    }

    async fn sweep(&self, minutes: u32) {
        self.sweep_at(self.at + MIN * minutes).await;
    }

    async fn sweep_at(&self, now: SystemTime) {
        shared(&self.s, async |tx| goals::runs_stall(tx, now, STALL).await).await;
    }

    /// Posts activity rows as the run's node does, under the claim it holds now.
    async fn post(&self, core: &Core, rows: Value) -> StatusCode {
        http()
            .post(format!(
                "{}/api/lina/node/runs/{}/activity",
                crate::lina_node::base(core),
                self.run.0
            ))
            .bearer_auth(&self.token)
            .json(&json!({"claim": self.claim.0, "lines": rows}))
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn renew(&self) {
        let renewed = shared(&self.s, async |tx| {
            goals::run_renew(tx, self.run, self.claim, LEASE).await
        })
        .await;
        assert!(renewed);
    }

    async fn claimed_at(&self) -> SystemTime {
        let sql = "SELECT state_at FROM goals.runs WHERE run_id = $1";
        q1(&self.s, sql, &[&self.run.0]).await
    }

    async fn marks(&self) -> i64 {
        let sql = "SELECT count(*) FROM goals.decisions WHERE goal_id = $1 AND origin = 'default'
            AND data->>'kind' = 'progress_stalled'";
        q1(&self.s, sql, &[&self.goal.0]).await
    }

    async fn state(&self) -> String {
        let sql = "SELECT state FROM goals.runs WHERE run_id = $1";
        q1(&self.s, sql, &[&self.run.0]).await
    }
}

fn unix(at: SystemTime) -> i64 {
    i64::try_from(at.duration_since(UNIX_EPOCH).unwrap().as_secs()).unwrap()
}

fn at_unix(seconds: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(u64::try_from(seconds).unwrap())
}

/// A `bash` step row as the node sends it, with a declared deadline on a start when `until` is given.
fn bash(seq: i64, id: &str, phase: &str, at: i64, until: Option<i64>) -> Value {
    let mut row = json!({"seq": seq, "at": at, "kind": "step",
        "data": {"id": id, "name": "bash", "phase": phase, "intent": null, "failed": null}});
    if let Some(until) = until {
        row["data"]["command_until"] = json!(until);
    }
    row
}

async fn claim(s: &Store, machine: MachineId, task: TaskId) -> Claimed {
    shared(s, async |tx| {
        let new = NewRun {
            brief: "Fix it.",
            started_by: StartedBy::Plan,
            tool: None,
        };
        goals::run_queue(tx, task, new).await?;
        claim_started(tx, machine, &["claude".into()], LEASE).await
    })
    .await
    .expect("the queued run is claimed")
}

#[tokio::test]
async fn a_quiet_run_is_marked_once_per_quiet_spell_and_stopped_as_stalled_at_the_second_threshold()
{
    let mut q = Quiet::new("stall_thresholds").await;
    assert_eq!(
        STALL,
        Stall {
            wake: MIN * 20,
            stop: MIN * 40
        }
    );

    q.sweep(19).await;
    assert_eq!((q.marks().await, q.state().await), (0, "running".into()));
    q.sweep(21).await;
    q.sweep(25).await;
    assert_eq!(
        (q.marks().await, q.state().await),
        (1, "running".into()),
        "one mark per quiet spell"
    );

    q.wrote().await;
    q.sweep(10).await;
    assert_eq!(q.marks().await, 1, "new activity ends the spell");
    q.sweep(21).await;
    assert_eq!(q.marks().await, 2, "a new spell is marked again");

    q.sweep(41).await;
    let sql = "SELECT state || ' ' || verified_by || ' ' || failure_kind || ' ' || cause FROM goals.runs WHERE run_id = $1";
    let ended: String = q1(&q.s, sql, &[&q.run.0]).await;
    assert_eq!(
        ended,
        "rejected core stalled stalled: no activity for 41 minutes"
    );
    let renewed = shared(&q.s, async |tx| {
        goals::run_renew(tx, q.run, q.claim, LEASE).await
    })
    .await;
    assert!(!renewed, "the node finds its claim gone and stops the tool");
    let line: String = q1(
        &q.s,
        "SELECT line FROM goals.goals WHERE goal_id = $1",
        &[&q.goal.0],
    )
    .await;
    assert_eq!(line, "The worker stopped making progress.");
}

#[tokio::test]
async fn waiting_on_the_person_or_a_usage_limit_is_not_quiet() {
    let mut q = Quiet::new("stall_waits").await;

    // An open to-do on the run's task, as an approval card is, holds the clock while it is open.
    let card = NewTodo {
        task: Some(q.task),
        ..new_todo(Some(q.goal), "Send the vendor the order?")
    };
    let todo = open_todo(&q.s, "alpha", card).await;
    q.sweep(120).await;
    assert_eq!((q.marks().await, q.state().await), (0, "running".into()));
    let closed = shared(&q.s, async |tx| {
        goals::todo_close(tx, todo, None, EndedBy::Core, None).await
    })
    .await;
    assert!(closed);
    q.wrote().await;
    q.sweep(19).await;
    assert_eq!(
        q.marks().await,
        0,
        "the clock starts again once the person's to-do ends"
    );

    // A usage-limit wait leaves `running`, and the next claim starts the clock again.
    let until = SystemTime::now();
    let waits = shared(&q.s, async |tx| {
        goals::run_waits(tx, q.run, q.claim, until, Wait::Limit).await
    })
    .await;
    assert!(waits);
    q.sweep(300).await;
    assert_eq!(q.state().await, "queued");
    let again = shared(&q.s, async |tx| {
        claim_started(tx, q.machine, &["claude".into()], LEASE).await
    })
    .await
    .expect("the run is claimed again after its reset");
    assert_eq!(again.run, q.run);
    q.at = q1(
        &q.s,
        "SELECT state_at FROM goals.runs WHERE run_id = $1",
        &[&q.run.0],
    )
    .await;
    q.sweep(39).await;
    assert_eq!((q.marks().await, q.state().await), (1, "running".into()));
}

#[tokio::test]
async fn a_run_that_never_reported_activity_is_marked_nudged_quoted_and_stopped_for_every_tool() {
    let (_db, s) = store("stall_silent_tool").await;
    let tools = ["claude", "codex", "lina-engine"];
    let (machine, _) = join_machine(&s, "m1", &tools, &[]).await;
    let mut runs = Vec::new();
    for tool in tools {
        let (goal, _, tasks) = open_goal(
            &s,
            "alpha",
            &format!("Fix with {tool}"),
            "Fix it.",
            &[new_task("Fix", other())],
        )
        .await;
        let claimed = shared(&s, async |tx| {
            let new = NewRun {
                brief: "Fix it.",
                started_by: StartedBy::Plan,
                tool: Some(tool),
            };
            goals::run_queue(tx, tasks[0], new).await?;
            claim_started(tx, machine, &[tool.into()], LEASE).await
        })
        .await
        .expect("the queued run is claimed");
        let claimed_at: SystemTime = q1(
            &s,
            "SELECT state_at FROM goals.runs WHERE run_id = $1",
            &[&claimed.run.0],
        )
        .await;
        runs.push((tool, goal, tasks[0], claimed.run, claimed_at));
    }

    let marks = async |goal: GoalId| -> i64 {
        q1(
            &s,
            "SELECT count(*) FROM goals.decisions WHERE goal_id = $1 AND origin = 'default'
                AND data->>'kind' = 'progress_stalled'",
            &[&goal.0],
        )
        .await
    };
    let notes = async |run: RunId| -> i64 {
        q1(
            &s,
            "SELECT count(*) FROM goals.run_notes WHERE run_id = $1",
            &[&run.0],
        )
        .await
    };

    // All three runs share one store, so sweep every phase at the same wall clock.
    let earliest = runs.iter().map(|(_, _, _, _, at)| *at).min().unwrap();
    let latest = runs.iter().map(|(_, _, _, _, at)| *at).max().unwrap();

    shared(&s, async |tx| {
        goals::runs_stall(tx, earliest + MIN * 19, STALL).await
    })
    .await;
    for (tool, goal, _, run, _) in &runs {
        assert_eq!((marks(*goal).await, notes(*run).await), (0, 0), "{tool}");
    }

    shared(&s, async |tx| {
        goals::runs_stall(tx, latest + MIN * 21, STALL).await
    })
    .await;
    shared(&s, async |tx| {
        goals::runs_stall(tx, latest + MIN * 25, STALL).await
    })
    .await;
    for (tool, goal, task, run, _) in &runs {
        let expected_notes = i64::from(*tool != "codex");
        assert_eq!(
            (marks(*goal).await, notes(*run).await),
            (1, expected_notes),
            "{tool}: one mark and at most one nudge"
        );
        let read = shared(&s, async |tx| goals::item(tx, task.0, Duration::ZERO).await).await;
        let run_view = serde_json::to_value(read).unwrap()["task"]["runs"][0].clone();
        assert_eq!(run_view["mid_state"], "progress_stalled", "{tool}");
        assert!(
            run_view["line"]
                .as_str()
                .is_some_and(|l| l.starts_with("Stalled")),
            "{tool}: {run_view}"
        );
    }

    shared(&s, async |tx| {
        goals::runs_stall(tx, latest + MIN * 41, STALL).await
    })
    .await;
    for (tool, _, _, run, _) in &runs {
        let state: String = q1(
            &s,
            "SELECT state || ' ' || failure_kind FROM goals.runs WHERE run_id = $1",
            &[&run.0],
        )
        .await;
        assert_eq!(state, "rejected stalled", "{tool}");
    }
    let outgoing: i64 = q1(&s, "SELECT count(*) FROM public.outgoing", &[]).await;
    assert_eq!(
        outgoing, 0,
        "stall handling writes no outgoing progress message"
    );
}

#[tokio::test]
async fn a_nudge_receipt_keeps_the_quiet_clock_and_the_last_report_is_quoted_once() {
    let (db, s) = store("stall_nudge_receipt").await;
    let (machine, token) = join_machine(&s, "m1", &["lina-engine"], &[]).await;
    let (goal, conv, tasks) = open_goal(
        &s,
        "alpha",
        "Write summary",
        "Summarize.",
        &[new_task("Summarize", other())],
    )
    .await;
    let claimed = shared(&s, async |tx| {
        let new = NewRun {
            brief: "Summarize.",
            started_by: StartedBy::Plan,
            tool: Some("lina-engine"),
        };
        goals::run_queue(tx, tasks[0], new).await?;
        claim_started(tx, machine, &["lina-engine".into()], LEASE).await
    })
    .await
    .expect("the queued run is claimed");
    let m = keyed(
        (0..20)
            .map(|_| ("goal", text("I keep watching the report.")))
            .collect(),
    );
    let core = Core::start(&db, &m);
    let at = unix(SystemTime::now());
    let mut rows = vec![json!({
        "seq": 1,
        "at": at,
        "kind": "text",
        "data": {"message": "PROGRESS.md", "text": "Step 2 done: parsed all invoices."}
    })];
    for n in 2..=6 {
        rows.push(json!({
            "seq": n,
            "at": at,
            "kind": "command",
            "data": {"command": format!("check-{n}"), "exit_code": 0, "tail": []}
        }));
    }
    let posted = http()
        .post(format!(
            "{}/api/lina/node/runs/{}/activity",
            crate::lina_node::base(&core),
            claimed.run.0
        ))
        .bearer_auth(&token)
        .json(&json!({"claim": claimed.claim.0, "lines": rows}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(posted, StatusCode::NO_CONTENT);
    let last_activity: SystemTime = q1(
        &s,
        "SELECT activity_at FROM goals.runs WHERE run_id = $1",
        &[&claimed.run.0],
    )
    .await;

    shared(&s, async |tx| {
        goals::runs_stall(tx, last_activity + MIN * 21, STALL).await
    })
    .await;
    let note_id: uuid::Uuid = q1(
        &s,
        "SELECT note_id FROM goals.run_notes WHERE run_id = $1",
        &[&claimed.run.0],
    )
    .await;
    shared(&s, async |tx| {
        goals::run_notes_hand(tx, &[claimed.run.0]).await
    })
    .await;
    let receipt = json!([{
        "seq": 7,
        "at": at + 1260,
        "kind": "text",
        "data": {"message": format!("run_note:{note_id}"), "text": "taken"}
    }]);
    let status = http()
        .post(format!(
            "{}/api/lina/node/runs/{}/activity",
            crate::lina_node::base(&core),
            claimed.run.0
        ))
        .bearer_auth(&token)
        .json(&json!({"claim": claimed.claim.0, "lines": receipt}))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::NO_CONTENT);
    let after_receipt: SystemTime = q1(
        &s,
        "SELECT activity_at FROM goals.runs WHERE run_id = $1",
        &[&claimed.run.0],
    )
    .await;
    assert_eq!(
        after_receipt, last_activity,
        "a receipt is not worker progress"
    );
    let outcome: String = q1(
        &s,
        "SELECT outcome FROM goals.run_notes WHERE note_id = $1",
        &[&note_id],
    )
    .await;
    assert_eq!(outcome, "taken");
    assert_eq!(
        item(&core, tasks[0].0).await["task"]["runs"][0]["mid_state"],
        "progress_stalled"
    );
    drop(core);

    shared(&s, async |tx| {
        goals::runs_stall(tx, last_activity + MIN * 25, STALL).await
    })
    .await;
    let note_count: i64 = q1(
        &s,
        "SELECT count(*) FROM goals.run_notes WHERE run_id = $1",
        &[&claimed.run.0],
    )
    .await;
    assert_eq!(note_count, 1, "one nudge per quiet spell");

    let _drv = driver(&db, &m);
    let needle = claimed.run.0.to_string();
    let woken = || {
        asked(&m, "goal")
            .iter()
            .filter(|r| opened_with(r).contains("Step 2 done: parsed all invoices."))
            .count()
    };
    until(
        "the stalled run's last report did not wake the session",
        async || woken() == 1,
    )
    .await;
    wait_settled(&s, conv).await;
    let wake = asked(&m, "goal")
        .into_iter()
        .find(|r| opened_with(r).contains(&needle))
        .unwrap();
    let body = opened_with(&wake);
    assert_contains_all(
        &body,
        &[
            "The core nudged it once.",
            "last report",
            "Step 2 done: parsed all invoices.",
            "last activity",
            "check-6",
        ],
    );
    assert_eq!(body.matches("Step 2 done: parsed all invoices.").count(), 1);
    assert_eq!(
        q1::<i64>(
            &s,
            "SELECT count(*) FROM goals.decisions WHERE goal_id = $1 AND data->>'kind' = 'progress_stalled'",
            &[&goal.0],
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_paused_goal_skips_stall_nudge_quote_and_stop() {
    let q = Quiet::new("stall_paused_goal").await;
    exec(
        &q.s,
        "UPDATE goals.goals SET state = 'stopped' WHERE goal_id = $1",
        &[&q.goal.0],
    )
    .await;
    q.sweep(21).await;
    q.sweep(60).await;
    let notes: i64 = q1(
        &q.s,
        "SELECT count(*) FROM goals.run_notes WHERE run_id = $1",
        &[&q.run.0],
    )
    .await;
    assert_eq!(
        (q.marks().await, notes, q.state().await),
        (0, 0, "running".into())
    );
    let read = shared(&q.s, async |tx| {
        goals::item(tx, q.task.0, Duration::ZERO).await
    })
    .await;
    assert_eq!(
        serde_json::to_value(read).unwrap()["task"]["runs"][0]["mid_state"],
        Value::Null
    );
}

#[tokio::test]
async fn the_first_stall_wakes_the_goal_session_once_with_the_run_s_last_activity() {
    let (db, s) = store("stall_wake").await;
    let (machine, _) = join_machine(&s, "m1", &["claude"], &[]).await;
    let (goal, conv, tasks) = open_goal(
        &s,
        "alpha",
        "Fix the build",
        "Fix it.",
        &[new_task("Fix", other())],
    )
    .await;
    let m = keyed(
        (0..20)
            .map(|_| ("goal", text("I keep watching the run.")))
            .collect(),
    );
    let _core = driver(&db, &m);
    wait_runs(&s, tasks[0], 1).await;
    let claimed = shared(&s, async |tx| {
        claim_started(tx, machine, &["claude".into()], LEASE).await
    })
    .await
    .expect("the driver's run is claimed");
    let rows = json!([
        {"seq": 1, "kind": "step", "data": {"id": "c1", "name": "bash", "phase": "start", "intent": "Run the tests", "failed": null}},
        {"seq": 2, "kind": "step", "data": {"id": "c1", "name": "bash", "phase": "end", "intent": null, "failed": true}},
        {"seq": 3, "kind": "command", "data": {"command": "make test", "exit_code": 2, "tail": ["parser.c:12: undefined symbol"]}},
    ]);
    let sql = "INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
        SELECT $1, seq, kind, data, now() FROM jsonb_to_recordset($2) AS r(seq bigint, kind text, data jsonb)";
    exec(&s, sql, &[&claimed.run.0, &rows]).await;
    let at: SystemTime = q1(
        &s,
        "UPDATE goals.runs SET activity_at = now() WHERE run_id = $1 RETURNING activity_at",
        &[&claimed.run.0],
    )
    .await;
    wait_settled(&s, conv).await;

    let sweep = async |minutes: u32| {
        let now = at + MIN * minutes;
        shared(&s, async |tx| goals::runs_stall(tx, now, STALL).await).await;
    };
    let woken = || {
        asked(&m, "goal")
            .iter()
            .filter(|r| opened_with(r).contains("wrote no activity for 21 minutes"))
            .count()
    };
    sweep(21).await;
    until(
        "the stalled run did not wake its goal session",
        async || woken() == 1,
    )
    .await;
    let wake = asked(&m, "goal")
        .into_iter()
        .find(|r| opened_with(r).contains("wrote no activity for 21 minutes"))
        .unwrap();
    assert_contains_all(
        &opened_with(&wake),
        &[
            &claimed.run.0.to_string(),
            "make test",
            "parser.c:12: undefined symbol",
            "40 minutes",
            "evidence only",
        ],
    );
    wait_settled(&s, conv).await;

    sweep(25).await;
    sweep(30).await;
    // Past one driver tick, so a pass that would wake the session again has run.
    tokio::time::sleep(Duration::from_secs(11)).await;
    wait_settled(&s, conv).await;
    assert_eq!(woken(), 1, "the same stall wakes the session once");
    let marks: i64 = q1(&s, "SELECT count(*) FROM goals.decisions WHERE goal_id = $1 AND data->>'kind' = 'progress_stalled'", &[&goal.0]).await;
    assert_eq!(marks, 1);
}

/// The words of the message that opened the request's turn.
fn opened_with(req: &Request) -> String {
    messages(req)
        .into_iter()
        .rev()
        .find(|m| m["role"] == "user")
        .map(|m| content(&m))
        .unwrap_or_default()
}

#[tokio::test]
async fn a_declared_command_holds_the_clock_until_its_deadline_and_no_replay_moves_it() {
    let mut q = Quiet::new("stall_command_deadline").await;
    let m = keyed(Vec::new());
    let core = Core::start(&q.db, &m);
    let at = unix(SystemTime::now());
    let until = at + 90 * 60;
    let start = bash(1, "build", "start", at, Some(until));
    assert_eq!(q.post(&core, json!([start])).await, StatusCode::NO_CONTENT);
    // The same row again with a later deadline is a replay and is skipped; a new start of the same step is refused.
    let mut later = start.clone();
    later["data"]["command_until"] = json!(until + 3600);
    assert_eq!(
        q.post(&core, json!([later.clone()])).await,
        StatusCode::NO_CONTENT
    );
    later["seq"] = json!(2);
    assert_eq!(q.post(&core, json!([later])).await, StatusCode::BAD_REQUEST);
    q.renew().await;

    let deadline = at_unix(until);
    q.sweep_at(deadline - Duration::from_secs(1)).await;
    assert_eq!(
        (q.marks().await, q.state().await),
        (0, "running".into()),
        "89 quiet minutes inside the declared command"
    );
    q.at = deadline;
    q.sweep_at(deadline + STALL.wake - Duration::from_secs(1))
        .await;
    assert_eq!(q.marks().await, 0, "the quiet time starts at the deadline");
    q.sweep(20).await;
    assert_eq!(
        q.marks().await,
        1,
        "first stall 20 minutes after the deadline"
    );
    q.sweep(40).await;
    let sql = "SELECT state || ' ' || cause FROM goals.runs WHERE run_id = $1";
    let ended: String = q1(&q.s, sql, &[&q.run.0]).await;
    assert_eq!(ended, "rejected stalled: no activity for 40 minutes");
}

/// The node sends the earlier of the shell's and the run's own deadlines. A run's wall time may pass 12 hours and starts
/// only after the node prepared the run, so a deadline 13 hours after the claim still holds the clock.
#[tokio::test]
async fn a_declared_command_holds_past_twelve_hours_after_the_claim_until_its_own_deadline() {
    let mut q = Quiet::new("stall_command_long").await;
    let m = keyed(Vec::new());
    let core = Core::start(&q.db, &m);
    let at = unix(SystemTime::now());
    let until = at + 13 * 3600;
    let start = bash(1, "build", "start", at, Some(until));
    assert_eq!(q.post(&core, json!([start])).await, StatusCode::NO_CONTENT);
    let twelve = q.claimed_at().await + Duration::from_secs(12 * 3600);
    q.sweep_at(twelve + STALL.stop).await;
    let deadline = at_unix(until);
    q.sweep_at(deadline - Duration::from_secs(1)).await;
    assert_eq!(
        (q.marks().await, q.state().await),
        (0, "running".into()),
        "held 12 hours and 40 minutes after the claim, up to its own deadline"
    );
    q.at = deadline;
    q.sweep(19).await;
    assert_eq!(q.marks().await, 0);
    q.sweep(20).await;
    assert_eq!(
        q.marks().await,
        1,
        "first stall 20 minutes after the deadline"
    );
}

/// A short deadline, as a node with a short wall time sends, ends the hold early, and nothing posted after it moves it.
#[tokio::test]
async fn a_short_declared_deadline_ends_the_hold_and_no_later_row_reopens_it() {
    let mut q = Quiet::new("stall_command_short").await;
    let m = keyed(Vec::new());
    let core = Core::start(&q.db, &m);
    let at = unix(SystemTime::now());
    let until = at + 120;
    let start = bash(1, "build", "start", at, Some(until));
    assert_eq!(
        q.post(&core, json!([start.clone()])).await,
        StatusCode::NO_CONTENT
    );
    let mut later = start.clone();
    later["data"]["command_until"] = json!(at + 6 * 3600);
    assert_eq!(
        q.post(&core, json!([later.clone()])).await,
        StatusCode::NO_CONTENT
    );
    later["seq"] = json!(2);
    assert_eq!(q.post(&core, json!([later])).await, StatusCode::BAD_REQUEST);
    q.renew().await;
    let deadline = at_unix(until);
    q.at = deadline;
    q.sweep(19).await;
    assert_eq!(q.marks().await, 0);
    q.sweep(20).await;
    assert_eq!(
        q.marks().await,
        1,
        "two minutes of hold, then the usual quiet time"
    );
    q.sweep(40).await;
    assert_eq!(q.state().await, "rejected");
}

#[tokio::test]
async fn the_command_s_own_end_releases_it_and_another_step_s_end_does_not() {
    let mut q = Quiet::new("stall_command_end").await;
    let m = keyed(Vec::new());
    let core = Core::start(&q.db, &m);
    let at = unix(SystemTime::now());
    let rows = json!([
        bash(1, "build", "start", at, Some(at + 90 * 60)),
        bash(2, "probe", "start", at, None),
        bash(3, "probe", "end", at, None)
    ]);
    assert_eq!(q.post(&core, rows).await, StatusCode::NO_CONTENT);
    q.at = q1(
        &q.s,
        "SELECT activity_at FROM goals.runs WHERE run_id = $1",
        &[&q.run.0],
    )
    .await;
    q.sweep(30).await;
    assert_eq!(
        q.marks().await,
        0,
        "another step's end leaves the build held"
    );
    let end = json!([bash(4, "build", "end", at, None)]);
    assert_eq!(q.post(&core, end).await, StatusCode::NO_CONTENT);
    q.at = q1(
        &q.s,
        "SELECT activity_at FROM goals.runs WHERE run_id = $1",
        &[&q.run.0],
    )
    .await;
    q.sweep(19).await;
    assert_eq!(q.marks().await, 0);
    q.sweep(20).await;
    assert_eq!(q.marks().await, 1, "the build's end released its hold");
}

#[tokio::test]
async fn a_command_declared_under_an_earlier_claim_holds_nothing_after_the_run_is_claimed_again() {
    let mut q = Quiet::new("stall_command_claim").await;
    let m = keyed(Vec::new());
    let core = Core::start(&q.db, &m);
    let at = unix(SystemTime::now());
    let start = bash(1, "build", "start", at, Some(at + 6 * 3600));
    assert_eq!(q.post(&core, json!([start])).await, StatusCode::NO_CONTENT);
    let waits = shared(&q.s, async |tx| {
        goals::run_waits(tx, q.run, q.claim, SystemTime::now(), Wait::Limit).await
    })
    .await;
    assert!(waits);
    let again = shared(&q.s, async |tx| {
        claim_started(tx, q.machine, &["claude".into()], LEASE).await
    })
    .await
    .expect("the run is claimed again after its reset");
    assert_eq!(again.run, q.run);
    q.claim = again.claim;
    q.at = q.claimed_at().await;
    q.sweep(19).await;
    assert_eq!(q.marks().await, 0);
    q.sweep(20).await;
    assert_eq!(
        (q.marks().await, q.state().await),
        (1, "running".into()),
        "the earlier claim's deadline is hours away and holds nothing"
    );
}

/// Each row on a run of its own, written as the store holds it: `claim` stamps the start of the run's claim on it.
/// Only a declared `bash` start of the current claim with no end there holds the clock.
#[tokio::test]
async fn only_a_declared_bash_start_of_the_current_claim_holds_the_clock() {
    let (_db, s) = store("stall_command_rows").await;
    let (machine, _) = join_machine(&s, "m1", &["claude"], &[]).await;
    let at = unix(SystemTime::now());
    let until = at + 90 * 60;
    let start = |data: Value| (data, None::<Value>);
    let declared = json!({"id": "build", "name": "bash", "phase": "start", "intent": null, "failed": null,
        "command_until": until, "claim": true});
    let with = |key: &str, value: Value| {
        let mut data = declared.clone();
        data[key] = value;
        data
    };
    let ended = |claim: bool| json!({"id": "build", "name": "bash", "phase": "end", "intent": null, "failed": false, "claim": claim});
    let cases = [
        ("declared", start(declared.clone()), true),
        (
            "ended in another claim",
            (declared.clone(), Some(ended(false))),
            true,
        ),
        ("ended", (declared.clone(), Some(ended(true))), false),
        (
            "written before claims were stamped",
            start(with("claim", json!(false))),
            false,
        ),
        ("plain", start(with("command_until", Value::Null)), false),
        (
            "with an intent",
            start(with("intent", json!("Run the build"))),
            false,
        ),
        ("already failed", start(with("failed", json!(false))), false),
        ("not bash", start(with("name", json!("read"))), false),
        (
            "deadline at its start",
            start(with("command_until", json!(at))),
            false,
        ),
    ];
    let mut runs = Vec::new();
    for (name, (first, second), _) in &cases {
        let (_, _, tasks) =
            open_goal(&s, "alpha", name, "Build it.", &[new_task(name, other())]).await;
        let run = claim(&s, machine, tasks[0]).await.run;
        for (seq, data) in [Some(first), second.as_ref()]
            .into_iter()
            .flatten()
            .enumerate()
        {
            let seq = i64::try_from(seq).unwrap() + 1;
            let mut data = data.clone();
            let stamped = data["claim"] == true;
            data.as_object_mut().unwrap().remove("claim");
            if data["command_until"].is_null() {
                data.as_object_mut().unwrap().remove("command_until");
            }
            let sql = "INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
                SELECT $1, $2::bigint, 'step', CASE WHEN $4::boolean THEN $3::jsonb || jsonb_build_object('claim_at_us',
                    (extract(epoch FROM r.state_at) * 1000000)::bigint)
                    WHEN $5::boolean THEN $3::jsonb || jsonb_build_object('claim_at_us', 1)
                    ELSE $3::jsonb END, to_timestamp($6::float8) FROM goals.runs r WHERE r.run_id = $1";
            let other_claim = !stamped && seq == 2;
            exec(
                &s,
                sql,
                &[&run.0, &seq, &data, &stamped, &other_claim, &(at as f64)],
            )
            .await;
        }
        runs.push(run);
    }
    // Every run went quiet when the last of them was claimed, before the declared deadline.
    let quiet: SystemTime = q1(
        &s,
        "SELECT max(state_at) FROM goals.runs WHERE state = 'running'",
        &[],
    )
    .await;
    exec(
        &s,
        "UPDATE goals.runs SET activity_at = $1 WHERE state = 'running'",
        &[&quiet],
    )
    .await;
    assert!(quiet + STALL.wake < at_unix(until));
    let now = quiet + STALL.wake;
    shared(&s, async |tx| goals::runs_stall(tx, now, STALL).await).await;
    for ((name, _, holds), run) in cases.iter().zip(&runs) {
        let marked: bool = q1(
            &s,
            "SELECT EXISTS (SELECT FROM goals.decisions WHERE data->>'kind' = 'progress_stalled'
                AND (data->>'run_id')::uuid = $1)",
            &[&run.0],
        )
        .await;
        assert_eq!(marked, !holds, "{name}");
    }
}

/// Two runs that stall in one sweep are both quoted, each once, also when the turn that follows was owed to an answer.
#[tokio::test]
async fn runs_that_stall_together_are_each_quoted_once_whatever_wakes_the_session() {
    for (name, answered) in [("stall_pair", false), ("stall_pair_answer", true)] {
        let (db, s) = store(name).await;
        let (machine, _) = join_machine(&s, "m1", &["claude"], &[]).await;
        let specs = [new_task("Fix A", other()), new_task("Fix B", other())];
        let (goal, conv, tasks) = open_goal(&s, "alpha", "Fix the build", "Fix it.", &specs).await;
        let todo = open_todo(&s, "alpha", new_todo(Some(goal), "Which branch?")).await;
        let m = keyed(
            (0..20)
                .map(|_| ("goal", text("I keep watching the runs.")))
                .collect(),
        );
        let _core = driver(&db, &m);
        for task in &tasks {
            wait_runs(&s, *task, 1).await;
        }
        let mut runs = Vec::new();
        for _ in &tasks {
            let claimed = shared(&s, async |tx| {
                claim_started(tx, machine, &["claude".into()], LEASE).await
            })
            .await
            .expect("the driver's run is claimed");
            let mut rows: Vec<Value> = (1..=6)
                .map(|n| {
                    json!({"seq": n, "kind": "command", "data": {"command": format!("step-{n}-{}", claimed.run.0),
                        "exit_code": 0, "tail": []}})
                })
                .collect();
            rows.push(
                json!({"seq": 7, "kind": "usage", "data": {"model": "usage-model", "tokens": 5}}),
            );
            let sql = "INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
                SELECT $1, seq, kind, data, now() FROM jsonb_to_recordset($2) AS r(seq bigint, kind text, data jsonb)";
            exec(&s, sql, &[&claimed.run.0, &Value::from(rows)]).await;
            runs.push(claimed.run.0);
        }
        let at: SystemTime = q1(&s, "SELECT now()", &[]).await;
        exec(
            &s,
            "UPDATE goals.runs SET activity_at = $1 WHERE run_id = ANY($2)",
            &[&at, &runs],
        )
        .await;
        wait_settled(&s, conv).await;
        let before = asked(&m, "goal").len();

        shared(&s, async |tx| {
            goals::runs_stall(tx, at + MIN * 21, STALL).await?;
            if answered {
                assert!(goals::todo_close(tx, todo, Some("main"), EndedBy::Person, None).await?);
            }
            Ok(())
        })
        .await;
        let quoted = |words: &str| {
            asked(&m, "goal")[before..]
                .iter()
                .filter(|r| opened_with(r).contains(words))
                .count()
        };
        until("both stalled runs were not quoted", async || {
            runs.iter().all(|run| quoted(&format!("step-6-{run}")) > 0)
        })
        .await;
        wait_settled(&s, conv).await;
        for run in &runs {
            for n in 2..=6 {
                assert_eq!(quoted(&format!("step-{n}-{run}")), 1, "{name} line {n}");
            }
            assert_eq!(
                quoted(&format!("step-1-{run}")),
                0,
                "only the last five lines"
            );
        }
        assert_eq!(quoted("usage-model"), 0);
    }
}

#[tokio::test]
async fn a_run_names_what_holds_it_while_it_is_under_way() {
    let mut q = Quiet::new("stall_mid_state").await;
    let m = keyed(Vec::new());
    let core = Core::start(&q.db, &m);
    let task = q.task.0;
    let mid = async || item(&core, task).await["task"]["runs"][0]["mid_state"].clone();
    assert_eq!(mid().await, Value::Null);
    q.sweep(21).await;
    assert_eq!(mid().await, "progress_stalled");
    q.wrote().await;
    assert_eq!(mid().await, Value::Null, "new activity ends the stall");
    let card = NewTodo {
        task: Some(q.task),
        ..new_todo(Some(q.goal), "Send the vendor the order?")
    };
    open_todo(&q.s, "alpha", card).await;
    assert_eq!(mid().await, "awaiting_input");
    let until = SystemTime::now() + MIN * 60;
    assert!(
        shared(&q.s, async |tx| {
            goals::run_waits(tx, q.run, q.claim, until, Wait::Limit).await
        })
        .await
    );
    assert_eq!(mid().await, "account_limit");
}

#[tokio::test]
async fn the_run_line_says_stalled_only_while_the_core_marks_the_run() {
    let mut q = Quiet::new("stall_line").await;
    let (s, task, run) = (q.s.clone(), q.task.0, q.run.0);
    let line = async || {
        let read = shared(&s, async |tx| goals::item(tx, task, Duration::ZERO).await).await;
        serde_json::to_value(read).unwrap()["task"]["runs"][0]["line"].take()
    };
    let quiet_for = async |minutes: i32| -> SystemTime {
        let sql = "UPDATE goals.runs SET activity_at = now() - make_interval(mins => $2)
            WHERE run_id = $1 RETURNING activity_at";
        q1(&s, sql, &[&run, &minutes]).await
    };
    let claimed = "UPDATE goals.runs SET state_at = now() - interval '1 hour' WHERE run_id = $1";
    exec(&s, claimed, &[&run]).await;

    q.at = quiet_for(21).await;
    assert_eq!(line().await, "Working, last activity 21 minutes ago.");
    let before = s.last_event().await.unwrap();
    q.sweep(21).await;
    q.sweep(22).await;
    let told = s.events_after(before).await.unwrap();
    let told = told
        .iter()
        .filter(|e| e.kind == "run" && e.id == run.to_string());
    assert_eq!(
        told.count(),
        1,
        "one run event tells an open task of its stall"
    );
    assert_eq!(line().await, "Stalled, last activity 21 minutes ago.");
    q.wrote().await;
    assert_eq!(line().await, "Working.");

    let declared = "INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
        SELECT run_id, 1, 'step', jsonb_build_object('id', 'build', 'name', 'bash', 'phase', 'start',
            'intent', NULL, 'failed', NULL,
            'command_until', floor(extract(epoch FROM now() + interval '10 minutes'))::bigint,
            'claim_at_us', (extract(epoch FROM state_at) * 1000000)::bigint), now() - interval '30 minutes'
        FROM goals.runs WHERE run_id = $1";
    exec(&s, declared, &[&run]).await;
    for minutes in [6, 21] {
        q.at = quiet_for(minutes).await;
        q.sweep(minutes.unsigned_abs()).await;
        assert_eq!(
            line().await,
            format!("Waiting for a long command to finish, last activity {minutes} minutes ago.")
        );
    }
}

/// A `subagent` row of part `id` as the node sends it: a `start` is also each step of the part's own progress.
fn part(seq: i64, id: &str, state: &str, at: i64, tokens: u64, until: Option<i64>) -> Value {
    let mut row = json!({"seq": seq, "at": at, "kind": "subagent",
        "data": {"id": id, "agent": "research", "state": state, "model": "m", "tokens": tokens}});
    if let Some(until) = until {
        row["data"]["until"] = json!(until);
    }
    row
}

impl Quiet {
    /// The parts marked `part_stalled`, as `part since_us` in the order they were marked.
    async fn paused(&self) -> Vec<String> {
        let sql = "SELECT coalesce(array_agg((data->>'part') || ' ' || (data->>'since_us') ORDER BY at, data->>'part'),
            '{}') FROM goals.decisions WHERE goal_id = $1 AND origin = 'default' AND data->>'kind' = 'part_stalled'";
        q1(&self.s, sql, &[&self.goal.0]).await
    }

    /// The run goes on through another part at `at`, as its node's appends move `activity_at`.
    async fn goes_on(&self, at: i64) {
        let sql = "UPDATE goals.runs SET activity_at = to_timestamp($2::float8) WHERE run_id = $1";
        exec(&self.s, sql, &[&self.run.0, &(at as f64)]).await;
    }
}

fn since(id: &str, at: i64) -> String {
    format!("{id} {}", at * 1_000_000)
}

/// lina#1660: B stops while A goes on. B is reported once per pause, whatever is swept, replayed or restarted; its own
/// progress ends the pause and a later pause is reported once more. A claim that no longer holds the run posts nothing.
#[tokio::test]
async fn a_quiet_part_is_reported_once_per_pause_while_its_sibling_goes_on() {
    let mut q = Quiet::new("stall_part_pause").await;
    let m = keyed(Vec::new());
    let core = Core::start(&q.db, &m);
    let t = unix(SystemTime::now());
    let first = json!([
        part(1, "A", "start", t - 1800, 0, None),
        part(2, "B", "start", t - 1800, 0, None),
        part(3, "B", "start", t - 1740, 3, None),
        part(4, "A", "start", t - 60, 9, None),
    ]);
    assert_eq!(q.post(&core, first.clone()).await, StatusCode::NO_CONTENT);
    q.goes_on(t).await;
    q.sweep_at(at_unix(t)).await;
    assert_eq!(
        q.paused().await,
        [since("B", t - 1740)],
        "only B, from its last row"
    );
    assert_eq!(
        (q.marks().await, q.state().await),
        (0, "running".into()),
        "the run itself is not stalled"
    );

    assert_eq!(
        q.post(&core, first).await,
        StatusCode::NO_CONTENT,
        "a replay is skipped"
    );
    q.sweep_at(at_unix(t + 60)).await;
    drop(core);
    let core = Core::start(&q.db, &m);
    q.sweep_at(at_unix(t + 120)).await;
    assert_eq!(
        q.paused().await,
        [since("B", t - 1740)],
        "one report for one pause"
    );

    let rows = json!([
        part(5, "B", "start", t, 4, None),
        part(6, "A", "start", t + 1000, 10, None)
    ]);
    assert_eq!(q.post(&core, rows).await, StatusCode::NO_CONTENT);
    q.goes_on(t + 1100).await;
    q.sweep_at(at_unix(t + 1100)).await;
    assert_eq!(q.paused().await.len(), 1, "B's progress ends its pause");
    let rows = json!([part(7, "A", "start", t + 1450, 11, None)]);
    assert_eq!(q.post(&core, rows).await, StatusCode::NO_CONTENT);
    q.goes_on(t + 1500).await;
    q.sweep_at(at_unix(t + 1500)).await;
    q.sweep_at(at_unix(t + 1560)).await;
    assert_eq!(
        q.paused().await,
        [since("B", t - 1740), since("B", t)],
        "a second pause is reported once"
    );

    // The run waits on a usage limit and is claimed again: the old claim's rows neither pause nor clear a part now.
    let waits = shared(&q.s, async |tx| {
        goals::run_waits(tx, q.run, q.claim, SystemTime::now(), Wait::Limit).await
    })
    .await;
    assert!(waits);
    let again = shared(&q.s, async |tx| {
        claim_started(tx, q.machine, &["claude".into()], LEASE).await
    })
    .await
    .expect("the run is claimed again");
    let old = std::mem::replace(&mut q.claim, again.claim);
    let t2 = unix(SystemTime::now());
    let rows = json!([
        part(8, "B", "start", t2 - 1500, 0, None),
        part(9, "A", "start", t2, 1, None)
    ]);
    assert_eq!(q.post(&core, rows).await, StatusCode::NO_CONTENT);
    q.goes_on(t2).await;
    q.sweep_at(at_unix(t2)).await;
    assert_eq!(q.paused().await.last(), Some(&since("B", t2 - 1500)));
    let current = q.claim;
    q.claim = old;
    let late = q
        .post(&core, json!([part(10, "B", "start", t2, 5, None)]))
        .await;
    assert_eq!(
        late,
        StatusCode::CONFLICT,
        "a late event of the replaced claim is refused"
    );
    q.claim = current;
    q.sweep_at(at_unix(t2 + 60)).await;
    assert_eq!(q.paused().await.len(), 3);
}

/// lina#1660: silence alone marks a part only when nothing explains it, never stops it, and a quiet run is told once.
#[tokio::test]
async fn queued_waiting_budgeted_and_ended_parts_are_not_paused_and_silence_stops_nothing() {
    let mut q = Quiet::new("stall_part_kinds").await;
    let m = keyed(Vec::new());
    let core = Core::start(&q.db, &m);
    let t = unix(SystemTime::now());
    let rows = json!([
        // C ended long ago; D runs inside its own budget, which ends at t + 3600. A queued part has sent no start.
        part(1, "C", "start", t - 3000, 0, None),
        part(2, "C", "end", t - 2900, 7, None),
        part(3, "D", "start", t - 3000, 0, Some(t + 3600)),
        part(4, "A", "start", t - 10, 1, None),
    ]);
    assert_eq!(q.post(&core, rows).await, StatusCode::NO_CONTENT);
    q.goes_on(t + 3000).await;
    q.sweep_at(at_unix(t + 3000)).await;
    assert_eq!(
        q.paused().await,
        [since("A", t - 10)],
        "only the started part that wrote nothing"
    );

    // Past D's budget, D is quiet from its end, and neither the run nor a part is stopped for silence.
    q.goes_on(t + 3600 + 1300).await;
    q.sweep_at(at_unix(t + 3600 + 1300)).await;
    assert_eq!(q.paused().await, [since("A", t - 10), since("D", t + 3600)]);
    q.goes_on(t + 9000).await;
    q.sweep_at(at_unix(t + 9000)).await;
    assert_eq!((q.marks().await, q.state().await), (0, "running".into()));

    // The person's open to-do holds every part, as it holds the run.
    let card = NewTodo {
        task: Some(q.task),
        ..new_todo(Some(q.goal), "Send the vendor the order?")
    };
    let todo = open_todo(&q.s, "alpha", card).await;
    let post = json!([
        part(5, "A", "start", t + 9000, 2, None),
        part(6, "D", "start", t + 9000, 2, None)
    ]);
    assert_eq!(q.post(&core, post).await, StatusCode::NO_CONTENT);
    q.goes_on(t + 20000).await;
    q.sweep_at(at_unix(t + 20000)).await;
    assert_eq!(q.paused().await.len(), 2, "held while the person is asked");
    let closed = shared(&q.s, async |tx| {
        goals::todo_close(tx, todo, None, EndedBy::Core, None).await
    })
    .await;
    assert!(closed);

    // The answer starts the parts' clocks again, as it does the run's, and a to-do that moves during a pause starts none.
    let moved = "UPDATE goals.todos SET state_at = to_timestamp($2::float8) WHERE todo_id = $1";
    exec(&q.s, moved, &[&todo.0, &((t + 20000) as f64)]).await;
    q.goes_on(t + 20100).await;
    q.sweep_at(at_unix(t + 20100)).await;
    assert_eq!(q.paused().await.len(), 2, "the wait was no silence");
    q.goes_on(t + 21300).await;
    q.sweep_at(at_unix(t + 21300)).await;
    assert_eq!(
        q.paused().await[2..],
        [since("A", t + 20000), since("D", t + 20000)]
    );
    exec(&q.s, moved, &[&todo.0, &((t + 22000) as f64)]).await;
    q.goes_on(t + 23300).await;
    q.sweep_at(at_unix(t + 23300)).await;
    assert_eq!(q.paused().await.len(), 4, "still the same pause");

    // The whole run goes quiet: the run-level rule wakes and stops it as before, and no part adds a report.
    let post = json!([
        part(7, "A", "start", t + 23400, 3, None),
        part(8, "D", "start", t + 23400, 3, None)
    ]);
    assert_eq!(q.post(&core, post).await, StatusCode::NO_CONTENT);
    q.at = at_unix(t + 23400);
    q.goes_on(t + 23400).await;
    q.sweep(21).await;
    assert_eq!(
        (q.marks().await, q.paused().await.len()),
        (1, 4),
        "one notice for a quiet run"
    );
    q.sweep(41).await;
    assert_eq!(q.state().await, "rejected");
}

/// lina#1660: the goal session gets one reason to check B, with B's last confirmed row, while A goes on.
#[tokio::test]
async fn a_quiet_part_wakes_the_goal_session_once_with_its_last_confirmed_activity() {
    let (db, s) = store("stall_part_wake").await;
    let (machine, _) = join_machine(&s, "m1", &["claude"], &[]).await;
    let (goal, conv, tasks) = open_goal(
        &s,
        "alpha",
        "Compare sources",
        "Compare.",
        &[new_task("Compare", other())],
    )
    .await;
    let todo = open_todo(&s, "alpha", new_todo(Some(goal), "Which format?")).await;
    let m = keyed(
        (0..20)
            .map(|_| ("goal", text("I keep watching the run.")))
            .collect(),
    );
    let core = driver(&db, &m);
    wait_runs(&s, tasks[0], 1).await;
    let claimed = shared(&s, async |tx| {
        claim_started(tx, machine, &["claude".into()], LEASE).await
    })
    .await
    .expect("the driver's run is claimed");
    let t = unix(SystemTime::now());
    let rows = json!([
        part(1, "A", "start", t - 1800, 0, None),
        part(2, "B", "start", t - 1800, 0, None),
        part(3, "B", "start", t - 1740, 4242, None),
        part(4, "A", "start", t - 30, 9, None),
    ]);
    let sql = "INSERT INTO goals.run_activity (run_id, seq, kind, data, at)
        SELECT $1, i.seq, i.kind, i.data || jsonb_build_object('claim_at_us', (extract(epoch FROM r.state_at) * 1000000)::bigint),
            to_timestamp(i.at) FROM goals.runs r, jsonb_to_recordset($2) AS i(seq bigint, kind text, data jsonb, at bigint)
        WHERE r.run_id = $1";
    exec(&s, sql, &[&claimed.run.0, &rows]).await;
    exec(
        &s,
        "UPDATE goals.runs SET activity_at = now() WHERE run_id = $1",
        &[&claimed.run.0],
    )
    .await;
    wait_settled(&s, conv).await;

    let woken = || {
        asked(&m, "goal")
            .into_iter()
            .filter(|r| opened_with(r).contains("part B of run"))
            .collect::<Vec<_>>()
    };
    let answer = async |todo: TodoId| {
        let before = asked(&m, "goal").len();
        shared(&s, async |tx| {
            assert!(goals::todo_close(tx, todo, Some("table"), EndedBy::Person, None).await?);
            Ok(())
        })
        .await;
        until("the answer did not wake the session", async || {
            asked(&m, "goal").len() > before
        })
        .await;
        wait_settled(&s, conv).await;
    };
    // A question on the task opens after the mark and before any turn told it.
    drop(core);
    shared(&s, async |tx| {
        goals::runs_stall(tx, at_unix(t), STALL).await
    })
    .await;
    let card = NewTodo {
        task: Some(tasks[0]),
        ..new_todo(Some(goal), "Send the vendor the order?")
    };
    let held = open_todo(&s, "alpha", card).await;
    let core = driver(&db, &m);
    answer(todo).await;
    assert_eq!(woken().len(), 0, "the open question holds the notice");
    answer(held).await;
    assert_eq!(woken().len(), 0, "the answer starts the part's clock again");
    exec(
        &s,
        "UPDATE goals.todos SET state_at = now() - interval '21 minutes' WHERE todo_id = $1",
        &[&held.0],
    )
    .await;
    until("the quiet part did not wake its goal session", async || {
        woken().len() == 1
    })
    .await;
    let reason = opened_with(&woken()[0]);
    assert_contains_all(
        &reason,
        &[
            &claimed.run.0.to_string(),
            "29 minutes",
            "4242",
            "evidence only",
        ],
    );
    assert!(!reason.contains("part A"), "{reason}");
    wait_settled(&s, conv).await;
    drop(core);
    let todo = open_todo(&s, "alpha", new_todo(Some(goal), "Which order?")).await;
    let _core = driver(&db, &m);
    shared(&s, async |tx| {
        goals::runs_stall(tx, at_unix(t + 120), STALL).await
    })
    .await;
    answer(todo).await;
    assert_eq!(woken().len(), 1, "no later turn quotes the same pause");
    let marks: (i64, i64) = (
        q1(&s, "SELECT count(*) FROM goals.decisions WHERE goal_id = $1 AND data->>'kind' = 'part_stalled'", &[&goal.0]).await,
        q1(&s, "SELECT count(*) FROM goals.decisions WHERE goal_id = $1 AND data->>'kind' = 'progress_stalled'", &[&goal.0]).await,
    );
    assert_eq!(marks, (1, 0));
    let state: String = q1(
        &s,
        "SELECT state FROM goals.runs WHERE run_id = $1",
        &[&claimed.run.0],
    )
    .await;
    assert_eq!(state, "running", "A continues");
}
