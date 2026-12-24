//! The reads of magpie (lina#1102): `/models/state`, `/quota`, `/usage` and `/settings/models` answer what the
//! mock magpie says, an unchanged read is 304, and a magpie that cannot be read is 200 with the values unknown.

use std::net::TcpListener;

use serde_json::{Value, json};

use super::server::{Core, KEY};
use super::store::revisions;
use super::{
    Magpie, Reply, arr, assert_err, check, eq, get, mapv, read_twice, seq, support, table,
};

fn ok(body: Value) -> Reply {
    Reply::Status(200, body.to_string())
}
pub(super) fn models() -> Reply {
    ok(json!({"object": "list", "data": [
        {"id": "claude/claude-opus-5-5", "object": "model"}, {"id": "codex/gpt-6-astra", "object": "model"},
        {"id": "grok/grok-9", "object": "model"}, {"id": "zai/m-out", "object": "model"},
        {"id": "cursor/m-cur", "object": "model"}, {"id": "unprefixed", "object": "model"}, {"object": "model"},
    ]}))
}
pub(super) fn quotas() -> Value {
    json!({"object": "list", "data": [
        {"provider": "claude", "name": "owner@example.invalid", "kind": "subscription", "plan": "max", "windows": [
            {"name": "5 hours", "used": 12, "resetsAt": "2026-11-12T15:00:00Z"},
            {"name": "7 days", "used": 40, "remaining": 60, "resetsAt": "2026-11-15T00:00:00Z"},
            {"name": "7 days · Fable", "used": 5},
        ]},
        {"provider": "codex", "name": "work", "kind": "subscription", "plan": "pro", "windows": [{"name": "5 hours", "remaining": 70}, {"name": "7 days"}]},
        {"provider": "grok", "name": "spare", "kind": "subscription", "plan": "basic", "windows": []},
        {"provider": "zai", "name": "key", "kind": "subscription", "windows": [{"name": "30 days", "used": 100, "resetsAt": "2026-11-16T00:00:00Z"}]},
        {"provider": "openrouter", "name": "key", "kind": "balance", "windows": [], "balance": "$12 left"},
    ]})
}
pub(super) fn usage() -> Reply {
    ok(json!({
        "period": "7d", "calls": 7, "input": 1200, "output": 300, "cache_read": 5000, "cache_write": 100, "cost": 0.42, "unpriced": 0,
        "models": [
            {"provider": "claude", "model": "claude-opus-5-5", "calls": 4, "input": 1000, "output": 200, "cache_read": 5000, "cache_write": 100, "cost": 0.4, "unpriced": 0},
            {"provider": "claude", "model": "claude-fable-5", "calls": 1, "input": 100, "output": 50, "cache_read": 0, "cache_write": 0, "cost": 0.01, "unpriced": 0},
            {"provider": "codex", "model": "gpt-6-astra", "calls": 2, "input": 100, "output": 50, "cache_read": 0, "cache_write": 0, "cost": 0.0, "unpriced": 2},
        ],
        "accounts": [
            {"provider": "claude", "account": "owner@example.invalid", "name": "owner@example.invalid", "calls": 5, "input": 1100, "output": 250, "cache_read": 5000, "cache_write": 100, "cost": 0.41, "unpriced": 0},
            {"provider": "codex", "account": "work", "name": "work", "calls": 2, "input": 100, "output": 50, "cache_read": 0, "cache_write": 0, "cost": 0.0, "unpriced": 2},
        ],
        "callerKeys": [
            {"callerKeyId": "k2", "callerKeyName": "laptop", "calls": 2, "input": 100, "output": 50, "cache_read": 0, "cache_write": 0, "cost": 0.0, "unpriced": 2},
            {"callerKeyId": "k1", "callerKeyName": "desktop", "calls": 5, "input": 1100, "output": 250, "cache_read": 5000, "cache_write": 100, "cost": 0.41, "unpriced": 0},
            {"callerKeyId": "k3", "calls": 0},
        ],
    }))
}

