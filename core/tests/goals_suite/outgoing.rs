use chrono::{DateTime, TimeDelta, Utc};
use lina_core::goals::{self, EndedBy, NewTodo, OpenedBy};
use lina_core::outgoing::{
    self, Attention, Class, DndState, InterruptionLevel, Kind, NewOutgoing, NewRisk, OutgoingError,
    Purpose, Released,
};
use lina_core::permissions;
use lina_core::store::AgentId;
use reqwest::Method;
use serde_json::json;

use crate::magpie::Magpie;
use crate::server::Core;
use crate::{
    api_json, close_todo, db_init, events_after, new_task, open_goal, open_todo, plan, queue,
    revise_settings, store,
};

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

#[tokio::test(flavor = "multi_thread")]
async fn same_transaction_recording_once_key_and_restart_safe_single_delivery() {
    let db = db_init("outgoing_same_tx", &["alpha"]);
    let s = store(&db, 2).await;
    let now = utc("2026-12-14T03:00:00Z");

    let opts = vec!["Proceed".to_owned(), "Cancel".to_owned()];
    let todo = open_todo(
        &s,
        "alpha",
        NewTodo {
            goal: None,
            task: None,
            what: "Confirm release",
            why: "Needs owner sign-off",
            recommend: "Proceed",
            material: "",
            once_key: None,
            options: &opts,
            due: Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()),
            judgement: true,
            held: false,
            opened_by: OpenedBy::Agent,
        },
    )
    .await
    .unwrap();

    // Recorded atomically in the same transaction as todo_open.
    let count: i64 = q1!(
        &s,
        "SELECT count(*) FROM public.outgoing WHERE item_kind = 'todo' AND item_id = $1",
        todo.0.to_string()
    );
    eq!(count, 1);

    // Duplicate once_key is deduplicated cleanly.
    let dup = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Question,
                purpose: Some(Purpose::Attention),
                item_kind: Some("todo"),
                item_id: Some(&todo.0.to_string()),
                title: "Confirm release",
                body: "",
                attention: Some(Attention {
                    question: "Confirm release".to_owned(),
                    options: opts.clone(),
                    recommended: "Proceed".to_owned(),
                }),
                due_at: Some(now),
                deliver_after: None,
                once_key: Some(&format!("todo:{}", todo.0)),
                blocking: true,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            now,
            "UTC",
        )
        .await
        .unwrap())
    });
    eq!(dup, None);

    // First dispatcher pass releases once; second pass (simulating restart) releases nothing.
    let first = sh!(&s, |tx| outgoing::dispatch_due(tx, now, "UTC", None).await);
    eq!(first.released.len(), 1);
    let second = sh!(&s, |tx| outgoing::dispatch_due(tx, now, "UTC", None).await);
    ok!(second.released.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn each_stop_of_a_resumed_goal_is_recorded_once() {
    let db = db_init("outgoing_second_stop", &["alpha"]);
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "Check delivery", None).await;
    let recorded = "SELECT count(*) FROM public.outgoing
        WHERE kind = 'goal_end' AND item_kind = 'goal' AND item_id = $1";
    let unsent = format!("{recorded} AND state IN ('pending', 'held')");

    ok!(sh!(&s, |tx| goals::goal_stop(tx, goal, "First stop").await));
    let first: i64 = q1!(&s, recorded, goal.0.to_string());
    eq!(first, 1);

    ok!(sh!(&s, |tx| goals::goal_resume(tx, goal).await));
    let running: i64 = q1!(&s, &unsent, goal.0.to_string());
    eq!(
        running,
        0,
        "a goal that runs again is not reported as stopped"
    );
    ok!(sh!(&s, |tx| goals::goal_stop(tx, goal, "Second stop").await));
    let second: i64 = q1!(&s, recorded, goal.0.to_string());
    eq!(second, 2);
    let told: i64 = q1!(&s, &unsent, goal.0.to_string());
    eq!(told, 1);

    // Stopping a stopped goal is not another stop.
    ok!(!sh!(&s, |tx| goals::goal_stop(tx, goal, "Second stop").await));
    let repeated: i64 = q1!(&s, recorded, goal.0.to_string());
    eq!(repeated, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn permission_decisions_create_no_outgoing_row() {
    let db = db_init("outgoing_no_perm_row", &["alpha"]);
    let s = store(&db, 2).await;

    let before: i64 = q1!(&s, "SELECT count(*) FROM public.outgoing");
    sh!(&s, |tx| {
        permissions::decision::act(
            tx,
            &AgentId::new("alpha"),
            "command: ls",
            "allowed by policy without asking",
            &json!({"rule": "policy"}),
        )
        .await
    });
    let decisions: i64 = q1!(&s, "SELECT count(*) FROM permissions.decisions");
    eq!(decisions, 1);
    let after: i64 = q1!(&s, "SELECT count(*) FROM public.outgoing");
    eq!(before, after);
}

#[tokio::test(flavor = "multi_thread")]
async fn four_purposes_mid_run_blocking_and_core_only_risk() {
    let db = db_init("outgoing_purposes", &["alpha"]);
    let s = store(&db, 2).await;
    let now = utc("2026-12-14T03:00:00Z");

    // 1. Missing purpose is refused.
    let err = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Notice,
                purpose: None,
                item_kind: None,
                item_id: None,
                title: "No purpose",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: None,
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            now,
            "UTC",
        )
        .await
        .unwrap_err())
    });
    ok!(matches!(err, OutgoingError::MissingPurpose));

    // 2. Risk is core-only: record() refuses it, record_risk() writes it as `now`.
    let risk_err = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Risk,
                purpose: Some(Purpose::Answer),
                item_kind: None,
                item_id: None,
                title: "Spoofed risk",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: None,
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            now,
            "UTC",
        )
        .await
        .unwrap_err())
    });
    ok!(matches!(risk_err, OutgoingError::RiskCoreOnly));

    let risk_id = sh!(&s, |tx| {
        Ok(outgoing::record_risk(
            tx,
            NewRisk {
                agent: "alpha",
                purpose: Purpose::Answer,
                item_kind: Some("node"),
                item_id: Some("node-1"),
                title: "Node unreachable",
                body: "Heartbeat timed out",
                attention: None,
                once_key: Some("risk:node-1"),
            },
            now,
        )
        .await
        .unwrap()
        .unwrap())
    });
    let risk_class: String = q1!(
        &s,
        "SELECT class FROM public.outgoing WHERE id = $1",
        risk_id.0
    );
    eq!(risk_class, "now");

    // 3. Attention without structured question/options/recommended is refused.
    let att_err = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Question,
                purpose: Some(Purpose::Attention),
                item_kind: None,
                item_id: None,
                title: "Missing payload",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: None,
                blocking: true,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            now,
            "UTC",
        )
        .await
        .unwrap_err())
    });
    ok!(matches!(att_err, OutgoingError::InvalidAttention(_)));

    // 4. Mid-run progress cannot be sent as `result`, and non-result/non-attention is blocked while a run is active.
    let goal = open_goal(&s, "alpha", "Ship feature", None).await;
    let tasks = plan(&s, goal, &[new_task("Implement", &[])]).await;
    let _run = queue(&s, tasks[0], None).await.unwrap();
    let goal_str = goal.0.to_string();

    let mid_result = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::GoalEnd,
                purpose: Some(Purpose::Result),
                item_kind: Some("goal"),
                item_id: Some(&goal_str),
                title: "Halfway update",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: None,
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            now,
            "UTC",
        )
        .await
        .unwrap_err())
    });
    ok!(matches!(mid_result, OutgoingError::GoalNotDoneAndVerified));

    let mid_answer = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Notice,
                purpose: Some(Purpose::Answer),
                item_kind: Some("goal"),
                item_id: Some(&goal_str),
                title: "Still working",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: None,
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            now,
            "UTC",
        )
        .await
        .unwrap_err())
    });
    ok!(matches!(mid_answer, OutgoingError::MidRunBlocked));

    // 5. At most one acknowledgement per request/item.
    let ack1 = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Notice,
                purpose: Some(Purpose::Acknowledgement),
                item_kind: Some("request"),
                item_id: Some("req-42"),
                title: "On it",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: None,
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            now,
            "UTC",
        )
        .await
        .unwrap())
    });
    ok!(ack1.is_some());

    let ack2 = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Notice,
                purpose: Some(Purpose::Acknowledgement),
                item_kind: Some("request"),
                item_id: Some("req-42"),
                title: "Still on it",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: None,
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            now,
            "UTC",
        )
        .await
        .unwrap_err())
    });
    ok!(matches!(ack2, OutgoingError::DuplicateAcknowledgement));
}

