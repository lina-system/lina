use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;

use super::classify::{ClassifyInput, can_upgrade, classify, counts_for_badge, interruption_level};
use super::dnd::{DndState, dnd_allows, format_rfc3339};
use super::pacing::{DEFAULT_MAX_DELAY_SECS, DeliverAfterInput, compute_deliver_after};
use super::{
    Attention, Class, DigestEntry, InterruptionLevel, Kind, OutgoingId, OutgoingRow, Purpose,
    Released, State,
};
use crate::push::payload_for_released;

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

#[test]
fn classification_table_covers_every_kind_and_rule() {
    let now = utc("2026-12-14T03:00:00Z"); // 12:00 in Asia/Seoul
    let seoul: Tz = "Asia/Seoul".parse().unwrap();
    let today = Some(utc("2026-12-14T09:00:00Z")); // 18:00 same day in Seoul
    let tomorrow = Some(utc("2026-12-15T09:00:00Z"));

    let base = |kind: Kind| ClassifyInput {
        kind,
        blocking: true,
        due_at: None,
        irreversible_loss_on_wait: false,
        monitor_exceeded: false,
        failed_or_stopped_run: false,
        now,
        zone: seoul,
        day_start_hour: 0,
    };

    assert_eq!(classify(&base(Kind::Risk)), Class::Now);
    assert_eq!(classify(&base(Kind::ReachOut)), Class::Now);

    // Blocking question/approval/hand_over: today or irreversible -> now; otherwise -> later; non-blocking -> listed.
    for kind in [Kind::Question, Kind::Approval, Kind::HandOver] {
        let mut due_today = base(kind);
        due_today.due_at = today;
        assert_eq!(classify(&due_today), Class::Now);

        let mut irreversible = base(kind);
        irreversible.irreversible_loss_on_wait = true;
        assert_eq!(classify(&irreversible), Class::Now);

        let mut due_tomorrow = base(kind);
        due_tomorrow.due_at = tomorrow;
        assert_eq!(classify(&due_tomorrow), Class::Later);

        let mut non_blocking = base(kind);
        non_blocking.blocking = false;
        non_blocking.due_at = today;
        assert_eq!(classify(&non_blocking), Class::Listed);
    }

    // Monitor: threshold exceeded -> now, otherwise -> listed.
    let mut mon = base(Kind::Monitor);
    assert_eq!(classify(&mon), Class::Listed);
    mon.monitor_exceeded = true;
    assert_eq!(classify(&mon), Class::Now);

    // Later kinds.
    assert_eq!(classify(&base(Kind::FollowUp)), Class::Later);
    assert_eq!(classify(&base(Kind::GoalEnd)), Class::Later);
    assert_eq!(classify(&base(Kind::Report)), Class::Later);

    // Notice: failed/stopped run -> later, ordinary -> listed.
    let mut notice = base(Kind::Notice);
    assert_eq!(classify(&notice), Class::Listed);
    notice.failed_or_stopped_run = true;
    assert_eq!(classify(&notice), Class::Later);
}

#[test]
fn class_ordering_is_upgrade_only() {
    assert!(can_upgrade(Class::Listed, Class::Later));
    assert!(can_upgrade(Class::Listed, Class::Now));
    assert!(can_upgrade(Class::Later, Class::Now));

    assert!(!can_upgrade(Class::Now, Class::Later));
    assert!(!can_upgrade(Class::Now, Class::Listed));
    assert!(!can_upgrade(Class::Later, Class::Listed));
    assert!(!can_upgrade(Class::Now, Class::Now));
}

#[test]
fn interruption_levels_and_badge_count_exclude_reach_out() {
    assert_eq!(
        interruption_level(Kind::Risk, Class::Now),
        InterruptionLevel::TimeSensitive
    );
    assert_eq!(
        interruption_level(Kind::Approval, Class::Now),
        InterruptionLevel::TimeSensitive
    );
    assert_eq!(
        interruption_level(Kind::ReachOut, Class::Now),
        InterruptionLevel::Active
    );
    assert_eq!(
        interruption_level(Kind::GoalEnd, Class::Later),
        InterruptionLevel::Passive
    );
    assert_eq!(
        interruption_level(Kind::Notice, Class::Listed),
        InterruptionLevel::None
    );

    assert!(counts_for_badge(Kind::Risk, Class::Now));
    assert!(counts_for_badge(Kind::Question, Class::Now));
    assert!(!counts_for_badge(Kind::ReachOut, Class::Now));
    assert!(!counts_for_badge(Kind::GoalEnd, Class::Later));
    assert!(!counts_for_badge(Kind::Notice, Class::Listed));
}