fn settings() -> Value {
    json!({"worker": {
        "runners": {"dsh": {"type": "command", "model": "zai/m-out", "fallback_model": "claude/claude-opus-5-5"}, "agy": {"type": "command", "model": "claude/gone"}},
        "models": {"aliases": {"planner": {"provider": "grok", "id": "grok-9"}}, "defaults": {"research": "planner", "ulw": "cursor/m-cur:high"}, "fallback": "codex/gpt-6-astra"},
    }})
}
fn row<'a>(rows: &'a Value, field: &str, name: &str) -> &'a Value {
    arr(rows)
        .iter()
        .find(|r| r[field] == name)
        .unwrap_or_else(|| panic!("no {field} {name} in {rows}"))
}
fn col(rows: &Value, field: &str) -> Vec<String> {
    mapv(arr(rows), |r| r[field].as_str().unwrap().to_owned())
}
fn all_null(v: &Value, fields: &[&str]) {
    for f in fields {
        assert_eq!(v[f], Value::Null, "{f}");
    }
}

#[tokio::test]
async fn the_models_quota_usage_and_model_check_are_what_magpie_says_and_an_unchanged_read_is_304()
{
    let db = support::database("contract_magpie_reads");
    revisions(&db, &[settings()]).await;
    let magpie = Magpie::start(vec![
        models(),
        models(),
        usage(),
        usage(),
        models(),
        models(),
    ]);
    magpie.quotas(quotas());
    let core = Core::start(&db, &magpie);

    let state = read_twice(&core, "GET /models/state", "/models/state").await;
    let listed = mapv(arr(&state["enabledModels"]), |m| {
        (&m["provider"], &m["model"])
    });
    let quota = read_twice(&core, "GET /quota", "/quota").await;
    let claude = row(&quota["quota"], "service", "Claude");
    let (acct, wins) = (&claude["accounts"][0], &claude["accounts"][0]["windows"]);
    let usage = read_twice(&core, "GET /usage", "/usage?range=7d").await;
    let accts = col(&usage["byAccount"], "account");
    let view = read_twice(&core, "GET /settings/models", "/settings/models").await;
    let (models, runners) = (&view["models"], &view["runners"]);
    let mut reqs = magpie.requests();
    reqs.extend(magpie.quota_requests());
    let (paths, auth) = (mapv(&reqs, |r| r.path.as_str()), format!("Bearer {KEY}"));

    seq! {
        check!(state; "errors" => json!([]), "enabled" => 6, "disabled" => 0);
        eq! { listed[0] => (&json!("claude"), &json!("claude/claude-opus-5-5")); listed[5] => (&json!(null), &json!("unprefixed")); }
        eq! { quota["errors"] => json!([]); col(&quota["quota"], "service") => ["OpenAI", "Claude", "Grok", "zai"]; quota["missing"] => json!(["Gemini", "Antigravity", "Cursor"]); col(wins, "key") => ["weekly", "custom:7 days · Fable"]; col(&acct["shortWindows"], "key") => ["fiveHour"]; !acct.to_string().contains("owner@example.invalid") => true; }
        check!(claude; "percent" => 40.0, "ratePerHour" => Value::Null); check!(acct; "plan" => "max", "mainWindow" => "weekly");
        check!(wins[0]; "percent" => 40.0, "left" => 60.0, "resetAt" => 1_794_700_800.0, "ratePerHour" => Value::Null, "warn" => false);
        check!(usage; "errors" => json!([]), "range" => "7d", "requests" => 7, "costUsd" => 0.42);
        eq! { usage["tokens"] => json!({"total": 6600, "input": 1200, "output": 300, "cacheRead": 5000}); row(&usage["byProvider"], "provider", "claude")["requests"] => 5; row(&usage["byProvider"], "provider", "claude")["tokens"]["input"] => 1100; row(&usage["byProvider"], "provider", "codex")["costUsd"] => json!(null); arr(&usage["byModel"]).len() => 3; accts.len() => 2; accts[0].starts_with('#') && !accts[0].contains('@') => true; accts[1] => "work"; col(&usage["byNode"], "node") => ["desktop", "laptop"]; }
        eq! { view["errors"] => json!([]); arr(models).len() => 5; arr(&view["warnings"]).len() => 3; row(models, "id", "grok-9")["state"] => "unknown"; row(models, "id", "m-out")["state"] => "out_of_quota"; row(runners, "name", "dsh")["warning"] => "dsh 모델의 쿼터가 다 찼습니다 · 다음 실행은 claude/claude-opus-5-5로 갑니다"; row(&view["modes"], "mode", "ulw")["warning"] => "ulw 기본 모델을 쓸 계정이 없습니다 · 다음 실행은 codex/gpt-6-astra로 갑니다"; }
        check!(row(models, "id", "claude-opus-5-5"); "state" => "ok", "left" => 60.0, "resetAt" => 1_794_700_800.0, "accounts" => 1);
        check!(row(models, "id", "gpt-6-astra"); "state" => "ok", "left" => 70.0);
        check!(row(models, "id", "m-cur"); "state" => "no_account", "accounts" => 0);
        check!(row(runners, "name", "agy"); "state" => "off", "usable" => false, "warning" => "agy 모델이 꺼져 있습니다 · 다음 실행은 codex/gpt-6-astra로 갑니다");
        check!(row(&view["modes"], "mode", "research"); "identity" => "grok/grok-9", "usable" => true);
        check!(view["fallback"]; "state" => "ok", "warning" => Value::Null);
        table! { |p| { assert!(paths.contains(&p), "{p} not in {paths:?}"); }; "/v1/models"; "/v1/magpie/quotas?kept=1"; "/v1/magpie/usage?period=7d"; }
        assert!(reqs.iter().all(|r| r.method == "GET" && r.headers["authorization"] == auth));
    }
}