#[tokio::test(flavor = "multi_thread")]
async fn upgrade_only_promotion_with_fake_clock_and_no_downgrade() {
    let db = db_init("outgoing_upgrade_only", &["alpha"]);
    let s = store(&db, 2).await;

    let day1 = utc("2026-12-14T03:00:00Z"); // 12:00 KST
    let day2_due = utc("2026-12-15T09:00:00Z"); // 18:00 KST next day
    let day2_morning = utc("2026-12-15T01:00:00Z"); // 10:00 KST next day

    let id = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Approval,
                purpose: Some(Purpose::Attention),
                item_kind: Some("todo"),
                item_id: Some("todo-upgrade"),
                title: "Approve budget",
                body: "",
                attention: Some(Attention {
                    question: "Approve budget?".to_owned(),
                    options: vec!["Approve".to_owned(), "Deny".to_owned()],
                    recommended: "Approve".to_owned(),
                }),
                due_at: Some(day2_due),
                deliver_after: None,
                once_key: Some("upgrade:1"),
                blocking: true,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            day1,
            "Asia/Seoul",
        )
        .await
        .unwrap()
        .unwrap())
    });

    // Starts as `later` on day 1.
    let class1: String = q1!(&s, "SELECT class FROM public.outgoing WHERE id = $1", id.0);
    eq!(class1, "later");

    // On day 2, dispatcher promotes it to `now` and pushes once.
    let batch = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, day2_morning, "Asia/Seoul", None).await
    });
    eq!(batch.promoted, vec![id]);
    eq!(batch.released.len(), 1);

    // Downgrade is refused.
    let down = sh!(&s, |tx| {
        Ok(outgoing::upgrade_class(tx, id, Class::Later)
            .await
            .unwrap_err())
    });
    ok!(matches!(
        down,
        OutgoingError::ClassDowngradeNotAllowed {
            from: Class::Now,
            to: Class::Later
        }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn dnd_api_holds_during_quiet_flushes_summary_after_and_telegram_feed_follows() {
    let db = db_init("outgoing_dnd_and_channels", &["alpha"]);
    let s = store(&db, 2).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);

    // Use a far-future window so a live Core's background dispatcher never expires DND on wall clock.
    let t0 = utc("2099-01-01T10:00:00Z");
    let t_until = t0 + TimeDelta::hours(1);

    let seq_before: i64 = q1!(&s, "SELECT coalesce(max(seq), 0) FROM public.events");

    // Set 1-hour DND via app-token PUT /settings/dnd.
    let (status, put_body) = api_json(
        &core,
        Method::PUT,
        "/settings/dnd",
        None,
        Some(&json!({
            "enabled": true,
            "until": outgoing::dnd::format_rfc3339(t_until),
            "zone": "UTC"
        })),
    )
    .await;
    eq!(status, 200);
    ok!(put_body["enabled"].is_boolean());

    // Stop the live core before exercising fake-clock dispatch_due so its background dispatcher
    // cannot race with our deterministic sweep assertions.
    drop(core);

    // Appended exactly 1 settings event.
    let evs = events_after(&s, seq_before).await;
    let settings_events: Vec<_> = evs.iter().filter(|(src, _, _)| src == "settings").collect();
    eq!(settings_events.len(), 1);

    // Record a `reach_out` (must be held during DND) and a `risk` (must break through DND).
    sh!(&s, |tx| {
        outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::ReachOut,
                purpose: Some(Purpose::Answer),
                item_kind: None,
                item_id: None,
                title: "Casual check-in",
                body: "How is it going?",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: Some("dnd:reach"),
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            t0,
            "UTC",
        )
        .await
        .unwrap();
        outgoing::record_risk(
            tx,
            NewRisk {
                agent: "alpha",
                purpose: Purpose::Answer,
                item_kind: Some("storage"),
                item_id: Some("backup-1"),
                title: "Backup failed",
                body: "Disk full",
                attention: None,
                once_key: Some("dnd:risk"),
            },
            t0,
        )
        .await
        .unwrap();
        Ok(())
    });

    // During DND (t0 + 10m): risk passes through immediately, reach_out is held.
    let during = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, t0 + TimeDelta::minutes(10), "UTC", None).await
    });
    eq!(during.released.len(), 1);
    eq!(during.held.len(), 1);

    // Restart core while DND is still active (until 2099): badge and released feed see only risk.
    let core = Core::start(&db, &magpie);

    // Badge count counts open `now` excluding `reach_out` -> 1 (the risk row).
    let (badge_status, badge_body) =
        api_json(&core, Method::GET, "/outgoing/badge", None, None).await;
    eq!(badge_status, 200);
    eq!(badge_body["count"], 1);

    // Telegram released feed during DND sees only the risk row, NOT the held reach_out.
    let (rel_status, rel_during) = api_json(
        &core,
        Method::GET,
        "/outgoing/released?agent=alpha",
        None,
        None,
    )
    .await;
    eq!(rel_status, 200);
    eq!(rel_during["released"].as_array().unwrap().len(), 1);
    eq!(rel_during["released"][0]["title"], "Backup failed");

    // After 1 hour (t_until): DND auto-expires, held reach_out flushes as 1 title-list DndSummary.
    let after = sh!(&s, |tx| outgoing::dispatch_due(tx, t_until, "UTC", None)
        .await);
    ok!(!after.dnd_active);
    eq!(after.released.len(), 1);
    match &after.released[0] {
        Released::DndSummary { titles, .. } => {
            eq!(titles.as_slice(), ["Casual check-in"]);
        }
        other => panic!("expected DndSummary, got {other:?}"),
    }

    // Telegram released feed after DND now includes the released reach_out.
    let (_, rel_after) = api_json(
        &core,
        Method::GET,
        "/outgoing/released?agent=alpha",
        None,
        None,
    )
    .await;
    eq!(rel_after["released"].as_array().unwrap().len(), 2);

    // GET /settings/dnd works with app token.
    let (get_status, _) = api_json(&core, Method::GET, "/settings/dnd", None, None).await;
    eq!(get_status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn todos_times_silent_digest_and_drop_on_view_or_close() {
    let db = db_init("outgoing_digest_and_drop", &["alpha"]);
    let s = store(&db, 2).await;

    revise_settings(&s, &json!({"todos": {"times": ["09:00", "18:00"]}})).await;

    let t_morning = utc("2026-12-14T08:00:00Z");
    let t_slot = utc("2026-12-14T09:00:00Z");

    sh!(&s, |tx| {
        outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Report,
                purpose: Some(Purpose::Answer),
                item_kind: Some("report"),
                item_id: Some("rep-1"),
                title: "Weekly summary",
                body: "All clear",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: Some("digest:rep-1"),
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            t_morning,
            "UTC",
        )
        .await
        .unwrap();
        outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::FollowUp,
                purpose: Some(Purpose::Answer),
                item_kind: Some("todo"),
                item_id: Some("todo-seen"),
                title: "Seen before slot",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: Some("digest:todo-seen"),
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            t_morning,
            "UTC",
        )
        .await
        .unwrap();
        Ok(())
    });

    // Before 09:00 slot, nothing is released.
    let before = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, utc("2026-12-14T08:30:00Z"), "UTC", None).await
    });
    ok!(before.released.is_empty());

    // Person views `todo-seen` before 09:00 -> dropped, never pushed.
    let dropped = sh!(&s, |tx| outgoing::drop_for_item(tx, "todo", "todo-seen")
        .await);
    eq!(dropped, 1);

    // At 09:00 slot, only `rep-1` is released in one silent LaterDigest.
    let at_slot = sh!(&s, |tx| outgoing::dispatch_due(tx, t_slot, "UTC", None)
        .await);
    eq!(at_slot.released.len(), 1);
    match &at_slot.released[0] {
        Released::LaterDigest { entries, .. } => {
            eq!(entries.len(), 1);
            eq!(entries[0].agent, "alpha");
            eq!(entries[0].title, "Weekly summary");
        }
        other => panic!("expected LaterDigest, got {other:?}"),
    }

    // Closing a todo drops any unsent outgoing row for it.
    let todo = open_todo(
        &s,
        "alpha",
        NewTodo {
            goal: None,
            task: None,
            what: "Pick color",
            why: "",
            recommend: "Blue",
            material: "",
            once_key: None,
            options: &["Blue".to_owned(), "Green".to_owned()],
            due: None,
            judgement: false,
            held: false,
            opened_by: OpenedBy::Agent,
        },
    )
    .await
    .unwrap();
    ok!(close_todo(&s, todo, Some("Blue"), EndedBy::Person).await);
    let state: String = q1!(
        &s,
        "SELECT state FROM public.outgoing WHERE item_kind = 'todo' AND item_id = $1",
        todo.0.to_string()
    );
    eq!(state, "dropped");

    // Ensure DndState round-trip via write_dnd + read_dnd works directly (for Stage 2 `quiet` adapter).
    let dnd = DndState {
        enabled: true,
        until: None,
        daily_start: Some("22:00".to_owned()),
        daily_end: Some("07:00".to_owned()),
        zone: Some("Asia/Seoul".to_owned()),
        override_until_next_window: None,
    };
    let written = sh!(&s, |tx| {
        Ok(outgoing::write_dnd(
            tx,
            &dnd,
            &json!({"kind": "agent", "agent": "alpha"}),
            t_slot,
            "Asia/Seoul",
        )
        .await
        .unwrap())
    });
    ok!(written.status.active);
    let read_back = sh!(&s, |tx| outgoing::read_dnd(tx, t_slot, "Asia/Seoul").await);
    eq!(read_back.daily_start.as_deref(), Some("22:00"));
}

