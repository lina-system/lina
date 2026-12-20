use chrono::{DateTime, NaiveDate, TimeZone as _, Utc};
use chrono_tz::Tz;
use lina_core::day::{day_bounds, period_starts, person_day};
use lina_core::model::cache::{self, Call, Picodollars, Report};
use lina_core::outgoing::{
    self, Class, ClassifyInput, DndState, Kind, NewOutgoing, Purpose, classify, dispatch,
    dnd_allows,
};
use lina_core::settings::{self, SettingsEdit, SettingsWrite};
use serde_json::json;

use crate::support;
use crate::{shared, store};

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn d(s: &str) -> NaiveDate {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
}

fn by_owner() -> serde_json::Value {
    json!({"kind": "app", "principal": "owner", "device": "test"})
}

#[test]
fn consistency_at_0130_and_turnover_at_0600_with_clock_times_unchanged() {
    let zone = Tz::UTC;
    let start_hour = 6;

    let at_0130 = utc("2026-12-21T01:30:00Z");
    let at_0559 = utc("2026-12-21T05:59:59Z");
    let at_0600 = utc("2026-12-21T06:00:00Z");

    // Due 2026-12-20 end-of-day (yesterday's calendar date), and due 2026-12-21 07:00 (after 06:00 turnover).
    let due_prev = Some(utc("2026-12-20T23:59:59Z"));
    let due_next = Some(utc("2026-12-21T07:00:00Z"));

    // Cache break call recorded at 2026-12-21T01:30:00Z.
    let call = |id: &str, turn: &str, at: &str| Call {
        id: id.into(),
        agent: "a".into(),
        conversation: "c".into(),
        purpose: "turn".into(),
        turn: turn.into(),
        started_at: utc(at).timestamp_millis(),
        failed: false,
        model: "m".into(),
        cache_read: Some(0),
        cache_write: Some(8192),
        report: Report {
            eligible_prefix: Some(8192),
            new_suffix_write: Some(0),
            write_micro_usd_per_mtok: Some(2_000_000),
            ..Report::default()
        },
        instance: None,
    };
    let calls = [
        call("0", "t0", "2026-12-20T12:00:00Z"),
        call("1", "t1", "2026-12-21T01:30:00Z"),
        call("2", "t2", "2026-12-21T06:00:00Z"),
    ];
    let found = cache::ledger(
        &calls,
        &[],
        zone,
        start_hour,
        &[d("2026-12-20"), d("2026-12-21")],
    );
    let threshold = Picodollars::of_micro(16_000);

    for (now, expected_day, expected_prev_class, expected_next_class, expected_crossed) in [
        (
            at_0130,
            d("2026-12-20"),
            Class::Now,
            Class::Later,
            Some("1"),
        ),
        (
            at_0559,
            d("2026-12-20"),
            Class::Now,
            Class::Later,
            Some("1"),
        ),
        (at_0600, d("2026-12-21"), Class::Now, Class::Now, Some("2")),
    ] {
        // Canonical day agrees with cache::local_day and period_starts.
        let p_day = person_day(now, zone, start_hour);
        assert_eq!(p_day, expected_day);
        assert_eq!(
            cache::local_day(zone, start_hour, now.timestamp_millis()),
            p_day
        );
        let (day_start, _, _) = period_starts(now, zone, start_hour);
        assert_eq!(day_start, day_bounds(expected_day, zone, start_hour).0);

        // Outgoing classification and DND allow rules agree at every timestamp.
        let cls = |due_at| {
            classify(&ClassifyInput {
                kind: Kind::Question,
                blocking: true,
                due_at,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
                now,
                zone,
                day_start_hour: start_hour,
            })
        };
        assert_eq!(cls(due_prev), expected_prev_class);
        assert_eq!(cls(due_next), expected_next_class);
        assert_eq!(
            dnd_allows(Kind::Question, true, due_next, now, zone, start_hour),
            expected_next_class == Class::Now
        );

        // Daily alert crossing agrees with canonical day.
        assert_eq!(
            cache::crossing(&found.breaks, zone, start_hour, p_day, threshold)
                .map(|c| c.call.as_str()),
            expected_crossed
        );

        // Goals overdue check: something due 2026-12-20 is NOT overdue at 01:30 or 05:59, and IS overdue at 06:00.
        assert_eq!(d("2026-12-20") < p_day, now >= at_0600);
    }

    // Clock times stay clock times regardless of day_start_hour: quiet hours and todos.times do not move.
    let dnd = DndState {
        enabled: false,
        until: None,
        daily_start: Some("23:00".to_owned()),
        daily_end: Some("07:00".to_owned()),
        zone: Some("UTC".to_owned()),
        override_until_next_window: None,
    };
    assert!(dnd.is_active(at_0130, "UTC"));
    assert_eq!(
        dnd.ends_at(at_0130, "UTC"),
        Some(utc("2026-12-21T07:00:00Z"))
    );
    let settings_default = json!({"todos": {"times": ["09:00", "18:00"]}});
    let settings_six = json!({"day_start_hour": 6, "todos": {"times": ["09:00", "18:00"]}});
    let at_10 = utc("2026-12-21T10:00:00Z");
    assert_eq!(
        dispatch::latest_todo_slot(&settings_default, at_10, zone),
        dispatch::latest_todo_slot(&settings_six, at_10, zone)
    );
    assert_eq!(
        dispatch::latest_todo_slot(&settings_six, at_10, zone),
        Some(utc("2026-12-21T09:00:00Z"))
    );
}