#[test]
fn dnd_auto_expires_after_one_hour_and_enforces_single_exception_policy() {
    let start = utc("2026-12-14T10:00:00Z");
    let one_hour_later = start + TimeDelta::hours(1);
    let dnd = DndState {
        enabled: true,
        until: Some(format_rfc3339(one_hour_later)),
        daily_start: None,
        daily_end: None,
        zone: Some("Asia/Seoul".to_owned()),
        override_until_next_window: None,
    };
    assert!(dnd.validate().is_ok());
    assert!(dnd.is_active(start + TimeDelta::minutes(30), "Asia/Seoul"));
    assert!(!dnd.is_active(one_hour_later, "Asia/Seoul"));
    assert!(!dnd.status(one_hour_later, "Asia/Seoul").enabled);

    let seoul: Tz = "Asia/Seoul".parse().unwrap();
    let due_today = Some(utc("2026-12-14T14:00:00Z"));
    let due_tomorrow = Some(utc("2026-12-15T14:00:00Z"));

    assert!(dnd_allows(Kind::Risk, false, None, start, seoul, 0));
    assert!(dnd_allows(Kind::Approval, true, due_today, start, seoul, 0));
    assert!(dnd_allows(Kind::Question, true, due_today, start, seoul, 0));
    assert!(dnd_allows(Kind::HandOver, true, due_today, start, seoul, 0));

    assert!(!dnd_allows(
        Kind::Approval,
        true,
        due_tomorrow,
        start,
        seoul,
        0
    ));
    assert!(!dnd_allows(
        Kind::Approval,
        false,
        due_today,
        start,
        seoul,
        0
    ));
    assert!(!dnd_allows(Kind::ReachOut, false, None, start, seoul, 0));
    assert!(!dnd_allows(Kind::GoalEnd, false, None, start, seoul, 0));
    assert!(!dnd_allows(Kind::Report, false, None, start, seoul, 0));
}

#[test]
fn dnd_daily_quiet_window_and_override() {
    let dnd = DndState {
        enabled: false,
        until: None,
        daily_start: Some("23:00".to_owned()),
        daily_end: Some("07:00".to_owned()),
        zone: Some("Asia/Seoul".to_owned()),
        override_until_next_window: None,
    };
    // 23:30 KST = 14:30 UTC
    let night = utc("2026-12-14T14:30:00Z");
    assert!(dnd.is_active(night, "Asia/Seoul"));
    // 07:00 KST next day = 22:00 UTC same day
    assert_eq!(
        dnd.ends_at(night, "Asia/Seoul"),
        Some(utc("2026-12-14T22:00:00Z"))
    );

    // 10:00 KST = 01:00 UTC
    let morning = utc("2026-12-14T01:00:00Z");
    assert!(!dnd.is_active(morning, "Asia/Seoul"));

    // Overridden until next window -> inactive during that window.
    let mut overridden = dnd.clone();
    overridden.override_until_next_window = Some("2026-12-14T22:00:00Z".to_owned());
    assert!(!overridden.is_active(night, "Asia/Seoul"));
}