#[tokio::test(flavor = "multi_thread")]
async fn dnd_release_cannot_skip_the_next_daily_start() {
    let db = db_init("outgoing_dnd_release", &["alpha"]);
    let s = store(&db, 2).await;
    let noon = utc("2026-12-15T12:00:00+09:00");
    let start = utc("2026-12-15T22:00:00+09:00");
    let end = utc("2026-12-16T07:00:00+09:00");
    let timed = DndState {
        enabled: true,
        until: Some("2026-12-16T10:00:00+09:00".to_owned()),
        daily_start: Some("22:00".to_owned()),
        daily_end: Some("07:00".to_owned()),
        ..Default::default()
    };
    let release = DndState {
        enabled: false,
        override_until_next_window: timed.status(noon, "Asia/Seoul").ends_at,
        until: None,
        ..timed
    };
    let saved = sh!(&s, |tx| {
        Ok(
            outgoing::write_dnd(tx, &release, &json!({"kind": "app"}), noon, "Asia/Seoul")
                .await
                .unwrap(),
        )
    });
    eq!(
        saved.status.override_until_next_window,
        Some(outgoing::dnd::format_rfc3339(start))
    );
    for (at, active) in [
        (start - TimeDelta::seconds(1), false),
        (start, true),
        (end - TimeDelta::seconds(1), true),
        (end, false),
    ] {
        let read = sh!(&s, |tx| outgoing::read_dnd(tx, at, "Asia/Seoul").await);
        eq!(read.active, active);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dnd_release_uses_the_next_instant_of_a_repeated_start() {
    let db = db_init("outgoing_dnd_repeated_start", &["alpha"]);
    let s = store(&db, 2).await;
    let first = utc("2026-11-01T01:30:00-04:00");
    let second = utc("2026-11-01T01:30:00-05:00");
    let tomorrow = utc("2026-11-02T01:30:00-05:00");
    let release = DndState {
        daily_start: Some("01:30".to_owned()),
        daily_end: Some("02:30".to_owned()),
        zone: Some("America/New_York".to_owned()),
        override_until_next_window: Some("2026-11-02T10:00:00-05:00".to_owned()),
        ..Default::default()
    };
    let one_second = TimeDelta::seconds(1);
    for (at, next) in [
        (first - one_second, first),
        (first, second),
        (utc("2026-11-01T01:45:00-04:00"), second),
        (second - one_second, second),
        (second, tomorrow),
        (second + one_second, tomorrow),
    ] {
        sh!(&s, |tx| {
            outgoing::write_dnd(tx, &release, &json!({"kind": "app"}), at, "UTC")
                .await
                .unwrap();
            Ok(())
        });
        let saved = sh!(&s, |tx| outgoing::read_dnd(tx, at, "UTC").await);
        ok!(!saved.active);
        eq!(
            saved.override_until_next_window,
            Some(outgoing::dnd::format_rfc3339(next))
        );
        let resumed = sh!(&s, |tx| outgoing::read_dnd(tx, next, "UTC").await);
        ok!(resumed.active);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replaying_an_answer_from_another_client_keeps_the_other_held_card_open() {
    let db = db_init("outgoing_held_replay", &["alpha"]);
    let s = store(&db, 2).await;
    let now = outgoing::now_utc();
    let until = now + TimeDelta::hours(1);
    let dnd = DndState {
        enabled: true,
        until: Some(outgoing::dnd::format_rfc3339(until)),
        ..Default::default()
    };
    sh!(&s, |tx| {
        outgoing::write_dnd(tx, &dnd, &json!({"kind": "app"}), now, "UTC")
            .await
            .unwrap();
        Ok(())
    });
    let options = ["Blue".to_owned(), "Green".to_owned()];
    let card = |what| NewTodo {
        options: &options,
        recommend: "Blue",
        opened_by: OpenedBy::Agent,
        ..crate::new_todo(None, None, what)
    };
    let a = open_todo(&s, "alpha", card("Cover color")).await.unwrap();
    let b = open_todo(&s, "alpha", card("Spine color")).await.unwrap();
    let during = sh!(&s, |tx| outgoing::dispatch_due(tx, now, "UTC", None).await);
    eq!(during.held.len(), 2);

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let path = format!("/goals/items/{}/answer", a.0);
    let answer = json!({"option": "Green"});
    let first = crate::api_req(Method::POST, &core, &path, Some(crate::server::TOKEN), None)
        .header("X-Lina-Client", "mobile")
        .json(&answer)
        .send()
        .await
        .unwrap();
    eq!(first.status().as_u16(), 200);
    let (status, _) = api_json(&core, Method::POST, &path, None, Some(&answer)).await;
    eq!(status, 409);

    let after = sh!(&s, |tx| outgoing::dispatch_due(tx, until, "UTC", None)
        .await);
    let [Released::DndSummary { titles, .. }] = after.released.as_slice() else {
        panic!("expected one summary, got {:?}", after.released);
    };
    eq!(titles.as_slice(), ["Spine color"]);
    let (status, item) = api_json(
        &core,
        Method::GET,
        &format!("/goals/items/{}", b.0),
        None,
        None,
    )
    .await;
    eq!(status, 200);
    eq!(item["state"], "waiting");
    eq!(item["todo"]["answer"], serde_json::Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn held_row_promoted_to_due_today_is_reevaluated_and_released_during_active_dnd() {
    let db = db_init("outgoing_held_reeval_dnd", &["alpha"]);
    let s = store(&db, 2).await;

    let day1 = utc("2026-12-14T10:00:00Z");
    let day2_morning = utc("2026-12-15T08:00:00Z");
    let day2_due = utc("2026-12-15T12:00:00Z");
    let dnd_until = utc("2026-12-16T00:00:00Z");

    // Enable DND covering both day 1 and day 2.
    let dnd = DndState {
        enabled: true,
        until: Some(outgoing::dnd::format_rfc3339(dnd_until)),
        daily_start: None,
        daily_end: None,
        zone: Some("UTC".to_owned()),
        override_until_next_window: None,
    };
    sh!(&s, |tx| {
        outgoing::write_dnd(tx, &dnd, &json!({"kind": "app"}), day1, "UTC")
            .await
            .unwrap();
        Ok(())
    });

    let id = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Approval,
                purpose: Some(Purpose::Attention),
                item_kind: Some("todo"),
                item_id: Some("todo-held-promote"),
                title: "Approve wire transfer",
                body: "",
                attention: Some(Attention {
                    question: "Approve wire transfer?".to_owned(),
                    options: vec!["Approve".to_owned(), "Cancel".to_owned()],
                    recommended: "Approve".to_owned(),
                }),
                due_at: Some(day2_due),
                deliver_after: None,
                once_key: Some("held-promote:1"),
                blocking: true,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            day1,
            "UTC",
        )
        .await
        .unwrap()
        .unwrap())
    });

    // Day 1 under DND: due tomorrow, so held.
    let b1 = sh!(&s, |tx| outgoing::dispatch_due(tx, day1, "UTC", None).await);
    ok!(b1.dnd_active);
    eq!(b1.held, vec![id]);
    ok!(b1.released.is_empty());

    // Day 2 while DND is STILL active: promoted to `now` and immediately released as DND exception.
    let b2 = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, day2_morning, "UTC", None).await
    });
    ok!(b2.dnd_active);
    eq!(b2.promoted, vec![id]);
    eq!(b2.released.len(), 1);
    let state: String = q1!(&s, "SELECT state FROM public.outgoing WHERE id = $1", id.0);
    eq!(state, "sent");
}

