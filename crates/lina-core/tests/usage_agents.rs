use lina_mock_magpie as magpie;
#[expect(
    dead_code,
    reason = "these tests do not start the core behind the gate"
)]
mod server;
mod support;

use chrono::{DateTime, Datelike as _, Duration, NaiveTime, TimeZone as _};
use chrono_tz::Pacific::Kiritimati;
use magpie::Magpie;
use serde_json::{Value, json};
use server::{Core, TOKEN};
use tokio_postgres::{Client, NoTls};

const ZONE: &str = "Pacific/Kiritimati";

async fn get(core: &Core, etag: Option<&str>) -> reqwest::Response {
    let base = core.agents.strip_suffix("/agents").unwrap();
    let mut request = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{base}/usage/agents"))
        .header("x-hermes-session-token", TOKEN);
    if let Some(etag) = etag {
        request = request.header("if-none-match", etag);
    }
    request.send().await.unwrap()
}

async fn turn(
    owner: &Client,
    agent: &str,
    kind: &str,
    state: &str,
    usage: Option<Value>,
    ended: f64,
) {
    owner
        .execute(
            "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort, usage, ended_at)
             SELECT gen_random_uuid(), $1, conversation_id, $3, 'test-model', 'medium', $4, to_timestamp($5::float8)
             FROM memory.conversations WHERE agent_id = $1 AND kind = $2 LIMIT 1",
            &[&agent, &kind, &state, &usage, &ended],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn each_agent_gets_the_tokens_of_its_complete_turns_in_the_persons_day_week_and_month() {
    let database = support::database("usage_agents");
    for agent in ["alpha", "beta", "gamma"] {
        let mut args = vec!["agent", "set", agent, "--model", "test-model"];
        if agent == "alpha" {
            args.extend(["--timezone", ZONE]);
        }
        database.lina_core(&args);
    }
    database.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
        .execute(
            "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
             SELECT gen_random_uuid(), agent, kind, '' FROM unnest(ARRAY['alpha', 'beta']) AS agent,
                 unnest(ARRAY['app', 'goal']) AS kind WHERE agent = 'alpha' OR kind = 'app'",
            &[],
        )
        .await
        .unwrap();

    let now: f64 = owner
        .query_one("SELECT extract(epoch FROM now())::float8", &[])
        .await
        .unwrap()
        .get(0);
    let local = DateTime::from_timestamp(now as i64, 0)
        .unwrap()
        .with_timezone(&Kiritimati);
    let midnight = |date: chrono::NaiveDate| {
        let start = Kiritimati
            .from_local_datetime(&date.and_time(NaiveTime::MIN))
            .single()
            .unwrap();
        start.timestamp() as f64
    };
    let today = local.date_naive();
    let day = midnight(today);
    let week = midnight(today - Duration::days(i64::from(today.weekday().num_days_from_monday())));
    let month = midnight(today.with_day(1).unwrap());
    let during = day + (now - day) / 2.0;

    let counted = [
        (week - 1.0, 1),
        (week, 2),
        (month - 1.0, 4),
        (month, 8),
        (day - 1.0, 16),
    ];
    for (index, (when, tokens)) in counted.into_iter().enumerate() {
        let kind = if index % 2 == 0 { "app" } else { "goal" };
        turn(
            &owner,
            "alpha",
            kind,
            "complete",
            Some(json!({"total_tokens": tokens})),
            when,
        )
        .await;
    }
    for (kind, usage) in [
        ("goal", json!({"total_tokens": 32})),
        (
            "app",
            json!({"total_tokens": 64, "prompt_tokens": 9999, "completion_tokens": 9999}),
        ),
        ("goal", json!({"total_tokens": 7})),
        (
            "goal",
            json!({"prompt_tokens": 100, "completion_tokens": 50}),
        ),
        (
            "app",
            json!({"input_tokens": 7, "output_tokens": 3, "cache_read_tokens": 999,
                   "cache_creation_tokens": 999, "reasoning_tokens": 999}),
        ),
        ("app", json!({"total_tokens": -5000})),
    ] {
        turn(&owner, "alpha", kind, "complete", Some(usage), during).await;
    }
    turn(&owner, "alpha", "app", "complete", None, during).await;
    turn(
        &owner,
        "alpha",
        "app",
        "failed",
        Some(json!({"total_tokens": 77777})),
        during,
    )
    .await;
    turn(
        &owner,
        "alpha",
        "app",
        "complete",
        Some(json!(12345)),
        during,
    )
    .await;
    turn(
        &owner,
        "beta",
        "app",
        "complete",
        Some(json!({"total_tokens": 1000})),
        during,
    )
    .await;

    let sum = |start: f64| -> i64 {
        let spent: i64 = counted
            .iter()
            .filter(|(when, _)| *when >= start)
            .map(|(_, tokens)| tokens)
            .sum();
        spent + 32 + 64 + 7 + 150 + 10
    };
    let (today_sum, week_sum, month_sum) = (sum(day), sum(week), sum(month));

    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    let answer = get(&core, None).await;
    assert_eq!(answer.status(), 200);
    let etag = answer.headers()["etag"].to_str().unwrap().to_owned();
    let body: Value = answer.json().await.unwrap();

    assert_eq!(body["version"], 1);
    assert!(body["at"].is_number(), "{body}");
    assert_eq!(body["zone"], ZONE);
    assert_eq!(body["refinersIncluded"], false);
    assert_eq!(
        body["agents"],
        json!([
            {"agent": "alpha", "today": today_sum, "week": week_sum, "month": month_sum},
            {"agent": "beta", "today": 1000, "week": 1000, "month": 1000},
            {"agent": "gamma", "today": 0, "week": 0, "month": 0},
        ])
    );
    assert_eq!(
        body["total"],
        json!({"today": today_sum + 1000, "week": week_sum + 1000, "month": month_sum + 1000})
    );
    assert!(
        magpie
            .requests()
            .iter()
            .all(|request| !request.path.contains("usage")),
        "the route asked magpie for usage"
    );

    let again = get(&core, Some(&etag)).await;
    assert_eq!(again.status(), 304);
}
