use chrono::{DateTime, TimeDelta, Utc};
use lina_core::goals::{self, EndedBy, NewTodo, OpenedBy, Source};
use lina_core::outgoing::{
    self, Attention, Class, DispatchBatch, InterruptionLevel, Kind, NewOutgoing, NewRisk,
    OutgoingError, Purpose, Released,
};
use lina_core::permissions;
use lina_core::store::{AgentId, Store};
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

/// A row of alpha's that no rule raises, for a test to change.
fn row<'a>(kind: Kind, title: &'a str, once_key: &'a str) -> NewOutgoing<'a> {
    NewOutgoing {
        agent: "alpha",
        kind,
        purpose: Some(Purpose::Answer),
        item_kind: None,
        item_id: None,
        title,
        body: "",
        attention: None,
        due_at: None,
        deliver_after: None,
        once_key: Some(once_key),
        blocking: false,
        irreversible_loss_on_wait: false,
        monitor_exceeded: false,
        failed_or_stopped_run: false,
    }
}

async fn record(s: &Store, new: NewOutgoing<'_>, at: DateTime<Utc>) -> outgoing::OutgoingId {
    sh!(s, |tx| {
        Ok(outgoing::record(tx, new, at, "UTC").await.unwrap().unwrap())
    })
}

async fn record_risk(s: &Store, item: &str, at: DateTime<Utc>) {
    sh!(s, |tx| {
        let risk = NewRisk {
            agent: "alpha",
            purpose: Purpose::Answer,
            item_kind: Some("storage"),
            item_id: Some(item),
            title: "Backup failed",
            body: "Disk full",
            attention: None,
            once_key: Some(item),
        };
        outgoing::record_risk(tx, risk, at).await.unwrap().unwrap();
        Ok(())
    });
}

pub(super) async fn dispatch(s: &Store, at: DateTime<Utc>) -> DispatchBatch {
    sh!(s, |tx| outgoing::dispatch_due(tx, at, "UTC").await)
}

pub(super) async fn subscribe(s: &Store) {
    sh!(s, |tx| {
        let endpoint = "https://fcm.googleapis.com/fcm/send/test-dev";
        lina_core::push::push_subscribe(tx, endpoint, &[4u8; 65], &[1u8; 16], None, None).await?;
        Ok(())
    });
}

/// The messages the subscribed device is owed, which it then gets.
pub(super) async fn pushed(s: &Store) -> Vec<serde_json::Value> {
    sh!(s, |tx| {
        let owed = lina_core::push::push_owed(tx).await?;
        for one in &owed {
            let shown = (!one.close).then_some(one.message.as_str());
            lina_core::push::push_shown(tx, &one.subscription.id, &one.tag, shown).await?;
        }
        Ok(owed
            .iter()
            .map(|one| serde_json::from_str(&one.message).unwrap())
            .collect())
    })
}

pub(super) async fn icon(s: &Store) -> i64 {
    sh!(s, |tx| outgoing::open_now_badge_count(tx).await)
}

/// The events of the outgoing record after `seq`, as kind and id.
pub(super) async fn outgoing_events(s: &Store, seq: i64) -> Vec<(String, String)> {
    events_after(s, seq)
        .await
        .into_iter()
        .filter(|(source, _, _)| source == "outgoing")
        .map(|(_, kind, id)| (kind, id))
        .collect()
}

pub(super) async fn last_seq(s: &Store) -> i64 {
    q1!(s, "SELECT coalesce(max(seq), 0) FROM public.events")
}

fn counted(counts: &[i64]) -> Vec<(String, String)> {
    let event = |n: &i64| ("counted".to_owned(), n.to_string());
    counts.iter().map(event).collect()
}