#[test]
fn deliver_after_is_deterministic_immediate_when_urgent_and_never_in_quiet_hours_over_one_week() {
    let seoul: Tz = "Asia/Seoul".parse().unwrap();
    let dnd = DndState {
        enabled: false,
        until: None,
        daily_start: Some("23:00".to_owned()),
        daily_end: Some("07:00".to_owned()),
        zone: Some("Asia/Seoul".to_owned()),
        override_until_next_window: None,
    };

    let base = DeliverAfterInput {
        now: utc("2026-12-14T04:00:00Z"), // 13:00 KST
        zone: seoul,
        kind: Kind::ReachOut,
        purpose: Purpose::Answer,
        class: Class::Now,
        in_conversation: false,
        dnd: dnd.clone(),
        closeness: 0.6,
        mood_energy: 0.7,
        agent_busy: false,
        usual_read_hours: vec![9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21],
        max_delay_secs: DEFAULT_MAX_DELAY_SECS,
    };

    // Deterministic: identical state produces identical timestamp.
    let first = compute_deliver_after(&base);
    let second = compute_deliver_after(&base);
    assert_eq!(first, second);
    let delivered = first.expect("non-urgent reach_out gets deferred timestamp");
    assert!(delivered > base.now);
    assert!(delivered <= base.now + TimeDelta::seconds(DEFAULT_MAX_DELAY_SECS as i64));

    // Immediate for risk, urgent non-reach_out now, active conversation, and acknowledgement.
    let mut risk = base.clone();
    risk.kind = Kind::Risk;
    assert_eq!(compute_deliver_after(&risk), None);

    let mut urgent = base.clone();
    urgent.kind = Kind::Approval;
    urgent.class = Class::Now;
    assert_eq!(compute_deliver_after(&urgent), None);

    let mut in_chat = base.clone();
    in_chat.in_conversation = true;
    assert_eq!(compute_deliver_after(&in_chat), None);

    let mut ack = base.clone();
    ack.purpose = Purpose::Acknowledgement;
    assert_eq!(compute_deliver_after(&ack), None);

    // 1-week synthetic message schedule: 672 timestamps (every 15 min for 7 days).
    // Invariant: 0 computed timestamps land inside quiet hours.
    let week_start = utc("2026-12-14T00:00:00Z");
    let mut quiet_hits = 0usize;
    for step in 0..(7 * 24 * 4) {
        let mut sample = base.clone();
        sample.now = week_start + TimeDelta::minutes(step * 15);
        sample.agent_busy = step % 3 == 0;
        if let Some(at) = compute_deliver_after(&sample)
            && dnd.is_active(at, "Asia/Seoul")
        {
            quiet_hits += 1;
        }
    }
    assert_eq!(quiet_hits, 0, "no deferred message may land in quiet hours");
}

#[test]
fn labeled_pacing_test_set() {
    struct Case {
        label: &'static str,
        kind: Kind,
        blocking: bool,
        due_offset_hours: Option<i64>,
        irreversible: bool,
        monitor_exceeded: bool,
        failed_run: bool,
        dnd_active: bool,
        expected_class: Class,
        expected_immediate_under_dnd: bool,
    }

    let now = utc("2026-12-14T03:00:00Z"); // 12:00 KST
    let seoul: Tz = "Asia/Seoul".parse().unwrap();

    let cases = [
        Case {
            label: "risk_always_now_breaks_dnd",
            kind: Kind::Risk,
            blocking: false,
            due_offset_hours: None,
            irreversible: false,
            monitor_exceeded: false,
            failed_run: false,
            dnd_active: true,
            expected_class: Class::Now,
            expected_immediate_under_dnd: true,
        },
        Case {
            label: "blocking_approval_due_today_breaks_dnd",
            kind: Kind::Approval,
            blocking: true,
            due_offset_hours: Some(2),
            irreversible: false,
            monitor_exceeded: false,
            failed_run: false,
            dnd_active: true,
            expected_class: Class::Now,
            expected_immediate_under_dnd: true,
        },
        Case {
            label: "blocking_question_due_tomorrow_is_later_and_held",
            kind: Kind::Question,
            blocking: true,
            due_offset_hours: Some(30),
            irreversible: false,
            monitor_exceeded: false,
            failed_run: false,
            dnd_active: true,
            expected_class: Class::Later,
            expected_immediate_under_dnd: false,
        },
        Case {
            label: "reach_out_is_now_outside_dnd_but_held_during_dnd",
            kind: Kind::ReachOut,
            blocking: false,
            due_offset_hours: None,
            irreversible: false,
            monitor_exceeded: false,
            failed_run: false,
            dnd_active: true,
            expected_class: Class::Now,
            expected_immediate_under_dnd: false,
        },
        Case {
            label: "monitor_over_threshold_is_now",
            kind: Kind::Monitor,
            blocking: false,
            due_offset_hours: None,
            irreversible: false,
            monitor_exceeded: true,
            failed_run: false,
            dnd_active: false,
            expected_class: Class::Now,
            expected_immediate_under_dnd: false,
        },
        Case {
            label: "non_blocking_hand_over_is_listed",
            kind: Kind::HandOver,
            blocking: false,
            due_offset_hours: Some(1),
            irreversible: true,
            monitor_exceeded: false,
            failed_run: false,
            dnd_active: false,
            expected_class: Class::Listed,
            expected_immediate_under_dnd: false,
        },
        Case {
            label: "goal_end_is_later",
            kind: Kind::GoalEnd,
            blocking: false,
            due_offset_hours: None,
            irreversible: false,
            monitor_exceeded: false,
            failed_run: false,
            dnd_active: false,
            expected_class: Class::Later,
            expected_immediate_under_dnd: false,
        },
        Case {
            label: "failed_run_notice_is_later",
            kind: Kind::Notice,
            blocking: false,
            due_offset_hours: None,
            irreversible: false,
            monitor_exceeded: false,
            failed_run: true,
            dnd_active: false,
            expected_class: Class::Later,
            expected_immediate_under_dnd: false,
        },
        Case {
            label: "ordinary_notice_is_listed",
            kind: Kind::Notice,
            blocking: false,
            due_offset_hours: None,
            irreversible: false,
            monitor_exceeded: false,
            failed_run: false,
            dnd_active: false,
            expected_class: Class::Listed,
            expected_immediate_under_dnd: false,
        },
    ];

    for c in cases {
        let due_at = c.due_offset_hours.map(|h| now + TimeDelta::hours(h));
        let got_class = classify(&ClassifyInput {
            kind: c.kind,
            blocking: c.blocking,
            due_at,
            irreversible_loss_on_wait: c.irreversible,
            monitor_exceeded: c.monitor_exceeded,
            failed_or_stopped_run: c.failed_run,
            now,
            zone: seoul,
            day_start_hour: 0,
        });
        assert_eq!(got_class, c.expected_class, "case {}", c.label);
        if c.dnd_active {
            assert_eq!(
                dnd_allows(c.kind, c.blocking, due_at, now, seoul, 0),
                c.expected_immediate_under_dnd,
                "dnd case {}",
                c.label
            );
        }
    }
}

