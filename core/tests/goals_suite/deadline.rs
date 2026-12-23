use std::collections::BTreeSet;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, Utc};
use lina_core::goals::deadline::{self, DeadlineSpec, EditOrigin, MoveOutcome, TaskDue};
use lina_core::goals::{self, GoalId, TaskId};
use lina_core::memory::impact::{self, Request};
use lina_core::memory::milestones::{
    self, ClaimId, Correction, Due as MilestoneDue, Milestone, MilestoneId,
};
use lina_core::memory::ontology::Consumer;
use lina_core::scheduler::{self, Move, RoutineChange, RoutineId, RoutineKind, TargetKind, tick};
use lina_core::store::{AgentId, Store};
use uuid::Uuid;

use crate::{db_init, new_task, open_goal, owner, store};

fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

fn date(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

fn time(text: &str) -> NaiveTime {
    NaiveTime::parse_from_str(text, "%H:%M:%S").unwrap()
}

fn alpha() -> AgentId {
    AgentId::new("alpha")
}

fn openapi_nullable(node: &serde_json::Value) -> serde_json::Value {
    match node {
        serde_json::Value::Array(items) => items.iter().map(openapi_nullable).collect(),
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if k != "nullable" {
                    out.insert(k.clone(), openapi_nullable(v));
                }
            }
            if map.get("nullable") == Some(&serde_json::json!(true))
                && let Some(kind) = out.get_mut("type")
            {
                *kind = serde_json::json!([kind.clone(), "null"]);
            }
            serde_json::Value::Object(out)
        }
        _ => node.clone(),
    }
}

fn assert_task_item_schema(value: &serde_json::Value) {
    static V: std::sync::OnceLock<jsonschema::Validator> = std::sync::OnceLock::new();
    let validator = V.get_or_init(|| {
        let doc: serde_json::Value = serde_norway::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../contracts/openapi/goals.yaml"
        )))
        .unwrap();
        let spec = openapi_nullable(&doc);
        jsonschema::draft7::new(&serde_json::json!({
            "$ref": "#/components/schemas/TaskItem",
            "components": spec["components"]
        }))
        .unwrap()
    });
    if let Err(err) = validator.validate(value) {
        panic!("TaskItem violates contracts/openapi/goals.yaml: {err}\n{value}");
    }
}

async fn set_agent_zone(db: &crate::support::Database, agent: &str, zone: &str) {
    let o = owner(db).await;
    o.execute(
        "UPDATE world.agents SET timezone = $2 WHERE agent_id = $1",
        &[&agent, &zone],
    )
    .await
    .unwrap();
}

async fn seed_milestone(
    db: &crate::support::Database,
    s: &Store,
    deliverable: &str,
    kind: &str,
    due: Option<MilestoneDue>,
) -> (MilestoneId, Option<ClaimId>) {
    let agent = alpha();
    let line_id = if due.is_some() {
        let o = owner(db).await;
        Some(
            o.query_one(
                "INSERT INTO memory.lines (agent_id, at, grade, text, who)
                 VALUES ('alpha', '2030-01-01', 'owner', 'Schedule note', 'person:owner')
                 RETURNING line_id",
                &[],
            )
            .await
            .unwrap()
            .get::<_, i64>(0),
        )
    } else {
        None
    };
    s.scoped(&agent, async |tx| {
        let page_id: i64 = match tx
            .query_opt(
                "SELECT page_id FROM memory.pages WHERE type = 'project' AND title = 'Album'",
                &[],
            )
            .await?
        {
            Some(row) => row.get(0),
            None => {
                let slug: String = tx
                    .query_one(
                        "SELECT memory.page_for('project', 'Album', '{}', true, true)",
                        &[],
                    )
                    .await?
                    .get(0);
                tx.query_one("SELECT page_id FROM memory.pages WHERE slug = $1", &[&slug])
                    .await?
                    .get(0)
            }
        };
        let milestone = milestones::milestone_for(
            tx,
            Milestone {
                project_page_id: page_id,
                deliverable,
                kind,
                occurrence: 1,
            },
            true,
        )
        .await?
        .expect("milestone created");
        let claim = match (due, line_id) {
            (Some(due), Some(line_id)) => {
                let src = format!("src-{deliverable}-{kind}-{}", Uuid::new_v4());
                let change = milestones::correct(
                    tx,
                    milestone,
                    Correction {
                        due,
                        line_id,
                        origin_key: "owner",
                        source_key: &src,
                    },
                )
                .await?;
                Some(change.claim)
            }
            _ => None,
        };
        Ok((milestone, claim))
    })
    .await
    .unwrap()
}

