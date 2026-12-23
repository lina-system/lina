use std::collections::BTreeSet;
use std::time::Duration;

use chrono::TimeDelta;
use lina_core::goals::deadline::{
    self, Deadline, DeadlineError, DeadlineSpec, EditOrigin, MoveOutcome, TaskDue,
};
use lina_core::goals::{self, TaskId};
use lina_core::memory::impact::{self, Root, Scope};
use lina_core::memory::milestones::{self, Change, Correction, Due, MilestoneId};
use lina_core::memory::ontology::Consumer;
use lina_core::store::Store;
use tokio_postgres::Client;

use crate::deadline::{instant, plan_bound_tasks, seed_milestone, time};
use crate::{db_init, new_task, open_goal, owner, plan, store};

const AGENT: &str = "alpha";
const SCOPE: Scope = Scope {
    agent_id: AGENT,
    holder: "owner",
};

async fn bind(s: &Store, task: TaskId, milestone: MilestoneId) -> Deadline {
    sc!(s, AGENT, |tx| deadline::bind_at(
        tx,
        task,
        milestone,
        TimeDelta::days(2),
        TimeDelta::days(1),
        Some(time("09:00:00")),
        instant("2030-01-01T00:00:00Z"),
    )
    .await
    .map_err(|error| match error {
        goals::DeadlineError::Store(error) => error,
        other => panic!("bind failed: {other}"),
    }))
}

async fn evidence(o: &Client) -> i64 {
    o.query_one(
        "INSERT INTO memory.lines (agent_id, at, grade, text, who)
         VALUES ('alpha', '2030-01-02', 'owner', 'Schedule change', 'person:owner') RETURNING line_id",
        &[],
    )
    .await
    .unwrap()
    .get(0)
}

async fn move_to(s: &Store, milestone: MilestoneId, line_id: i64, date: &str) -> Change {
    sc!(s, AGENT, |tx| milestones::correct(
        tx,
        milestone,
        Correction {
            due: Due::Date(date.into()),
            line_id,
            origin_key: "owner",
            source_key: date,
        }
    )
    .await)
}

fn uses(bound: &Deadline, task: TaskId) -> BTreeSet<Consumer> {
    let reminder = bound.reminder.as_ref().unwrap().follow_up_id;
    [
        Consumer::Task(task.0.as_u128()),
        Consumer::Reminder(reminder.as_u128()),
    ]
    .into()
}

async fn captured(s: &Store, change: &Change) -> BTreeSet<Consumer> {
    let (seq, root) = (change.seq.unwrap(), Root::Claim(change.claim.0));
    let read = sc!(s, AGENT, |tx| impact::impact(tx, SCOPE, seq, root).await);
    read.unwrap().consumers().keys().copied().collect()
}

#[tokio::test]
async fn a_correction_captures_its_own_task_and_reminder_and_no_neighbour() {
    let db = db_init("impact_example", &[AGENT]);
    let s = store(&db, 4).await;
    let o = owner(&db).await;
    let goal = open_goal(&s, AGENT, "Album", None).await;
    let mut seeded = Vec::new();
    for (deliverable, kind) in [
        ("Original", "final_delivery"),
        ("Original", "demo"),
        ("Remix", "final_delivery"),
    ] {
        let due = Some(Due::Date("2030-01-18".into()));
        seeded.push(seed_milestone(&db, &s, deliverable, kind, due).await.0);
    }
    let (original, demo, remix) = (seeded[0], seeded[1], seeded[2]);
    let tasks = plan(
        &s,
        goal,
        &["Original", "Demo", "Remix"].map(|title| new_task(title, &[])),
    )
    .await;
    // The remix task carries the final milestone's id. Only its kind tells the two apart.
    o.execute(
        "UPDATE goals.tasks SET task_id=$1 WHERE task_id=$2",
        &[&original.0, &tasks[2].0],
    )
    .await
    .unwrap();
    let bound = bind(&s, tasks[0], original).await;
    bind(&s, tasks[1], demo).await;
    let remixed = bind(&s, TaskId(original.0), remix).await;

    let line = evidence(&o).await;
    let change = move_to(&s, original, line, "2030-01-23").await;
    let expected = uses(&bound, tasks[0]);
    assert_eq!(captured(&s, &change).await, expected);
    let stored: i32 = o
        .query_one(
            "SELECT captured FROM memory.impact_runs WHERE agent_id='alpha' AND seq=$1",
            &[&change.seq],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, 2);

    // Once those are applied, the walk from the new claim still finds the same two.
    for consumer in &expected {
        sc!(&s, AGENT, |tx| impact::settle(tx, *consumer).await);
    }
    assert_eq!(captured(&s, &change).await, expected);

    // A rebound task leaves its old milestone.
    bind(&s, tasks[0], remix).await;
    let change = move_to(&s, remix, line, "2030-01-24").await;
    let mut both = expected.clone();
    both.extend(uses(&remixed, TaskId(original.0)));
    assert_eq!(captured(&s, &change).await, both);
    let change = move_to(&s, original, line, "2030-01-25").await;
    let current: i64 = o
        .query_one(
            "SELECT count(*) FROM memory.impact_captures WHERE agent_id='alpha' AND seq=$1",
            &[&change.seq],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(current, 0);
}

#[tokio::test]
async fn a_plan_that_binds_two_scopes_waits_for_the_first_before_it_holds_the_second() {
    let db = db_init("impact_plan_scopes", &[AGENT]);
    let s = store(&db, 4).await;
    let o = owner(&db).await;
    let goal = open_goal(&s, AGENT, "Album", None).await;
    let due = Some(Due::Date("2030-01-18".into()));
    let (private, _) = seed_milestone(&db, &s, "Original", "demo", due).await;
    o.batch_execute("SELECT memory.lock_scope('*','owner'), memory.page_for('project','Single','{}',false,true)")
        .await
        .unwrap();
    let shared: uuid::Uuid = o
        .query_one(
            "SELECT memory.milestone_for(page_id,'Single','demo',1,true) FROM memory.pages WHERE title='Single'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let spec = |milestone| DeadlineSpec {
        milestone,
        lead: TimeDelta::days(2),
        reminder_lead: TimeDelta::days(1),
        reminder_at: None,
    };
    let scope = "SELECT FROM memory.graph_scopes WHERE agent_id=$1 FOR UPDATE NOWAIT";
    o.batch_execute("BEGIN").await.unwrap();
    o.execute(scope, &[&"*"]).await.unwrap();
    let bound = [
        ("Private", spec(private)),
        ("Shared", spec(MilestoneId(shared))),
    ];
    let (planned, free) = tokio::join!(plan_bound_tasks(&s, goal, &bound), async {
        waited_on(&o).await;
        let free = o.execute(scope, &[&AGENT]).await;
        o.batch_execute("ROLLBACK").await.unwrap();
        free
    });
    assert_eq!((planned.len(), free.unwrap()), (2, 1));
}

/// Waits until some transaction waits for the one open on `o`.
async fn waited_on(o: &Client) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !o
            .query_one(
                "SELECT EXISTS (SELECT FROM pg_stat_activity
                 WHERE pg_backend_pid() = ANY (pg_blocking_pids(pid)))",
                &[],
            )
            .await
            .unwrap()
            .get::<_, bool>(0)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("another transaction must wait for this one");
}

