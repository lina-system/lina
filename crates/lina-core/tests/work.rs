//! The work record (lina#1147, build 3 design on lina#1306) through the public functions of `lina_core::work`, against
//! a migrated test store: each change appends its events, the goal's reading follows its rows, and reading writes
//! nothing.

mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use lina_core::store::{AgentId, CoreLock, Store, StoreError, Transaction};
use lina_core::work::{
    self, Answer, Answered, Check, End, EndedBy, GoalId, MachineId, NewRun, NewTask, NewTodo,
    OpenedBy, Reading, RunId, SettingsEdit, SettingsWrite, Source, StartedBy, TaskId, TaskKind,
    Verdict,
};
use serde_json::{Value, json};
use support::Database;
use tokio_postgres::error::SqlState;
use uuid::Uuid;

const LEASE: Duration = Duration::from_secs(600);

const END: End<'static> = End {
    cause: "exit",
    exit_code: Some(0),
    result: Some("done"),
    head: None,
};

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

struct Record {
    database: Database,
    store: Store,
    agent: AgentId,
}

impl Record {
    async fn new(name: &str, pool_size: usize) -> Record {
        let database = support::database(name);
        database.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
        let store = Store::connect(&database.app_dsn(), pool_size)
            .await
            .unwrap();
        Record {
            database,
            store,
            agent: AgentId::new("alpha"),
        }
    }

    async fn shared<R>(
        &self,
        work: impl AsyncFnOnce(&Transaction<'_>) -> Result<R, StoreError>,
    ) -> R {
        self.store.shared(work).await.unwrap()
    }

    /// An open goal of alpha in a new conversation of kind goal, which no core function makes yet.
    async fn goal(&self, title: &str) -> GoalId {
        let conversation: Uuid = self
            .store
            .scoped(&self.agent, async |transaction| {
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
        self.shared(async |transaction| {
            work::goal_open(
                transaction,
                &self.agent,
                conversation,
                title,
                "do it",
                None,
                None,
            )
            .await
        })
        .await
    }

    async fn machine(&self, name: &str) -> MachineId {
        self.shared(async |transaction| {
            work::machine_invite(transaction, name, &self.agent, name, LEASE).await
        })
        .await
    }

    async fn add(&self, goal: GoalId, tasks: &[NewTask]) -> Vec<TaskId> {
        self.shared(async |transaction| work::plan_change(transaction, goal, tasks, &[]).await)
            .await
    }

    async fn queue(&self, task: TaskId, tool: Option<&str>) -> Option<RunId> {
        self.shared(async |transaction| {
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool,
            };
            work::run_queue(transaction, task, new).await
        })
        .await
    }

    async fn claim(&self, machine: MachineId, tool: &str, lease: Duration) -> work::Claimed {
        self.shared(async |transaction| {
            work::run_claim(transaction, machine, &[tool.to_owned()], &[], lease).await
        })
        .await
        .expect("a queued run to claim")
    }

    async fn check(&self, run: RunId, check: Check<'_>) -> bool {
        self.shared(async |transaction| work::run_check(transaction, run, check).await)
            .await
    }

    async fn stand(&self, goal: GoalId) -> (work::Stand, SystemTime) {
        self.shared(async |transaction| {
            let stand = work::stand(transaction, goal).await?.unwrap();
            let changed = transaction
                .query_one(
                    "SELECT changed_at FROM work.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?
                .get(0);
            Ok((stand, changed))
        })
        .await
    }

    async fn one(&self, sql: &str, id: Uuid) -> String {
        self.shared(async |transaction| Ok(transaction.query_one(sql, &[&id]).await?.get(0)))
            .await
    }

    async fn task_state(&self, task: TaskId) -> String {
        self.one("SELECT state FROM work.tasks WHERE task_id = $1", task.0)
            .await
    }

    async fn run_state(&self, run: RunId) -> String {
        self.one("SELECT state FROM work.runs WHERE run_id = $1", run.0)
            .await
    }

    /// The events after `cursor` as (source, kind, id), and the new cursor.
    async fn events(&self, cursor: i64) -> (Vec<(String, String, String)>, i64) {
        let events = self.store.events_after(cursor).await.unwrap();
        let next = events.last().map_or(cursor, |event| event.seq);
        let events = events
            .into_iter()
            .map(|event| (event.source, event.kind, event.id))
            .collect();
        (events, next)
    }
}

fn task(title: &str, after: &[i32]) -> NewTask {
    NewTask {
        title: title.to_owned(),
        purpose: title.to_owned(),
        done_when: format!("{title} is done"),
        kind: TaskKind::Other { doer: None },
        brief: format!("do {title}"),
        skills: Vec::new(),
        tool: None,
        after: after.to_vec(),
        needs: Default::default(),
        secrets: Vec::new(),
    }
}

fn todo(goal: Option<GoalId>, task: Option<TaskId>, what: &str) -> NewTodo<'_> {
    NewTodo {
        goal,
        task,
        what,
        why: "",
        recommend: "",
        material: "",
        once_key: None,
        options: &[],
        due: None,
        judgement: false,
        held: false,
        opened_by: OpenedBy::Person,
    }
}

fn lines(lines: &[&str]) -> Vec<String> {
    lines.iter().map(|line| (*line).to_owned()).collect()
}

fn judgement(what: &str, held: bool) -> NewTodo<'_> {
    NewTodo {
        why: "The work waits on it.",
        judgement: true,
        held,
        opened_by: OpenedBy::Agent,
        ..todo(None, None, what)
    }
}

async fn set_ceiling(record: &Record, ceiling: i64) {
    let by = json!({"kind": "cli", "principal": "owner", "device": "local"});
    let patch = json!({"todos": {"ceiling": ceiling}});
    let written = record
        .shared(async |transaction| {
            let newest = work::settings_revision(transaction, None).await?.unwrap();
            work::settings_write(
                transaction,
                &newest.etag(),
                SettingsEdit::Patch(&patch),
                &by,
                false,
            )
            .await
        })
        .await;
    assert!(matches!(written, SettingsWrite::Written { .. }));
}

const HELD: &str = "judgement to-dos are at the ceiling";

fn event(kind: &str, id: Uuid) -> (String, String, String) {
    ("work".to_owned(), kind.to_owned(), id.to_string())
}

/// Walks one goal step by step: after each step, the events since the step began and the goal's reading.
struct Walk<'a> {
    record: &'a Record,
    goal: GoalId,
    cursor: i64,
    since: SystemTime,
}

