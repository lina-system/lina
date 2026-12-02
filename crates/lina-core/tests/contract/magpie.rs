//! The reads of magpie (lina#1102): `/models/state`, `/quota`, `/usage` and `/work/settings/models` answer what the
//! mock magpie says, an unchanged read is 304, and a magpie that cannot be read is 200 with the values unknown.

use std::net::TcpListener;

use serde_json::{Value, json};
use tokio_postgres::NoTls;

use super::server::{Core, KEY, TOKEN};
use super::{Answer, Magpie, Reply, client, get, send, support, url};

/// What `GET /v1/models` answers: two models, a third with no provider, and an entry with no id.
pub(super) fn models() -> Reply {
    json_reply(json!({"object": "list", "data": [
        {"id": "claude/claude-opus-5-5", "object": "model"},
        {"id": "codex/gpt-6-astra", "object": "model"},
        {"id": "grok/grok-9", "object": "model"},
        {"id": "zai/m-out", "object": "model"},
        {"id": "cursor/m-cur", "object": "model"},
        {"id": "unprefixed", "object": "model"},
        {"object": "model"},
    ]}))
}

/// What `GET /v1/magpie/quotas?kept=1` answers: Claude with a weekly and a model's window, Codex with only a
/// five-hour one, Grok with none, an account at its limit, and a key's balance.
pub(super) fn quotas() -> Reply {
    json_reply(json!({"object": "list", "data": [
        {"provider": "claude", "name": "owner@example.invalid", "kind": "subscription", "plan": "max", "windows": [
            {"name": "5 hours", "used": 12, "resetsAt": "2026-11-12T15:00:00Z"},
            {"name": "7 days", "used": 40, "remaining": 60, "resetsAt": "2026-11-15T00:00:00Z"},
            {"name": "7 days · Fable", "used": 5},
        ]},
        {"provider": "codex", "name": "work", "kind": "subscription", "plan": "pro", "windows": [
            {"name": "5 hours", "remaining": 70},
            {"name": "7 days"},
        ]},
        {"provider": "grok", "name": "spare", "kind": "subscription", "plan": "basic", "windows": []},
        {"provider": "zai", "name": "key", "kind": "subscription", "windows": [
            {"name": "30 days", "used": 100, "resetsAt": "2026-11-16T00:00:00Z"},
        ]},
        {"provider": "openrouter", "name": "key", "kind": "balance", "windows": [], "balance": "$12 left"},
    ]}))
}

/// What `GET /v1/magpie/usage` answers.
pub(super) fn usage() -> Reply {
    json_reply(json!({
        "period": "7d", "calls": 7, "input": 1200, "output": 300, "cache_read": 5000, "cache_write": 100,
        "cost": 0.42, "unpriced": 0,
        "models": [
            {"provider": "claude", "model": "claude-opus-5-5", "calls": 4, "input": 1000, "output": 200,
             "cache_read": 5000, "cache_write": 100, "cost": 0.4, "unpriced": 0},
            {"provider": "claude", "model": "claude-fable-5", "calls": 1, "input": 100, "output": 50,
             "cache_read": 0, "cache_write": 0, "cost": 0.01, "unpriced": 0},
            {"provider": "codex", "model": "gpt-6-astra", "calls": 2, "input": 100, "output": 50,
             "cache_read": 0, "cache_write": 0, "cost": 0.0, "unpriced": 2},
        ],
        "accounts": [
            {"provider": "claude", "account": "owner@example.invalid", "name": "owner@example.invalid", "calls": 5,
             "input": 1100, "output": 250, "cache_read": 5000, "cache_write": 100, "cost": 0.41, "unpriced": 0},
            {"provider": "codex", "account": "work", "name": "work", "calls": 2, "input": 100, "output": 50,
             "cache_read": 0, "cache_write": 0, "cost": 0.0, "unpriced": 2},
        ],
        "callerKeys": [
            {"callerKeyId": "k2", "callerKeyName": "laptop", "calls": 2, "input": 100, "output": 50,
             "cache_read": 0, "cache_write": 0, "cost": 0.0, "unpriced": 2},
            {"callerKeyId": "k1", "callerKeyName": "desktop", "calls": 5, "input": 1100, "output": 250,
             "cache_read": 5000, "cache_write": 100, "cost": 0.41, "unpriced": 0},
            {"callerKeyId": "k3", "calls": 0},
        ],
    }))
}