#[tokio::test]
async fn settings_validate_day_start_hours_and_isolate_people_not_agents() {
    let db = support::database("day_start_people");
    let s = store(&db, 1).await;

    // Default unset is midnight (0) for owner and any other person.
    let (owner_default, alice_default) = shared(&s, async |tx| {
        Ok((
            settings::day_start_hour(tx).await?,
            settings::day_start_hour_for_person(tx, "alice").await?,
        ))
    })
    .await;
    assert_eq!((owner_default, alice_default), (0, 0));

    // Invalid values are refused.
    for bad in [
        json!({"day_start_hour": -1}),
        json!({"day_start_hour": 24}),
        json!({"day_start_hour": "06:00"}),
        json!({"day_start_hour": 6.5}),
        json!({"day_start_hours": {"alice": 24}}),
        json!({"day_start_hours": {"   ": 6}}),
    ] {
        let written = shared(&s, async |tx| {
            let cur = settings::settings_revision(tx, None).await?.unwrap();
            let person = lina_core::goals::person(tx).await?;
            let etag = cur.etag_with(&person, false);
            settings::settings_write(tx, &etag, SettingsEdit::Patch(&bad), &by_owner(), false).await
        })
        .await;
        assert!(
            matches!(written, SettingsWrite::Invalid(_)),
            "expected invalid for {bad}"
        );
    }

    // Set owner=0 (unset), alice=6, bob=2.
    shared(&s, async |tx| {
        assert!(matches!(
            settings::write_day_start_hour_for(tx, "alice", Some(6), &by_owner()).await?,
            SettingsWrite::Written { .. }
        ));
        assert!(matches!(
            settings::write_day_start_hour_for(tx, "bob", Some(2), &by_owner()).await?,
            SettingsWrite::Written { .. }
        ));
        Ok(())
    })
    .await;

    let (owner_h, alice_h, bob_h) = shared(&s, async |tx| {
        Ok((
            settings::day_start_hour(tx).await?,
            settings::day_start_hour_for_person(tx, "alice").await?,
            settings::day_start_hour_for_person(tx, "bob").await?,
        ))
    })
    .await;
    assert_eq!((owner_h, alice_h, bob_h), (0, 6, 2));

    // At 01:30, alice and bob are still on 2026-12-20; owner is on 2026-12-21.
    let at_0130 = utc("2026-12-21T01:30:00Z");
    assert_eq!(person_day(at_0130, Tz::UTC, owner_h), d("2026-12-21"));
    assert_eq!(person_day(at_0130, Tz::UTC, alice_h), d("2026-12-20"));
    assert_eq!(person_day(at_0130, Tz::UTC, bob_h), d("2026-12-20"));

    // At 03:00, bob turned over to 2026-12-21 while alice is still on 2026-12-20.
    let at_0300 = utc("2026-12-21T03:00:00Z");
    assert_eq!(person_day(at_0300, Tz::UTC, alice_h), d("2026-12-20"));
    assert_eq!(person_day(at_0300, Tz::UTC, bob_h), d("2026-12-21"));

    // Setting owner to 9 does not change alice or bob.
    shared(&s, async |tx| {
        assert!(matches!(
            settings::write_day_start_hour(tx, Some(9), &by_owner()).await?,
            SettingsWrite::Written { .. }
        ));
        Ok(())
    })
    .await;
    let (owner_h2, alice_h2, bob_h2) = shared(&s, async |tx| {
        Ok((
            settings::day_start_hour(tx).await?,
            settings::day_start_hour_for_person(tx, "alice").await?,
            settings::day_start_hour_for_person(tx, "bob").await?,
        ))
    })
    .await;
    assert_eq!((owner_h2, alice_h2, bob_h2), (9, 6, 2));

    // Resetting owner to None returns owner to midnight (0).
    shared(&s, async |tx| {
        assert!(matches!(
            settings::write_day_start_hour(tx, None, &by_owner()).await?,
            SettingsWrite::Written { .. }
        ));
        Ok(())
    })
    .await;
    let owner_reset = shared(&s, async |tx| settings::day_start_hour(tx).await).await;
    assert_eq!(owner_reset, 0);
}