#[test]
fn attention_validation_requires_question_options_and_recommended() {
    let valid = Attention {
        question: "Deploy now?".to_owned(),
        options: vec!["Deploy".to_owned(), "Wait".to_owned()],
        recommended: "Deploy".to_owned(),
    };
    assert!(valid.validate().is_ok());

    let mut no_q = valid.clone();
    no_q.question = "   ".to_owned();
    assert!(no_q.validate().is_err());

    let mut no_opts = valid.clone();
    no_opts.options = vec![];
    assert!(no_opts.validate().is_err());

    let mut no_rec = valid;
    no_rec.recommended = String::new();
    assert!(no_rec.validate().is_err());
}

#[test]
fn push_payload_sets_interruption_level_and_omits_zero_badge() {
    let now = utc("2026-12-14T12:00:00Z");
    let row = OutgoingRow {
        id: OutgoingId(uuid::Uuid::new_v4()),
        agent: "alpha".to_owned(),
        kind: Kind::ReachOut,
        purpose: Purpose::Answer,
        item_kind: None,
        item_id: None,
        class: Class::Now,
        state: State::Sent,
        title: "Quick check-in".to_owned(),
        body: "Have a minute?".to_owned(),
        attention: None,
        due_at_rfc3339: None,
        deliver_after_rfc3339: None,
        sent_at_rfc3339: Some(format_rfc3339(now)),
        once_key: None,
        delivery_kind: "single".to_owned(),
        delivery_tag: None,
        due_at: None,
        deliver_after: None,
        sent_at: Some(now),
        created_at: now,
        updated_at: now,
    };

    let msg_zero = payload_for_released(
        &Released::Single {
            row: Box::new(row.clone()),
            interruption: InterruptionLevel::Active,
        },
        0,
    )
    .unwrap();
    assert_eq!(msg_zero["interruptionLevel"], "active");
    assert!(msg_zero.get("badge").is_none());

    let msg_two = payload_for_released(
        &Released::Single {
            row: Box::new(row),
            interruption: InterruptionLevel::TimeSensitive,
        },
        2,
    )
    .unwrap();
    assert_eq!(msg_two["interruptionLevel"], "time-sensitive");
    assert_eq!(msg_two["badge"], 2);

    let digest = payload_for_released(
        &Released::LaterDigest {
            ids: vec![uuid::Uuid::new_v4()],
            entries: vec![DigestEntry {
                id: uuid::Uuid::new_v4(),
                agent: "alpha".to_owned(),
                title: "Review draft".to_owned(),
            }],
            interruption: InterruptionLevel::Passive,
            at: now.timestamp(),
        },
        0,
    )
    .unwrap();
    assert_eq!(digest["interruptionLevel"], "passive");
    assert_eq!(digest["title"], "Waiting items");
    assert_eq!(digest["worded"], true);
    assert_eq!(digest["body"], "alpha - Review draft");
    assert!(digest.get("badge").is_none());

    let summary = payload_for_released(
        &Released::DndSummary {
            ids: vec![uuid::Uuid::new_v4()],
            titles: vec!["Review draft".to_owned()],
            agents: vec!["Alpha".to_owned()],
            interruption: InterruptionLevel::Passive,
            at: now.timestamp(),
        },
        0,
    )
    .unwrap();
    assert_eq!(summary["interruptionLevel"], "passive");
    assert_eq!(summary["title"], "While quiet");
    assert_eq!(summary["worded"], true);
    assert_eq!(summary["body"], "Review draft");
    assert!(summary.get("badge").is_none());
}