fn json_reply(body: Value) -> Reply {
    Reply::Status(200, body.to_string())
}

/// The work settings of one revision: two runners, a mode on an alias, a mode on a model magpie has no account
/// for, and the fallback.
fn settings() -> Value {
    json!({"worker": {
        "runners": {
            "dsh": {"type": "command", "model": "zai/m-out", "fallback_model": "claude/claude-opus-5-5"},
            "agy": {"type": "command", "model": "claude/gone"},
        },
        "models": {
            "aliases": {"planner": {"provider": "grok", "id": "grok-9"}},
            "defaults": {"research": "planner", "ulw": "cursor/m-cur:high"},
            "fallback": "codex/gpt-6-astra",
        },
    }})
}

/// Writes revision 1 of the work settings, which only the owner may.
async fn revise(database: &support::Database, settings: &Value) {
    let (owner, connection) = tokio_postgres::connect(&database.owner_dsn(), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    owner
        .execute(
            "INSERT INTO work.settings (rev, by, base, settings) VALUES (1, '{}', 0, $1)",
            &[settings],
        )
        .await
        .unwrap();
}

/// A read with the token, and the same read with its ETag, which answers 304 with no body.
async fn read_twice(core: &Core, file: &str, operation: &str, path: &str) -> Value {
    let first = get(core, file, operation, path).await;
    assert_eq!(first.status, 200, "{}", first.body);
    let etag = first.headers["etag"].to_str().unwrap();
    let again = send(
        client()
            .get(url(core, path))
            .header("x-hermes-session-token", TOKEN)
            .header("if-none-match", etag),
    )
    .await;
    again.conforms(file, operation);
    assert_eq!(again.status, 304, "{path}");
    assert_eq!(again.body, "");
    first.json()
}

fn check<'a>(rows: &'a Value, field: &str, name: &str) -> &'a Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row[field] == name)
        .unwrap_or_else(|| panic!("no {field} {name} in {rows}"))
}