async fn plan_bound_tasks(s: &Store, goal: GoalId, specs: &[(&str, DeadlineSpec)]) -> Vec<TaskId> {
    let tasks: Vec<_> = specs
        .iter()
        .map(|(title, _)| new_task(title, &[]))
        .collect();
    let deadlines: Vec<_> = specs.iter().map(|(_, spec)| Some(spec.clone())).collect();
    let agent = alpha();
    s.scoped(&agent, async |tx| {
        goals::plan_change_in(tx, goal, &tasks, &[], None, &deadlines)
            .await
            .map_err(|e| match e {
                goals::DeadlineError::Store(s) => s,
                other => panic!("plan_change_in failed: {other}"),
            })
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn two_milestones_bind_tasks_and_persist_across_restart_with_items_and_brief() {
    let db = db_init("deadline_persist", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let (m1, c1) = seed_milestone(
        &db,
        &s,
        "Original",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let (m2, c2) = seed_milestone(
        &db,
        &s,
        "Demo",
        "demo",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;

    let spec = |milestone| DeadlineSpec {
        milestone,
        lead: TimeDelta::days(2),
        reminder_lead: TimeDelta::days(1),
        reminder_at: Some(time("09:00:00")),
    };
    let ids = plan_bound_tasks(
        &s,
        goal,
        &[("Prep final", spec(m1)), ("Prep demo", spec(m2))],
    )
    .await;
    let (t1, t2) = (ids[0], ids[1]);
    drop(s);

    // Reconnect to verify persistence across a restart.
    let s = store(&db, 4).await;
    let expected_rem = instant("2030-01-15T00:00:00Z"); // 2030-01-15 09:00 Asia/Seoul
    for (task, milestone, claim) in [(t1, m1, c1), (t2, m2, c2)] {
        let dl = sc!(&s, "alpha", |tx| goals::deadline::read(tx, task).await).unwrap();
        eq!(dl.milestone_id, milestone);
        eq!(dl.claim_id, claim);
        eq!(
            dl.due,
            TaskDue::Date {
                date: date("2030-01-16"),
                zone: "Asia/Seoul".into(),
            }
        );
        eq!(dl.version, 1);
        eq!(dl.auto_version, 1);
        eq!(dl.reminder_auto_version, 1);
        eq!(dl.edit_origin, EditOrigin::Agent);

        let rem = dl.reminder.expect("reminder scheduled");
        eq!(rem.state, "waiting");
        eq!(rem.version, 1);
        eq!(rem.due_at, Some(expected_rem));
        eq!(rem.zone, "Asia/Seoul");

        let due_date: String = q1!(
            &s,
            "SELECT due::text FROM goals.items WHERE item_id = $1",
            task.0
        );
        eq!(due_date, "2030-01-16");

        let item = sc!(&s, "alpha", |tx| goals::item(tx, task.0, Duration::ZERO)
            .await)
        .unwrap();
        let val = serde_json::to_value(&item).unwrap();
        assert_task_item_schema(&val);
        eq!(val["due"], "2030-01-16");
        eq!(val["task"]["deadline"]["reminder"]["state"], "waiting");

        let (target_kind, target_id): (String, Uuid) = sh!(&s, |tx| {
            let r = tx
                .query_one(
                    "SELECT follow_up_target_kind, follow_up_target_id FROM public.routines WHERE routine_id = $1",
                    &[&rem.follow_up_id],
                )
                .await?;
            Ok((r.get(0), r.get(1)))
        });
        eq!((target_kind.as_str(), target_id), ("task", task.0));

        let once_key = scheduler::follow_up_once_key(rem.follow_up_id, 1);
        let (out_state, out_deliver): (String, SystemTime) = sh!(&s, |tx| {
            let r = tx
                .query_one(
                    "SELECT state, deliver_after FROM public.outgoing WHERE once_key = $1",
                    &[&once_key],
                )
                .await?;
            Ok((r.get(0), r.get(1)))
        });
        eq!(out_state, "pending");
        eq!(DateTime::<Utc>::from(out_deliver), expected_rem);
    }

    let brief1 = sc!(&s, "alpha", |tx| goals::test_read_task(tx, goal, 1).await).unwrap();
    ok!(brief1.contains("; due 2030-01-16"), "{brief1}");
    let brief2 = sc!(&s, "alpha", |tx| goals::test_read_task(tx, goal, 2).await).unwrap();
    ok!(brief2.contains("; due 2030-01-16"), "{brief2}");
}

#[tokio::test]
async fn unknown_milestone_claim_reads_unknown_schedules_no_reminder_and_is_not_overdue() {
    let db = db_init("deadline_unknown", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "UTC").await;
    let goal = open_goal(&s, "alpha", "Unscheduled work", None).await;
    let (m_unknown, _) = seed_milestone(&db, &s, "TBD", "other", None).await;
    let (m_timed, _) = seed_milestone(
        &db,
        &s,
        "Timed",
        "release",
        Some(MilestoneDue::Time {
            at: SystemTime::from(instant("2030-01-18T09:30:00Z")), // 18:30 Asia/Seoul
            zone: "Asia/Seoul".into(),
        }),
    )
    .await;

    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(
            tx,
            goal,
            &[
                new_task("Wait on claim", &[]),
                new_task("Timed launch", &[]),
            ],
            &[],
        )
        .await
    });
    let (t_unknown, t_timed) = (ids[0], ids[1]);
    let now = instant("2030-01-01T00:00:00Z");

    let dl = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t_unknown,
            m_unknown,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    eq!(dl.due, TaskDue::Unknown);
    eq!(dl.claim_id, None);
    eq!(dl.reminder, None);
    ok!(!dl.due.is_overdue(date("2099-12-31")));

    let item_due: Option<String> = q1!(
        &s,
        "SELECT due::text FROM goals.items WHERE item_id = $1",
        t_unknown.0
    );
    eq!(item_due, None);
    let item = sc!(&s, "alpha", |tx| goals::item(
        tx,
        t_unknown.0,
        Duration::ZERO
    )
    .await)
    .unwrap();
    let val = serde_json::to_value(&item).unwrap();
    assert_task_item_schema(&val);
    eq!(val["due"], serde_json::Value::Null);
    let routines_count: i64 = q1!(
        &s,
        "SELECT count(*) FROM public.routines WHERE follow_up_target_kind = 'task' AND follow_up_target_id = $1",
        t_unknown.0
    );
    eq!(routines_count, 0);
    let brief_unknown = sc!(&s, "alpha", |tx| goals::test_read_task(tx, goal, 1).await).unwrap();
    ok!(brief_unknown.contains("; due unknown"), "{brief_unknown}");

    // Timed milestone keeps its zone and time-of-day when reminder_at is None.
    let timed = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t_timed,
            m_timed,
            TimeDelta::days(2),
            TimeDelta::days(1),
            None,
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    eq!(
        timed.due,
        TaskDue::Time {
            at: instant("2030-01-16T09:30:00Z"),
            zone: "Asia/Seoul".into(),
        }
    );
    eq!(
        timed.reminder.unwrap().due_at,
        Some(instant("2030-01-15T09:30:00Z"))
    );
    let timed_date: String = q1!(
        &s,
        "SELECT due::text FROM goals.items WHERE item_id = $1",
        t_timed.0
    );
    eq!(timed_date, "2030-01-16");
    let timed_item = sc!(&s, "alpha", |tx| goals::item(tx, t_timed.0, Duration::ZERO)
        .await)
    .unwrap();
    assert_task_item_schema(&serde_json::to_value(&timed_item).unwrap());
}

#[tokio::test]
async fn moving_due_twice_with_same_expected_version_applies_once_and_keeps_other_task() {
    let db = db_init("deadline_stale", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let (m1, _) = seed_milestone(
        &db,
        &s,
        "Original",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let (m2, _) = seed_milestone(
        &db,
        &s,
        "Demo",
        "demo",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let now = instant("2030-01-01T00:00:00Z");
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(
            tx,
            goal,
            &[new_task("Prep final", &[]), new_task("Prep demo", &[])],
            &[],
        )
        .await
    });
    let (t1, t2) = (ids[0], ids[1]);
    let d1 = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t1,
            m1,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    let d2 = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t2,
            m2,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    let fid1 = d1.reminder.as_ref().unwrap().follow_up_id;

    let new_due = TaskDue::Date {
        date: date("2030-01-21"),
        zone: "Asia/Seoul".into(),
    };
    let move_once = || async {
        s.scoped(&alpha(), async |tx| {
            deadline::move_due_at(tx, t1, new_due.clone(), 1, EditOrigin::Person, now)
                .await
                .map_err(|e| panic!("{e}"))
        })
        .await
        .unwrap()
    };
    let (a, b) = tokio::join!(move_once(), move_once());
    let (moved, stale) = match (a, b) {
        (MoveOutcome::Moved(m), MoveOutcome::Stale { current_version })
        | (MoveOutcome::Stale { current_version }, MoveOutcome::Moved(m)) => (m, current_version),
        other => panic!("expected one Moved and one Stale, got {other:?}"),
    };
    eq!(stale, 2);
    eq!(moved.version, 2);
    eq!(moved.auto_version, 1);
    eq!(moved.due, new_due);
    let rem1 = moved.reminder.expect("reminder stays bound");
    eq!(rem1.follow_up_id, fid1);
    eq!(rem1.version, 2);
    eq!(rem1.state, "waiting");
    eq!(rem1.due_at, Some(instant("2030-01-20T00:00:00Z")));

    let pending_count: i64 = q1!(
        &s,
        "SELECT count(*) FROM public.routines WHERE follow_up_target_kind = 'task' AND follow_up_target_id = $1 AND state = 'waiting'",
        t1.0
    );
    eq!(pending_count, 1);
    let outgoing_states: Vec<(String, String)> = sh!(&s, |tx| {
        Ok(tx
            .query(
                "SELECT once_key, state FROM public.outgoing WHERE item_kind = 'follow_up' AND item_id = $1 ORDER BY once_key",
                &[&fid1.to_string()],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect())
    });
    eq!(
        outgoing_states,
        vec![
            (scheduler::follow_up_once_key(fid1, 1), "dropped".to_owned()),
            (scheduler::follow_up_once_key(fid1, 2), "pending".to_owned()),
        ]
    );

    // Other task is completely unchanged.
    let d2_after = sc!(&s, "alpha", |tx| deadline::read(tx, t2).await).unwrap();
    eq!(d2_after, d2);
}

#[tokio::test]
async fn manual_edits_preserve_auto_version_and_reminder_auto_version() {
    let db = db_init("deadline_versions", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let (m1, _) = seed_milestone(
        &db,
        &s,
        "Original",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let (m2, _) = seed_milestone(
        &db,
        &s,
        "Demo",
        "demo",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let (m3, _) = seed_milestone(
        &db,
        &s,
        "Remix",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let now = instant("2030-01-01T00:00:00Z");
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(
            tx,
            goal,
            &[
                new_task("Task edit", &[]),
                new_task("Reminder edit", &[]),
                new_task("Reconcile edit", &[]),
            ],
            &[],
        )
        .await
    });
    let (t1, t2, t3) = (ids[0], ids[1], ids[2]);
    for (task, milestone) in [(t1, m1), (t2, m2), (t3, m3)] {
        sc!(&s, "alpha", |tx| {
            deadline::bind_at(
                tx,
                task,
                milestone,
                TimeDelta::days(2),
                TimeDelta::days(1),
                Some(time("09:00:00")),
                now,
            )
            .await
            .map_err(|e| panic!("{e}"))
        });
    }

    // Person edits task 1 -> version raises, auto_version and reminder_auto_version stay.
    let MoveOutcome::Moved(d1) = sc!(&s, "alpha", |tx| {
        deadline::move_due_at(
            tx,
            t1,
            TaskDue::Date {
                date: date("2030-01-20"),
                zone: "Asia/Seoul".into(),
            },
            1,
            EditOrigin::Person,
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    }) else {
        panic!("expected Moved");
    };
    eq!(
        (d1.version, d1.auto_version, d1.reminder_auto_version),
        (2, 1, 1)
    );
    eq!(d1.reminder.as_ref().unwrap().version, 2);

    // Person edits task 2's reminder via routine_set -> follow-up version raises, reminder_auto_version stays.
    let conv: Uuid = q1!(
        &s,
        "SELECT conversation_id FROM goals.goals WHERE goal_id = $1",
        goal.0
    );
    let r2_name = format!("task-deadline-{}", t2.0);
    let new_rem = instant("2030-01-14T00:00:00Z");
    sc!(&s, "alpha", |tx| {
        scheduler::routine_set(
            tx,
            &alpha(),
            conv,
            &r2_name,
            RoutineChange {
                kind: Some(RoutineKind::FollowUp),
                at: Some(new_rem),
                zone: Some("Asia/Seoul"),
                prompt: Some("Earlier reminder."),
                target_kind: Some(TargetKind::Task),
                target_id: Some(t2.0),
                ..Default::default()
            },
            now,
        )
        .await
        .map(|r| r.unwrap())
    });
    let d2 = sc!(&s, "alpha", |tx| deadline::read(tx, t2).await).unwrap();
    eq!(
        (d2.version, d2.auto_version, d2.reminder_auto_version),
        (1, 1, 1)
    );
    let rem2 = d2.reminder.expect("reminder exists");
    eq!(rem2.version, 2);
    eq!(rem2.due_at, Some(new_rem));

    // Reconciliation advances both auto_version and reminder_auto_version.
    let MoveOutcome::Moved(d3) = sc!(&s, "alpha", |tx| {
        deadline::move_due_at(
            tx,
            t3,
            TaskDue::Date {
                date: date("2030-01-21"),
                zone: "Asia/Seoul".into(),
            },
            1,
            EditOrigin::Reconciliation,
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    }) else {
        panic!("expected Moved");
    };
    eq!(
        (d3.version, d3.auto_version, d3.reminder_auto_version),
        (2, 2, 2)
    );
    eq!(d3.reminder.as_ref().unwrap().version, 2);
}

#[tokio::test]
async fn due_change_never_rearms_fired_cancelled_or_dropped_reminder() {
    let db = db_init("deadline_no_rearm", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let (m1, _) = seed_milestone(
        &db,
        &s,
        "Fired",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let (m2, _) = seed_milestone(
        &db,
        &s,
        "Cancelled",
        "demo",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let (m3, _) = seed_milestone(
        &db,
        &s,
        "Dropped",
        "review",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let now = instant("2030-01-01T00:00:00Z");
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(
            tx,
            goal,
            &[
                new_task("Fired task", &[]),
                new_task("Cancelled task", &[]),
                new_task("Dropped task", &[]),
            ],
            &[],
        )
        .await
    });
    let (t_fired, t_cancelled, t_dropped) = (ids[0], ids[1], ids[2]);
    let mut fids = Vec::new();
    for (task, milestone) in [(t_fired, m1), (t_cancelled, m2), (t_dropped, m3)] {
        let d = sc!(&s, "alpha", |tx| {
            deadline::bind_at(
                tx,
                task,
                milestone,
                TimeDelta::days(2),
                TimeDelta::days(1),
                Some(time("09:00:00")),
                now,
            )
            .await
            .map_err(|e| panic!("{e}"))
        });
        fids.push(d.reminder.unwrap().follow_up_id);
    }
    let (f_fired, f_cancelled, f_dropped) = (fids[0], fids[1], fids[2]);

    // Cancel t_cancelled's reminder before the tick.
    ok!(sc!(&s, "alpha", |tx| {
        scheduler::routine_move(tx, &alpha(), RoutineId(f_cancelled), Move::Remove, now).await
    }));
    // Drop t_dropped before the tick so the tick drops its reminder as target_closed.
    sc!(&s, "alpha", |tx| {
        goals::plan_change(tx, goal, &[], &[(t_dropped, "no longer needed")]).await
    });
    // Backdate dropped task's state_at so closure precedes the fake-clock due time.
    ex!(
        &s,
        "UPDATE goals.tasks SET state_at = '2030-01-10T00:00:00Z' WHERE task_id = $1",
        t_dropped.0
    );

    let fire_at = instant("2030-01-15T00:00:00Z");
    let fired = tick::tick(&s, fire_at).await;
    eq!(fired.turns.len(), 1);

    let expected_states = [
        (t_fired, f_fired, "fired", Some("fired")),
        (t_cancelled, f_cancelled, "removed", None),
        (t_dropped, f_dropped, "dropped", Some("target_closed")),
    ];
    for (task, fid, expected_state, expected_decision) in expected_states {
        let moved = sc!(&s, "alpha", |tx| {
            deadline::move_due_at(
                tx,
                task,
                TaskDue::Date {
                    date: date("2030-01-25"),
                    zone: "Asia/Seoul".into(),
                },
                1,
                EditOrigin::Reconciliation,
                fire_at + TimeDelta::hours(1),
            )
            .await
            .map_err(|e| panic!("{e}"))
        });
        let MoveOutcome::Moved(d) = moved else {
            panic!("expected Moved");
        };
        let rem = d.reminder.expect("follow-up record remains attached");
        eq!(rem.follow_up_id, fid);
        eq!(rem.state, expected_state);
        eq!(rem.decision.as_deref(), expected_decision);
        let routine_rows: i64 = q1!(
            &s,
            "SELECT count(*) FROM public.routines WHERE follow_up_target_kind = 'task' AND follow_up_target_id = $1",
            task.0
        );
        eq!(routine_rows, 1);
        let pending_outgoing: i64 = q1!(
            &s,
            "SELECT count(*) FROM public.outgoing WHERE item_kind = 'follow_up' AND item_id = $1 AND state = 'pending'",
            fid.to_string()
        );
        let expected_pending = i64::from(expected_state == "fired");
        eq!(pending_outgoing, expected_pending);
    }
}

#[tokio::test]
async fn reminder_fires_once_with_fake_clock_across_racing_ticks_and_restart() {
    let db = db_init("deadline_race_restart", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let (m1, _) = seed_milestone(
        &db,
        &s,
        "Original",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let now = instant("2030-01-01T00:00:00Z");
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(tx, goal, &[new_task("Prep final", &[])], &[]).await
    });
    let task = ids[0];
    let dl = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            task,
            m1,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    let fid = dl.reminder.unwrap().follow_up_id;
    let due = instant("2030-01-15T00:00:00Z"); // 2030-01-15 09:00 Asia/Seoul

    ok!(tick::tick(&s, due - TimeDelta::seconds(1))
        .await
        .turns
        .is_empty());
    let (a, b) = tokio::join!(tick::tick(&s, due), tick::tick(&s, due));
    eq!(a.turns.len() + b.turns.len(), 1);
    drop(s);

    // Simulate process restart and race two more ticks after the reminder time.
    let s = store(&db, 4).await;
    let (c, d) = tokio::join!(
        tick::tick(&s, due + TimeDelta::hours(1)),
        tick::tick(&s, due + TimeDelta::hours(1))
    );
    eq!(c.turns.len() + d.turns.len(), 0);

    let (state, decision): (String, Option<String>) = sh!(&s, |tx| {
        let r = tx
            .query_one(
                "SELECT state, follow_up_decision FROM public.routines WHERE routine_id = $1",
                &[&fid],
            )
            .await?;
        Ok((r.get(0), r.get(1)))
    });
    eq!(
        (state.as_str(), decision.as_deref()),
        ("fired", Some("fired"))
    );
    let fire_count: i64 = q1!(
        &s,
        "SELECT count(*) FROM public.fires WHERE routine_id = $1",
        fid
    );
    eq!(fire_count, 1);
    let pending_turns: i64 = sc!(&s, "alpha", |tx| {
        Ok(tx
            .query_one(
                "SELECT count(*) FROM talk.turns t WHERE talk.pending_routine(t)",
                &[],
            )
            .await?
            .get(0))
    });
    eq!(pending_turns, 1);
    let once_keys: Vec<String> = sh!(&s, |tx| {
        Ok(tx
            .query(
                "SELECT once_key FROM public.outgoing WHERE item_kind = 'follow_up' AND item_id = $1",
                &[&fid.to_string()],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    });
    eq!(once_keys, vec![scheduler::follow_up_once_key(fid, 1)]);
}

#[tokio::test]
async fn unknown_move_and_rebind_cancel_waiting_reminder_and_drop_outgoing() {
    let db = db_init("deadline_unknown_cancel", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let (m_known, _) = seed_milestone(
        &db,
        &s,
        "Original",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let (m_unknown, _) = seed_milestone(&db, &s, "TBD", "other", None).await;
    let now = instant("2030-01-01T00:00:00Z");
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(
            tx,
            goal,
            &[
                new_task("Move unknown", &[]),
                new_task("Rebind unknown", &[]),
            ],
            &[],
        )
        .await
    });
    let (t_move, t_rebind) = (ids[0], ids[1]);
    let d_move = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t_move,
            m_known,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    let d_rebind = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t_rebind,
            m_known,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    let fid_move = d_move.reminder.unwrap().follow_up_id;
    let fid_rebind = d_rebind.reminder.unwrap().follow_up_id;

    let MoveOutcome::Moved(moved) = sc!(&s, "alpha", |tx| {
        deadline::move_due_at(tx, t_move, TaskDue::Unknown, 1, EditOrigin::Person, now)
            .await
            .map_err(|e| panic!("{e}"))
    }) else {
        panic!("expected Moved");
    };
    eq!(moved.due, TaskDue::Unknown);
    eq!(moved.reminder.as_ref().unwrap().state, "removed");
    let out_move: String = q1!(
        &s,
        "SELECT state FROM public.outgoing WHERE once_key = $1",
        scheduler::follow_up_once_key(fid_move, 1)
    );
    eq!(out_move, "dropped");

    let rebound = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t_rebind,
            m_unknown,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    eq!(rebound.due, TaskDue::Unknown);
    eq!(rebound.reminder.as_ref().unwrap().state, "removed");
    let out_rebind: String = q1!(
        &s,
        "SELECT state FROM public.outgoing WHERE once_key = $1",
        scheduler::follow_up_once_key(fid_rebind, 1)
    );
    eq!(out_rebind, "dropped");
}

#[tokio::test]
async fn outgoing_dispatcher_waits_for_follow_up_decision_and_drops_when_task_closes() {
    use lina_core::outgoing::{self, Released};

    let db = db_init("deadline_dispatch_gate", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let (m_open, _) = seed_milestone(
        &db,
        &s,
        "Open",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let (m_done, _) = seed_milestone(
        &db,
        &s,
        "Done",
        "demo",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let now = instant("2030-01-01T00:00:00Z");
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(
            tx,
            goal,
            &[new_task("Open task", &[]), new_task("Closing task", &[])],
            &[],
        )
        .await
    });
    let (t_open, t_done) = (ids[0], ids[1]);
    let d_open = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t_open,
            m_open,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    let d_done = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            t_done,
            m_done,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    let fid_open = d_open.reminder.unwrap().follow_up_id;
    let fid_done = d_done.reminder.unwrap().follow_up_id;

    // Close t_done before reminder time.
    sc!(&s, "alpha", |tx| {
        goals::plan_change(tx, goal, &[], &[(t_done, "finished early")]).await
    });
    ex!(
        &s,
        "UPDATE goals.tasks SET state_at = '2030-01-10T00:00:00Z' WHERE task_id = $1",
        t_done.0
    );

    let due = instant("2030-01-15T00:00:00Z"); // 2030-01-15 09:00 Asia/Seoul
    // Dispatcher running before scheduler tick releases neither row.
    let before = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, due, "Asia/Seoul", None).await
    });
    ok!(before.released.is_empty());

    // Scheduler tick drops t_done's follow-up and fires t_open's follow-up.
    let ticked = tick::tick(&s, due).await;
    eq!(ticked.turns.len(), 1);

    let after = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, due, "Asia/Seoul", None).await
    });
    eq!(after.released.len(), 1);
    let Released::LaterDigest { entries, .. } = &after.released[0] else {
        panic!("expected LaterDigest, got {:?}", after.released[0]);
    };
    eq!(entries.len(), 1);
    eq!(
        entries[0].title,
        "Reminder for task \"Open task\", due 2030-01-16."
    );
    let open_key = scheduler::follow_up_once_key(fid_open, 1);
    let done_key = scheduler::follow_up_once_key(fid_done, 1);
    let states: (String, String) = sh!(&s, |tx| {
        let s_open: String = tx
            .query_one(
                "SELECT state FROM public.outgoing WHERE once_key = $1",
                &[&open_key],
            )
            .await?
            .get(0);
        let s_done: String = tx
            .query_one(
                "SELECT state FROM public.outgoing WHERE once_key = $1",
                &[&done_key],
            )
            .await?
            .get(0);
        Ok((s_open, s_done))
    });
    eq!(states, ("sent".to_owned(), "dropped".to_owned()));
}

#[tokio::test]
async fn elapsed_reminder_does_not_prevent_saving_or_moving_a_future_deadline() {
    let db = db_init("deadline_past_rem", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let (m1, _) = seed_milestone(
        &db,
        &s,
        "Tomorrow",
        "final_delivery",
        Some(MilestoneDue::Date("2030-01-18".into())),
    )
    .await;
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(tx, goal, &[new_task("Short lead", &[])], &[]).await
    });
    let task = ids[0];
    // Reminder for 2030-01-16 due date is 2030-01-15 09:00 KST (00:00Z); bind at 12:00Z (after reminder, before due).
    let now = instant("2030-01-15T03:00:00Z");
    let dl = sc!(&s, "alpha", |tx| {
        deadline::bind_at(
            tx,
            task,
            m1,
            TimeDelta::days(2),
            TimeDelta::days(1),
            Some(time("09:00:00")),
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    eq!(
        dl.due,
        TaskDue::Date {
            date: date("2030-01-16"),
            zone: "Asia/Seoul".into(),
        }
    );
    eq!(dl.reminder, None);

    // Move further out so reminder becomes future -> follow-up is scheduled.
    let MoveOutcome::Moved(later) = sc!(&s, "alpha", |tx| {
        deadline::move_due_at(
            tx,
            task,
            TaskDue::Date {
                date: date("2030-01-20"),
                zone: "Asia/Seoul".into(),
            },
            1,
            EditOrigin::Person,
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    }) else {
        panic!("expected Moved");
    };
    let rem = later.reminder.expect("future reminder scheduled");
    eq!(rem.state, "waiting");
    eq!(rem.due_at, Some(instant("2030-01-19T00:00:00Z")));

    // Move closer so reminder is elapsed again -> deadline still updates and waiting reminder cancels.
    let MoveOutcome::Moved(sooner) = sc!(&s, "alpha", |tx| {
        deadline::move_due_at(
            tx,
            task,
            TaskDue::Date {
                date: date("2030-01-16"),
                zone: "Asia/Seoul".into(),
            },
            2,
            EditOrigin::Person,
            now,
        )
        .await
        .map_err(|e| panic!("{e}"))
    }) else {
        panic!("expected Moved");
    };
    eq!(
        sooner.due,
        TaskDue::Date {
            date: date("2030-01-16"),
            zone: "Asia/Seoul".into(),
        }
    );
    eq!(sooner.reminder.as_ref().unwrap().state, "removed");
    let out_state: String = q1!(
        &s,
        "SELECT state FROM public.outgoing WHERE once_key = $1",
        scheduler::follow_up_once_key(rem.follow_up_id, 1)
    );
    eq!(out_state, "dropped");
}

/// Correct a milestone, settle everyone the revision affects and return them.
async fn corrected(
    db: &crate::support::Database,
    s: &Store,
    milestone: MilestoneId,
    due: &str,
) -> BTreeSet<Consumer> {
    let line_id: i64 = owner(db)
        .await
        .query_one(
            "INSERT INTO memory.lines (agent_id, at, grade, text, who)
             VALUES ('alpha', '2030-01-01', 'owner', 'New date', 'person:owner') RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    sc!(s, "alpha", |tx| {
        let correction = Correction {
            due: MilestoneDue::Date(due.into()),
            line_id,
            origin_key: "owner",
            source_key: due,
        };
        let seq = milestones::correct(tx, milestone, correction)
            .await?
            .seq
            .unwrap();
        let request = Request {
            scope: impact::scope(tx, milestone).await?.unwrap(),
            milestone,
            seq,
        };
        let impact = impact::impact(tx, &request).await?.unwrap();
        for consumer in impact.consumers().keys() {
            impact::settle(tx, &request.scope, *consumer, seq).await?;
        }
        Ok(impact.consumers().keys().copied().collect())
    })
}

#[tokio::test]
async fn a_correction_reaches_the_bound_task_and_every_reminder_it_was_given() {
    let db = db_init("deadline_uses", &["alpha"]);
    let s = store(&db, 4).await;
    set_agent_zone(&db, "alpha", "Asia/Seoul").await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let due = || Some(MilestoneDue::Date("2030-01-18".into()));
    let (original, _) = seed_milestone(&db, &s, "Original", "final_delivery", due()).await;
    let (demo, _) = seed_milestone(&db, &s, "Original", "demo", due()).await;
    let (remix, _) = seed_milestone(&db, &s, "Remix", "final_delivery", due()).await;
    let (undated, _) = seed_milestone(&db, &s, "Encore", "release", None).await;
    let spec = |milestone| DeadlineSpec {
        reminder_at: Some(time("09:00:00")),
        ..DeadlineSpec::new(milestone, TimeDelta::days(2))
    };
    let tasks = plan_bound_tasks(
        &s,
        goal,
        &[
            ("Prep final", spec(original)),
            ("Prep demo", spec(demo)),
            ("Prep remix", spec(remix)),
            ("Prep encore", spec(undated)),
        ],
    )
    .await;
    let read = async |task| sc!(&s, "alpha", |tx| deadline::read(tx, task).await).unwrap();
    let follow_up = async |task| read(task).await.reminder.unwrap().follow_up_id.as_u128();
    let task = |id: TaskId| Consumer::Task(id.0.as_u128());
    let first = Consumer::Reminder(follow_up(tasks[0]).await);
    eq!(
        corrected(&db, &s, original, "2030-01-23").await,
        BTreeSet::from([task(tasks[0]), first])
    );

    // An undated milestone gives its task no reminder until a move creates one.
    eq!(
        corrected(&db, &s, undated, "2030-02-10").await,
        BTreeSet::from([task(tasks[3])])
    );
    sc!(&s, "alpha", |tx| {
        let due = TaskDue::Date {
            date: date("2030-02-08"),
            zone: "Asia/Seoul".into(),
        };
        deadline::move_due(tx, tasks[3], due, 1, EditOrigin::Reconciliation)
            .await
            .map_err(|e| panic!("{e}"))
    });
    let late = Consumer::Reminder(follow_up(tasks[3]).await);
    eq!(
        corrected(&db, &s, undated, "2030-02-12").await,
        BTreeSet::from([task(tasks[3]), late])
    );

    // Binding to another milestone moves the task and its reminder with it.
    sc!(&s, "alpha", |tx| {
        let to = spec(remix);
        deadline::bind(
            tx,
            tasks[1],
            to.milestone,
            to.lead,
            to.reminder_lead,
            to.reminder_at,
        )
        .await
        .map_err(|e| panic!("{e}"))
    });
    let moved = Consumer::Reminder(follow_up(tasks[1]).await);
    eq!(
        corrected(&db, &s, demo, "2030-01-24").await,
        BTreeSet::new()
    );
    let stayed = Consumer::Reminder(follow_up(tasks[2]).await);
    eq!(
        corrected(&db, &s, remix, "2030-01-25").await,
        BTreeSet::from([task(tasks[1]), moved, task(tasks[2]), stayed])
    );
}

#[tokio::test]
async fn a_task_rebound_by_another_agent_leaves_the_private_milestone() {
    let db = db_init("deadline_rebind", &["alpha", "beta"]);
    let s = store(&db, 4).await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let due = Some(MilestoneDue::Date("2030-01-18".into()));
    let (private, _) = seed_milestone(&db, &s, "Original", "final_delivery", due).await;
    let c = owner(&db).await;
    c.batch_execute("SELECT memory.page_for('project', 'Shared', '{}', false, true)")
        .await
        .unwrap();
    let shared: Uuid = c
        .query_one(
            "SELECT memory.milestone_for(page_id, 'Original', 'demo', 1, true)
             FROM memory.pages WHERE title = 'Shared'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let spec = DeadlineSpec::new(private, TimeDelta::days(1));
    let task = plan_bound_tasks(&s, goal, &[("Prep final", spec)]).await[0];
    let day = TimeDelta::days(1);
    sc!(&s, "beta", |tx| {
        deadline::bind(tx, task, MilestoneId(shared), day, day, None)
            .await
            .map_err(|e| panic!("{e}"))
    });
    eq!(
        corrected(&db, &s, private, "2030-01-24").await,
        BTreeSet::new()
    );
}

#[tokio::test]
async fn a_bind_during_a_correction_waits_and_uses_the_new_claim() {
    let db = db_init("deadline_bind_order", &["alpha"]);
    let s = store(&db, 4).await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let first = Some(MilestoneDue::Date("2030-01-18".into()));
    let (milestone, _) = seed_milestone(&db, &s, "Original", "final_delivery", first).await;
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(tx, goal, &[new_task("Prep final", &[])], &[]).await
    });
    let c = owner(&db).await;
    c.batch_execute("SET lina.agent_id = 'alpha'; BEGIN")
        .await
        .unwrap();
    let corrected: Uuid = c
        .query_one(
            "SELECT claim FROM memory.correct_milestone($1, NULL, '2030-01-23', NULL,
                 (SELECT max(line_id) FROM memory.lines), 'owner', 'open')",
            &[&milestone.0],
        )
        .await
        .unwrap()
        .get(0);
    let (started, ready) = tokio::sync::oneshot::channel::<i32>();
    let agent = alpha();
    let bind = s.scoped(&agent, async |tx| {
        let pid = tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0);
        started.send(pid).unwrap();
        let day = TimeDelta::days(1);
        deadline::bind(tx, ids[0], milestone, day, day, None)
            .await
            .map_err(|e| panic!("{e}"))
            .unwrap();
        Ok(())
    });
    let (done, ()) = tokio::join!(bind, async {
        let pid = ready.await.unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            while !c
                .query_one(
                    "SELECT pg_backend_pid() = ANY (pg_blocking_pids($1))",
                    &[&pid],
                )
                .await
                .unwrap()
                .get::<_, bool>(0)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the bind waits for this correction");
        c.batch_execute("COMMIT").await.unwrap();
    });
    done.unwrap();
    let used: Uuid = c
        .query_one(
            "SELECT claim_id FROM goals.task_deadlines WHERE task_id = $1",
            &[&ids[0].0],
        )
        .await
        .unwrap()
        .get(0);
    eq!(used, corrected);
}

#[tokio::test]
async fn a_correction_during_a_bind_waits_and_captures_the_new_task() {
    let db = db_init("deadline_bind_race", &["alpha"]);
    let s = store(&db, 4).await;
    let goal = open_goal(&s, "alpha", "Album release", None).await;
    let first = Some(MilestoneDue::Date("2030-01-18".into()));
    let (milestone, _) = seed_milestone(&db, &s, "Original", "final_delivery", first).await;
    let ids = sc!(&s, "alpha", |tx| {
        goals::plan_change(tx, goal, &[new_task("Prep final", &[])], &[]).await
    });
    let watcher = owner(&db).await;
    let (bound, ready) = tokio::sync::oneshot::channel::<i32>();
    let agent = alpha();
    let bind = s.scoped(&agent, async |tx| {
        let spec = DeadlineSpec::new(milestone, TimeDelta::days(2));
        deadline::bind(tx, ids[0], spec.milestone, spec.lead, spec.reminder_lead, None)
            .await
            .map_err(|e| panic!("{e}"))
            .unwrap();
        let pid: i32 = tx.query_one("SELECT pg_backend_pid()", &[]).await?.get(0);
        bound.send(pid).unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            while !watcher
                .query_one(
                    "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE $1 = ANY (pg_blocking_pids(pid)))",
                    &[&pid],
                )
                .await
                .unwrap()
                .get::<_, bool>(0)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the correction waits for this bind");
        Ok(())
    });
    let (done, found) = tokio::join!(bind, async {
        ready.await.unwrap();
        corrected(&db, &s, milestone, "2030-01-23").await
    });
    done.unwrap();
    ok!(found.contains(&Consumer::Task(ids[0].0.as_u128())));
}