impl Walk<'_> {
    async fn step(
        &mut self,
        events: &[(String, String, String)],
        reading: Reading,
        detail: &[&str],
    ) {
        let (appended, cursor) = self.record.events(self.cursor).await;
        assert_eq!(appended, events);
        self.cursor = cursor;
        let (stand, changed) = self.record.stand(self.goal).await;
        assert_eq!((stand.reading, stand.detail), (reading, lines(detail)));
        assert_eq!(stand.since, changed);
        assert!(stand.since >= self.since, "since went back");
        self.since = stand.since;
    }
}

#[tokio::test]
async fn every_change_appends_its_events_and_the_reading_follows_the_rows() {
    let record = Record::new("work_one_event", 2).await;
    let start = record.store.last_event().await.unwrap();
    let machine = record.machine("box").await;
    let (events, cursor) = record.events(start).await;
    assert_eq!(events, [event("machine", machine.0)]);

    let goal = record.goal("ship it").await;
    let mut walk = Walk {
        record: &record,
        goal,
        cursor,
        since: SystemTime::UNIX_EPOCH,
    };
    walk.step(&[event("goal", goal.0)], Reading::Running, &["plan"])
        .await;

    let tasks = record
        .add(goal, &[task("one", &[]), task("two", &[1])])
        .await;
    let (one, two) = (tasks[0], tasks[1]);
    walk.step(
        &[event("task", one.0), event("task", two.0)],
        Reading::Waiting,
        &["to start: one"],
    )
    .await;

    let run = record.queue(one, None).await.unwrap();
    walk.step(&[event("run", run.0)], Reading::Waiting, &["queued: one"])
        .await;

    let claimed = record.claim(machine, "codex", LEASE).await;
    assert_eq!((claimed.run, claimed.task), (run, one));
    walk.step(
        &[event("run", run.0)],
        Reading::Waiting,
        &["run on box: one"],
    )
    .await;

    // A talk change between work changes comes through the same cursor, in its place.
    record
        .shared(async |transaction| {
            transaction
                .execute(
                    "INSERT INTO memory.events (source, kind, id) VALUES ('talk', 'message', 'alpha')",
                    &[],
                )
                .await?;
            Ok(())
        })
        .await;
    let ended = record
        .shared(async |transaction| work::run_end(transaction, run, claimed.claim, END).await)
        .await;
    assert!(ended);
    let talk = ("talk".to_owned(), "message".to_owned(), "alpha".to_owned());
    walk.step(
        &[talk, event("run", run.0)],
        Reading::Waiting,
        &["checks: one"],
    )
    .await;

    assert!(
        record
            .check(run, Check::Unverified("tests are flaky"))
            .await
    );
    walk.step(&[event("run", run.0)], Reading::Running, &["verify: one"])
        .await;

    for reading in [Reading::Running, Reading::Running, Reading::Stuck] {
        let woken = record
            .shared(async |transaction| work::goal_wake(transaction, goal).await)
            .await;
        assert!(woken);
        walk.step(&[event("goal", goal.0)], reading, &["verify: one"])
            .await;
    }

    let accepted = record
        .shared(async |transaction| {
            work::run_verdict(transaction, run, &record.agent, Verdict::Accepted, "fine").await
        })
        .await;
    assert!(accepted);
    walk.step(
        &[event("run", run.0), event("task", one.0)],
        Reading::Waiting,
        &["to start: two"],
    )
    .await;
    // A change of the goal's rows ends the run of wakes that read stuck; the count of all wakes stays.
    let wakes: (i32, i32) = record
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT wake_tries, wakes FROM work.goals WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?;
            Ok((row.get(0), row.get(1)))
        })
        .await;
    assert_eq!(wakes, (0, 3));

    let opened = record
        .shared(async |transaction| {
            work::todo_open(
                transaction,
                &record.agent,
                todo(Some(goal), None, "pick a name"),
            )
            .await
        })
        .await
        .unwrap();
    walk.step(
        &[event("todo", opened.0)],
        Reading::Waiting,
        &["to start: two", "pick a name"],
    )
    .await;

    let closed = record
        .shared(async |transaction| {
            work::todo_close(transaction, opened, Some("lina"), EndedBy::Person, None).await
        })
        .await;
    assert!(closed);
    // The person's answer is also a decision of the goal.
    walk.step(
        &[event("todo", opened.0), event("goal", goal.0)],
        Reading::Waiting,
        &["to start: two"],
    )
    .await;

    let stopped = record
        .shared(async |transaction| work::goal_stop(transaction, goal, "person said stop").await)
        .await;
    assert!(stopped);
    walk.step(
        &[event("goal", goal.0)],
        Reading::Stopped,
        &["person said stop"],
    )
    .await;

    let resumed = record
        .shared(async |transaction| work::goal_resume(transaction, goal).await)
        .await;
    assert!(resumed);
    walk.step(
        &[event("goal", goal.0)],
        Reading::Waiting,
        &["to start: two"],
    )
    .await;

    let added = record
        .shared(async |transaction| {
            work::plan_change(transaction, goal, &[], &[(two, "not needed")]).await
        })
        .await;
    assert!(added.is_empty());
    walk.step(
        &[event("task", two.0)],
        Reading::Running,
        &["decide what is next"],
    )
    .await;

    let done = record
        .shared(async |transaction| {
            let worked = ["small tasks".to_owned()];
            let failed = ["flaky tests".to_owned()];
            work::goal_done(transaction, goal, Some("one is done"), &worked, &failed).await
        })
        .await;
    assert!(done);
    walk.step(&[event("goal", goal.0)], Reading::Done, &[])
        .await;

    let (worked, failed, redos): (Option<Vec<String>>, Option<Vec<String>>, Value) = record
        .shared(async |transaction| {
            let row = transaction
                .query_one(
                    "SELECT worked, failed, redos FROM work.goal_retro WHERE goal_id = $1",
                    &[&goal.0],
                )
                .await?;
            Ok((row.get(0), row.get(1), row.get(2)))
        })
        .await;
    assert_eq!(worked, Some(vec!["small tasks".to_owned()]));
    assert_eq!(failed, Some(vec!["flaky tests".to_owned()]));
    assert_eq!(
        redos,
        json!([{"task": "two", "what": "task dropped", "cause": "not needed"}])
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_writers_on_one_goal_leave_one_gapless_ordered_event_log() {
    const CHANGES: usize = 40;
    let record = Record::new("work_two_writers", 3).await;
    let goal = record.goal("race").await;
    let start = record.store.last_event().await.unwrap();
    let done = AtomicBool::new(false);

    let writer = async |repo: &'static str| {
        for i in 0..CHANGES {
            let code = NewTask {
                kind: TaskKind::Code {
                    repo: repo.to_owned(),
                    base: None,
                },
                ..task(&format!("{repo} {i}"), &[])
            };
            let added = record.add(goal, &[code]).await;
            assert!(record.queue(added[0], None).await.is_some());
        }
    };
    let writers = async {
        tokio::join!(writer("repo-a"), writer("repo-b"));
        done.store(true, Ordering::SeqCst);
    };
    let reader = async {
        let (mut seen, mut cursor) = (Vec::new(), start);
        while !done.load(Ordering::SeqCst) {
            for event in record.store.events_after(cursor).await.unwrap() {
                cursor = event.seq;
                seen.push(event.seq);
            }
        }
        (seen, cursor)
    };
    let ((), (mut seen, cursor)) = tokio::join!(writers, reader);
    seen.extend(
        record
            .store
            .events_after(cursor)
            .await
            .unwrap()
            .iter()
            .map(|event| event.seq),
    );

    let table: Vec<i64> = record
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT seq FROM memory.events WHERE seq > $1 ORDER BY seq",
                    &[&start],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await;
    assert_eq!(seen, table);
    assert_eq!(table.len(), 2 * CHANGES * 2);
    assert!(table.windows(2).all(|pair| pair[0] < pair[1]));

    let tasks: Vec<(String, Uuid, Option<String>, String)> = record
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT t.title, t.goal_id, t.repo, g.agent
                     FROM work.tasks t JOIN work.goals g USING (goal_id) ORDER BY t.n",
                    &[],
                )
                .await?;
            Ok(rows
                .iter()
                .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                .collect())
        })
        .await;
    assert_eq!(tasks.len(), 2 * CHANGES);
    for (title, goal_id, repo, agent) in tasks {
        assert_eq!(goal_id, goal.0);
        assert_eq!(agent, "alpha");
        assert_eq!(repo.as_deref(), title.split_once(' ').map(|(repo, _)| repo));
    }
}