#[tokio::test(flavor = "multi_thread")]
async fn released_feed_cursor_preserves_microseconds_and_tie_breaks_equal_timestamps() {
    let db = db_init("outgoing_cursor_precision", &["alpha"]);
    let s = store(&db, 2).await;

    // Sub-second timestamp with non-zero microseconds.
    let ts = utc("2026-12-14T10:00:00.456789Z");

    sh!(&s, |tx| {
        for i in 1..=2 {
            outgoing::record_risk(
                tx,
                NewRisk {
                    agent: "alpha",
                    purpose: Purpose::Answer,
                    item_kind: Some("node"),
                    item_id: Some(&format!("n-{i}")),
                    title: &format!("Alert {i}"),
                    body: "check",
                    attention: None,
                    once_key: Some(&format!("cursor:{i}")),
                },
                ts,
            )
            .await
            .unwrap();
        }
        Ok(())
    });

    let batch = sh!(&s, |tx| outgoing::dispatch_due(tx, ts, "UTC", None).await);
    eq!(batch.released.len(), 2);

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);

    // Page 1: limit=1 returns first row with microsecond sent_at_rfc3339.
    let (st1, page1) = api_json(
        &core,
        Method::GET,
        "/outgoing/released?agent=alpha&limit=1",
        None,
        None,
    )
    .await;
    eq!(st1, 200);
    let rows1 = page1["released"].as_array().unwrap();
    eq!(rows1.len(), 1);
    let sent1 = rows1[0]["sent_at_rfc3339"].as_str().unwrap();
    let id1 = rows1[0]["id"].as_str().unwrap();
    ok!(
        sent1.contains(".456789Z"),
        "expected microseconds in {sent1}"
    );

    // Page 2: using (after, after_id) returns the second row at the exact same timestamp, not a duplicate.
    let (st2, page2) = api_json(
        &core,
        Method::GET,
        &format!("/outgoing/released?agent=alpha&limit=1&after={sent1}&after_id={id1}"),
        None,
        None,
    )
    .await;
    eq!(st2, 200);
    let rows2 = page2["released"].as_array().unwrap();
    eq!(rows2.len(), 1);
    let sent2 = rows2[0]["sent_at_rfc3339"].as_str().unwrap();
    let id2 = rows2[0]["id"].as_str().unwrap();
    ne!(id1, id2);

    // Page 3: polling again with last (after, after_id) returns empty (no duplicate replay).
    let (st3, page3) = api_json(
        &core,
        Method::GET,
        &format!("/outgoing/released?agent=alpha&limit=10&after={sent2}&after_id={id2}"),
        None,
        None,
    )
    .await;
    eq!(st3, 200);
    ok!(page3["released"].as_array().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn badge_clears_when_delivered_item_is_resolved_and_web_push_obeys_dispatcher() {
    let db = db_init("outgoing_badge_and_webpush", &["alpha"]);
    let s = store(&db, 2).await;

    // Subscribe one device so push::push_owed computes Web Push messages.
    sh!(&s, |tx| {
        lina_core::push::push_subscribe(
            tx,
            "https://fcm.googleapis.com/fcm/send/test-dev",
            &[4u8; 65],
            &[1u8; 16],
            None,
            None,
        )
        .await?;
        Ok(())
    });

    let t0 = utc("2026-12-14T10:00:00Z");
    let t_until = t0 + TimeDelta::hours(1);

    // Enable 1-hour DND.
    let dnd = DndState {
        enabled: true,
        until: Some(outgoing::dnd::format_rfc3339(t_until)),
        daily_start: None,
        daily_end: None,
        zone: Some("UTC".to_owned()),
        override_until_next_window: None,
    };
    sh!(&s, |tx| {
        outgoing::write_dnd(tx, &dnd, &json!({"kind": "app"}), t0, "UTC")
            .await
            .unwrap();
        Ok(())
    });

    // Agent opens a future-due question during DND: must NOT be owed as Web Push while held.
    let future_todo = open_todo(
        &s,
        "alpha",
        NewTodo {
            goal: None,
            task: None,
            what: "Pick next week venue",
            why: "",
            recommend: "Room A",
            material: "",
            once_key: None,
            options: &["Room A".to_owned(), "Room B".to_owned()],
            // Far-future due day: the live Core started below would otherwise promote and resend
            // this todo on the wall-clock due day.
            due: Some(chrono::NaiveDate::from_ymd_opt(2099, 12, 20).unwrap()),
            judgement: true,
            held: false,
            opened_by: OpenedBy::Agent,
        },
    )
    .await
    .unwrap();

    let during = sh!(&s, |tx| outgoing::dispatch_due(tx, t0, "UTC", None).await);
    eq!(during.held.len(), 1);
    let owed_during = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    ok!(
        owed_during.is_empty(),
        "future-due agent todo held under DND must not be pushed via Web Push"
    );

    // After DND ends: flushed as DndSummary and owed via Web Push with passive interruptionLevel.
    let after = sh!(&s, |tx| outgoing::dispatch_due(tx, t_until, "UTC", None)
        .await);
    eq!(after.released.len(), 1);
    let owed_after = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    eq!(owed_after.len(), 1);
    let msg: serde_json::Value = serde_json::from_str(&owed_after[0].message).unwrap();
    eq!(msg["title"], "While quiet");
    eq!(msg["interruptionLevel"], "passive");
    ok!(msg["body"]
        .as_str()
        .unwrap()
        .contains("Pick next week venue"));

    // Record a `report` (`later`) and release it at a `todos.times` slot -> owed as LaterDigest Web Push.
    revise_settings(&s, &json!({"todos": {"times": ["12:00"]}})).await;
    sh!(&s, |tx| {
        outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Report,
                purpose: Some(Purpose::Answer),
                item_kind: Some("report"),
                item_id: Some("rep-webpush"),
                title: "Daily summary",
                body: "All tasks verified",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: Some("webpush:rep-1"),
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            t_until,
            "UTC",
        )
        .await
        .unwrap();
        Ok(())
    });
    let t_digest = utc("2026-12-14T12:00:00Z");
    sh!(&s, |tx| outgoing::dispatch_due(tx, t_digest, "UTC", None)
        .await);
    let owed_digest = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    ok!(owed_digest.iter().any(|o| {
        let v: serde_json::Value = serde_json::from_str(&o.message).unwrap();
        v["title"] == "Waiting items"
            && v["interruptionLevel"] == "passive"
            && v["body"]
                .as_str()
                .unwrap_or_default()
                .contains("Daily summary")
    }));

    // Record and release a `now` risk item -> badge = 1.
    let risk_id = sh!(&s, |tx| {
        Ok(outgoing::record_risk(
            tx,
            NewRisk {
                agent: "alpha",
                purpose: Purpose::Answer,
                item_kind: Some("storage"),
                item_id: Some("disk-1"),
                title: "Disk nearly full",
                body: "95 percent used",
                attention: None,
                once_key: Some("badge-clear:disk-1"),
            },
            t_digest,
        )
        .await
        .unwrap()
        .unwrap())
    });
    sh!(&s, |tx| outgoing::dispatch_due(tx, t_digest, "UTC", None)
        .await);

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);

    let (_, badge_open) = api_json(&core, Method::GET, "/outgoing/badge", None, None).await;
    eq!(badge_open["count"], 1);

    // Mark the delivered item as seen -> badge clears to 0 while delivery state stays `sent`.
    let (seen_st, seen_body) = api_json(
        &core,
        Method::POST,
        "/outgoing/seen",
        None,
        Some(&json!({"item_kind": "storage", "item_id": "disk-1"})),
    )
    .await;
    eq!(seen_st, 200);
    eq!(seen_body["dropped"], 1);

    let (_, badge_cleared) = api_json(&core, Method::GET, "/outgoing/badge", None, None).await;
    eq!(badge_cleared["count"], 0);

    let (state, resolved): (String, bool) = sh!(&s, |tx| {
        let row = tx
            .query_one(
                "SELECT state, resolved_at IS NOT NULL FROM public.outgoing WHERE id = $1",
                &[&risk_id.0],
            )
            .await?;
        Ok((row.get(0), row.get(1)))
    });
    eq!(state, "sent");
    ok!(resolved);
    let _ = future_todo;
}

