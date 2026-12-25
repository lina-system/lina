use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use chrono::{DateTime, NaiveTime, TimeZone as _};
use chrono_tz::Pacific::Kiritimati;
use lina_core::model::world::{WorldClient, WorldRequest};
use lina_core::store::AgentId;
use lina_core::world::models::{ModelTier, WorldModels, WorldStep};
use reqwest::Method;
use serde_json::{Value, json};
use tokio_postgres::Client;
use uuid::Uuid;

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::{api_req, db_init, owner, revise_settings, set_agents, store, support};

const ZONE: &str = "Pacific/Kiritimati";
const PROBE_FAILED: i64 = 1;

async fn get_world(core: &Core, path: &str, etag: Option<&str>) -> reqwest::Response {
    let mut r = api_req(Method::GET, core, path, Some(TOKEN), None);
    if let Some(e) = etag {
        r = r.header("if-none-match", e);
    }
    r.send().await.unwrap()
}

async fn insert_world_call(
    o: &Client,
    agent: &str,
    step: WorldStep,
    model: &str,
    usage: Option<Value>,
    failed: bool,
    at: f64,
) {
    o.execute(
        "INSERT INTO public.model_calls
            (agent_id, purpose, run_id, request_id, model, usage, started_at, duration_ms, failed, reasoning_effort, selection)
         VALUES ($1, $2, gen_random_uuid(), gen_random_uuid(), $3, $4::jsonb, to_timestamp($5::float8), 12, $6, $7, $8)",
        &[
            &agent,
            &step.ledger_purpose(),
            &model,
            &usage,
            &at,
            &failed,
            &step.spec().effort,
            &step.selection(),
        ],
    )
    .await
    .unwrap();
}