#[tokio::test]
async fn a_reminder_that_a_moved_deadline_creates_is_captured_by_the_next_correction() {
    let db = db_init("impact_new_reminder", &[AGENT]);
    let s = store(&db, 4).await;
    let o = owner(&db).await;
    let goal = open_goal(&s, AGENT, "Album", None).await;
    let (milestone, _) = seed_milestone(&db, &s, "Original", "demo", None).await;
    let task = plan(&s, goal, &[new_task("Prepare", &[])]).await[0];
    assert!(bind(&s, task, milestone).await.reminder.is_none());

    let due = TaskDue::Date {
        date: "2030-01-21".parse().unwrap(),
        zone: "Asia/Seoul".into(),
    };
    let now = instant("2030-01-01T00:00:00Z");
    let moved = sc!(&s, AGENT, |tx| Ok(deadline::move_due_at(
        tx,
        task,
        due,
        1,
        EditOrigin::Person,
        now
    )
    .await
    .unwrap()));
    let MoveOutcome::Moved(moved) = moved else {
        panic!("expected a moved deadline");
    };
    let change = move_to(&s, milestone, evidence(&o).await, "2030-01-23").await;
    assert_eq!(captured(&s, &change).await, uses(&moved, task));
}

#[tokio::test]
async fn a_binding_to_a_milestone_that_is_not_visible_is_an_error() {
    let db = db_init("impact_hidden_milestone", &[AGENT]);
    let s = store(&db, 4).await;
    let goal = open_goal(&s, AGENT, "Album", None).await;
    let task = plan(&s, goal, &[new_task("Prepare", &[])]).await[0];
    let bound = sc!(&s, AGENT, |tx| Ok(deadline::bind_at(
        tx,
        task,
        MilestoneId(uuid::Uuid::new_v4()),
        TimeDelta::days(2),
        TimeDelta::days(1),
        None,
        instant("2030-01-01T00:00:00Z"),
    )
    .await));
    assert!(
        matches!(bound, Err(DeadlineError::MilestoneNotVisible(id)) if id == task),
        "{bound:?}"
    );
}

#[tokio::test]
async fn a_binding_made_during_a_correction_reads_the_new_claim() {
    let db = db_init("impact_bind_race", &[AGENT]);
    let s = store(&db, 4).await;
    let o = owner(&db).await;
    let goal = open_goal(&s, AGENT, "Album", None).await;
    let due = Some(Due::Date("2030-01-18".into()));
    let (milestone, _) = seed_milestone(&db, &s, "Original", "demo", due).await;
    let task = plan(&s, goal, &[new_task("Prepare", &[])]).await[0];
    let line = evidence(&o).await;

    o.batch_execute("SET lina.agent_id='alpha'; BEGIN")
        .await
        .unwrap();
    let claim: uuid::Uuid = o
        .query_one(
            "SELECT claim FROM memory.correct_milestone($1,NULL,'2030-01-23',NULL,$2,'owner','moved')",
            &[&milestone.0, &line],
        )
        .await
        .unwrap()
        .get(0);
    let (bound, ()) = tokio::join!(bind(&s, task, milestone), async {
        waited_on(&o).await;
        o.batch_execute("COMMIT").await.unwrap();
    });
    assert_eq!(bound.claim_id.unwrap().0, claim);
}