#[tokio::test(flavor = "multi_thread")]
async fn badge_count_change_does_not_resend_shown_push_and_approval_keeps_wording() {
    let db = db_init("outgoing_badge_no_resend_and_wording", &["alpha"]);
    let s = store(&db, 2).await;

    sh!(&s, |tx| {
        lina_core::push::push_subscribe(
            tx,
            "https://fcm.googleapis.com/fcm/send/test-dev",
            &[4u8; 65],
            &[1u8; 16],
            None,
            None,
        )
        .await?;
        Ok(())
    });

    let t0 = utc("2026-12-14T10:00:00Z");

    // Open an approval todo due today and attach an approval payload.
    let approval_todo = open_todo(
        &s,
        "alpha",
        NewTodo {
            goal: None,
            task: None,
            what: "raw command title",
            why: "needs approval",
            recommend: "approve",
            material: "",
            once_key: None,
            options: &["approve".to_owned(), "deny".to_owned()],
            due: Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()),
            judgement: false,
            held: false,
            opened_by: OpenedBy::Agent,
        },
    )
    .await
    .unwrap();
    let approval_payload = json!({
        "tool": "bash",
        "command": "rm -rf /tmp/demo",
        "kind": "command",
        "summary": "Delete /tmp/demo"
    });
    sh!(&s, |tx| {
        lina_core::goals::todo_approval(tx, approval_todo, &approval_payload).await
    });

    // Release the approval via the outgoing dispatcher and mark it shown on the device.
    sh!(&s, |tx| outgoing::dispatch_due(tx, t0, "UTC", None).await);
    let owed1 = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    eq!(owed1.len(), 1);
    let msg1: serde_json::Value = serde_json::from_str(&owed1[0].message).unwrap();
    if let Some(expected_words) = lina_core::permissions::words::of_approval(&approval_payload) {
        eq!(msg1["title"], expected_words.text);
        eq!(msg1["worded"], true);
        ok!(msg1.get("recommend").is_none());
    }
    sh!(&s, |tx| {
        lina_core::push::push_shown(
            tx,
            &owed1[0].subscription.id,
            &owed1[0].tag,
            Some(&owed1[0].message),
        )
        .await
    });

    // Record and release a second `now` item, changing badge_count from 1 to 2.
    sh!(&s, |tx| {
        outgoing::record_risk(
            tx,
            NewRisk {
                agent: "alpha",
                purpose: Purpose::Answer,
                item_kind: Some("storage"),
                item_id: Some("disk-2"),
                title: "Second alert",
                body: "98 percent used",
                attention: None,
                once_key: Some("badge-no-resend:disk-2"),
            },
            t0 + TimeDelta::seconds(5),
        )
        .await
        .unwrap();
        Ok(())
    });
    sh!(&s, |tx| {
        outgoing::dispatch_due(tx, t0 + TimeDelta::seconds(5), "UTC", None).await
    });

    // Only the new storage alert is owed; the already-shown approval must NOT be resent due to badge change.
    let owed2 = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    eq!(owed2.len(), 1);
    eq!(owed2[0].tag, "storage:disk-2");
}