async fn insert_plain_call(
    o: &Client,
    agent: Option<&str>,
    purpose: &str,
    usage: Option<Value>,
    at: f64,
) {
    o.execute(
        "INSERT INTO public.model_calls (agent_id, purpose, model, usage, started_at, duration_ms, failed)
         VALUES ($1, $2, 'test-model', $3::jsonb, to_timestamp($4::float8), 10, $3::jsonb IS NULL)",
        &[&agent, &purpose, &usage, &at],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn every_world_step_routes_through_table_and_matches_gateway_request_ids() {
    let db = db_init("world_usage_steps", &["alpha"]);
    let o = owner(&db).await;
    db.world_on();
    // Saturate the separate memory extraction daily counter to confirm World has no blocking cap.
    o.execute(
        "INSERT INTO memory.extraction_calls (day, calls) VALUES (current_date, 2000)",
        &[],
    )
    .await
    .unwrap();
    let (release, gate) = mpsc::channel();
    let usage = |cost: f64| json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15, "cost": cost});
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["ok".into()], Some(usage(0.001))),
        Reply::Stream(vec!["day".into()], Some(usage(0.002))),
        Reply::Stream(vec!["silent".into()], Some(usage(0.0005))),
        Reply::Stream(vec!["swap".into()], Some(usage(0.0015))),
        Reply::Stream(vec!["reject".into()], Some(usage(0.0008))),
        Reply::Stream(vec!["owner prose".into()], Some(usage(0.01))),
        Reply::Busy(1),
        Reply::Stream(vec!["retried ok".into()], Some(usage(0.001))),
        Reply::Busy(1),
        Reply::Gated(vec!["late silent".into()], gate),
    ]);
    let gateway = Arc::new(
        lina_core::model::Magpie::new(&magpie.base_url(), "synthetic-magpie-key")
            .unwrap()
            .recording(store(&db, 2).await),
    );
    let client = WorldClient::new(
        gateway,
        WorldModels {
            cheap: "cheap-world".into(),
            strong: "strong-world".into(),
            cheap_effort: None,
        },
        store(&db, 2).await,
    );
    let alpha = AgentId::new("alpha");
    let mut expected_by_id: BTreeMap<Uuid, (WorldStep, Uuid, bool)> = BTreeMap::new();

    for step in WorldStep::ALL {
        let activity = Uuid::new_v4();
        let answer = client
            .send(WorldRequest {
                agent: &alpha,
                step,
                activity,
                system: "world system",
                input: "world input",
            })
            .await;
        assert!(answer.result.is_ok(), "step {} should succeed", step.name());
        let expected_model = match step.spec().tier {
            ModelTier::Cheap => "cheap-world",
            ModelTier::Strong => "strong-world",
        };
        assert_eq!(answer.model, expected_model);
        expected_by_id.insert(answer.request_id, (step, activity, false));
    }

    // Retry under one activity leaves two distinct ledger rows sharing run_id = activity.
    let retry_activity = Uuid::new_v4();
    let first_try = client
        .send(WorldRequest {
            agent: &alpha,
            step: WorldStep::InnerJudgment,
            activity: retry_activity,
            system: "retry",
            input: "1",
        })
        .await;
    assert!(first_try.result.is_err());
    expected_by_id.insert(
        first_try.request_id,
        (WorldStep::InnerJudgment, retry_activity, true),
    );
    let second_try = client
        .send(WorldRequest {
            agent: &alpha,
            step: WorldStep::InnerJudgment,
            activity: retry_activity,
            system: "retry",
            input: "2",
        })
        .await;
    assert!(second_try.result.is_ok());
    expected_by_id.insert(
        second_try.request_id,
        (WorldStep::InnerJudgment, retry_activity, false),
    );
    assert_ne!(first_try.request_id, second_try.request_id);

    // Failed picture review keeps its row.
    let review_activity = Uuid::new_v4();
    let failed_review = client
        .send(WorldRequest {
            agent: &alpha,
            step: WorldStep::PictureReview,
            activity: review_activity,
            system: "review",
            input: "img",
        })
        .await;
    assert!(failed_review.result.is_err());
    expected_by_id.insert(
        failed_review.request_id,
        (WorldStep::PictureReview, review_activity, true),
    );

    // Cancelled in-flight silent check keeps its row with step, effort, model, activity, and request id.
    let cancelled_activity = Uuid::new_v4();
    let before_cancel = magpie.requests().len();
    let task = tokio::spawn(async move {
        client
            .send(WorldRequest {
                agent: &alpha,
                step: WorldStep::SpeakCheck,
                activity: cancelled_activity,
                system: "speak",
                input: "maybe",
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while magpie.requests().len() <= before_cancel {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("gated request must reach gateway before cancel");
    let cancelled_id = Uuid::parse_str(
        magpie.requests()[before_cancel]
            .headers
            .get("x-lina-request-id")
            .unwrap(),
    )
    .unwrap();
    task.abort();
    let _ = task.await;
    expected_by_id.insert(
        cancelled_id,
        (WorldStep::SpeakCheck, cancelled_activity, true),
    );

    let count_sql = "SELECT count(*) FROM public.model_calls WHERE selection LIKE 'world:%'";
    tokio::time::timeout(Duration::from_secs(2), async {
        while o.query_one(count_sql, &[]).await.unwrap().get::<_, i64>(0)
            < expected_by_id.len() as i64
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("all World calls including cancelled call must be logged");

    let recorded = magpie.requests();
    assert_eq!(recorded.len(), expected_by_id.len());
    let mut gateway_headers: BTreeMap<Uuid, (String, String)> = BTreeMap::new();
    for req in &recorded {
        let id = Uuid::parse_str(req.headers.get("x-lina-request-id").unwrap()).unwrap();
        let model = req.body["model"].as_str().unwrap().to_owned();
        let effort = req.body["reasoning_effort"].as_str().unwrap().to_owned();
        let (step, _, _) = expected_by_id[&id];
        let expected_model = match step.spec().tier {
            ModelTier::Cheap => "cheap-world",
            ModelTier::Strong => "strong-world",
        };
        assert_eq!(model, expected_model);
        assert_eq!(effort, step.spec().effort);
        gateway_headers.insert(id, (model, effort));
    }

    let rows = o
        .query(
            "SELECT agent_id, purpose, run_id, request_id, model, reasoning_effort, selection, failed, usage
             FROM public.model_calls WHERE selection LIKE 'world:%' ORDER BY call_id",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), expected_by_id.len());
    for row in &rows {
        let request_id: Uuid = row.get("request_id");
        let (step, activity, failed) = expected_by_id.remove(&request_id).unwrap();
        let (gw_model, gw_effort) = gateway_headers.remove(&request_id).unwrap();
        assert_eq!(row.get::<_, String>("agent_id"), "alpha");
        assert_eq!(row.get::<_, String>("purpose"), step.ledger_purpose());
        assert_eq!(row.get::<_, Uuid>("run_id"), activity);
        assert_eq!(row.get::<_, String>("model"), gw_model);
        assert_eq!(row.get::<_, String>("reasoning_effort"), gw_effort);
        assert_eq!(row.get::<_, String>("selection"), step.selection());
        assert_eq!(row.get::<_, bool>("failed"), failed);
        if failed {
            assert_eq!(row.get::<_, Option<Value>>("usage"), None);
        } else {
            assert!(row.get::<_, Option<Value>>("usage").is_some());
        }
    }
    assert!(expected_by_id.is_empty());
    assert!(gateway_headers.is_empty());
    let _ = release.send(());
}

#[tokio::test]
async fn world_usage_read_groups_by_day_step_model_agent_and_leaves_agent_usage_untouched() {
    let db = support::database("world_usage_read");
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--timezone",
        ZONE,
    ]);
    set_agents(&db, &["beta"]);
    let s = store(&db, 2).await;
    revise_settings(&s, &json!({"day_start_hour": 6})).await;
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let o = owner(&db).await;

    let day2 = chrono::NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
    let at_local = |d: chrono::NaiveDate, h: u32, m: u32| {
        Kiritimati
            .from_local_datetime(&d.and_time(NaiveTime::from_hms_opt(h, m, 0).unwrap()))
            .single()
            .unwrap()
            .timestamp() as f64
    };
    // 05:30 on 2026-12-11 belongs to person day 2026-12-10 when day_start_hour = 6.
    let d1_at = at_local(day2, 5, 30);
    let d2_at = at_local(day2, 6, 15);

    insert_world_call(
        &o,
        "alpha",
        WorldStep::InnerJudgment,
        "cheap-world",
        Some(json!({"prompt_tokens": 10, "total_tokens": 10, "cost": 0.0015})),
        false,
        d1_at,
    )
    .await;
    insert_world_call(
        &o,
        "alpha",
        WorldStep::InnerJudgment,
        "cheap-world",
        Some(json!({"total_tokens": 5, "cost": 0})),
        false,
        d1_at,
    )
    .await;
    // Unpriced variants must stay missing (null when alone), never zero.
    for bad in [
        Some(json!({"total_tokens": 20})),
        None,
        Some(json!({"cost": -0.5})),
        Some(json!({"cost": "free"})),
    ] {
        let failed = bad.is_none();
        insert_world_call(
            &o,
            "beta",
            WorldStep::DayGeneration,
            "cheap-world",
            bad,
            failed,
            d1_at,
        )
        .await;
    }
    // Mixed bucket: one priced call and one failed unpriced call.
    insert_world_call(
        &o,
        "alpha",
        WorldStep::OwnerText,
        "strong-world",
        Some(json!({"total_tokens": 50, "cost": 0.002})),
        false,
        d2_at,
    )
    .await;
    insert_world_call(
        &o,
        "alpha",
        WorldStep::OwnerText,
        "strong-world",
        None,
        true,
        d2_at,
    )
    .await;

    let now: f64 = o
        .query_one("SELECT extract(epoch FROM now())::float8", &[])
        .await
        .unwrap()
        .get(0);
    let when = now - 1.0;
    insert_plain_call(
        &o,
        Some("alpha"),
        "turn",
        Some(json!({"total_tokens": 100})),
        when,
    )
    .await;
    insert_plain_call(
        &o,
        Some("alpha"),
        "judge",
        Some(json!({"total_tokens": 12})),
        when,
    )
    .await;
    insert_plain_call(
        &o,
        Some("beta"),
        "goal_turn",
        Some(json!({"total_tokens": 40})),
        when,
    )
    .await;
    o.execute(
        "INSERT INTO public.model_calls
            (agent_id, purpose, run_id, request_id, model, usage, started_at, duration_ms, failed)
         VALUES ('beta', 'worker', gen_random_uuid(), gen_random_uuid(), 'test-model', $1::jsonb,
                 to_timestamp($2::float8), 10, false)",
        &[&json!({"total_tokens": 25}), &when],
    )
    .await
    .unwrap();
    // Also place a recent World call inside today's /usage/agents window so exclusion is proven live.
    insert_world_call(
        &o,
        "alpha",
        WorldStep::SpeakCheck,
        "cheap-world",
        Some(json!({"total_tokens": 9000, "cost": 0.05})),
        false,
        when,
    )
    .await;
    let today_day = lina_core::day::person_day(
        DateTime::from_timestamp(when as i64, 0).unwrap(),
        Kiritimati,
        6,
    )
    .to_string();

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);

    // Filtered day 1: day_start_hour=6 puts 05:30 on 2026-12-10.
    let res = get_world(&core, "/usage/world?date=2026-12-10", None).await;
    eq! { res.status(), 200 };
    let etag = res.headers()["etag"].to_str().unwrap().to_owned();
    let d1: Value = res.json().await.unwrap();
    eq! { (&d1["zone"], &d1["date"]), (&json!(ZONE), &json!("2026-12-10")) };
    eq! {
        d1["rows"],
        json!([
            {
                "day": "2026-12-10",
                "step": "day_generation",
                "model": "cheap-world",
                "agent": "beta",
                "requests": 4,
                "failed": 1,
                "measuredMicroUsd": null,
                "missingCost": 4,
            },
            {
                "day": "2026-12-10",
                "step": "inner_judgment",
                "model": "cheap-world",
                "agent": "alpha",
                "requests": 2,
                "failed": 0,
                "measuredMicroUsd": 1500,
                "missingCost": 0,
            }
        ])
    };
    eq! {
        d1["total"],
        json!({"requests": 6, "failed": 1, "measuredMicroUsd": 1500, "missingCost": 4})
    };
    eq! { get_world(&core, "/usage/world?date=2026-12-10", Some(&etag)).await.status(), 304 };

    // Filtered day 2: 06:15 rolls into 2026-12-11.
    let d2: Value = get_world(&core, "/usage/world?date=2026-12-11", None)
        .await
        .json()
        .await
        .unwrap();
    eq! {
        d2["rows"],
        json!([{
            "day": "2026-12-11",
            "step": "owner_text",
            "model": "strong-world",
            "agent": "alpha",
            "requests": 2,
            "failed": 1,
            "measuredMicroUsd": 2000,
            "missingCost": 1,
        }])
    };
    eq! {
        d2["total"],
        json!({"requests": 2, "failed": 1, "measuredMicroUsd": 2000, "missingCost": 1})
    };

    // Unfiltered read includes all days and invalid date is 400.
    let all: Value = get_world(&core, "/usage/world", None)
        .await
        .json()
        .await
        .unwrap();
    eq! { all["date"], Value::Null };
    eq! { all["rows"].as_array().unwrap().len(), 4 };
    eq! {
        all["total"],
        json!({"requests": 9, "failed": 2, "measuredMicroUsd": 53500, "missingCost": 5})
    };
    ok! { all["rows"].as_array().unwrap().iter().any(|r| r["day"] == today_day && r["step"] == "speak_check") };
    eq! { get_world(&core, "/usage/world?date=tomorrow", None).await.status(), 400 };

    // Existing /usage/agents totals exclude every World row (including the 9,000-token speak_check call).
    let agents_usage: Value = get_world(&core, "/usage/agents", None)
        .await
        .json()
        .await
        .unwrap();
    let each = |n: i64| json!({"today": n, "week": n, "month": n});
    let sum = |t: i64, f: i64| json!({"today": t, "week": t, "month": t, "unmeasured": each(0), "failed": each(f)});
    eq! {
        agents_usage["agents"],
        json!([
            {"agent": "alpha", "today": 112, "week": 112, "month": 112, "unmeasured": each(0), "failed": each(0)},
            {"agent": "beta", "today": 65, "week": 65, "month": 65, "unmeasured": each(0), "failed": each(0)},
        ])
    };
    eq! { agents_usage["total"], sum(177, PROBE_FAILED) };
    let purposes: Vec<Value> = [
        ("goal_turn", 40, 0),
        ("judge", 12, 0),
        ("probe", 0, PROBE_FAILED),
        ("turn", 100, 0),
        ("worker", 25, 0),
    ]
    .map(|(p, t, f)| {
        let mut v = sum(t, f);
        v["purpose"] = json!(p);
        v
    })
    .into();
    eq! { agents_usage["purposes"], Value::Array(purposes) };
}