#[tokio::test]
async fn an_interrupted_hand_off_resumes_without_a_second_run() {
    let record = Record::new("work_hand_off", 2).await;
    let dsn = record.database.app_dsn();
    let lock = CoreLock::take(&dsn).await.unwrap();
    let machine = record.machine("box").await;
    let goal = record.goal("hand off").await;
    let task = record.add(goal, &[task("one", &[])]).await[0];
    let runs = "SELECT count(*)::text FROM work.runs WHERE task_id = $1";

    let cursor = record.store.last_event().await.unwrap();
    let failed = record
        .store
        .shared(async |transaction| {
            let new = NewRun {
                brief: "go",
                started_by: StartedBy::Plan,
                tool: None,
            };
            assert!(work::run_queue(transaction, task, new).await?.is_some());
            transaction.execute("SELECT 1 / 0", &[]).await?;
            Ok(())
        })
        .await;
    assert!(failed.is_err());
    assert_eq!(record.one(runs, task.0).await, "0");
    assert!(record.events(cursor).await.0.is_empty());

    let run = record.queue(task, None).await.unwrap();
    let Record {
        database, store, ..
    } = record;
    drop(store);
    drop(lock);
    // The old core's lock ends with its connection, a moment after the drop.
    let mut lock = CoreLock::take(&dsn).await;
    for _ in 0..50 {
        if !matches!(lock, Err(StoreError::Locked)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        lock = CoreLock::take(&dsn).await;
    }
    let _lock = lock.unwrap();
    let record = Record {
        store: Store::connect(&dsn, 2).await.unwrap(),
        database,
        agent: AgentId::new("alpha"),
    };

    assert_eq!(record.queue(task, None).await, None);
    let claimed = record.claim(machine, "codex", LEASE).await;
    assert_eq!(claimed.run, run);
    assert_eq!(record.one(runs, task.0).await, "1");
    let run_events = record
        .one(
            "SELECT count(*)::text FROM memory.events WHERE source = 'work' AND id = $1::uuid::text",
            run.0,
        )
        .await;
    assert_eq!(run_events, "2");
}

#[tokio::test]
async fn reading_the_record_changes_no_row() {
    let record = Record::new("work_reads", 2).await;
    let machine = record.machine("box").await;
    let goal = record.goal("read me").await;
    let tasks = record
        .add(goal, &[task("one", &[]), task("two", &[])])
        .await;
    record.queue(tasks[0], None).await.unwrap();
    record.claim(machine, "codex", LEASE).await;
    record
        .shared(async |transaction| {
            work::todo_open(
                transaction,
                &record.agent,
                todo(None, Some(tasks[1]), "which one"),
            )
            .await
        })
        .await
        .unwrap();

    let fingerprint = async || -> Vec<String> {
        record
            .shared(async |transaction| {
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
    };
    let before = fingerprint().await;
    for _ in 0..3 {
        let (stand, _) = record.stand(goal).await;
        assert_eq!(stand.reading, Reading::Waiting);
    }
    assert_eq!(fingerprint().await, before);
}

/// The state a case drives its task's one run to.
#[derive(Clone, Copy, Debug)]
enum Case {
    Queued,
    Running,
    Checking,
    Unverified,
    Proven,
    Accepted,
    RejectedByCheck,
    RejectedByVerdict,
    Lost,
    Cancelled,
}

#[tokio::test]
async fn each_run_state_either_holds_its_tasks_one_run_or_frees_it() {
    use Case::*;
    let record = Record::new("work_run_states", 2).await;
    let machine = record.machine("box").await;
    // The run's state, and whether the task takes another run.
    let cases = [
        (Queued, "queued", false),
        (Running, "running", false),
        (Checking, "checking", false),
        (Unverified, "unverified", false),
        (Proven, "proven", false),
        (Accepted, "accepted", false),
        (RejectedByCheck, "rejected", true),
        (RejectedByVerdict, "rejected", true),
        (Lost, "rejected", true),
        (Cancelled, "cancelled", true),
    ];
    for (case, state, frees) in cases {
        // Each case's runs carry its own tool, so a claim takes only that case's run.
        let tool = format!("{case:?}");
        let goal = record.goal(&tool).await;
        let task = record.add(goal, &[task("one", &[])]).await[0];
        let run = record.queue(task, Some(&tool)).await.unwrap();
        if !matches!(case, Queued | Cancelled) {
            let lease = if matches!(case, Lost) {
                Duration::ZERO
            } else {
                LEASE
            };
            let claimed = record.claim(machine, &tool, lease).await;
            assert_eq!(claimed.run, run, "{case:?}");
            let changed = match case {
                Lost => {
                    record
                        .shared(async |transaction| work::run_lost(transaction, run).await)
                        .await
                }
                Running => true,
                _ => {
                    record
                        .shared(async |transaction| {
                            work::run_end(transaction, run, claimed.claim, END).await
                        })
                        .await
                }
            };
            assert!(changed, "{case:?}");
        }
        let changed = match case {
            Proven => record.check(run, Check::Proven).await,
            Unverified | Accepted | RejectedByVerdict => {
                record.check(run, Check::Unverified("unclear")).await
            }
            RejectedByCheck => record.check(run, Check::Rejected("tests fail")).await,
            Cancelled => {
                record
                    .shared(async |transaction| {
                        Ok(work::goal_stop(transaction, goal, "pause").await?
                            && work::goal_resume(transaction, goal).await?)
                    })
                    .await
            }
            _ => true,
        };
        assert!(changed, "{case:?}");
        if let Accepted | RejectedByVerdict = case {
            let verdict = if matches!(case, Accepted) {
                Verdict::Accepted
            } else {
                Verdict::Rejected
            };
            let verified = record
                .shared(async |transaction| {
                    work::run_verdict(transaction, run, &record.agent, verdict, "seen").await
                })
                .await;
            assert!(verified, "{case:?}");
        }
        assert_eq!(record.run_state(run).await, state, "{case:?}");
        assert_eq!(
            record.queue(task, Some(&tool)).await.is_some(),
            frees,
            "{case:?}"
        );
    }
}

#[tokio::test]
async fn a_result_closes_its_task_only_while_the_condition_holds() {
    let record = Record::new("work_evaluate", 2).await;
    let machine = record.machine("box").await;
    let goal = record.goal("evaluate").await;
    let tasks = record
        .add(
            goal,
            &[
                task("proven", &[]),
                task("lost", &[]),
                task("dropped", &[]),
                task("parked", &[]),
            ],
        )
        .await;
    let (proven, lost, dropped, parked) = (tasks[0], tasks[1], tasks[2], tasks[3]);

    // A proven run closes its task.
    let run = record.queue(proven, None).await.unwrap();
    let claimed = record.claim(machine, "codex", LEASE).await;
    record
        .shared(async |transaction| work::run_end(transaction, run, claimed.claim, END).await)
        .await;
    let cursor = record.store.last_event().await.unwrap();
    assert!(record.check(run, Check::Proven).await);
    assert_eq!(
        record.events(cursor).await.0,
        [event("run", run.0), event("task", proven.0)]
    );
    assert_eq!(record.task_state(proven).await, "done");

    // An end report under the claim of a lost run changes nothing, on that run or on the next attempt.
    let first = record.queue(lost, None).await.unwrap();
    let stale = record.claim(machine, "codex", Duration::ZERO).await;
    assert!(
        record
            .shared(async |transaction| work::run_lost(transaction, first).await)
            .await
    );
    let second = record.queue(lost, None).await.unwrap();
    record.claim(machine, "codex", LEASE).await;
    let cursor = record.store.last_event().await.unwrap();
    for run in [first, second] {
        let ended = record
            .shared(async |transaction| work::run_end(transaction, run, stale.claim, END).await)
            .await;
        assert!(!ended);
    }
    assert!(record.events(cursor).await.0.is_empty());
    assert_eq!(
        (
            record.run_state(first).await,
            record.run_state(second).await
        ),
        ("rejected".to_owned(), "running".to_owned())
    );

    // A verdict on a run whose task was dropped meanwhile leaves the task dropped.
    let run = record.queue(dropped, None).await.unwrap();
    let claimed = record.claim(machine, "codex", LEASE).await;
    record
        .shared(async |transaction| work::run_end(transaction, run, claimed.claim, END).await)
        .await;
    assert!(record.check(run, Check::Unverified("unclear")).await);
    record
        .shared(async |transaction| {
            work::plan_change(transaction, goal, &[], &[(dropped, "not needed")]).await
        })
        .await;
    let cursor = record.store.last_event().await.unwrap();
    record
        .shared(async |transaction| {
            work::run_verdict(transaction, run, &record.agent, Verdict::Accepted, "late").await
        })
        .await;
    assert_eq!(record.events(cursor).await.0, [event("run", run.0)]);
    assert_eq!(record.task_state(dropped).await, "dropped");

    // Closing a to-do releases the task parked on it. The to-do belongs to its task's goal, also when another is named.
    let other = record.goal("other").await;
    let opened = record
        .shared(async |transaction| {
            work::todo_open(
                transaction,
                &record.agent,
                todo(Some(other), Some(parked), "which colour"),
            )
            .await
        })
        .await
        .unwrap();
    let (stand, _) = record.stand(goal).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (
            Reading::Waiting,
            lines(&["run on box: lost", "which colour"])
        )
    );
    record
        .shared(async |transaction| {
            work::todo_close(transaction, opened, Some("red"), EndedBy::Person, None).await
        })
        .await;
    let (stand, _) = record.stand(goal).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (
            Reading::Waiting,
            lines(&["run on box: lost", "to start: parked"])
        )
    );
}

#[tokio::test]
async fn a_to_do_of_the_person_stays_open_until_its_agent_or_the_person_ends_it() {
    let record = Record::new("work_person_todos", 2).await;
    record
        .database
        .lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let beta = AgentId::new("beta");
    let open = async |keeper: &AgentId, what: &str, once_key: Option<&str>| {
        record
            .shared(async |transaction| {
                let new = NewTodo {
                    once_key,
                    ..todo(None, None, what)
                };
                work::todo_open(transaction, keeper, new).await
            })
            .await
    };
    let tables: (bool, bool) = record
        .shared(async |transaction| {
            let sql =
                "SELECT to_regclass('work.todos') IS NOT NULL, to_regclass('work.waits') IS NULL";
            let row = transaction.query_one(sql, &[]).await?;
            Ok((row.get(0), row.get(1)))
        })
        .await;
    assert_eq!(tables, (true, true));
    let by_beta = open(&beta, "call the bank", Some("bank")).await.unwrap();
    let by_alpha = open(&record.agent, "buy milk", None).await.unwrap();
    assert_eq!(open(&beta, "call the bank again", Some("bank")).await, None);

    let open_todos = async || -> Vec<(Uuid, String, String, Option<Uuid>)> {
        record
            .shared(async |transaction| {
                let rows = transaction
                    .query(
                        "SELECT todo_id, keeper, what, goal_id FROM work.todos WHERE state = 'open'
                         ORDER BY keeper, created_at",
                        &[],
                    )
                    .await?;
                Ok(rows
                    .iter()
                    .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
                    .collect())
            })
            .await
    };
    assert_eq!(
        open_todos().await,
        [
            (by_alpha.0, "alpha".to_owned(), "buy milk".to_owned(), None),
            (
                by_beta.0,
                "beta".to_owned(),
                "call the bank".to_owned(),
                None
            ),
        ]
    );

    let closed = record
        .shared(async |transaction| {
            work::todo_close(
                transaction,
                by_alpha,
                Some("done"),
                EndedBy::Agent(Source::Evidence),
                None,
            )
            .await
        })
        .await;
    assert!(closed);
    let answered = record
        .shared(async |transaction| {
            work::todo_answer(transaction, by_beta, Answer::Text("done")).await
        })
        .await;
    assert_eq!(answered, Answered::Ended(vec![by_beta]));
    let ended: Vec<String> = record
        .shared(async |transaction| {
            let rows = transaction
                .query(
                    "SELECT ended_by FROM work.todos WHERE todo_id = ANY ($1) ORDER BY keeper",
                    &[&vec![by_alpha.0, by_beta.0]],
                )
                .await?;
            Ok(rows.iter().map(|row| row.get(0)).collect())
        })
        .await;
    assert_eq!(ended, ["agent", "person"]);
    assert!(open_todos().await.is_empty());
}

#[tokio::test]
async fn the_store_refuses_a_state_outside_the_table() {
    let record = Record::new("work_bad_state", 2).await;
    let goal = record.goal("guarded").await;
    let task = record.add(goal, &[task("one", &[])]).await[0];
    let run = record.queue(task, None).await.unwrap();
    let todo = record
        .shared(async |transaction| {
            work::todo_open(transaction, &record.agent, todo(Some(goal), None, "ok?")).await
        })
        .await
        .unwrap();

    for (table, column, id) in [
        ("goals", "goal_id", goal.0),
        ("tasks", "task_id", task.0),
        ("runs", "run_id", run.0),
        ("todos", "todo_id", todo.0),
    ] {
        let sql = format!("UPDATE work.{table} SET state = 'paused' WHERE {column} = $1");
        let refused = record
            .store
            .shared(async |transaction| transaction.execute(&sql, &[&id]).await.map_err(Into::into))
            .await;
        match refused {
            Err(StoreError::Postgres(error)) => {
                assert_eq!(error.code(), Some(&SqlState::CHECK_VIOLATION), "{table}")
            }
            other => panic!("work.{table} took the state paused: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_silent_machine_s_run_is_held_until_its_hold_is_over() {
    const HOLD: Duration = Duration::from_secs(1800);
    let record = Record::new("work_hold", 2).await;
    let first = record.machine("box").await;
    let second = record.machine("spare").await;
    let goal = record.goal("hold").await;
    let tasks = record
        .add(goal, &[task("one", &[]), task("two", &[])])
        .await;
    let run = record.queue(tasks[0], None).await.unwrap();
    let claimed = record.claim(first, "codex", LEASE).await;
    // The run had been running for `ran` when its lease ran out, `silent` ago.
    let age = async |run: RunId, ran: &str, silent: &str| {
        let sql = format!(
            "UPDATE work.runs SET lease_until = now() - interval '{silent}',
                state_at = now() - interval '{silent}' - interval '{ran}'
             WHERE run_id = $1"
        );
        record
            .shared(async |transaction| Ok(transaction.execute(&sql, &[&run.0]).await?))
            .await;
    };
    let take = async || {
        record
            .shared(async |transaction| {
                work::run_take(transaction, second, &["codex".to_owned()], &[], HOLD, LEASE).await
            })
            .await
    };

    age(run, "1 minute", "20 minutes").await;
    assert_eq!(take().await, None, "inside --hold");
    let passed = record
        .shared(async |transaction| work::runs_lapsed(transaction).await)
        .await;
    assert_eq!(passed, [], "the 10-second pass leaves a machine's run");
    age(run, "5 hours", "40 minutes").await;
    assert_eq!(take().await, None, "the hold grew with the time it ran");
    // Its holder still ends it.
    let ended = record
        .shared(async |transaction| work::run_end(transaction, run, claimed.claim, END).await)
        .await;
    assert!(ended);

    // The hold is never more than 12 hours.
    let run = record.queue(tasks[1], None).await.unwrap();
    let claimed = record.claim(first, "codex", LEASE).await;
    age(run, "30 hours", "13 hours").await;
    let taken = take().await.expect("the hold is over");
    assert_ne!(taken.run, run);
    assert_eq!(
        record
            .one(
                "SELECT state || ' ' || cause FROM work.runs WHERE run_id = $1",
                run.0
            )
            .await,
        "rejected lost"
    );
    assert_eq!(
        record
            .one(
                "SELECT state || ' ' || machine_id FROM work.runs WHERE run_id = $1",
                taken.run.0
            )
            .await,
        format!("running {}", second.0)
    );
    let late = record
        .shared(async |transaction| work::run_end(transaction, run, claimed.claim, END).await)
        .await;
    assert!(!late);
}

#[tokio::test]
async fn a_silent_run_is_taken_only_by_a_machine_that_has_the_task_s_needs() {
    const HOLD: Duration = Duration::from_secs(1800);
    let record = Record::new("work_take_needs", 2).await;
    let tools = ["codex".to_owned()];
    let seen = async |name: &str, os: work::Os| {
        let machine = record.machine(name).await;
        let facts = work::Facts {
            os,
            arch: "x86_64".to_owned(),
            cpus: 32,
            memory: 128_000,
            gpus: Vec::new(),
            permissions: work::Permissions::default(),
            unconfined: Vec::new(),
            user_setup: Vec::new(),
            slots: 1,
            gpu_slots: 1,
            steady: true,
            fast_link: true,
        };
        record
            .shared(async |transaction| {
                work::machine_seen(transaction, machine, &tools, &facts).await
            })
            .await;
        machine
    };
    let first = seen("mac", work::Os::Macos).await;
    let linux = seen("box", work::Os::Linux).await;
    let second = seen("spare-mac", work::Os::Macos).await;
    let goal = record.goal("needs").await;
    let mut on_mac = task("one", &[]);
    on_mac.needs = work::TaskNeeds::own(work::Needs {
        os: Some(work::Os::Macos),
        ..Default::default()
    });
    let tasks = record.add(goal, &[on_mac]).await;
    let run = record.queue(tasks[0], None).await.unwrap();
    let claimed = record.claim(first, "codex", LEASE).await;
    // The run's machine has been silent for longer than the hold.
    let silent = async || {
        record
            .shared(async |transaction| {
                let sql = "UPDATE work.runs SET lease_until = now() - interval '40 minutes',
                        state_at = now() - interval '41 minutes'
                     WHERE run_id = $1";
                Ok(transaction.execute(sql, &[&run.0]).await?)
            })
            .await
    };
    silent().await;
    let take = async |machine: MachineId| {
        record
            .shared(async |transaction| {
                work::run_take(transaction, machine, &tools, &[], HOLD, LEASE).await
            })
            .await
    };

    assert_eq!(take(linux).await, None, "a machine without the needs");
    assert_eq!(record.run_state(run).await, "running");
    let held = record
        .shared(async |transaction| {
            work::run_renew(transaction, run, claimed.claim, Duration::ZERO).await
        })
        .await;
    assert!(held, "the first machine's claim still holds the run");

    // The renewal moved the lease, so the machine goes silent again.
    silent().await;
    let taken = take(second).await.expect("a machine with the needs");
    assert_eq!(taken.task, tasks[0]);
    assert_ne!(taken.run, run);
    assert_eq!(record.run_state(run).await, "rejected");
}

#[tokio::test]
async fn the_person_cancels_only_a_silent_run_and_its_next_attempt_is_queued() {
    const HOLD: Duration = Duration::from_secs(1800);
    let record = Record::new("work_cancel_silent", 2).await;
    let machine = record.machine("box").await;
    let goal = record.goal("cancel").await;
    let task = record.add(goal, &[task("one", &[])]).await[0];
    let run = record.queue(task, None).await.unwrap();
    // A lease of nothing: the machine is silent from the claim on.
    let claimed = record.claim(machine, "codex", Duration::ZERO).await;
    let facts = work::Facts {
        os: work::Os::Linux,
        arch: "x86_64".to_owned(),
        cpus: 32,
        memory: 128_000,
        gpus: Vec::new(),
        permissions: work::Permissions::default(),
        unconfined: Vec::new(),
        user_setup: Vec::new(),
        slots: 1,
        gpu_slots: 1,
        steady: true,
        fast_link: true,
    };
    record
        .shared(async |transaction| {
            work::machine_seen(transaction, machine, &["codex".to_owned()], &facts).await
        })
        .await;
    let silent_since = async |hold: Duration| {
        let item = record
            .shared(async |transaction| work::item(transaction, task.0, hold).await)
            .await;
        serde_json::to_value(item).unwrap()["task"]["runs"][0]["silent_since"].clone()
    };
    let cancel = async |hold: Duration| {
        record
            .shared(async |transaction| work::run_cancel_silent(transaction, run, hold).await)
            .await
    };

    assert_eq!(silent_since(HOLD).await, Value::Null);
    assert!(!cancel(HOLD).await);
    assert_eq!(record.run_state(run).await, "running");

    let seen = record
        .one(
            "SELECT floor(extract(epoch FROM seen_at))::bigint::text FROM work.machines
             WHERE machine_id = $1",
            machine.0,
        )
        .await;
    assert_eq!(silent_since(Duration::ZERO).await.to_string(), seen);
    assert!(cancel(Duration::ZERO).await);
    assert_eq!(
        record
            .one(
                "SELECT state || ' ' || cause FROM work.runs WHERE run_id = $1",
                run.0
            )
            .await,
        "cancelled lost"
    );
    assert_eq!(
        record
            .one(
                "SELECT state || ' ' || started_by FROM work.runs WHERE task_id = $1 AND attempt = 2",
                task.0
            )
            .await,
        "queued rule"
    );
    let late = record
        .shared(async |transaction| work::run_end(transaction, run, claimed.claim, END).await)
        .await;
    assert!(!late);
}

#[tokio::test]
async fn a_new_goal_stays_not_started_while_judgement_to_dos_are_at_the_ceiling() {
    let record = Record::new("work_ceiling", 2).await;
    set_ceiling(&record, 2).await;
    let early = record.goal("early").await;
    assert!(
        record
            .shared(async |transaction| work::goal_wake(transaction, early).await)
            .await
    );
    let (stand, _) = record.stand(early).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (Reading::Running, lines(&["plan"]))
    );

    let shown = record
        .shared(async |transaction| {
            work::todo_open(transaction, &record.agent, judgement("Which wood?", false)).await
        })
        .await
        .unwrap();
    let below = record.goal("below").await;
    let (stand, _) = record.stand(below).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (Reading::Running, lines(&["plan"]))
    );

    let held = record
        .shared(async |transaction| {
            work::todo_open(transaction, &record.agent, judgement("Which finish?", true)).await
        })
        .await
        .unwrap();
    let (stand, _) = record.stand(early).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (Reading::Running, lines(&["plan"]))
    );
    let late = record.goal("late").await;
    let (stand, _) = record.stand(late).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (Reading::NotStarted, lines(&[HELD]))
    );
    let item = serde_json::to_value(
        record
            .shared(async |transaction| work::item(transaction, late.0, LEASE).await)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(item["state"], "not_started");
    assert_eq!(item["detail"], json!([HELD]));
    let busy = record.goal("busy").await;
    record.add(busy, &[task("sand", &[])]).await;
    let (stand, _) = record.stand(busy).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (Reading::Waiting, lines(&["to start: sand"]))
    );

    record
        .shared(async |transaction| {
            work::todo_close(transaction, shown, Some("oak"), EndedBy::Person, None).await
        })
        .await;
    let (stand, _) = record.stand(late).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (Reading::Running, lines(&["plan"]))
    );

    record
        .shared(async |transaction| {
            work::todo_close(transaction, held, Some("oil"), EndedBy::Person, None).await
        })
        .await;
    set_ceiling(&record, 1).await;
    record
        .shared(async |transaction| {
            work::todo_open(
                transaction,
                &record.agent,
                todo(None, None, "Buy the stain"),
            )
            .await
        })
        .await
        .unwrap();
    let plain = record.goal("plain").await;
    let (stand, _) = record.stand(plain).await;
    assert_eq!(
        (stand.reading, stand.detail),
        (Reading::Running, lines(&["plan"]))
    );
}

