use chrono::{DateTime, TimeDelta, Utc};
use lina_core::goals::{EndedBy, NewTodo, OpenedBy};
use lina_core::outgoing::{
    self, Attention, Class, DndState, Kind, NewOutgoing, NewRisk, OutgoingError, Purpose, Released,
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

    let t0 = utc("2026-12-14T10:00:00Z");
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