/// Each push names where the app opens it (lina#33): an item's card in its agent's chat, a report beside it, and the
/// list of what waits on the person, at its first row, for a push with no item of its own.
#[test]
fn push_payload_names_the_address_the_app_opens() {
    let now = utc("2026-12-14T12:00:00Z");
    let todo = uuid::Uuid::new_v4().to_string();
    let single = |agent: &str, item_kind: Option<&str>, item_id: Option<&str>| {
        let row = OutgoingRow {
            id: OutgoingId(uuid::Uuid::new_v4()),
            agent: agent.to_owned(),
            kind: Kind::Question,
            purpose: Purpose::Attention,
            item_kind: item_kind.map(str::to_owned),
            item_id: item_id.map(str::to_owned),
            class: Class::Now,
            state: State::Sent,
            title: "Pick the venue".to_owned(),
            body: String::new(),
            attention: None,
            due_at_rfc3339: None,
            deliver_after_rfc3339: None,
            sent_at_rfc3339: Some(format_rfc3339(now)),
            once_key: None,
            delivery_kind: "single".to_owned(),
            delivery_tag: None,
            due_at: None,
            deliver_after: None,
            sent_at: Some(now),
            created_at: now,
            updated_at: now,
        };
        let rel = Released::Single {
            row: Box::new(row),
            interruption: InterruptionLevel::TimeSensitive,
        };
        payload_for_released(&rel, 0).unwrap()["navigate"].clone()
    };
    assert_eq!(
        single("alpha", Some("todo"), Some(&todo)),
        format!("#/talk/alpha?card={todo}")
    );
    assert_eq!(
        single("my agent", Some("goal"), Some("g/1")),
        "#/talk/my%20agent?card=g%2F1"
    );
    assert_eq!(
        single("alpha", Some("report"), Some("rep-1")),
        "#/talk/alpha/reports/rep-1"
    );
    for (kind, id) in [
        (Some("notice"), Some("n-1")),
        (Some("storage"), Some("disk-1")),
        (None, None),
    ] {
        assert_eq!(single("alpha", kind, id), "#/todos?at=first", "{kind:?}");
    }
    let digest = payload_for_released(
        &Released::LaterDigest {
            ids: vec![uuid::Uuid::new_v4()],
            entries: vec![DigestEntry {
                id: uuid::Uuid::new_v4(),
                agent: "alpha".to_owned(),
                title: "Review draft".to_owned(),
            }],
            interruption: InterruptionLevel::Passive,
            at: now.timestamp(),
        },
        0,
    )
    .unwrap();
    let summary = payload_for_released(
        &Released::DndSummary {
            ids: vec![uuid::Uuid::new_v4()],
            titles: vec!["Review draft".to_owned()],
            agents: vec!["Alpha".to_owned()],
            interruption: InterruptionLevel::Passive,
            at: now.timestamp(),
        },
        0,
    )
    .unwrap();
    assert_eq!(digest["navigate"], "#/todos?at=first");
    assert_eq!(summary["navigate"], "#/todos?at=first");
}