#[tokio::test(flavor = "multi_thread")]
async fn todo_open_computes_due_at_in_person_timezone() {
    let db = db_init("outgoing_todo_timezone", &["alpha"]);
    let s = store(&db, 2).await;

    // Configure person's timezone via settings.dnd.zone (fallback when world.agents is RLS-hidden in shared tx).
    revise_settings(
        &s,
        &json!({"dnd": {"enabled": false, "zone": "Asia/Seoul"}}),
    )
    .await;

    let todo_id = open_todo(
        &s,
        "alpha",
        NewTodo {
            goal: None,
            task: None,
            what: "Check Seoul deadline",
            why: "",
            recommend: "",
            material: "",
            once_key: None,
            options: &[],
            due: Some(chrono::NaiveDate::from_ymd_opt(2026, 12, 20).unwrap()),
            judgement: false,
            held: false,
            opened_by: OpenedBy::Agent,
        },
    )
    .await
    .unwrap();

    // 2026-12-20 23:59:59 Asia/Seoul (+09:00) == 2026-12-20T14:59:59Z (not 23:59:59Z).
    let due_sys: Option<std::time::SystemTime> = q1!(
        &s,
        "SELECT due_at FROM public.outgoing WHERE item_kind = 'todo' AND item_id = $1",
        todo_id.0.to_string()
    );
    let due_utc = chrono::DateTime::<chrono::Utc>::from(due_sys.unwrap());
    eq!(
        outgoing::dnd::format_rfc3339(due_utc),
        "2026-12-20T14:59:59Z"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn delivered_later_digest_promotes_to_now_on_due_day_and_sends_single_once() {
    let db = db_init("outgoing_digest_promote_due", &["alpha"]);
    let s = store(&db, 2).await;

    revise_settings(&s, &json!({"todos": {"times": ["09:00", "18:00"]}})).await;

    // Far-future days: the live Core started below runs its own dispatcher on the wall clock,
    // which would promote this row first once the real date reaches the due day.
    let day1 = utc("2099-12-14T01:00:00Z"); // 10:00 KST Dec 14
    let day1_slot = utc("2099-12-14T09:00:00Z"); // 18:00 KST Dec 14
    let day2_due = utc("2099-12-15T14:59:59Z"); // 23:59:59 KST Dec 15
    let day2_morning = utc("2099-12-15T00:30:00Z"); // 09:30 KST Dec 15

    let id = sh!(&s, |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Question,
                purpose: Some(Purpose::Attention),
                item_kind: Some("todo"),
                item_id: Some("todo-digest-due"),
                title: "Approve quarterly budget",
                body: "Needs sign-off by tomorrow",
                attention: Some(Attention {
                    question: "Approve quarterly budget".to_owned(),
                    options: vec!["Approve".to_owned(), "Hold".to_owned()],
                    recommended: "Approve".to_owned(),
                }),
                due_at: Some(day2_due),
                deliver_after: None,
                once_key: Some("digest-promote:1"),
                blocking: true,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            day1,
            "Asia/Seoul",
        )
        .await
        .unwrap()
        .unwrap())
    });

    // Day 1 at 18:00 KST: delivered once in a passive LaterDigest (`state = 'sent'`).
    let first = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, day1_slot, "Asia/Seoul", None).await
    });
    ok!(first.promoted.is_empty());
    eq!(first.released.len(), 1);
    ok!(matches!(first.released[0], Released::LaterDigest { .. }));

    let (state1, class1, kind1): (String, String, String) = sh!(&s, |tx| {
        let row = tx
            .query_one(
                "SELECT state, class, delivery_kind FROM public.outgoing WHERE id = $1",
                &[&id.0],
            )
            .await?;
        Ok((row.get(0), row.get(1), row.get(2)))
    });
    eq!(state1, "sent");
    eq!(class1, "later");
    eq!(kind1, "later_digest");

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let (_, badge_before) = api_json(&core, Method::GET, "/outgoing/badge", None, None).await;
    eq!(badge_before["count"], 0);

    // Day 2: due today in Asia/Seoul -> promoted to `now`, counted in badge, delivered once as Single.
    let second = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, day2_morning, "Asia/Seoul", None).await
    });
    eq!(second.promoted, vec![id]);
    eq!(second.released.len(), 1);
    match &second.released[0] {
        Released::Single { row, interruption } => {
            eq!(row.id, id);
            eq!(row.class, Class::Now);
            eq!(row.delivery_kind, "single");
            eq!(*interruption, InterruptionLevel::TimeSensitive);
        }
        other => panic!("expected Single on due day, got {other:?}"),
    }

    let (_, badge_after) = api_json(&core, Method::GET, "/outgoing/badge", None, None).await;
    eq!(badge_after["count"], 1);

    // Subsequent sweeps do not re-promote or duplicate delivery.
    let third = sh!(&s, |tx| {
        outgoing::dispatch_due(
            tx,
            day2_morning + TimeDelta::seconds(10),
            "Asia/Seoul",
            None,
        )
        .await
    });
    ok!(third.promoted.is_empty());
    ok!(third.released.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn todo_revise_and_ask_again_sync_outgoing_snapshot_and_deliver_latest() {
    let db = db_init("outgoing_todo_sync", &["alpha"]);
    let s = store(&db, 2).await;

    let now = outgoing::now_utc();
    let t_until = now + TimeDelta::hours(1);
    let seoul = outgoing::dispatch::parse_zone("Asia/Seoul");
    let today_seoul = now.with_timezone(&seoul).date_naive();
    let future_day = today_seoul + chrono::Days::new(7);

    // Enable 1-hour DND in Asia/Seoul.
    let dnd = DndState {
        enabled: true,
        until: Some(outgoing::dnd::format_rfc3339(t_until)),
        daily_start: None,
        daily_end: None,
        zone: Some("Asia/Seoul".to_owned()),
        override_until_next_window: None,
    };
    sh!(&s, |tx| {
        outgoing::write_dnd(tx, &dnd, &json!({"kind": "app"}), now, "Asia/Seoul")
            .await
            .unwrap();
        Ok(())
    });

    let orig_opts = vec!["Option A".to_owned(), "Option B".to_owned()];
    let todo_id = open_todo(
        &s,
        "alpha",
        NewTodo {
            goal: None,
            task: None,
            what: "Pick launch window",
            why: "Initial rationale",
            recommend: "Option A",
            material: "",
            once_key: None,
            options: &orig_opts,
            due: Some(future_day),
            judgement: true,
            held: false,
            opened_by: OpenedBy::Agent,
        },
    )
    .await
    .unwrap();

    // Under DND, the future-due question is held.
    let during = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, now, "Asia/Seoul", None).await
    });
    eq!(during.held.len(), 1);

    // Revise the todo while held: public.outgoing snapshot updates in the same transaction.
    let rev_opts = vec!["Option B".to_owned(), "Option C".to_owned()];
    let revised = sh!(&s, |tx| {
        lina_core::goals::todo_revise(
            tx,
            todo_id,
            lina_core::goals::Revision {
                what: "Pick launch window v2",
                why: "Updated rationale",
                recommend: "Option B",
                material: "",
                options: &rev_opts,
            },
        )
        .await
    });
    ok!(revised);

    let (title1, body1, att1, state1): (String, String, Option<serde_json::Value>, String) =
        sh!(&s, |tx| {
            let row = tx
                .query_one(
                    "SELECT title, body, attention, state FROM public.outgoing
                     WHERE item_kind = 'todo' AND item_id = $1",
                    &[&todo_id.0.to_string()],
                )
                .await?;
            Ok((
                row.get(0),
                row.get(1),
                row.get::<_, Option<tokio_postgres::types::Json<serde_json::Value>>>(2)
                    .map(|tokio_postgres::types::Json(v)| v),
                row.get(3),
            ))
        });
    eq!(title1, "Pick launch window v2");
    eq!(body1, "Updated rationale");
    eq!(state1, "held");
    eq!(att1.as_ref().unwrap()["recommended"], "Option B");

    // When DND ends, DndSummary carries the revised title.
    let flushed = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, t_until, "Asia/Seoul", None).await
    });
    eq!(flushed.released.len(), 1);
    match &flushed.released[0] {
        Released::DndSummary { titles, .. } => {
            eq!(titles, &vec!["Pick launch window v2".to_owned()]);
        }
        other => panic!("expected DndSummary, got {other:?}"),
    }

    // Ask the same question again with an updated recommendation and today's due date.
    let ask_opts = vec!["Option C".to_owned(), "Defer".to_owned()];
    let asked_id = sh!(&s, |tx| {
        lina_core::goals::todo_ask_again(
            tx,
            &AgentId::new("alpha"),
            NewTodo {
                goal: None,
                task: None,
                what: "Pick launch window v2",
                why: "Deadline moved to today",
                recommend: "Option C",
                material: "",
                once_key: None,
                options: &ask_opts,
                due: Some(today_seoul),
                judgement: true,
                held: false,
                opened_by: OpenedBy::Agent,
            },
        )
        .await
    });
    eq!(asked_id, Some(todo_id));

    let (body2, att2, class2, state2, due2): (
        String,
        Option<serde_json::Value>,
        String,
        String,
        Option<std::time::SystemTime>,
    ) = sh!(&s, |tx| {
        let row = tx
            .query_one(
                "SELECT body, attention, class, state, due_at FROM public.outgoing
                 WHERE item_kind = 'todo' AND item_id = $1",
                &[&todo_id.0.to_string()],
            )
            .await?;
        Ok((
            row.get(0),
            row.get::<_, Option<tokio_postgres::types::Json<serde_json::Value>>>(1)
                .map(|tokio_postgres::types::Json(v)| v),
            row.get(2),
            row.get(3),
            row.get(4),
        ))
    });
    eq!(body2, "Deadline moved to today");
    eq!(att2.as_ref().unwrap()["recommended"], "Option C");
    eq!(class2, "now");
    eq!(state2, "pending");
    let due2_local = DateTime::<Utc>::from(due2.unwrap()).with_timezone(&seoul);
    eq!(due2_local.date_naive(), today_seoul);
    eq!(
        due2_local.time(),
        chrono::NaiveTime::from_hms_opt(23, 59, 59).unwrap()
    );

    // Next dispatch delivers the revised urgent question as Single.
    let redelivered = sh!(&s, |tx| {
        outgoing::dispatch_due(tx, t_until + TimeDelta::seconds(5), "Asia/Seoul", None).await
    });
    eq!(redelivered.released.len(), 1);
    match &redelivered.released[0] {
        Released::Single { row, interruption } => {
            eq!(row.title, "Pick launch window v2");
            eq!(row.body, "Deadline moved to today");
            eq!(row.attention.as_ref().unwrap().recommended, "Option C");
            eq!(*interruption, InterruptionLevel::TimeSensitive);
        }
        other => panic!("expected Single after todo_ask_again, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn digest_and_dnd_summary_push_resolve_display_name_and_mark_worded() {
    let db = db_init("outgoing_digest_display_name", &["alpha", "beta"]);
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--display-name",
        "Alpha Lead",
    ]);
    let s = store(&db, 2).await;

    sh!(&s, |tx| {
        lina_core::push::push_subscribe(
            tx,
            "https://fcm.googleapis.com/fcm/send/test-digest-name",
            &[4u8; 65],
            &[1u8; 16],
            None,
            None,
        )
        .await?;
        Ok(())
    });

    revise_settings(&s, &json!({"todos": {"times": ["12:00"]}})).await;
    let t0 = utc("2026-12-14T11:00:00Z");
    let t_slot = utc("2026-12-14T12:00:00Z");

    sh!(&s, |tx| {
        outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Report,
                purpose: Some(Purpose::Answer),
                item_kind: Some("report"),
                item_id: Some("rep-alpha"),
                title: "Approve budget",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: Some("digest-name:alpha"),
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            t0,
            "UTC",
        )
        .await
        .unwrap();
        outgoing::record(
            tx,
            NewOutgoing {
                agent: "beta",
                kind: Kind::Report,
                purpose: Some(Purpose::Answer),
                item_kind: Some("report"),
                item_id: Some("rep-beta"),
                title: "Check schedule",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: Some("digest-name:beta"),
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            t0,
            "UTC",
        )
        .await
        .unwrap();
        Ok(())
    });

    sh!(&s, |tx| outgoing::dispatch_due(tx, t_slot, "UTC", None)
        .await);
    let owed = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    let digest = owed
        .iter()
        .map(|o| serde_json::from_str::<serde_json::Value>(&o.message).unwrap())
        .find(|v| {
            v["tag"]
                .as_str()
                .unwrap_or_default()
                .starts_with("later-digest:")
        })
        .expect("expected LaterDigest push payload");
    eq!(digest["title"], "Waiting items");
    eq!(digest["worded"], true);
    eq!(digest["interruptionLevel"], "passive");
    let body = digest["body"].as_str().unwrap();
    ok!(
        body.contains("Alpha Lead - Approve budget"),
        "expected display name in digest body, got: {body}"
    );
    ok!(
        body.contains("Check schedule"),
        "expected fallback agent item in digest body, got: {body}"
    );

    // DndSummary also sets `worded: true` and `interruptionLevel: "passive"`.
    let t_dnd = utc("2026-12-14T13:00:00Z");
    let t_dnd_end = t_dnd + TimeDelta::hours(1);
    let dnd = DndState {
        enabled: true,
        until: Some(outgoing::dnd::format_rfc3339(t_dnd_end)),
        daily_start: None,
        daily_end: None,
        zone: Some("UTC".to_owned()),
        override_until_next_window: None,
    };
    sh!(&s, |tx| {
        outgoing::write_dnd(tx, &dnd, &json!({"kind": "app"}), t_dnd, "UTC")
            .await
            .unwrap();
        outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::ReachOut,
                purpose: Some(Purpose::Answer),
                item_kind: Some("conversation"),
                item_id: Some("conv-summary-worded"),
                title: "Quiet window item",
                body: "",
                attention: None,
                due_at: None,
                deliver_after: None,
                once_key: Some("dnd-worded:1"),
                blocking: false,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            t_dnd,
            "UTC",
        )
        .await
        .unwrap();
        Ok(())
    });
    sh!(&s, |tx| outgoing::dispatch_due(tx, t_dnd, "UTC", None)
        .await);
    sh!(&s, |tx| outgoing::dispatch_due(tx, t_dnd_end, "UTC", None)
        .await);
    let owed_dnd = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    let summary = owed_dnd
        .iter()
        .map(|o| serde_json::from_str::<serde_json::Value>(&o.message).unwrap())
        .find(|v| {
            v["tag"]
                .as_str()
                .unwrap_or_default()
                .starts_with("dnd-summary:")
        })
        .expect("expected DndSummary push payload");
    eq!(summary["title"], "While quiet");
    eq!(summary["worded"], true);
    eq!(summary["interruptionLevel"], "passive");
    ok!(summary["body"]
        .as_str()
        .unwrap()
        .contains("Quiet window item"));
}
