//! Runs that write no activity while their node keeps the lease (lina#1194). Every check reads the thresholds on a clock
//! the test gives, so no test waits for them.

use std::time::{Duration, SystemTime};

use crate::common::*;
use lina_core::goals::{EndedBy, STALL, Stall, Wait};

const LEASE: Duration = Duration::from_secs(24 * 60 * 60);
const MIN: Duration = Duration::from_secs(60);

struct Quiet {
    _db: Database,
    s: Store,
    machine: MachineId,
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
        let (machine, _) = join_machine(&s, "m1", &["claude"], &[]).await;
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
            _db: db,
            s,
            machine,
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
        let now = self.at + MIN * minutes;
        shared(&self.s, async |tx| goals::runs_stall(tx, now, STALL).await).await;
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

    async fn step(&self, seq: i64, phase: &str) {
        let data =
            json!({"id": "c1", "name": "bash", "phase": phase, "intent": null, "failed": null});
        let sql = "INSERT INTO goals.run_activity (run_id, seq, kind, data, at) VALUES ($1, $2, 'step', $3, now())";
        exec(&self.s, sql, &[&self.run.0, &seq, &data]).await;
    }
}

async fn claim(s: &Store, machine: MachineId, task: TaskId) -> Claimed {
    shared(s, async |tx| {
        let new = NewRun {
            brief: "Fix it.",
            started_by: StartedBy::Plan,
            tool: None,
        };
        goals::run_queue(tx, task, new).await?;
        goals::run_claim(tx, machine, &["claude".into()], &[], LEASE).await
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
async fn waiting_on_the_person_a_usage_limit_or_a_declared_command_is_not_quiet() {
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

    // A step started and not ended holds the clock for an hour from its start.
    q.step(1, "start").await;
    q.wrote().await;
    q.sweep(59).await;
    q.sweep(79).await;
    assert_eq!(q.marks().await, 0);
    q.sweep(81).await;
    assert_eq!(q.marks().await, 1, "a step held past its hour is quiet");
    q.step(2, "end").await;
    q.wrote().await;
    q.sweep(21).await;
    assert_eq!(q.marks().await, 2, "an ended step holds nothing");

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
        goals::run_claim(tx, q.machine, &["claude".into()], &[], LEASE).await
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
    assert_eq!((q.marks().await, q.state().await), (3, "running".into()));
}

#[tokio::test]
async fn a_tool_that_writes_no_activity_is_never_read_as_quiet() {
    let (_db, s) = store("stall_silent_tool").await;
    let (machine, _) = join_machine(&s, "m1", &["claude"], &[]).await;
    let (_, _, tasks) = open_goal(&s, "alpha", "Fix", "Fix it.", &[new_task("Fix", other())]).await;
    let claimed = claim(&s, machine, tasks[0]).await;
    let later = SystemTime::now() + MIN * 300;
    shared(&s, async |tx| goals::runs_stall(tx, later, STALL).await).await;
    let state: String = q1(
        &s,
        "SELECT state FROM goals.runs WHERE run_id = $1",
        &[&claimed.run.0],
    )
    .await;
    assert_eq!(state, "running");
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
        goals::run_claim(tx, machine, &["claude".into()], &[], LEASE).await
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