#[tokio::test]
async fn a_waiting_run_clears_machine_gpu_and_chosen_tool_for_failover() {
    let record = Record::new("work_run_waits_reset", 2).await;
    let see = async |name: &str, tool: &str, gpu_index: u32| {
        let machine = record.machine(name).await;
        let facts = work::Facts {
            os: work::Os::Linux,
            arch: "x86_64".to_owned(),
            cpus: 32,
            memory: 128_000,
            gpus: vec![work::Gpu {
                index: gpu_index,
                memory: 24_000,
            }],
            permissions: work::Permissions::default(),
            unconfined: Vec::new(),
            user_setup: Vec::new(),
            slots: 1,
            gpu_slots: 1,
            steady: true,
            fast_link: true,
        };
        record
            .shared(async |transaction| {
                work::machine_seen(transaction, machine, &[tool.to_owned()], &facts).await
            })
            .await;
        machine
    };
    let one = see("one", "claude", 0).await;
    let two = see("two", "codex", 1).await;

    let goal = record.goal("failover").await;
    let mut untyped = task("untyped", &[]);
    untyped.needs = work::TaskNeeds::own(work::Needs {
        gpu_memory: Some(16_000),
        ..Default::default()
    });
    let mut pinned_tool = task("explicit", &[]);
    pinned_tool.tool = Some("claude".to_owned());
    let tasks = record.add(goal, &[untyped, pinned_tool]).await;

    let run = record.queue(tasks[0], None).await.unwrap();
    let claimed = record
        .shared(async |transaction| {
            work::run_claim(transaction, one, &["claude".to_owned()], &[0], LEASE).await
        })
        .await
        .expect("machine one claims untyped run");
    assert_eq!(claimed.run, run);
    assert_eq!(claimed.tool.as_deref(), Some("claude"));
    assert_eq!(claimed.gpu, Some(0));

    let until = SystemTime::now() + Duration::from_millis(150);
    let waited = record
        .shared(async |transaction| {
            work::run_waits(transaction, run, claimed.claim, until, "usage limit").await
        })
        .await;
    assert!(waited);

    let item = serde_json::to_value(
        record
            .shared(async |transaction| work::item(transaction, tasks[0].0, LEASE).await)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(item["task"]["runs"][0]["state"], "queued");
    assert_eq!(item["task"]["runs"][0]["machine"], Value::Null);
    let row = record
        .one(
            "SELECT coalesce(tool, '<null>') || ' ' || coalesce(machine_id::text, '<null>') || ' ' || coalesce(gpu::text, '<null>')
             FROM work.runs WHERE run_id = $1",
            run.0,
        )
        .await;
    assert_eq!(row, "<null> <null> <null>");

    let too_early = record
        .shared(async |transaction| {
            work::run_claim(transaction, two, &["codex".to_owned()], &[1], LEASE).await
        })
        .await;
    assert_eq!(too_early, None, "not_before has not passed yet");

    tokio::time::sleep(Duration::from_millis(200)).await;
    let failover = record
        .shared(async |transaction| {
            work::run_claim(transaction, two, &["codex".to_owned()], &[1], LEASE).await
        })
        .await
        .expect("machine two claims untyped run after not_before");
    assert_eq!(failover.run, run);
    assert_eq!(failover.tool.as_deref(), Some("codex"));
    assert_eq!(failover.gpu, Some(1));

    // A task that names its own tool keeps it when run_waits requeues the run.
    let explicit_run = record.queue(tasks[1], Some("claude")).await.unwrap();
    let explicit_claim = record
        .shared(async |transaction| {
            work::run_claim(transaction, one, &["claude".to_owned()], &[0], LEASE).await
        })
        .await
        .expect("machine one claims explicit-tool run");
    assert_eq!(explicit_claim.run, explicit_run);
    let waited = record
        .shared(async |transaction| {
            work::run_waits(
                transaction,
                explicit_run,
                explicit_claim.claim,
                SystemTime::now(),
                "usage limit",
            )
            .await
        })
        .await;
    assert!(waited);
    let wrong_tool = record
        .shared(async |transaction| {
            work::run_claim(transaction, two, &["codex".to_owned()], &[1], LEASE).await
        })
        .await;
    assert_eq!(
        wrong_tool, None,
        "explicit-tool run keeps its tool and rejects codex"
    );
    let resumed = record
        .shared(async |transaction| {
            work::run_claim(transaction, one, &["claude".to_owned()], &[0], LEASE).await
        })
        .await
        .expect("machine one reclaims explicit-tool run");
    assert_eq!(resumed.run, explicit_run);
    assert_eq!(resumed.tool.as_deref(), Some("claude"));
}
