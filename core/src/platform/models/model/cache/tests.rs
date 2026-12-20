//! The synthetic cases of `cases/`: invented calls, events and prices, with handwritten answers and wrong answers
//! each answer must differ from.

use std::collections::HashMap;

use chrono::{DateTime, NaiveDate};
use chrono_tz::Tz;
use serde_json::{Map, Value, json};

use super::*;
use crate::model::usage_object;
use crate::wire::frame::{TokenField, Usage};

const INPUTS: &str = include_str!("cases/inputs.json");
const EXPECTED: &str = include_str!("cases/expected.json");
const WRONG: &str = include_str!("cases/wrong.json");
const PRESENCE: &str = include_str!("cases/usage_presence.json");
const SUMS: &str = include_str!("cases/usage_sums.json");

fn millis(text: &str) -> i64 {
    DateTime::parse_from_rfc3339(text)
        .unwrap_or_else(|e| panic!("{text}: {e}"))
        .timestamp_millis()
}

fn count(value: &Value) -> Option<u64> {
    value.as_u64()
}

fn call(c: &Value) -> Call {
    let text = |k: &str| c[k].as_str().unwrap_or_default().to_owned();
    Call {
        id: text("call_id"),
        agent: text("agent_id"),
        conversation: text("conversation_id"),
        purpose: text("purpose"),
        turn: text("turn_id"),
        started_at: millis(c["started_at"].as_str().unwrap()),
        failed: c["failed"].as_bool().unwrap(),
        model: text("model"),
        cache_read: count(&c["cache_read"]),
        cache_write: count(&c["cache_write"]),
        report: Report {
            provider: c["provider"].as_str().map(str::to_owned),
            eligible_prefix: count(&c["eligible_prefix"]),
            new_suffix_write: count(&c["new_suffix_write"]),
            // The cases price a token; the gateway prices a million of them.
            write_micro_usd_per_mtok: count(&c["write_micro_usd_per_token"]).map(|p| p * 1_000_000),
            expires_at: c["expires_at"].as_str().map(millis),
        },
        instance: c["instance"].as_str().map(str::to_owned),
    }
}

fn event(e: &Value) -> Event {
    let kind = match e["kind"].as_str().unwrap() {
        "compaction_committed" => EventKind::CompactionCommitted,
        "memory_reinserted" => EventKind::MemoryReinserted {
            prefix: e["location"] == "prefix",
        },
        "restart_completed" => EventKind::RestartCompleted {
            before: e["before"].as_str().unwrap_or_default().to_owned(),
            after: e["after"].as_str().unwrap_or_default().to_owned(),
            affected_turns: e["affected_turns"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|t| t.as_str().unwrap().to_owned())
                .collect(),
        },
        "frozen_plugin_section_restore_failed" => EventKind::FrozenPluginSectionRestoreFailed,
        "turn_interrupted" => EventKind::Unrelated,
        other => panic!("an event kind the cases do not use: {other}"),
    };
    Event {
        agent: e["agent_id"].as_str().unwrap().to_owned(),
        conversation: e["conversation_id"].as_str().unwrap().to_owned(),
        at: millis(e["at"].as_str().unwrap()),
        kind,
    }
}

fn day(text: &str) -> NaiveDate {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
}

fn micro(cost: Option<Picodollars>) -> Value {
    cost.map_or(Value::Null, |c| {
        serde_json::from_str(&c.micro_text()).unwrap()
    })
}