#[tokio::test]
async fn the_models_quota_usage_and_model_check_are_what_magpie_says_and_an_unchanged_read_is_304()
{
    let database = support::database("contract_magpie_reads");
    revise(&database, &settings()).await;
    // Each read is made twice, the second with its ETag, and magpie answers in the order asked.
    let magpie = Magpie::start(vec![
        models(),
        models(),
        quotas(),
        quotas(),
        usage(),
        usage(),
        models(),
        quotas(),
        models(),
        quotas(),
    ]);
    let core = Core::start(&database, &magpie);

    let state = read_twice(&core, "board", "GET /models/state", "/models/state").await;
    assert_eq!(state["errors"], json!([]));
    assert_eq!(state["enabled"], 6);
    assert_eq!(state["disabled"], 0);
    let listed: Vec<(&Value, &Value)> = state["enabledModels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|model| (&model["provider"], &model["model"]))
        .collect();
    assert_eq!(
        listed[0],
        (&json!("claude"), &json!("claude/claude-opus-5-5"))
    );
    assert_eq!(listed[5], (&json!(null), &json!("unprefixed")));

    let quota = read_twice(&core, "board", "GET /quota", "/quota").await;
    assert_eq!(quota["errors"], json!([]));
    let services: Vec<&str> = quota["quota"]
        .as_array()
        .unwrap()
        .iter()
        .map(|service| service["service"].as_str().unwrap())
        .collect();
    assert_eq!(services, ["OpenAI", "Claude", "Grok", "zai"]);
    assert_eq!(quota["missing"], json!(["Gemini", "Antigravity", "Cursor"]));
    let claude = check(&quota["quota"], "service", "Claude");
    assert_eq!(claude["percent"], 40.0);
    assert_eq!(claude["ratePerHour"], json!(null));
    let account = &claude["accounts"][0];
    assert_eq!(account["plan"], "max");
    assert_eq!(account["mainWindow"], "weekly");
    // The five-hour window is never shown; the weekly one comes first.
    let windows: Vec<&Value> = account["windows"].as_array().unwrap().iter().collect();
    assert_eq!(
        windows
            .iter()
            .map(|window| &window["key"])
            .collect::<Vec<_>>(),
        ["weekly", "custom:7 days · Fable"]
    );
    assert_eq!(windows[0]["percent"], 40.0);
    assert_eq!(windows[0]["left"], 60.0);
    assert_eq!(windows[0]["resetAt"], 1_794_700_800.0);
    assert_eq!(windows[0]["ratePerHour"], json!(null));
    assert_eq!(windows[0]["warn"], false);
    assert!(!account.to_string().contains("owner@example.invalid"));

    let usage = read_twice(&core, "board", "GET /usage", "/usage?range=7d").await;
    assert_eq!(usage["errors"], json!([]));
    assert_eq!(usage["range"], "7d");
    assert_eq!(usage["requests"], 7);
    assert_eq!(
        usage["tokens"],
        json!({"total": 6600, "input": 1200, "output": 300, "cacheRead": 5000})
    );
    assert_eq!(usage["costUsd"], 0.42);
    let by_provider = &usage["byProvider"];
    assert_eq!(check(by_provider, "provider", "claude")["requests"], 5);
    assert_eq!(
        check(by_provider, "provider", "claude")["tokens"]["input"],
        1100
    );
    // Magpie priced none of codex's calls: its cost is unknown, not 0.
    assert_eq!(
        check(by_provider, "provider", "codex")["costUsd"],
        json!(null)
    );
    assert_eq!(usage["byModel"].as_array().unwrap().len(), 3);
    let accounts: Vec<&str> = usage["byAccount"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["account"].as_str().unwrap())
        .collect();
    assert_eq!(accounts.len(), 2);
    // A fixed message, so a failure does not print an account.
    assert!(
        accounts[0].starts_with('#') && !accounts[0].contains('@'),
        "an account with an address is not served as its hash"
    );
    assert!(
        accounts[1] == "work",
        "an account without an address is served by its name"
    );
    // One row per caller key with a name, by name.
    let machines: Vec<&str> = usage["byMachine"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["machine"].as_str().unwrap())
        .collect();
    assert_eq!(machines, ["desktop", "laptop"]);

    let view = read_twice(
        &core,
        "settings",
        "GET /work/settings/models",
        "/work/settings/models",
    )
    .await;
    assert_eq!(view["errors"], json!([]));
    let models = &view["models"];
    let row = |id: &str| check(models, "id", id);
    assert_eq!(models.as_array().unwrap().len(), 5);
    assert_eq!(row("claude-opus-5-5")["state"], "ok");
    assert_eq!(row("claude-opus-5-5")["left"], 60.0);
    assert_eq!(row("claude-opus-5-5")["resetAt"], 1_794_700_800.0);
    assert_eq!(row("claude-opus-5-5")["accounts"], 1);
    assert_eq!(row("gpt-6-astra")["state"], "ok");
    assert_eq!(row("gpt-6-astra")["left"], 70.0);
    assert_eq!(row("grok-9")["state"], "unknown");
    assert_eq!(row("m-out")["state"], "out_of_quota");
    assert_eq!(row("m-cur")["state"], "no_account");
    assert_eq!(row("m-cur")["accounts"], 0);

    let runners = &view["runners"];
    assert_eq!(
        check(runners, "name", "dsh")["warning"],
        "dsh 모델의 쿼터가 다 찼습니다 · 다음 실행은 claude/claude-opus-5-5로 갑니다"
    );
    let agy = check(runners, "name", "agy");
    assert_eq!(agy["state"], "off");
    assert_eq!(agy["usable"], false);
    assert_eq!(
        agy["warning"],
        "agy 모델이 꺼져 있습니다 · 다음 실행은 codex/gpt-6-astra로 갑니다"
    );
    let research = check(&view["modes"], "mode", "research");
    assert_eq!(research["identity"], "grok/grok-9");
    assert_eq!(research["usable"], true);
    assert_eq!(
        check(&view["modes"], "mode", "ulw")["warning"],
        "ulw 기본 모델을 쓸 계정이 없습니다 · 다음 실행은 codex/gpt-6-astra로 갑니다"
    );
    assert_eq!(view["fallback"]["state"], "ok");
    assert_eq!(view["fallback"]["warning"], json!(null));
    assert_eq!(view["warnings"].as_array().unwrap().len(), 3);

    // The reads asked magpie for these paths with the key.
    let requests = magpie.requests();
    let paths: Vec<&str> = requests
        .iter()
        .map(|request| request.path.as_str())
        .collect();
    for path in [
        "/v1/models",
        "/v1/magpie/quotas?kept=1",
        "/v1/magpie/usage?period=7d",
    ] {
        assert!(paths.contains(&path), "{path} not in {paths:?}");
    }
    assert!(requests.iter().all(|request| {
        request.method == "GET" && request.headers["authorization"] == format!("Bearer {KEY}")
    }));
}

#[tokio::test]
async fn a_magpie_that_cannot_be_read_leaves_the_models_quota_and_usage_unknown_not_zero() {
    let database = support::database("contract_magpie_unread");
    revise(&database, &settings()).await;
    // A port nothing listens on.
    let closed = TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base = format!("http://127.0.0.1:{closed}/v1");
    let magpie = Magpie::start(Vec::new());
    let core = Core::start_with(&database, &magpie, &[("MAGPIE_BASE_URL", &base)]);

    let only_magpie = |view: &Value| {
        let errors = view["errors"].as_array().unwrap();
        assert_eq!(errors.len(), 1, "{view}");
        assert_eq!(errors[0]["source"], "magpie");
        assert!(!errors[0]["message"].as_str().unwrap().is_empty());
    };

    let state = read_twice(&core, "board", "GET /models/state", "/models/state").await;
    only_magpie(&state);
    for field in ["enabled", "disabled", "enabledModels"] {
        assert_eq!(state[field], json!(null), "{field}");
    }

    let quota = read_twice(&core, "board", "GET /quota", "/quota").await;
    only_magpie(&quota);
    assert_eq!(quota["quota"], json!(null));
    assert_eq!(quota["missing"], json!(null));

    let usage = read_twice(&core, "board", "GET /usage", "/usage").await;
    only_magpie(&usage);
    assert_eq!(usage["range"], "today");
    for field in [
        "requests",
        "costUsd",
        "byModel",
        "byProvider",
        "byAccount",
        "byMachine",
    ] {
        assert_eq!(usage[field], json!(null), "{field}");
    }
    assert_eq!(
        usage["tokens"],
        json!({"total": null, "input": null, "output": null, "cacheRead": null})
    );

    // The check has no last good list to fall back on: no models, and every named model unknown.
    let view = read_twice(
        &core,
        "settings",
        "GET /work/settings/models",
        "/work/settings/models",
    )
    .await;
    only_magpie(&view);
    assert_eq!(view["models"], json!([]));
    let checks = view["runners"]
        .as_array()
        .unwrap()
        .iter()
        .chain(view["modes"].as_array().unwrap())
        .chain([&view["fallback"]]);
    for check in checks {
        assert_eq!(check["state"], "unknown", "{check}");
        assert_eq!(check["usable"], true);
        assert_eq!(check["warning"], json!(null));
    }
}

#[tokio::test]
async fn a_range_that_is_not_today_7d_or_30d_is_refused() {
    let database = support::database("contract_magpie_range");
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    let answer: Answer = get(&core, "board", "GET /usage", "/usage?range=year").await;

    assert_eq!(answer.status, 400);
    assert_eq!(answer.json()["error"]["code"], "invalid_range");
    assert!(magpie.requests().is_empty());
}