#[tokio::test]
async fn outgoing_promotion_and_midday_change_respect_day_start_hour() {
    let db = support::database("day_start_outgoing");
    let s = store(&db, 1).await;

    shared(&s, async |tx| {
        settings::write_day_start_hour(tx, Some(6), &by_owner()).await?;
        Ok(())
    })
    .await;

    let at_0130 = utc("2026-12-21T01:30:00Z");
    let at_0559 = utc("2026-12-21T05:59:59Z");
    let at_0600 = utc("2026-12-21T06:00:00Z");

    // Blocking question due at 2026-12-21 07:00 is Later at 01:30 and 05:59, and promotes to Now at 06:00.
    let id = shared(&s, async |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Question,
                purpose: Some(Purpose::Answer),
                item_kind: Some("todo"),
                item_id: Some("later-0700"),
                title: "Later question",
                body: "Due after 06:00",
                attention: None,
                due_at: Some(utc("2026-12-21T07:00:00Z")),
                deliver_after: None,
                once_key: Some("day-start-test:later-0700"),
                blocking: true,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            at_0130,
            "UTC",
        )
        .await
        .unwrap()
        .unwrap())
    })
    .await;
    // Blocking question due 2026-12-20 23:59:59 is immediately Now at 01:30.
    let prev_id = shared(&s, async |tx| {
        Ok(outgoing::record(
            tx,
            NewOutgoing {
                agent: "alpha",
                kind: Kind::Question,
                purpose: Some(Purpose::Answer),
                item_kind: Some("todo"),
                item_id: Some("prev-eod"),
                title: "Yesterday question",
                body: "Due on current person day",
                attention: None,
                due_at: Some(utc("2026-12-20T23:59:59Z")),
                deliver_after: None,
                once_key: Some("day-start-test:prev-eod"),
                blocking: true,
                irreversible_loss_on_wait: false,
                monitor_exceeded: false,
                failed_or_stopped_run: false,
            },
            at_0130,
            "UTC",
        )
        .await
        .unwrap()
        .unwrap())
    })
    .await;

    let (later_class, prev_class): (String, String) = shared(&s, async |tx| {
        Ok((
            tx.query_one("SELECT class FROM public.outgoing WHERE id = $1", &[&id.0])
                .await?
                .get(0),
            tx.query_one(
                "SELECT class FROM public.outgoing WHERE id = $1",
                &[&prev_id.0],
            )
            .await?
            .get(0),
        ))
    })
    .await;
    assert_eq!(later_class, "later");
    assert_eq!(prev_class, "now");

    let before_06 = shared(&s, async |tx| {
        outgoing::promote_due_today(tx, at_0559, "UTC").await
    })
    .await;
    assert!(before_06.is_empty());

    let at_06 = shared(&s, async |tx| {
        outgoing::promote_due_today(tx, at_0600, "UTC").await
    })
    .await;
    assert_eq!(at_06, vec![id]);

    // Mid-day change in extraction_calls: 0 -> 6 at 02:00 neither skips a day nor resets or double-counts 2026-12-21.
    let take_for = |at: DateTime<Utc>, hour: u8| person_day(at, Tz::UTC, hour).to_string();
    let d1 = take_for(utc("2026-12-21T01:00:00Z"), 0);
    let d2 = take_for(utc("2026-12-21T02:00:00Z"), 6);
    let d3 = take_for(utc("2026-12-21T06:00:00Z"), 6);
    assert_eq!(
        (d1.as_str(), d2.as_str(), d3.as_str()),
        ("2026-12-21", "2026-12-20", "2026-12-21")
    );
    shared(&s, async |tx| {
        let sql = "INSERT INTO memory.extraction_calls (day, calls) VALUES ($1::text::date, 1)
            ON CONFLICT (day) DO UPDATE SET calls = memory.extraction_calls.calls + 1";
        for day in [&d1, &d2, &d3] {
            tx.execute(sql, &[day]).await?;
        }
        Ok(())
    })
    .await;
    let rows: Vec<(String, i32)> = shared(&s, async |tx| {
        Ok(tx
            .query(
                "SELECT day::text, calls FROM memory.extraction_calls ORDER BY day",
                &[],
            )
            .await?
            .into_iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect())
    })
    .await;
    assert_eq!(
        rows,
        vec![("2026-12-20".to_owned(), 1), ("2026-12-21".to_owned(), 2)]
    );

    // Reverse mid-day change 6 -> 0 at 02:00: DST spring-forward boundary also never skips or double-counts.
    let ny: Tz = "America/New_York".parse().unwrap();
    let dst_before = ny
        .with_ymd_and_hms(2026, 3, 8, 1, 30, 0)
        .single()
        .unwrap()
        .with_timezone(&Utc);
    let dst_after = ny
        .with_ymd_and_hms(2026, 3, 8, 3, 30, 0)
        .single()
        .unwrap()
        .with_timezone(&Utc);
    assert_eq!(person_day(dst_before, ny, 6), d("2026-03-07"));
    assert_eq!(person_day(dst_after, ny, 0), d("2026-03-08"));
}