/// One case answered in the shape of `expected.json`.
fn answer(case: &Value) -> Value {
    let s = &case["settings"];
    assert_eq!(s["min_rewrite_tokens"], json!(MIN_REWRITE_TOKENS));
    let zone: Tz = s["zone"].as_str().unwrap().parse().unwrap();
    let days: Vec<NaiveDate> = s["days"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| day(d.as_str().unwrap()))
        .collect();
    let rows = case["calls"].as_array().unwrap();
    let started: HashMap<&str, &str> = rows
        .iter()
        .map(|c| {
            (
                c["call_id"].as_str().unwrap(),
                c["started_at"].as_str().unwrap(),
            )
        })
        .collect();
    let calls: Vec<Call> = rows.iter().map(call).collect();
    let events: Vec<Event> = case["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(event)
        .collect();
    let ledger = ledger(&calls, &events, zone, 0, &days);
    let breaks: Vec<Value> = ledger
        .breaks
        .iter()
        .map(|b| {
            let mut row = json!({
                "day": b.day.to_string(),
                "agent_id": b.agent,
                "conversation_id": b.conversation,
                "turn_id": b.turn,
                "at": started[b.charges[0].call.as_str()],
                "cause": b.cause.name(),
                "call_ids": b.charges.iter().map(|c| c.call.as_str()).collect::<Vec<_>>(),
                "rewrite_tokens": b.tokens(),
                "rewrite_micro_usd": micro(b.cost()),
            });
            if let Some(detail) = b.cause.detail() {
                row["detail"] = json!(detail);
            }
            row
        })
        .collect();
    let threshold = Picodollars::of_micro(s["threshold_micro_usd"].as_u64().unwrap());
    let alerted: Vec<&str> = s["already_alerted_days"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d.as_str().unwrap())
        .collect();
    let alerts: Vec<Value> = days
        .iter()
        .filter(|d| s["alerts_enabled"] == true && !alerted.contains(&d.to_string().as_str()))
        .filter_map(|d| {
            crossing(&ledger.breaks, zone, 0, *d, threshold)
                .map(|c| json!({"day": d.to_string(), "at_call": c.call}))
        })
        .collect();
    json!({"breaks": breaks, "alerts": alerts, "insufficient_call_ids": ledger.insufficient})
}

fn cases() -> (Map<String, Value>, Map<String, Value>) {
    let inputs: Map<String, Value> = serde_json::from_str(INPUTS).unwrap();
    let expected: Map<String, Value> = serde_json::from_str(EXPECTED).unwrap();
    (inputs, expected)
}

#[test]
fn every_synthetic_case_gets_its_handwritten_answer() {
    let (inputs, expected) = cases();
    assert_eq!(inputs.len(), 30);
    let mut keys: Vec<&String> = inputs.keys().collect();
    keys.sort();
    assert_eq!(keys, {
        let mut k: Vec<&String> = expected.keys().collect();
        k.sort();
        k
    });
    let wrong: Vec<&String> = keys
        .into_iter()
        .filter(|k| answer(&inputs[k.as_str()]) != expected[k.as_str()])
        .collect();
    assert!(wrong.is_empty(), "cases answered otherwise: {wrong:?}");
}

#[test]
fn every_wrong_answer_differs_from_the_computed_one() {
    let (inputs, expected) = cases();
    let rows: Vec<Value> = serde_json::from_str(WRONG).unwrap();
    assert_eq!(rows.len(), 41);
    for row in &rows {
        let key = row["key"].as_str().unwrap();
        let mut candidate = expected[key].clone();
        let mut path: Vec<&str> = row["replace"].as_str().unwrap().split('.').collect();
        let field = path.pop().unwrap();
        let parent = path
            .iter()
            .fold(&mut candidate, |node, step| match step.parse::<usize>() {
                Ok(i) => &mut node[i],
                Err(_) => &mut node[*step],
            });
        let slot = match field.parse::<usize>() {
            Ok(i) => &mut parent[i],
            Err(_) => {
                assert!(parent.get(field).is_some(), "{row}");
                &mut parent[field]
            }
        };
        *slot = row["value"].clone();
        assert_ne!(answer(&inputs[key]), candidate, "{}: {}", key, row["why"]);
    }
}

#[test]
fn a_fixed_point_price_sums_without_rounding() {
    // 4,097 tokens at 3.75 dollars per million tokens, three times: 0.04609125 dollars.
    let one = Picodollars(4_097 * 3_750_000);
    let three = Picodollars(one.0 * 3);
    assert_eq!(three.micro_text(), "46091.25");
    assert_eq!(three.usd_text(), "0.04609125");
    assert_eq!(Picodollars::of_micro(2_000_000).usd_text(), "2");
    assert!(three > Picodollars::of_micro(46_091));
    assert!(three < Picodollars::of_micro(46_092));
}

#[test]
fn a_skipped_midnight_still_bounds_a_day() {
    // Midnight did not exist in Santiago on 2032-09-05: the clocks went from 00:00 to 01:00.
    let zone: Tz = "America/Santiago".parse().unwrap();
    let (start, end) = day_bounds(zone, 0, day("2032-09-05"));
    assert_eq!(local_day(zone, 0, start), day("2032-09-05"));
    assert_eq!(local_day(zone, 0, start - 1), day("2032-09-04"));
    assert_eq!(local_day(zone, 0, end), day("2032-09-06"));
    assert_eq!(end - start, 23 * 3_600_000);
}

#[test]
fn an_asked_day_is_a_date_of_a_four_digit_year() {
    let seoul: Tz = "Asia/Seoul".parse().unwrap();
    for text in ["0001-01-01", "2026-12-15", "9999-12-31"] {
        let asked = asked_day(seoul, 0, Some(text)).unwrap();
        let (start, end) = day_bounds(seoul, 0, asked);
        assert_eq!(
            (local_day(seoul, 0, start), local_day(seoul, 0, end - 1)),
            (asked, asked)
        );
    }
    // The last two are chrono's last and first dates: one has no next day, the other no instant at its midnight here.
    for text in [
        "15/12/2026",
        "2026-12-15T00:00",
        "",
        "+262142-12-31",
        "-262143-01-01",
    ] {
        assert_eq!(asked_day(seoul, 0, Some(text)), Err(DATE_WRITTEN), "{text}");
    }
}

fn field(name: &str) -> TokenField {
    serde_json::from_value(json!(name)).unwrap()
}

fn usage(counts: &[u64], measured: bool, provided: &[TokenField], prompt: Option<u64>) -> Usage {
    Usage {
        model: "m".into(),
        measured,
        provided: provided.to_vec(),
        prompt_tokens: prompt,
        input: counts[0],
        output: counts[1],
        cache_read: counts[2],
        cache_write: counts[3],
        cost: None,
        started_at: 0,
        duration_ms: 0,
        first_token_ms: None,
        failed: false,
        reasoning_effort: None,
        selection: None,
        subagent: false,
        compaction: false,
        cache: None,
        request: None,
        response_model: None,
        failure: None,
        status: None,
    }
}

/// The usage-presence cases: what a usage frame says it measured, and the ledger's usage object for it.
#[test]
fn a_usage_object_keeps_only_reported_counts_and_names_the_missing_ones() {
    let presence: Value = serde_json::from_str(PRESENCE).unwrap();
    let sums: Value = serde_json::from_str(SUMS).unwrap();
    let rows: Vec<&Value> = presence["cases"]
        .as_array()
        .unwrap()
        .iter()
        .chain(sums["extra_cases"].as_array().unwrap())
        .collect();
    assert_eq!(rows.len(), 14);
    let mut objects = HashMap::new();
    for row in &rows {
        let id = row["id"].as_str().unwrap();
        let rust = &row["expected_rust"];
        let provided: Vec<TokenField> = rust["provided"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| field(f.as_str().unwrap()))
            .collect();
        let measured = rust["measured"].as_bool().unwrap();
        if row["start"] == "rust" {
            // An older frame leaves out the flag, the list or both: each takes its own default.
            let mut frame = json!({"model": "m", "input": 0, "output": 0, "cache_read": 0, "cache_write": 0,
                "started_at": 0, "duration_ms": 0, "failed": false});
            for key in ["measured", "provided"] {
                if let Some(v) = row["source"].get(key) {
                    frame[key] = v.clone();
                }
            }
            let parsed: Usage = serde_json::from_value(frame).unwrap();
            assert_eq!(
                (parsed.measured, &parsed.provided),
                (measured, &provided),
                "{id}"
            );
            continue;
        }
        let counts: Vec<u64> = row["counts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_u64().unwrap())
            .collect();
        let object = usage_object(&usage(
            &counts,
            measured,
            &provided,
            count(&row["source"]["prompt_tokens"]),
        ));
        let keys = &row["gateway_keys"];
        let want = (keys.as_object().is_some_and(|k| !k.is_empty())).then(|| keys.clone());
        assert_eq!(object, want, "{id}");
        objects.insert(id, object.unwrap_or_else(|| json!({})));
    }
    // A reader adds what was counted: the total when given, else the prompt and the output.
    let observed = |object: &Value, omit_total: bool| {
        let total = (!omit_total)
            .then(|| object["total_tokens"].as_u64())
            .flatten();
        total.unwrap_or_else(|| {
            let details = &object["prompt_tokens_details"];
            let prompt = object["prompt_tokens"].as_u64().unwrap_or_else(|| {
                details["cached_tokens"].as_u64().unwrap_or(0)
                    + details["cache_write_tokens"].as_u64().unwrap_or(0)
            });
            prompt + object["completion_tokens"].as_u64().unwrap_or(0)
        })
    };
    let mut rejected = 0;
    let receipts = sums["receipts"].as_object().unwrap();
    let trials = receipts
        .iter()
        .map(|(id, r)| (id.as_str(), r, false))
        .chain(
            sums["fallback_without_total_tokens"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| (t["id"].as_str().unwrap(), t, true)),
        );
    for (id, trial, omit) in trials {
        let object = &objects[id];
        let seen = observed(object, omit);
        assert_eq!(json!(seen), trial["known_tokens"], "{id}");
        if !omit {
            assert_eq!(
                object.get("missing_tokens"),
                trial.get("missing_tokens"),
                "{id}"
            );
        }
        for bad in trial["reject"].as_array().unwrap() {
            assert_ne!(&json!(seen), bad, "{id}");
            rejected += 1;
        }
    }
    assert_eq!(rejected, 14);
}

#[test]
fn a_turn_across_midnight_is_one_break_and_each_rewrite_costs_on_its_own_day() {
    let zone: Tz = "Asia/Seoul".parse().unwrap();
    let request = |id: &str, turn: &str, at: &str| Call {
        id: id.into(),
        agent: "a".into(),
        conversation: "c".into(),
        purpose: "turn".into(),
        turn: turn.into(),
        started_at: millis(at),
        failed: false,
        model: "m".into(),
        cache_read: Some(0),
        cache_write: Some(8192),
        report: Report {
            eligible_prefix: Some(8192),
            new_suffix_write: Some(0),
            write_micro_usd_per_mtok: Some(1_000_000),
            ..Report::default()
        },
        instance: None,
    };
    // Midnight in Seoul is 15:00 UTC.
    let calls = [
        request("0", "t0", "2032-01-02T14:58:00Z"),
        request("1", "t1", "2032-01-02T14:59:00Z"),
        request("2", "t1", "2032-01-02T15:01:00Z"),
    ];
    let (first, next) = (day("2032-01-02"), day("2032-01-03"));
    let found = ledger(&calls, &[], zone, 0, &[first, next]);
    assert_eq!(found.breaks.len(), 1);
    let only = &found.breaks[0];
    assert_eq!((only.day, only.tokens()), (first, 16_384));
    // 8,192 tokens at one micro-dollar each fall on either side of midnight.
    let over = Picodollars::of_micro(8_191);
    assert_eq!(
        crossing(&found.breaks, zone, 0, first, over).map(|c| c.call.as_str()),
        Some("1")
    );
    assert_eq!(
        crossing(&found.breaks, zone, 0, next, over).map(|c| c.call.as_str()),
        Some("2")
    );
    let exactly_one = Picodollars::of_micro(8_192);
    assert_eq!(crossing(&found.breaks, zone, 0, next, exactly_one), None);
}

#[test]
fn a_day_keeps_its_rewrites_of_a_turn_that_began_breaking_days_before() {
    let zone: Tz = "Asia/Seoul".parse().unwrap();
    let request = |id: &str, turn: &str, at: &str| Call {
        id: id.into(),
        agent: "a".into(),
        conversation: "c".into(),
        purpose: "turn".into(),
        turn: turn.into(),
        started_at: millis(at),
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
    // One turn waits two days between its rewrites, as a turn held on an approval can.
    let calls = [
        request("0", "t0", "2032-01-01T03:00:00Z"),
        request("1", "t1", "2032-01-01T03:01:00Z"),
        request("2", "t1", "2032-01-03T03:00:00Z"),
    ];
    let today = day("2032-01-03");
    let found = ledger(&calls, &[], zone, 0, &[today]);
    assert_eq!(found.breaks.len(), 1);
    assert_eq!(found.breaks[0].day, day("2032-01-01"));
    // Today's rewrite alone costs 16,384 micro-dollars, past a threshold of 16,000.
    let threshold = Picodollars::of_micro(16_000);
    assert_eq!(
        crossing(&found.breaks, zone, 0, today, threshold).map(|c| c.call.as_str()),
        Some("2")
    );
}