fn titles(batch: &DispatchBatch) -> Vec<&str> {
    let [Released::LaterDigest { entries, .. }] = batch.released.as_slice() else {
        panic!("expected one digest, got {:?}", batch.released);
    };
    entries.iter().map(|entry| entry.title.as_str()).collect()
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
    let first = sh!(&s, |tx| outgoing::dispatch_due(tx, now, "UTC").await);
    eq!(first.released.len(), 1);
    let second = sh!(&s, |tx| outgoing::dispatch_due(tx, now, "UTC").await);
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

    // A notice already on a device is taken back when the goal runs again.
    subscribe(&s).await;
    let digest = dispatch(&s, utc("2099-01-01T09:00:00Z")).await;
    eq!(titles(&digest), ["Check delivery"]);
    eq!(pushed(&s).await.len(), 1);
    ok!(sh!(&s, |tx| goals::goal_resume(tx, goal).await));
    let owed = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    eq!(owed.iter().map(|one| one.close).collect::<Vec<_>>(), [true]);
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
        outgoing::dispatch_due(tx, day2_morning, "Asia/Seoul").await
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
async fn one_switch_silences_every_class_on_every_channel_and_replays_nothing() {
    let db = db_init("outgoing_one_switch", &["alpha"]);
    db.world_on();
    let s = store(&db, 2).await;
    subscribe(&s).await;
    revise_settings(&s, &json!({"todos": {"times": ["12:00"]}})).await;
    let day = TimeDelta::days(1);
    let (morning, noon) = (utc("2099-01-01T10:00:00Z"), utc("2099-01-01T12:00:00Z"));

    // One alert is on the device and another is still queued when the person turns notifications off.
    record_risk(&s, "shown", morning).await;
    eq!(dispatch(&s, morning).await.released.len(), 1);
    eq!(pushed(&s).await.len(), 1);
    record_risk(&s, "queued", morning).await;
    revise_settings(&s, &json!({"notifications": {"enabled": false}})).await;

    let urgent = NewOutgoing {
        blocking: true,
        irreversible_loss_on_wait: true,
        ..row(Kind::Approval, "Approve the transfer", "off:approval")
    };
    record(&s, urgent, morning).await;
    record(&s, row(Kind::ReachOut, "Hello", "off:hello"), morning).await;
    record(&s, row(Kind::Report, "Weekly", "off:report"), morning).await;
    record_risk(&s, "while-off", morning).await;

    // A new connection stands for a restart: the setting is stored, not remembered.
    let s = store(&db, 2).await;
    let feed = async || {
        sh!(&s, |tx| outgoing::released_since(tx, None, None, None, 100)
            .await)
    };
    for at in [morning, noon] {
        ok!(dispatch(&s, at).await.released.is_empty());
        eq!(pushed(&s).await, Vec::<serde_json::Value>::new());
        ok!(feed().await.is_empty());
    }

    // On again: nothing from before or during the silence is sent, at once or at a later set time.
    revise_settings(&s, &json!({"notifications": {"enabled": true}})).await;
    for at in [noon, noon + day] {
        ok!(dispatch(&s, at).await.released.is_empty());
        eq!(pushed(&s).await, Vec::<serde_json::Value>::new());
        ok!(feed().await.is_empty());
    }
    // What still waits is still open: three risks and the approval, and not the greeting or the report.
    eq!(icon(&s).await, 4);

    // A new event follows the setting of now.
    record_risk(&s, "after", noon + day).await;
    eq!(dispatch(&s, noon + day).await.released.len(), 1);
    let owed = pushed(&s).await;
    eq!(owed.len(), 1);
    eq!(owed[0]["tag"], "storage:after");
    eq!(feed().await.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_urgent_item_that_comes_while_notifications_are_off_still_tells_the_clients_the_count() {
    let db = db_init("outgoing_off_count", &["alpha"]);
    let s = store(&db, 2).await;
    revise_settings(&s, &json!({"notifications": {"enabled": false}})).await;
    let at = utc("2026-12-14T10:00:00Z");
    record_risk(&s, "disk", at).await;
    let seq = last_seq(&s).await;
    for _ in 0..2 {
        ok!(dispatch(&s, at).await.released.is_empty());
        eq!(outgoing_events(&s, seq).await, counted(&[1]));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_icon_counts_a_question_until_it_is_answered_and_an_alert_until_it_is_seen() {
    let db = db_init("outgoing_icon", &["alpha"]);
    let s = store(&db, 2).await;
    subscribe(&s).await;
    let now = outgoing::now_utc();
    let options = ["Blue".to_owned(), "Green".to_owned()];
    let urgent = |what| NewTodo {
        options: &options,
        due: Some(now.date_naive()),
        opened_by: OpenedBy::Agent,
        ..crate::new_todo(None, None, what)
    };
    let asked = open_todo(&s, "alpha", urgent("Cover color")).await.unwrap();
    let withdrawn = open_todo(&s, "alpha", urgent("Spine color")).await.unwrap();
    record_risk(&s, "disk", now).await;
    eq!(dispatch(&s, now).await.released.len(), 3);
    eq!(pushed(&s).await.len(), 3);
    eq!(icon(&s).await, 3);

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);
    let seq = last_seq(&s).await;
    let path = format!("/goals/items/{}", asked.0);

    // Opened, not answered: its notice goes, which the clients are told, nothing is sent again, and the number stays.
    let (status, _) = api_json(&core, Method::GET, &path, None, None).await;
    eq!(status, 200);
    let tag = format!("todo:{}", asked.0);
    eq!(
        pushed(&s).await,
        [json!({"v": 1, "type": "close", "tag": tag, "badge": 3})]
    );
    ok!(dispatch(&s, now).await.released.is_empty());
    let (_, badge) = api_json(&core, Method::GET, "/outgoing/badge", None, None).await;
    eq!(badge["count"], 3);
    eq!(outgoing_events(&s, seq).await, counted(&[3]));

    // Answered, withdrawn by its agent, and, for an alert nobody can answer, seen.
    let answer = json!({"option": "Green"});
    let answer_path = format!("{path}/answer");
    let (status, _) = api_json(&core, Method::POST, &answer_path, None, Some(&answer)).await;
    eq!(status, 200);
    eq!(icon(&s).await, 2);
    ok!(close_todo(&s, withdrawn, None, EndedBy::Agent(Source::Earlier)).await);
    eq!(icon(&s).await, 1);
    let seen = json!({"item_kind": "storage", "item_id": "disk"});
    let (status, _) = api_json(&core, Method::POST, "/outgoing/seen", None, Some(&seen)).await;
    eq!(status, 200);
    eq!(icon(&s).await, 0);
    eq!(outgoing_events(&s, seq).await, counted(&[3, 2, 1, 0]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_opened_before_its_due_day_counts_from_that_day_and_is_not_sent() {
    let db = db_init("outgoing_opened_then_due", &["alpha"]);
    let s = store(&db, 2).await;
    let (day1, day2) = (utc("2026-12-14T10:00:00Z"), utc("2026-12-15T10:00:00Z"));
    let question = NewOutgoing {
        item_kind: Some("todo"),
        item_id: Some("opened"),
        due_at: Some(day2),
        blocking: true,
        ..row(Kind::Question, "Pick the venue", "opened")
    };
    let id = record(&s, question, day1).await;
    let seq = last_seq(&s).await;
    eq!(
        sh!(&s, |tx| outgoing::seen_for_items(tx, "todo", &["opened"])
            .await),
        1
    );
    eq!(icon(&s).await, 0);
    // It was never sent, so no device has a notice to withdraw.
    eq!(outgoing_events(&s, seq).await, counted(&[]));
    let due = dispatch(&s, day2).await;
    eq!(due.promoted, [id]);
    ok!(due.released.is_empty());
    eq!(icon(&s).await, 1);
    eq!(outgoing_events(&s, seq).await, counted(&[1]));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_alert_no_screen_opens_stops_counting_when_its_day_is_over() {
    let db = db_init("outgoing_day_alert", &["alpha"]);
    let s = store(&db, 2).await;
    let alert = NewOutgoing {
        item_kind: Some("cache_breaks"),
        item_id: Some("2026-12-14"),
        monitor_exceeded: true,
        ..row(
            Kind::Monitor,
            "Cache rewrites cost more than $1",
            "cache-break",
        )
    };
    record(&s, alert, utc("2026-12-14T10:00:00Z")).await;
    let seq = last_seq(&s).await;
    let on = async |day| sh!(&s, |tx| outgoing::end_others(tx, "cache_breaks", day).await);
    eq!(on("2026-12-14").await, 0);
    eq!(icon(&s).await, 1);
    eq!(on("2026-12-15").await, 1);
    eq!(icon(&s).await, 0);
    eq!(outgoing_events(&s, seq).await, counted(&[0]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_blocking_question_with_no_due_date_is_named_once_in_each_digest_until_it_is_over() {
    let db = db_init("outgoing_still_waiting", &["alpha"]);
    let s = store(&db, 2).await;
    subscribe(&s).await;
    revise_settings(&s, &json!({"todos": {"times": ["09:00", "18:00"]}})).await;
    let (first, second) = (utc("2099-01-01T09:00:00Z"), utc("2099-01-01T18:00:00Z"));
    let goal = open_goal(&s, "alpha", "Print the book", None).await;
    let ask = async |what| {
        let new = NewTodo {
            opened_by: OpenedBy::Agent,
            ..crate::new_todo(Some(goal), None, what)
        };
        open_todo(&s, "alpha", new).await.unwrap()
    };
    ask("Which paper?").await;
    let answered = ask("Which cover?").await;
    let withdrawn = ask("Which size?").await;
    record(&s, row(Kind::Question, "Blocks nothing", "listed"), first).await;
    eq!(
        titles(&dispatch(&s, first).await),
        ["Which paper?", "Which cover?", "Which size?"]
    );
    eq!(pushed(&s).await.len(), 1);

    let s = store(&db, 2).await;
    ok!(close_todo(&s, answered, Some("Red"), EndedBy::Person).await);
    ok!(close_todo(&s, withdrawn, None, EndedBy::Agent(Source::Earlier)).await);
    let new = NewTodo {
        opened_by: OpenedBy::Agent,
        ..crate::new_todo(Some(goal), None, "Which printer?")
    };
    open_todo(&s, "alpha", new).await.unwrap();
    eq!(
        titles(&dispatch(&s, second).await),
        ["Which paper?", "Which printer?"]
    );
    ok!(dispatch(&s, second).await.released.is_empty());

    // One notice, the new digest, in place of the earlier one.
    let sent = pushed(&s).await;
    let shown: Vec<_> = sent.iter().filter(|m| m["type"] == "show").collect();
    eq!(shown.len(), 1, "{sent:?}");
    eq!(
        shown[0]["tag"],
        format!("later-digest:{}", second.timestamp())
    );
    eq!(
        shown[0]["body"],
        "alpha - Which paper?\nalpha - Which printer?"
    );
    eq!(shown[0]["interruptionLevel"], "passive");
    let closed: Vec<_> = sent.iter().filter(|m| m["type"] == "close").collect();
    eq!(closed.len(), 1, "{sent:?}");
    eq!(
        closed[0]["tag"],
        format!("later-digest:{}", first.timestamp())
    );
    let open: i64 = q1!(
        &s,
        "SELECT count(*) FROM goals.todos WHERE what = 'Which paper?' AND state = 'open'"
    );
    eq!(open, 1);
}

/// The titles of what one pass sent, those of a digest included.
fn sent_titles(batch: &DispatchBatch) -> Vec<String> {
    let of = |released: &Released| match released {
        Released::Single { row, .. } => vec![row.title.clone()],
        Released::LaterDigest { entries, .. } => entries.iter().map(|e| e.title.clone()).collect(),
    };
    batch.released.iter().flat_map(of).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_labelled_set_is_sent_at_once_at_the_set_time_or_never() {
    let db = db_init("outgoing_labelled", &["alpha"]);
    db.world_on();
    let s = store(&db, 2).await;
    revise_settings(&s, &json!({"todos": {"times": ["12:00"]}})).await;
    let (morning, noon) = (utc("2099-01-01T10:00:00Z"), utc("2099-01-01T12:00:00Z"));
    let (today, tomorrow) = (
        Some(utc("2099-01-01T20:00:00Z")),
        Some(utc("2099-01-02T20:00:00Z")),
    );
    // When an unseen row is sent with notifications on. Seen, or with notifications off, none is.
    let cases = [
        ("question due today", Kind::Question, true, today, "at once"),
        ("approval due today", Kind::Approval, true, today, "at once"),
        (
            "hand-over due tomorrow",
            Kind::HandOver,
            true,
            tomorrow,
            "set time",
        ),
        (
            "question with no date",
            Kind::Question,
            true,
            None,
            "set time",
        ),
        (
            "question that blocks nothing",
            Kind::Question,
            false,
            today,
            "never",
        ),
        ("greeting", Kind::ReachOut, false, None, "at once"),
        ("goal end", Kind::GoalEnd, false, None, "set time"),
        ("report", Kind::Report, false, None, "set time"),
        ("follow-up", Kind::FollowUp, false, None, "set time"),
        ("notice", Kind::Notice, false, None, "never"),
    ];
    for enabled in [true, false] {
        if !enabled {
            revise_settings(&s, &json!({"notifications": {"enabled": false}})).await;
        }
        for (label, kind, blocking, due_at, when) in cases {
            for seen in [false, true] {
                let name = format!("{label}, on: {enabled}, seen: {seen}");
                let new = NewOutgoing {
                    item_kind: Some("thing"),
                    item_id: Some(&name),
                    due_at,
                    blocking,
                    ..row(kind, &name, &name)
                };
                record(&s, new, morning).await;
                if seen {
                    sh!(&s, |tx| outgoing::seen_for_items(tx, "thing", &[&name])
                        .await);
                }
                let early = sent_titles(&dispatch(&s, morning).await);
                let late = sent_titles(&dispatch(&s, noon).await);
                let one = vec![name.clone()];
                let want = match when {
                    _ if seen || !enabled => (vec![], vec![]),
                    "at once" => (one, vec![]),
                    "set time" => (vec![], one),
                    _ => (vec![], vec![]),
                };
                eq!((early, late), want, "{name}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn three_goals_ending_within_a_minute_give_one_notice_and_two_alerts_give_two() {
    let db = db_init("outgoing_one_notice", &["alpha"]);
    let s = store(&db, 2).await;
    subscribe(&s).await;
    revise_settings(&s, &json!({"todos": {"times": ["12:00"]}})).await;
    let (morning, noon) = (utc("2099-01-01T10:00:00Z"), utc("2099-01-01T12:00:00Z"));
    let ends = ["Goal one", "Goal two", "Goal three"];
    for (at, title) in ends.into_iter().enumerate() {
        let at = morning + TimeDelta::seconds(20 * i64::try_from(at).unwrap());
        record(&s, row(Kind::GoalEnd, title, title), at).await;
    }
    record(&s, row(Kind::Notice, "Listed", "listed"), morning).await;
    record_risk(&s, "disk-1", morning).await;
    record_risk(&s, "disk-2", morning).await;
    eq!(
        dispatch(&s, morning + TimeDelta::minutes(1))
            .await
            .released
            .len(),
        2
    );
    eq!(pushed(&s).await.len(), 2);
    eq!(titles(&dispatch(&s, noon).await), ends);
    let notice = pushed(&s).await;
    eq!(notice.len(), 1, "{notice:?}");
    eq!(
        notice[0]["body"],
        "alpha - Goal one\nalpha - Goal two\nalpha - Goal three"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn reading_the_notice_list_drops_its_rows_and_leaves_a_newer_one() {
    let db = db_init("outgoing_notice_list", &["alpha"]);
    let s = store(&db, 2).await;
    revise_settings(&s, &json!({"todos": {"times": ["09:00"]}})).await;
    let add = async |said| {
        let id = lina_core::talk::NoticeId(uuid::Uuid::new_v4());
        ok!(sh!(&s, |tx| {
            lina_core::talk::notice_add_once(
                tx,
                &AgentId::new("alpha"),
                id,
                lina_core::talk::Notice::Word(said),
                None,
                Kind::Report,
                said,
                "UTC",
                false,
            )
            .await
        }));
        id
    };
    add("Missed the 8 o'clock check").await;
    let last = add("Checked the backups").await;
    sh!(&s, |tx| lina_core::talk::notices_read_through(tx, last)
        .await);
    add("Checked the mail").await;
    eq!(
        titles(&dispatch(&s, utc("2099-01-01T09:00:00Z")).await),
        ["Checked the mail"]
    );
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
        outgoing::dispatch_due(tx, utc("2026-12-14T08:30:00Z"), "UTC").await
    });
    ok!(before.released.is_empty());

    // Person views `todo-seen` before 09:00 -> dropped, never pushed.
    let dropped = sh!(&s, |tx| {
        outgoing::seen_for_items(tx, "todo", &["todo-seen"]).await
    });
    eq!(dropped, 1);

    // At 09:00 slot, only `rep-1` is released in one silent LaterDigest.
    let at_slot = sh!(&s, |tx| outgoing::dispatch_due(tx, t_slot, "UTC").await);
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
}

#[tokio::test(flavor = "multi_thread")]
async fn replaying_an_answer_from_another_client_keeps_the_other_waiting_card_open() {
    let db = db_init("outgoing_held_replay", &["alpha"]);
    let s = store(&db, 2).await;
    let now = outgoing::now_utc();
    // The next set time is half a day away, so the live core below never reaches it.
    let slot = DateTime::from_timestamp((now.timestamp() / 60 + 12 * 60) * 60, 0).unwrap();
    let times = json!([slot.format("%H:%M").to_string()]);
    revise_settings(&s, &json!({"todos": {"times": times}})).await;
    let options = ["Blue".to_owned(), "Green".to_owned()];
    let card = |what| NewTodo {
        options: &options,
        recommend: "Blue",
        opened_by: OpenedBy::Agent,
        ..crate::new_todo(None, None, what)
    };
    let a = open_todo(&s, "alpha", card("Cover color")).await.unwrap();
    let b = open_todo(&s, "alpha", card("Spine color")).await.unwrap();
    ok!(dispatch(&s, now).await.released.is_empty());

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

    eq!(titles(&dispatch(&s, slot).await), ["Spine color"]);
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

    let batch = sh!(&s, |tx| outgoing::dispatch_due(tx, ts, "UTC").await);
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
    let t_report = t0 + TimeDelta::hours(1);

    // Agent opens a future-due question: must NOT be owed as Web Push before the dispatcher releases it.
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

    ok!(dispatch(&s, t0).await.released.is_empty());
    let owed_before = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    ok!(
        owed_before.is_empty(),
        "a future-due agent todo must not be pushed before a set time"
    );

    // The question was made on the wall clock, so its set time is a far one.
    let after = dispatch(&s, utc("2099-01-01T18:00:00Z")).await;
    eq!(titles(&after), ["Pick next week venue"]);
    let owed_after = sh!(&s, |tx| lina_core::push::push_owed(tx).await);
    eq!(owed_after.len(), 1);
    let msg: serde_json::Value = serde_json::from_str(&owed_after[0].message).unwrap();
    eq!(msg["title"], "Waiting items");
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
            t_report,
            "UTC",
        )
        .await
        .unwrap();
        Ok(())
    });
    let t_digest = utc("2026-12-14T12:00:00Z");
    sh!(&s, |tx| outgoing::dispatch_due(tx, t_digest, "UTC").await);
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
    sh!(&s, |tx| outgoing::dispatch_due(tx, t_digest, "UTC").await);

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
        lina_core::goals::todo_approval(
            tx,
            approval_todo,
            permissions::floor::Code::listed("recursive_delete"),
            &approval_payload,
        )
        .await
    });

    // Release the approval via the outgoing dispatcher and mark it shown on the device.
    sh!(&s, |tx| outgoing::dispatch_due(tx, t0, "UTC").await);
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
        outgoing::dispatch_due(tx, t0 + TimeDelta::seconds(5), "UTC").await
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

    // The agent's row is hidden from a shared transaction by row-level security, and its zone still counts.
    db.lina_core(&["agent", "set", "alpha", "--timezone", "Asia/Seoul"]);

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
        outgoing::clock::format_rfc3339(due_utc),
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
        outgoing::dispatch_due(tx, day1_slot, "Asia/Seoul").await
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
        outgoing::dispatch_due(tx, day2_morning, "Asia/Seoul").await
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
        outgoing::dispatch_due(tx, day2_morning + TimeDelta::seconds(10), "Asia/Seoul").await
    });
    ok!(third.promoted.is_empty());
    ok!(third.released.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn todo_revise_and_ask_again_sync_outgoing_snapshot_and_deliver_latest() {
    let db = db_init("outgoing_todo_sync", &["alpha"]);
    db.lina_core(&["agent", "set", "alpha", "--timezone", "Asia/Seoul"]);
    let s = store(&db, 2).await;

    let now = outgoing::now_utc();
    // A set time tomorrow, well before the question's due day.
    let slot = now + TimeDelta::days(1);
    let times = json!([slot.format("%H:%M").to_string()]);
    revise_settings(&s, &json!({"todos": {"times": times}})).await;
    let seoul = outgoing::dispatch::parse_zone("Asia/Seoul");
    let today_seoul = now.with_timezone(&seoul).date_naive();
    let future_day = today_seoul + chrono::Days::new(7);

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

    // The future-due question waits for the set time.
    ok!(dispatch(&s, now).await.released.is_empty());

    // Revise the todo while it waits: public.outgoing snapshot updates in the same transaction.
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
    eq!(state1, "pending");
    eq!(att1.as_ref().unwrap()["recommended"], "Option B");

    // The digest carries the revised title.
    eq!(titles(&dispatch(&s, slot).await), ["Pick launch window v2"]);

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
        outgoing::dispatch_due(tx, slot + TimeDelta::seconds(5), "Asia/Seoul").await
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
async fn digest_push_resolves_display_name_and_marks_worded() {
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

    sh!(&s, |tx| outgoing::dispatch_due(tx, t_slot, "UTC").await);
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
}

async fn switch(s: &Store, on: bool) {
    revise_settings(s, &json!({"notifications": {"enabled": on}})).await;
}

fn asked(goal: lina_core::goals::GoalId, what: &str) -> NewTodo<'_> {
    NewTodo {
        opened_by: OpenedBy::Agent,
        ..crate::new_todo(Some(goal), None, what)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_card_the_store_withdraws_leaves_the_digest_the_icon_and_the_device() {
    let db = db_init("outgoing_store_withdraws", &["alpha"]);
    let s = store(&db, 2).await;
    subscribe(&s).await;
    let card = |once_key, new| NewTodo {
        judgement: true,
        once_key: Some(once_key),
        opened_by: OpenedBy::Agent,
        ..new
    };
    let later = card("learn_proposal:1", crate::new_todo(None, None, "Propose A"));
    let urgent = card("learn_proposal:2", crate::urgent("Propose B"));
    let later = open_todo(&s, "alpha", later).await.unwrap();
    let urgent = open_todo(&s, "alpha", urgent).await.unwrap();
    let first = utc("2099-01-01T09:00:00Z");
    eq!(sent_titles(&dispatch(&s, first).await).len(), 2);
    eq!(pushed(&s).await.len(), 2);
    eq!(icon(&s).await, 1);

    // The store closes a withdrawn proposal's card itself and does not tell the outgoing record.
    let sql = "SELECT learning.retract_proposal_cards($1)";
    let cards = vec![later.0, urgent.0];
    crate::owner(&db)
        .await
        .execute(sql, &[&cards])
        .await
        .unwrap();
    let seq = last_seq(&s).await;
    for n in 1..=2 {
        let next = dispatch(&s, first + TimeDelta::days(n)).await;
        eq!(sent_titles(&next), Vec::<String>::new());
    }
    eq!(icon(&s).await, 0);
    eq!(outgoing_events(&s, seq).await, counted(&[0]));
    let closed = pushed(&s).await;
    eq!(closed.len(), 2, "{closed:?}");
    ok!(closed.iter().all(|m| m["type"] == "close"), "{closed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_digest_after_a_silence_names_only_what_was_asked_again() {
    let db = db_init("outgoing_digest_after_silence", &["alpha"]);
    let s = store(&db, 2).await;
    subscribe(&s).await;
    let goal = open_goal(&s, "alpha", "Print the book", None).await;
    for what in ["Which paper?", "Which cover?"] {
        open_todo(&s, "alpha", asked(goal, what)).await.unwrap();
    }
    let slot = utc("2099-01-01T09:00:00Z");
    eq!(titles(&dispatch(&s, slot).await).len(), 2);
    // The device was out of reach until notifications had been turned off and on.
    switch(&s, false).await;
    switch(&s, true).await;
    eq!(pushed(&s).await, Vec::<serde_json::Value>::new());

    let alpha = AgentId::new("alpha");
    let again = sh!(&s, |tx| {
        lina_core::goals::todo_ask_again(tx, &alpha, asked(goal, "Which cover?")).await
    });
    ok!(again.is_some());
    let later = dispatch(&s, slot + TimeDelta::hours(1)).await;
    eq!(titles(&later), ["Which cover?"]);
    let owed = pushed(&s).await;
    eq!(owed.len(), 1, "{owed:?}");
    eq!(owed[0]["body"], "alpha - Which cover?");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_question_is_announced_when_it_is_first_shown_with_notifications_on() {
    let db = db_init("outgoing_held_silence", &["alpha"]);
    let s = store(&db, 2).await;
    let goal = open_goal(&s, "alpha", "Print the book", None).await;
    let held = async |what| {
        let new = NewTodo {
            held: true,
            judgement: true,
            ..asked(goal, what)
        };
        open_todo(&s, "alpha", new).await.unwrap()
    };
    let show = async |todo| ok!(sh!(&s, |tx| lina_core::goals::todo_release(tx, todo).await));
    let shown_off = held("Shown while off").await;
    let shown_on = held("Shown once on").await;
    let slot = utc("2099-01-01T09:00:00Z");

    switch(&s, false).await;
    show(shown_off).await;
    ok!(dispatch(&s, slot).await.released.is_empty());
    switch(&s, true).await;
    show(shown_on).await;
    eq!(titles(&dispatch(&s, slot).await), ["Shown once on"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upgrade_sends_nothing_a_device_already_shows() {
    let db = db_init("outgoing_upgrade_shown", &["alpha"]);
    let s = store(&db, 2).await;
    subscribe(&s).await;
    let noon = utc("2099-01-01T12:00:00Z");
    revise_settings(&s, &json!({"todos": {"times": ["12:00"]}})).await;
    let question = open_todo(&s, "alpha", crate::urgent("Pick the venue"))
        .await
        .unwrap();
    for title in ["Goal one", "Goal two"] {
        record(&s, row(Kind::GoalEnd, title, title), noon).await;
    }
    // Ids against the order the rows were made in, which an earlier core listed a digest by.
    ex!(
        &s,
        "UPDATE public.outgoing SET id = ('00000000-0000-4000-8000-00000000000' || CASE title WHEN 'Goal one' THEN '2' ELSE '1' END)::uuid
         WHERE kind = 'goal_end'"
    );
    dispatch(&s, noon).await;
    eq!(pushed(&s).await.len(), 2);

    // What a core before the one switch stored for the same rows: no count at zero, no text where the item has none,
    // and the digest by id.
    ex!(
        &s,
        "UPDATE public.pushes SET message = (message::jsonb - 'badge' || jsonb_build_object('body',
            CASE WHEN tag LIKE 'todo:%' THEN '' ELSE E'alpha - Goal two\\nalpha - Goal one' END))::text"
    );
    eq!(pushed(&s).await, Vec::<serde_json::Value>::new());

    // A reason the question gets later is news.
    let revision = lina_core::goals::Revision {
        what: "Pick the venue",
        why: "The hall closes its list today",
        recommend: "",
        material: "",
        options: &[],
    };
    ok!(sh!(&s, |tx| lina_core::goals::todo_revise(
        tx, question, revision
    )
    .await));
    let revised = pushed(&s).await;
    eq!(revised.len(), 1, "{revised:?}");
    eq!(revised[0]["body"], "The hall closes its list today");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reopened_question_counts_on_the_icon_again_and_is_not_sent() {
    let db = db_init("outgoing_reopened", &["alpha"]);
    let s = store(&db, 2).await;
    subscribe(&s).await;
    let now = outgoing::now_utc();
    let todo = open_todo(&s, "alpha", crate::urgent("Pick the venue"))
        .await
        .unwrap();
    eq!(dispatch(&s, now).await.released.len(), 1);
    eq!(pushed(&s).await.len(), 1);
    ok!(close_todo(&s, todo, Some("yes"), EndedBy::Person).await);
    eq!(icon(&s).await, 0);
    let seq = last_seq(&s).await;
    let reopened = sh!(&s, |tx| lina_core::goals::todo_reopen(tx, todo).await);
    eq!(reopened, lina_core::goals::Reopened::Open);
    eq!(icon(&s).await, 1);
    eq!(outgoing_events(&s, seq).await, counted(&[1]));
    ok!(dispatch(&s, now).await.released.is_empty());
    let sent = pushed(&s).await;
    ok!(sent.iter().all(|m| m["type"] == "close"), "{sent:?}");
    ok!(close_todo(&s, todo, Some("no"), EndedBy::Person).await);
    eq!(icon(&s).await, 0);
}
