//! The stored samples of every account window and the rates `GET /quota` reads from them (lina#64).

use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio_postgres::Client;

use crate::magpie::Magpie;
use crate::server::{Core, TOKEN};
use crate::{api_req, db_init, owner};

fn account_id(provider: &str, name: &str) -> String {
    let digest = Sha256::digest(format!("magpie:{provider}:{name}"));
    digest[..6].iter().map(|b| format!("{b:02x}")).collect()
}

/// Stores samples of (hours ago, percent, hours from now to the reset the provider named).
async fn seed(o: &Client, account: &str, window: &str, samples: &[(f64, f64, Option<f64>)]) {
    for (ago, percent, reset) in samples {
        o.execute(
            "INSERT INTO public.quota_samples (account, window_key, at, percent, resets_at)
             VALUES ($1, $2, now() - $3::float8 * interval '1 hour', $4, now() + $5::float8 * interval '1 hour')",
            &[&account, &window, ago, percent, reset],
        )
        .await
        .unwrap();
    }
}

async fn samples(o: &Client, account: &str) -> i64 {
    o.query_one(
        "SELECT count(*) FROM public.quota_samples WHERE account = $1",
        &[&account],
    )
    .await
    .unwrap()
    .get(0)
}

/// Waits until the store holds `count` samples of `account`. The core stores a round's readings in one statement, so the
/// others of that round are there too.
async fn sampled(o: &Client, account: &str, count: i64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while samples(o, account).await < count {
        assert!(Instant::now() < deadline, "the core took no sample");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn quota(core: &Core) -> Value {
    let answer = api_req(Method::GET, core, "/quota", Some(TOKEN), None)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 200);
    answer.json().await.unwrap()
}

fn close(value: &Value, want: f64) {
    let got = value
        .as_f64()
        .unwrap_or_else(|| panic!("no number, not {want}"));
    // The samples of one window are seeded by separate statements, milliseconds apart.
    assert!((got - want).abs() < 1e-3, "{got} is not {want}");
}

#[tokio::test]
async fn the_quota_read_serves_each_windows_pace_from_the_stored_samples() {
    let db = db_init("quota_rates", &[]);
    let o = owner(&db).await;
    let [main, spare, short] =
        [("claude", "main"), ("claude", "spare"), ("codex", "new")].map(|(p, n)| account_id(p, n));
    // The last sample is a minute old, so the core takes none of its own during the test.
    let last = 1.0 / 60.0;
    let at = |ago: f64| ago + last;
    // Used 10 to 40, reset, then used 0 to 25.
    let weekly = [
        (at(168.0), 10.0, Some(-90.0)),
        (at(100.0), 40.0, Some(-90.0)),
        (at(80.0), 5.0, Some(78.0)),
        (at(5.0), 20.0, Some(78.0)),
        (last, 25.0, Some(78.0)),
    ];
    seed(&o, &main, "weekly", &weekly).await;
    // A dip from 40 to 38 with the same reset ahead.
    let dip = [
        (at(168.0), 10.0, Some(30.0)),
        (at(100.0), 40.0, Some(30.0)),
        (at(5.0), 38.0, Some(30.0)),
        (last, 41.0, Some(30.0)),
    ];
    seed(&o, &main, "custom:7 days · Fable", &dip).await;
    // The view leaves this one out of `windows`.
    let five_hour = [(at(5.0), 0.0, Some(1.0)), (last, 90.0, Some(1.0))];
    seed(&o, &main, "fiveHour", &five_hour).await;
    let flat = [
        (at(168.0), 50.0, None),
        (at(5.0), 50.0, None),
        (last, 50.0, None),
    ];
    seed(&o, &spare, "weekly", &flat).await;
    let young = [
        (at(30.0), 10.0, Some(100.0)),
        (at(5.0), 40.0, Some(100.0)),
        (last, 40.0, Some(100.0)),
    ];
    seed(&o, &short, "weekly", &young).await;
    let two = [(at(1.0 / 6.0), 49.0, Some(78.0)), (last, 50.0, Some(78.0))];
    seed(&o, &short, "monthly", &two).await;

    let resets =
        |hours| (DateTime::<Utc>::from(SystemTime::now()) + TimeDelta::hours(hours)).to_rfc3339();
    let magpie = Magpie::start(vec![]);
    magpie.quotas(json!({"data": [
        {"provider": "claude", "name": "main", "windows": [
            {"name": "5 hours", "used": 90, "resetsAt": resets(1)},
            {"name": "7 days", "used": 25, "resetsAt": resets(78)},
            {"name": "7 days · Fable", "used": 41, "resetsAt": resets(30)},
        ]},
        {"provider": "claude", "name": "spare", "windows": [{"name": "7 days", "used": 50}]},
        {"provider": "codex", "name": "new", "windows": [
            {"name": "7 days", "used": 40, "resetsAt": resets(100)},
            {"name": "30 days", "used": 50, "resetsAt": resets(78)},
        ]},
    ]}));
    let core = Core::start(&db, &magpie);
    let view = quota(&core).await;
    let service = |name: &str| {
        let rows = view["quota"].as_array().unwrap();
        rows.iter().find(|s| s["service"] == name).unwrap()
    };
    let claude = service("Claude");
    let windows = &claude["accounts"][0]["windows"];

    let week = &windows[0];
    close(&week["ratePerHour5h"], 5.0 / 5.0);
    close(&week["ratePerHour7d"], (30.0 + 25.0) / 168.0);
    close(&week["spanHours5h"], 5.0);
    close(&week["spanHours7d"], 168.0);
    assert_eq!(
        (&week["runsOut5h"], &week["runsOut7d"]),
        (&json!(true), &json!(false)),
        "75 percent is left for 78 hours"
    );

    close(&windows[1]["ratePerHour5h"], 1.0 / 5.0);
    close(&windows[1]["ratePerHour7d"], 31.0 / 168.0);

    let kept_apart = &claude["accounts"][0]["shortWindows"];
    assert_eq!(kept_apart[0]["key"], "fiveHour");
    close(&kept_apart[0]["ratePerHour5h"], 90.0 / 5.0);
    assert_eq!(kept_apart[0]["runsOut5h"], true);

    let still = &claude["accounts"][1]["windows"][0];
    assert_eq!(still["ratePerHour5h"], 0.0);
    assert_eq!(still["ratePerHour7d"], 0.0);
    assert_eq!(still["runsOut7d"], Value::Null, "it names no reset");
    assert_eq!(still["readAt"], Value::Null, "it names no reading time");

    let new = &service("OpenAI")["accounts"][0]["windows"][0];
    close(&new["spanHours7d"], 30.0);
    close(&new["ratePerHour7d"], 1.0);
    assert_eq!(
        (&new["runsOut5h"], &new["runsOut7d"]),
        (&json!(false), &json!(true))
    );
    let two = &service("OpenAI")["accounts"][0]["windows"][1];
    close(&two["spanHours5h"], 1.0 / 6.0);
    assert_eq!(two["runsOut5h"], true, "1 percent in 10 minutes");

    close(&claude["ratePerHour5h"], (1.0 + 0.0) / 2.0);
    close(&claude["ratePerHour7d"], 55.0 / 168.0 / 2.0);
    close(&claude["spanHours5h"], 5.0);
    close(&claude["spanHours7d"], 168.0);
    assert_eq!(
        magpie.quota_requests().len(),
        1,
        "a restarted core waits until the next sample is due"
    );
}

#[tokio::test]
async fn the_core_samples_every_window_and_keeps_fourteen_days() {
    let db = db_init("quota_samples", &[]);
    let o = owner(&db).await;
    let day = 24.0;
    seed(
        &o,
        "gone",
        "weekly",
        &[(14.1 * day, 3.0, None), (13.9 * day, 4.0, None)],
    )
    .await;
    let magpie = Magpie::start(vec![]);
    magpie.quotas(json!({"data": [
        {"provider": "claude", "name": "main", "windows": [
            {"name": "5 hours", "used": 12, "resetsAt": "2027-01-01T05:00:00Z"},
            {"name": "7 days", "remaining": 60},
            {"name": "30 days", "used": 0, "notReadSince": "2026-01-01T05:00:00Z", "resetsAt": "2999-01-01T00:00:00Z"},
            {"name": "Odd", "used": 0, "notReadSince": "soon"},
            {"name": "Told", "used": 0, "text": true},
            {"name": "Free", "used": 0, "unlimited": true},
        ]},
        {"provider": "codex", "name": "ahead", "readAt": "2999-01-01T00:00:00Z", "windows": [
            {"name": "7 days", "used": 50, "resetsAt": 1_798_779_600_000_000_000_i64},
        ]},
        {"provider": "openrouter", "name": "key", "kind": "balance", "windows": [{"name": "Total", "used": 9}]},
    ]}));
    let core = Core::start(&db, &magpie);
    let main = account_id("claude", "main");
    sampled(&o, &main, 1).await;
    // The last column: whether the sample is dated at the core's own read.
    let rows: Vec<(String, String, f64, Option<f64>, bool)> = o
        .query(
            "SELECT account, window_key, percent, extract(epoch FROM resets_at)::float8,
                    at BETWEEN now() - interval '1 minute' AND now()
             FROM public.quota_samples ORDER BY percent",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4)))
        .collect();
    assert_eq!(
        rows,
        [
            ("gone".to_owned(), "weekly".to_owned(), 4.0, None, false),
            (
                main.clone(),
                "fiveHour".to_owned(),
                12.0,
                Some(1_798_779_600.0),
                true
            ),
            (main, "weekly".to_owned(), 40.0, None, true),
            (
                account_id("codex", "ahead"),
                "weekly".to_owned(),
                50.0,
                None,
                true
            ),
        ]
    );
    // The read shows the window without a sample too, and marks its 0 percent as no reading.
    let view = quota(&core).await;
    let windows = view["quota"][1]["accounts"][0]["windows"]
        .as_array()
        .unwrap();
    let marks: Vec<(&Value, &Value, &Value)> = windows
        .iter()
        .map(|w| (&w["key"], &w["notReadSince"], &w["resetAt"]))
        .collect();
    assert_eq!(
        marks,
        [
            (&json!("weekly"), &Value::Null, &Value::Null),
            (&json!("monthly"), &json!(1_767_243_600.0), &Value::Null)
        ]
    );
}

#[tokio::test]
async fn a_window_name_the_store_refuses_loses_no_other_sample() {
    let db = db_init("quota_nul", &[]);
    let o = owner(&db).await;
    let magpie = Magpie::start(vec![]);
    magpie.quotas(json!({"data": [
        {"provider": "claude", "name": "main", "windows": [
            {"name": "Odd\0name", "used": 5},
            {"name": "7 days", "used": 40},
        ]},
        {"provider": "codex", "name": "other", "windows": [{"name": "7 days", "used": 50}]},
    ]}));
    let _core = Core::start(&db, &magpie);
    let (main, other) = (account_id("claude", "main"), account_id("codex", "other"));
    sampled(&o, &main, 1).await;
    assert_eq!(
        (samples(&o, &main).await, samples(&o, &other).await),
        (1, 1)
    );
}

#[tokio::test]
async fn a_reading_the_gateway_keeps_is_one_sample_at_the_time_it_was_read() {
    let db = db_init("quota_kept", &[]);
    let o = owner(&db).await;
    // Whole seconds, as the core stores them.
    let now = DateTime::<Utc>::from(SystemTime::now()).timestamp();
    let time = |hours: i64| {
        let at = DateTime::from_timestamp(now, 0).unwrap() + TimeDelta::hours(hours);
        at.to_rfc3339()
    };
    let [slid, kept, stand_in, new, fast] =
        ["slid", "kept", "stand-in", "new", "fast"].map(|name| account_id("claude", name));
    // Three hours ago the gateway read 40 percent of the first three windows, to be reset two hours from now.
    for (account, read, percent, reset) in [
        (&slid, -3, 40.0, 2),
        (&kept, -3, 40.0, 2),
        (&stand_in, -3, 40.0, 2),
        (&fast, -8, 10.0, 3),
    ] {
        o.execute(
            "INSERT INTO public.quota_samples (account, window_key, at, percent, resets_at)
             VALUES ($1, 'weekly', $2::text::timestamptz, $3, $4::text::timestamptz)",
            &[account, &time(read), &percent, &time(reset)],
        )
        .await
        .unwrap();
    }
    let card = |name: &str, dated: &str, read: i64, used: i64, reset: i64| {
        json!({"provider": "claude", "name": name, (dated): time(read), "windows": [
            {"name": "7 days", "used": used, "resetsAt": time(reset)},
        ]})
    };
    let magpie = Magpie::start(vec![]);
    magpie.quotas(json!({"data": [
        // Read again two hours later: the reset of a sliding window has moved as far as the clock.
        card("slid", "readAt", -1, 38, 4),
        card("kept", "readAt", -3, 40, 2),
        card("stand-in", "asOf", -3, 40, 2),
        card("new", "readAt", -3, 10, 2),
        card("fast", "readAt", -3, 60, 3),
    ]}));
    // The newest sample is hours old, so the core reads at once.
    let core = Core::start(&db, &magpie);
    sampled(&o, &new, 1).await;
    assert_eq!(
        (samples(&o, &kept).await, samples(&o, &stand_in).await),
        (1, 1),
        "the gateway read each once"
    );
    let view = quota(&core).await;
    let week = |account: usize| &view["quota"][0]["accounts"][account]["windows"][0];
    close(&week(0)["spanHours5h"], 2.0);
    assert_eq!(week(0)["ratePerHour5h"], 0.0, "a dip is no reset");
    // Only `slid`, over 2 hours, and `fast`, over 5, have a rate.
    let service = &view["quota"][0];
    close(&service["ratePerHour5h"], (0.0 + 10.0) / 2.0);
    assert_eq!(
        service["spanHours5h"], 2.0,
        "the average covers no more than its shortest history"
    );
    let read = |hours: i64| (now - hours * 3600) as f64;
    assert_eq!(
        [0, 2, 4].map(|account| week(account)["readAt"].clone()),
        [read(1), read(3), read(3)],
        "the time of the reading, not of the request"
    );
    close(&week(4)["ratePerHour5h"], 10.0);
    assert_eq!(
        week(4)["runsOut5h"],
        true,
        "40 percent was left for the 6 hours from the reading to the reset"
    );
}

#[tokio::test]
async fn each_account_has_one_history_of_its_own() {
    let db = db_init("quota_accounts", &[]);
    let o = owner(&db).await;
    let now = DateTime::<Utc>::from(SystemTime::now());
    let time = |minutes: i64| (now + TimeDelta::minutes(minutes)).to_rfc3339();
    // Every window is flat. `own` is what the gateway says of the account beside its provider and product name.
    let card = |provider: &str, own: Value, read: i64, used: i64, reset: i64| {
        let mut card = json!({"provider": provider, "name": "Product", "readAt": time(read), "windows": [
            {"name": "7 days", "used": used, "resetsAt": time(reset * 60)},
        ]});
        card.as_object_mut()
            .unwrap()
            .extend(own.as_object().unwrap().clone());
        card
    };
    let login = |user: &str, pin: &str| json!({"kind": "subscription", "user": user, "pin": pin});
    let key = |pin: &str, user: &str| json!({"kind": "plan", "pin": pin, "user": user});
    // Two keys of one name on another gateway, whose cards come without a pin. There was only one of them when its samples
    // were stored.
    let old = [(5.0, 10.0, None), (4.0, 10.0, None)];
    let twin = account_id("office/relay", "user:same");
    seed(&o, &twin, "weekly", &old).await;
    let twins = |read: i64| {
        [(0, 10), (1, 90)].map(|(later, used)| {
            let own = json!({"kind": "plan", "user": "same", "from": "office"});
            card("office/relay", own, read + later, used, 70)
        })
    };
    let first = [
        card("codex", login("a", "codex/1"), -180, 20, 100),
        card("codex", login("b", "codex/2"), -179, 80, 50),
        card(
            "relay",
            json!({"kind": "plan", "pin": "relay/1"}),
            -180,
            30,
            60,
        ),
        card("grok", json!({}), -180, 50, 60),
    ];
    // The first login was last read by another gateway, which writes it another way. The key has got a name, which a second
    // key has too.
    let second = [
        card(
            "office/codex",
            json!({"kind": "subscription", "user": "A ", "from": "office"}),
            -60,
            20,
            100,
        ),
        card("codex", login("b", "codex/2"), -59, 80, 50),
        card("relay", key("relay/1", "same"), -60, 30, 60),
        card("relay", key("relay/2", "same"), -59, 70, 90),
        card("grok", json!({}), -60, 50, 60),
    ];
    let magpie = Magpie::start(vec![]);
    let nameless = account_id("grok", "Product");
    magpie.quotas(json!({"data": first.into_iter().chain(twins(-180)).collect::<Vec<_>>()}));
    let core = Core::start(&db, &magpie);
    sampled(&o, &nameless, 1).await;
    drop(core);
    magpie.quotas(json!({"data": second.into_iter().chain(twins(-60)).collect::<Vec<_>>()}));
    // The newest sample is an hour old, so the core reads at once.
    let core = Core::start(&db, &magpie);
    sampled(&o, &nameless, 2).await;

    let histories: Vec<i64> = o
        .query(
            "SELECT count(*) FROM public.quota_samples GROUP BY account ORDER BY 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        histories,
        [1, 2, 2, 2, 2],
        "the second key was read once, the others twice, and the twins have no history"
    );
    // The second twin may appear after the core's last read, while the samples of the first are still stored.
    seed(&o, &twin, "weekly", &old).await;
    let view = quota(&core).await;
    let service = |name: &str| {
        let rows = view["quota"].as_array().unwrap();
        rows.iter().find(|s| s["service"] == name).unwrap()
    };
    let rates = |name: &str| -> Vec<Value> {
        let accounts = service(name)["accounts"].as_array().unwrap();
        accounts
            .iter()
            .map(|a| a["windows"][0]["ratePerHour5h"].clone())
            .collect()
    };
    assert_eq!(rates("OpenAI"), [json!(0.0), json!(0.0)]);
    assert_eq!(rates("relay"), [json!(0.0), Value::Null]);
    assert_eq!(samples(&o, &twin).await, 2);
    assert_eq!(
        rates("office/relay"),
        [Value::Null, Value::Null],
        "no rate from the stored samples"
    );
    let twin_week = &service("office/relay")["accounts"][0]["windows"][0];
    for field in ["ratePerHour7d", "spanHours5h", "runsOut5h", "runsOut7d"] {
        assert_eq!(twin_week[field], Value::Null, "{field}");
    }
    assert_eq!(
        service("office/relay")["spanHours5h"],
        Value::Null,
        "no rate, no span"
    );
}

#[tokio::test]
async fn a_login_keeps_its_history_while_its_card_has_no_pin() {
    let db = db_init("quota_pinless", &[]);
    let o = owner(&db).await;
    let now = DateTime::<Utc>::from(SystemTime::now());
    let time = |hours: i64| (now + TimeDelta::hours(hours)).to_rfc3339();
    // The gateway gives the card no pin while it cannot use the sign-in. A key's card beside it always has one.
    let answer = |pinned: bool, read: i64| {
        let mut card = json!({"provider": "kiro", "name": "Product", "kind": "subscription", "user": "c",
            "readAt": time(read), "windows": [{"name": "7 days", "used": 20, "resetsAt": time(100)}]});
        if pinned {
            card["pin"] = json!("kiro/1");
        }
        json!({"data": [card, {"provider": "relay", "name": "Product", "kind": "plan", "pin": "relay/1",
            "readAt": time(read), "windows": [{"name": "7 days", "used": 30}]}]})
    };
    let (login, key) = (
        account_id("kiro", "login:c"),
        account_id("relay", "pin:relay/1"),
    );

    let magpie = Magpie::start(vec![]);
    // Each answer is an hour newer than the last. The newest sample is that old too, so a core that starts reads at once.
    for (round, pinned, read, rate) in [
        (1, true, -3, Value::Null),
        (2, false, -2, json!(0.0)),
        (3, true, -1, json!(0.0)),
    ] {
        magpie.quotas(answer(pinned, read));
        let core = Core::start(&db, &magpie);
        sampled(&o, &key, round).await;
        assert_eq!(
            samples(&o, &login).await,
            round,
            "every reading of the login is kept"
        );
        let view = quota(&core).await;
        let services = view["quota"].as_array().unwrap();
        let service = services.iter().find(|s| s["service"] == "kiro").unwrap();
        let week = &service["accounts"][0]["windows"][0];
        assert_eq!(week["ratePerHour5h"], rate, "round {round}");
    }
}

/// The cards of `the_quota_read_tells_the_state_of_each_account`: what the gateway says of each account beside its name and
/// its one window, whether it lists the account as on, and the `state` and `paused` the core serves.
fn states() -> Vec<(&'static str, Value, Option<bool>, &'static str, bool)> {
    let now = DateTime::<Utc>::from(SystemTime::now());
    let time = |hours: i64| (now + TimeDelta::hours(hours)).to_rfc3339();
    let read = time(-1);
    let ahead = |minutes: i64| (now + TimeDelta::minutes(minutes)).to_rfc3339();
    vec![
        ("on", json!({"readAt": time(-4)}), Some(true), "ok", false),
        (
            "sign-in ends later",
            json!({"readAt": read, "signInEnds": time(24)}),
            Some(true),
            "ok",
            false,
        ),
        (
            "no such end",
            json!({"readAt": read, "signInEnds": "soon"}),
            Some(true),
            "ok",
            false,
        ),
        ("off", json!({"readAt": read}), Some(false), "paused", true),
        (
            "off and unread",
            json!({"error": "no answer"}),
            Some(false),
            "paused",
            true,
        ),
        (
            "sign-in ended",
            json!({"readAt": read, "signInEnds": time(-1)}),
            Some(true),
            "reauth",
            false,
        ),
        (
            "sign-in ended and unread",
            json!({"error": "no answer", "signInEnds": time(-1)}),
            Some(true),
            "reauth",
            false,
        ),
        (
            "sign-in ended and off",
            json!({"error": "no answer", "signInEnds": time(-1)}),
            Some(false),
            "reauth",
            true,
        ),
        (
            "no pin",
            json!({"readAt": read, "pin": null}),
            Some(true),
            "unknown",
            false,
        ),
        (
            "not listed",
            json!({"readAt": read}),
            None,
            "unknown",
            false,
        ),
        (
            "on not told",
            json!({"readAt": read}),
            None,
            "unknown",
            false,
        ),
        (
            "failed",
            json!({"readAt": read, "error": "sign in again"}),
            Some(true),
            "unknown",
            false,
        ),
        (
            "stand-in",
            json!({"readAt": read, "asOf": read}),
            Some(true),
            "unknown",
            false,
        ),
        ("kept", json!({"asOf": read}), Some(true), "unknown", false),
        (
            "read error",
            json!({"readAt": read, "readError": "no answer"}),
            Some(true),
            "unknown",
            false,
        ),
        (
            "old",
            json!({"readAt": time(-6)}),
            Some(true),
            "unknown",
            false,
        ),
        ("no reading time", json!({}), Some(true), "unknown", false),
        (
            "clock a little ahead",
            json!({"readAt": ahead(5)}),
            Some(true),
            "ok",
            false,
        ),
        (
            "clock far ahead",
            json!({"readAt": ahead(20)}),
            Some(true),
            "unknown",
            false,
        ),
        // Two cards of one id.
        (
            "twin on",
            json!({"readAt": read, "user": "twin"}),
            Some(true),
            "ok",
            false,
        ),
        (
            "twin off",
            json!({"readAt": read, "user": "twin"}),
            Some(false),
            "paused",
            true,
        ),
    ]
}

/// The gateway's cards for [`states`], each with its place as the used percent.
fn state_cards() -> Value {
    let cards: Vec<Value> = states()
        .into_iter()
        .enumerate()
        .map(|(used, (name, own, ..))| {
            let mut card = json!({"provider": "claude", "name": "Product", "kind": "subscription", "user": name,
                "pin": format!("claude/{name}"), "windows": [{"name": "7 days", "used": used}]});
            card.as_object_mut()
                .unwrap()
                .extend(own.as_object().unwrap().clone());
            card
        })
        .collect();
    json!({"data": cards})
}

/// The accounts of the one service of `cards`, in their order, each with the percent and the time of its last reading.
async fn state_accounts(core: &Core, cards: &Value) -> Vec<Value> {
    let view = quota(core).await;
    assert_eq!(view["errors"], json!([]));
    let accounts = view["quota"][0]["accounts"].as_array().unwrap().clone();
    let cards = cards["data"].as_array().unwrap();
    assert_eq!(accounts.len(), cards.len());
    for (account, card) in accounts.iter().zip(cards) {
        let read = card["readAt"]
            .as_str()
            .or(card["asOf"].as_str())
            .map(|at| DateTime::parse_from_rfc3339(at).unwrap())
            // A time still to come is served as none.
            .filter(|at| *at <= DateTime::<Utc>::from(SystemTime::now()))
            .map(|at| at.timestamp() as f64);
        let week = &account["windows"][0];
        assert_eq!(
            (week["percent"].as_f64(), week["readAt"].as_f64()),
            (card["windows"][0]["used"].as_f64(), read),
            "the last reading of {}",
            card["user"]
        );
    }
    accounts
}

#[tokio::test]
async fn the_quota_read_tells_the_state_of_each_account() {
    let db = db_init("quota_states", &[]);
    let magpie = Magpie::start(vec![]);
    let cards = state_cards();
    magpie.quotas(cards.clone());
    let mut listed: Vec<Value> = states()
        .into_iter()
        .map(|(name, _, on, ..)| {
            // An account that is not listed has a namesake at another provider.
            let provider = if on.is_some() { "claude" } else { "codex" };
            json!({"provider": provider, "pin": format!("{provider}/{name}"), "on": on.unwrap_or(true)})
        })
        .collect();
    listed.push(json!({"provider": "claude", "pin": "claude/on not told"}));
    magpie.accounts(json!({"object": "list", "data": listed}));
    let core = Core::start(&db, &magpie);
    let accounts = state_accounts(&core, &cards).await;
    for (account, (name, _, _, state, paused)) in accounts.iter().zip(states()) {
        assert_eq!(
            (&account["state"], &account["paused"]),
            (&json!(state), &json!(paused)),
            "{name}"
        );
    }
    let [.., on, off] = &accounts[..] else {
        panic!("no twins")
    };
    assert_eq!(on["id"], off["id"], "the twins have one id");
}

#[tokio::test]
async fn quotas_are_served_with_unknown_states_when_the_accounts_cannot_be_read() {
    let db = db_init("quota_no_accounts", &[]);
    let magpie = Magpie::start(vec![]);
    let cards = state_cards();
    magpie.quotas(cards.clone());
    let core = Core::start(&db, &magpie);
    // First the gateway answers 404, then something that is no list of accounts.
    for answer in [None, Some(json!([])), Some(json!({"data": null}))] {
        if let Some(answer) = answer {
            magpie.accounts(answer);
        }
        for (account, (name, _, _, state, _)) in
            state_accounts(&core, &cards).await.iter().zip(states())
        {
            // The end of a sign-in is on the card itself.
            let want = if state == "reauth" { state } else { "unknown" };
            assert_eq!(
                (&account["state"], &account["paused"]),
                (&json!(want), &json!(false)),
                "{name}"
            );
        }
    }
}

async fn start_clocked_core(
    db: &crate::support::Database,
    magpie: &Magpie,
    dir: std::path::PathBuf,
    clock: std::sync::Arc<std::sync::atomic::AtomicI64>,
) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    use std::sync::atomic::Ordering;

    let owner = crate::server::owner_args(&dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let core = lina_core::serve::Core {
        app: None,
        cors: None,
        engine: "unused".into(),
        engine_limit: lina_core::serve::DEFAULT_ENGINE_LIMIT,
        forge: None,
        forge_sync: None,
        goal_driver: false,
        hold: Duration::from_secs(1800),
        large_files: lina_core::large_files::LargeFiles::built_in(dir.join("large-files")),
        lease: Duration::from_secs(90),
        model: lina_core::model::Magpie::new(&magpie.base_url(), crate::server::KEY).unwrap(),
        owner: lina_core::serve::Owner::new(
            owner[1].clone(),
            vec![owner[3].clone()],
            owner[5].clone(),
        )
        .unwrap()
        .with_local_proxy(owner[7].parse().unwrap()),
        owner_store: lina_core::store::OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
            .await
            .unwrap(),
        preview_life: Duration::from_secs(1800),
        public_url: None,
        screen_summaries: None,
        secrets: None,
        spool: None,
        stall: lina_core::goals::STALL,
        store: crate::store(db, 8).await,
        ticket_life: Duration::from_secs(30),
        token: TOKEN.into(),
        tool_limit: Duration::from_secs(60),
        home: dir,
    };
    let (passes, _) = tokio::sync::watch::channel(0);
    let handle = tokio::spawn(lina_core::serve::serve_with_routine_clock(
        listener,
        core,
        lina_core::channels::readers::Endpoints::default(),
        move || {
            let secs = clock.load(Ordering::SeqCst).max(0) as u64;
            SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
        },
        passes,
    ));
    (origin, handle)
}

async fn quota_at(origin: &str) -> Value {
    let answer = lina_core::http_client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{origin}/api/lina/quota"))
        .header("x-lina-token", TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 200);
    answer.json().await.unwrap()
}

fn find_account<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["quota"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["accounts"].as_array().unwrap())
        .find(|a| a["id"] == id)
        .unwrap_or_else(|| panic!("account {id} missing in {view}"))
}

fn rfc3339(secs: i64) -> String {
    DateTime::from_timestamp(secs, 0).unwrap().to_rfc3339()
}

#[tokio::test]
async fn a_future_dated_reading_stays_unknown_when_its_date_arrives_and_after_restart() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    let db = db_init("quota_future_restart", &[]);
    let t0 = DateTime::<Utc>::from(SystemTime::now()).timestamp();
    let clock = Arc::new(AtomicI64::new(t0));
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("lina-quota-future-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let far = t0 + 3 * 24 * 3600;
    let over = t0 + 20 * 60;
    let slight = t0 + 5 * 60;
    let magpie = Magpie::start(vec![]);
    magpie.quotas(json!({"data": [
        {"provider": "claude", "name": "Product", "kind": "subscription", "user": "far",
            "pin": "claude/far", "readAt": rfc3339(far), "windows": [{"name": "7 days", "used": 40}]},
        {"provider": "claude", "name": "Product", "kind": "subscription", "user": "over",
            "pin": "claude/over", "readAt": rfc3339(over), "windows": [{"name": "7 days", "used": 30}]},
        {"provider": "claude", "name": "Product", "kind": "subscription", "user": "slight",
            "pin": "claude/slight", "readAt": rfc3339(slight), "windows": [{"name": "7 days", "used": 20}]},
    ]}));
    magpie.accounts(json!({"object": "list", "data": [
        {"provider": "claude", "pin": "claude/far", "on": true},
        {"provider": "claude", "pin": "claude/over", "on": true},
        {"provider": "claude", "pin": "claude/slight", "on": true},
    ]}));
    let far_id = account_id("claude", "login:far");
    let over_id = account_id("claude", "login:over");
    let slight_id = account_id("claude", "login:slight");

    let (origin1, core1) = start_clocked_core(&db, &magpie, dir.clone(), Arc::clone(&clock)).await;
    let v0 = quota_at(&origin1).await;
    assert_eq!(find_account(&v0, &far_id)["state"], "unknown");
    assert_eq!(
        find_account(&v0, &far_id)["windows"][0]["readAt"],
        Value::Null
    );
    assert_eq!(find_account(&v0, &over_id)["state"], "unknown");
    assert_eq!(
        find_account(&v0, &over_id)["windows"][0]["readAt"],
        Value::Null
    );
    assert_eq!(find_account(&v0, &slight_id)["state"], "ok");
    assert_eq!(
        find_account(&v0, &slight_id)["windows"][0]["readAt"],
        Value::Null
    );

    // Move past the 20-minute reading without restarting: still unknown; 5-minute reading is ok.
    clock.store(t0 + 25 * 60, Ordering::SeqCst);
    let v1 = quota_at(&origin1).await;
    assert_eq!(find_account(&v1, &over_id)["state"], "unknown");
    assert_eq!(
        find_account(&v1, &over_id)["windows"][0]["readAt"],
        Value::Null
    );
    assert_eq!(find_account(&v1, &slight_id)["state"], "ok");
    assert_eq!(
        find_account(&v1, &slight_id)["windows"][0]["readAt"],
        json!(slight as f64)
    );

    // Move past the 3-day reading without restarting: still unknown.
    let later = far + 3600;
    clock.store(later, Ordering::SeqCst);
    let v2 = quota_at(&origin1).await;
    assert_eq!(find_account(&v2, &far_id)["state"], "unknown");
    assert_eq!(
        find_account(&v2, &far_id)["windows"][0]["readAt"],
        Value::Null
    );

    // Restart the core at the later time: the old future-dated reading must stay unknown.
    core1.abort();
    let (origin2, core2) = start_clocked_core(&db, &magpie, dir.clone(), Arc::clone(&clock)).await;
    let v3 = quota_at(&origin2).await;
    assert_eq!(find_account(&v3, &far_id)["state"], "unknown");
    assert_eq!(
        find_account(&v3, &far_id)["windows"][0]["readAt"],
        Value::Null
    );

    // A new reading with a correct date makes the account ok again.
    magpie.quotas(json!({"data": [
        {"provider": "claude", "name": "Product", "kind": "subscription", "user": "far",
            "pin": "claude/far", "readAt": rfc3339(later), "windows": [{"name": "7 days", "used": 45}]},
    ]}));
    let v4 = quota_at(&origin2).await;
    assert_eq!(find_account(&v4, &far_id)["state"], "ok");
    assert_eq!(
        find_account(&v4, &far_id)["windows"][0]["readAt"],
        json!(later as f64)
    );

    core2.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_future_dated_reading_seen_by_sampling_stays_unknown_after_restart() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    let db = db_init("quota_future_sampling", &[]);
    let o = owner(&db).await;
    let t0 = DateTime::<Utc>::from(SystemTime::now()).timestamp();
    let clock = Arc::new(AtomicI64::new(t0));
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("lina-quota-sample-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    let far = t0 + 3 * 24 * 3600;
    let magpie = Magpie::start(vec![]);
    magpie.quotas(json!({"data": [
        {"provider": "claude", "name": "Product", "kind": "subscription", "user": "far",
            "pin": "claude/far", "readAt": rfc3339(far), "windows": [{"name": "7 days", "used": 40}]},
    ]}));
    magpie.accounts(json!({"object": "list", "data": [
        {"provider": "claude", "pin": "claude/far", "on": true},
    ]}));
    let far_id = account_id("claude", "login:far");

    // Start core 1 and let only sampling_quota observe the future-dated reading (no GET /quota).
    let (_origin1, core1) = start_clocked_core(&db, &magpie, dir.clone(), Arc::clone(&clock)).await;
    sampled(&o, &far_id, 1).await;
    core1.abort();

    // Restart after the reading's timestamp arrives.
    let later = far + 3600;
    clock.store(later, Ordering::SeqCst);
    let (origin2, core2) = start_clocked_core(&db, &magpie, dir.clone(), Arc::clone(&clock)).await;
    let view = quota_at(&origin2).await;
    assert_eq!(find_account(&view, &far_id)["state"], "unknown");
    assert_eq!(
        find_account(&view, &far_id)["windows"][0]["readAt"],
        Value::Null
    );

    // A new reading with a correct date makes the account ok again.
    magpie.quotas(json!({"data": [
        {"provider": "claude", "name": "Product", "kind": "subscription", "user": "far",
            "pin": "claude/far", "readAt": rfc3339(later), "windows": [{"name": "7 days", "used": 45}]},
    ]}));
    let view2 = quota_at(&origin2).await;
    assert_eq!(find_account(&view2, &far_id)["state"], "ok");
    assert_eq!(
        find_account(&view2, &far_id)["windows"][0]["readAt"],
        json!(later as f64)
    );

    core2.abort();
    let _ = std::fs::remove_dir_all(&dir);
}