#[tokio::test]
async fn midday_start_hour_change_preserves_daily_monthly_and_extraction_allowances() {
    let db = support::database("day_start_spend_preserve");
    let s = store(&db, 1).await;

    // Pure boundary test: 0 -> 6 at 12:00Z keeps both Dec 21 00:00Z daily lower bound and Dec 1 00:00Z monthly lower bound.
    let r1 = (1, utc("2026-12-21T12:00:00Z"), 6);
    assert_eq!(
        settings::effective_spend_period_starts(utc("2026-12-21T13:00:00Z"), Tz::UTC, 6, &[r1]),
        (utc("2026-12-21T00:00:00Z"), utc("2026-12-01T00:00:00Z"))
    );
    let r2 = (2, utc("2026-12-21T14:00:00Z"), 12);
    assert_eq!(
        settings::effective_spend_period_starts(
            utc("2026-12-21T15:00:00Z"),
            Tz::UTC,
            12,
            &[r2, r1]
        ),
        (utc("2026-12-21T00:00:00Z"), utc("2026-12-01T00:00:00Z"))
    );
    // Next day at 06:00Z rolls daily forward to Dec 22 06:00Z while keeping Dec 1 00:00Z for the active month.
    assert_eq!(
        settings::effective_spend_period_starts(utc("2026-12-22T06:00:00Z"), Tz::UTC, 6, &[r1]),
        (utc("2026-12-22T06:00:00Z"), utc("2026-12-01T00:00:00Z"))
    );
    // Next month at Jan 1 06:00Z rolls both boundaries cleanly to Jan 1 06:00Z.
    assert_eq!(
        settings::effective_spend_period_starts(utc("2027-01-01T06:00:00Z"), Tz::UTC, 6, &[r1]),
        (utc("2027-01-01T06:00:00Z"), utc("2027-01-01T06:00:00Z"))
    );

    // Real DB test against public.settings revision history.
    shared(&s, async |tx| {
        settings::write_day_start_hour(tx, Some(6), &by_owner()).await?;
        Ok(())
    })
    .await;
    db.sh("psql --dbname day_start_spend_preserve --command \"UPDATE public.settings SET at = '2026-12-21T12:00:00Z'::timestamptz WHERE rev = 1\"");
    let (day_start, month_start) = shared(&s, async |tx| {
        settings::spend_period_starts(tx, utc("2026-12-21T13:00:00Z"), Tz::UTC).await
    })
    .await;
    assert_eq!(day_start, utc("2026-12-21T00:00:00Z"));
    assert_eq!(month_start, utc("2026-12-01T00:00:00Z"));

    // Settled calls from Dec 1 02:00Z and Dec 21 02:00Z remain inside the active monthly and daily windows.
    let early_month_call = utc("2026-12-01T02:00:00Z");
    let early_day_call = utc("2026-12-21T02:00:00Z");
    assert!(early_month_call >= month_start);
    assert!(early_day_call >= day_start);

    let (next_day_start, next_day_month_start) = shared(&s, async |tx| {
        settings::spend_period_starts(tx, utc("2026-12-22T06:00:00Z"), Tz::UTC).await
    })
    .await;
    assert_eq!(next_day_start, utc("2026-12-22T06:00:00Z"));
    assert_eq!(next_day_month_start, utc("2026-12-01T00:00:00Z"));
    assert!(early_day_call < next_day_start);

    let (next_month_day, next_month_start) = shared(&s, async |tx| {
        settings::spend_period_starts(tx, utc("2027-01-01T06:00:00Z"), Tz::UTC).await
    })
    .await;
    assert_eq!(next_month_day, utc("2027-01-01T06:00:00Z"));
    assert_eq!(next_month_start, utc("2027-01-01T06:00:00Z"));

    // Extraction allowance carryover: 0 -> 6 at 02:00Z keeps 2,000 calls from 00:00..02:00Z inside
    // the active window until 06:00Z, then separates them so the 06:00Z rollover gets a fresh allowance.
    db.sh("psql --dbname day_start_spend_preserve --command \"UPDATE public.settings SET at = '2026-12-21T02:00:00Z'::timestamptz WHERE rev = 1\"");
    shared(&s, async |tx| {
        tx.execute(
            "INSERT INTO memory.extraction_calls (day, calls) VALUES ('2026-12-21'::date, 2000)",
            &[],
        )
        .await?;
        tx.execute(
            "INSERT INTO memory.extraction_call_events (at)
             SELECT '2026-12-21T01:00:00Z'::timestamptz FROM generate_series(1, 2000)",
            &[],
        )
        .await?;
        Ok(())
    })
    .await;
    let take_sql = "WITH used AS (
            SELECT CASE
                WHEN $4::bool THEN (SELECT count(*) FROM memory.extraction_call_events WHERE at >= $2::timestamptz AND at < $3::timestamptz)
                ELSE greatest(
                    (SELECT count(*) FROM memory.extraction_call_events WHERE at >= $2::timestamptz AND at < $3::timestamptz),
                    coalesce((SELECT calls FROM memory.extraction_calls WHERE day = $1::text::date), 0)
                )
            END AS n
        ),
        ev AS (
            INSERT INTO memory.extraction_call_events (at)
            SELECT $5::timestamptz FROM used WHERE used.n < 2000
            RETURNING call_id
        )
        INSERT INTO memory.extraction_calls (day, calls)
        SELECT $1::text::date, 1 FROM ev
        ON CONFLICT (day) DO UPDATE SET calls = least(2000, memory.extraction_calls.calls + 1)
        RETURNING calls";
    let exhausted_sql = "SELECT CASE
            WHEN $4::bool THEN (SELECT count(*) FROM memory.extraction_call_events WHERE at >= $2::timestamptz AND at < $3::timestamptz)
            ELSE greatest(
                (SELECT count(*) FROM memory.extraction_call_events WHERE at >= $2::timestamptz AND at < $3::timestamptz),
                coalesce((SELECT calls FROM memory.extraction_calls WHERE day = $1::text::date), 0)
            )
        END >= 2000";

    // At 02:30Z, carried calls exhaust the active 2026-12-20 window until 06:00Z.
    let before = shared(&s, async |tx| {
        settings::extraction_day_window(tx, utc("2026-12-21T02:30:00Z"), Tz::UTC).await
    })
    .await;
    assert_eq!(before.day, "2026-12-20");
    assert!(!before.legacy_carried);
    let at_0230 = lina_core::day::to_sys(utc("2026-12-21T02:30:00Z"));
    shared(&s, async |tx| {
        let exhausted: bool = tx
            .query_one(
                exhausted_sql,
                &[
                    &before.day,
                    &before.window_start,
                    &before.next_start,
                    &before.legacy_carried,
                ],
            )
            .await?
            .get(0);
        assert!(exhausted);
        let took = tx
            .query_opt(
                take_sql,
                &[
                    &before.day,
                    &before.window_start,
                    &before.next_start,
                    &before.legacy_carried,
                    &at_0230,
                ],
            )
            .await?;
        assert!(took.is_none());
        Ok(())
    })
    .await;

    // At 06:00Z, carried usage is separated from the new window so the rollover receives a fresh allowance.
    let after = shared(&s, async |tx| {
        settings::extraction_day_window(tx, utc("2026-12-21T06:00:00Z"), Tz::UTC).await
    })
    .await;
    assert_eq!(after.day, "2026-12-21");
    assert!(after.legacy_carried);
    let at_0600 = lina_core::day::to_sys(utc("2026-12-21T06:00:00Z"));
    shared(&s, async |tx| {
        let exhausted: bool = tx
            .query_one(
                exhausted_sql,
                &[
                    &after.day,
                    &after.window_start,
                    &after.next_start,
                    &after.legacy_carried,
                ],
            )
            .await?
            .get(0);
        assert!(!exhausted);
        let took = tx
            .query_opt(
                take_sql,
                &[
                    &after.day,
                    &after.window_start,
                    &after.next_start,
                    &after.legacy_carried,
                    &at_0600,
                ],
            )
            .await?;
        assert!(took.is_some());
        Ok(())
    })
    .await;
}