async fn unread_view(core: &Core, op: &str, path: &str) -> Value {
    let view = read_twice(core, op, path).await;
    let errs = arr(&view["errors"]);
    eq! { errs.len() => 1; errs[0]["source"] => "magpie"; !errs[0]["message"].as_str().unwrap().is_empty() => true; }
    view
}

#[tokio::test]
async fn a_magpie_that_cannot_be_read_leaves_the_models_quota_and_usage_unknown_not_zero() {
    let db = support::database("contract_magpie_unread");
    revisions(&db, &[settings()]).await;
    // It closes every connection without an answer. It keeps its port, so no other test's mock is given that port and
    // gets this core's reads.
    let unread = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let base = format!("http://{}/v1", unread.local_addr().unwrap());
    std::thread::spawn(move || {
        for connection in unread.incoming() {
            drop(connection);
        }
    });
    let core = Core::start_with(&db, &Magpie::start(vec![]), &[("MAGPIE_BASE_URL", &base)]);
    let (state, quota, usage, view) = (
        unread_view(&core, "GET /models/state", "/models/state").await,
        unread_view(&core, "GET /quota", "/quota").await,
        unread_view(&core, "GET /usage", "/usage").await,
        unread_view(&core, "GET /settings/models", "/settings/models").await,
    );
    seq! {
        all_null(&state, &["enabled", "disabled", "enabledModels"]); check!(quota; "quota" => Value::Null, "missing" => Value::Null);
        all_null(&usage, &["requests", "costUsd", "byModel", "byProvider", "byAccount", "byNode"]);
        eq! { usage["range"] => "today"; usage["tokens"] => json!({"total": null, "input": null, "output": null, "cacheRead": null}); view["models"] => json!([]); }
        for c in arr(&view["runners"]).iter().chain(arr(&view["modes"])).chain([&view["fallback"]]) { check!(c; "state" => "unknown", "usable" => true, "warning" => Value::Null); }
    }
}

#[tokio::test]
async fn a_range_that_is_not_today_7d_or_30d_is_refused() {
    let db = support::database("contract_magpie_range");
    let magpie = Magpie::start(vec![]);
    let core = Core::start(&db, &magpie);
    seq! { assert_err(&get(&core, "GET /usage", "/usage?range=year").await, 400, "invalid_range"); assert!(magpie.requests().is_empty(), "{:?}", magpie.requests()); }
}
