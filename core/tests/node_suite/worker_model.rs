use reqwest::StatusCode;
use serde_json::{Value, json};

use std::fs;
use std::sync::mpsc;
use std::time::Duration;

use lina_core::goals::{self, RunId};
use uuid::Uuid;

use super::magpie::{Magpie, Reply};
use super::server::{Core, KEY};
use super::{Harness, Scratch, TaskOpts, env, eventually, lina_node};

/// A tool that routes its models: it asks the relay the node handed it, with the key and the model it was handed.
const ROUTED: &str = r#"#!/bin/sh
[ "$1" = --version ] && { echo 'routed 1'; exit 0; }
cat >/dev/null
printf 'ok\n' > proof.txt
[ -n "$OPENAI_BASE_URL" ] || exit 0
curl -sS -H "Authorization: Bearer $OPENAI_API_KEY" -H 'content-type: application/json' \
  -d "{\"model\":\"$LINA_MODEL\",\"stream\":true,\"messages\":[{\"role\":\"user\",\"content\":\"count\"}]}" \
  "$OPENAI_BASE_URL/chat/completions" > answer.txt
"#;

const ENDED: &str = "result: done\nstands: It is shipped.\nnext: Nothing.\n";

async fn harness(name: &str) -> Harness {
    let (db, store, _) = env(name).await;
    db.lina_core(&["agent", "set", "alpha", "--model", "model-a"]);
    let magpie = Magpie::answering(|request| {
        match request.body["messages"][0]["content"].as_str() {
                Some("limited") => Reply::Limited(7),
                Some("overloaded") => Reply::Status(529, "overloaded".into()),
                Some("odd status") => Reply::Status(600, "odd".into()),
                Some("half") => Reply::Hold(vec!["pears ".into()]),
                Some("only done") => Reply::Raw("data: [DONE]\n\n".into()),
                Some("named") => Reply::Named(
                    "model-a-2026-12".into(),
                    vec![super::magpie::Part::Text("pears".into())],
                    None,
                ),
                Some("named held") => Reply::HoldNamed("model-a-2026-12".into(), vec!["pe".into()]),
                Some("named half") => Reply::Raw(
                    "data: {\"model\":\"model-a-2026-12\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pe\"}}]}\n\n".into(),
                ),
                Some("named other") => Reply::Raw(
                    "data: {\"model\":\"Some Model (free)\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pe\"}}]}\n\ndata: [DONE]\n\n".into(),
                ),
                Some(asked) if asked.contains(" event of ") => {
                    let words: Vec<_> = asked.split(' ').collect();
                    let event = event_of(words[0], words[3].parse().unwrap(), words.get(4).copied());
                    Reply::Raw(format!("{event}\n\ndata: [DONE]\n\n"))
                }
                Some("empty") => Reply::Stream(vec![], None),
                Some("counted") => Reply::Stream(vec!["pears".into()], Some(counted())),
                Some("counted half") => Reply::Raw(format!(
                    "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"pe\"}}}}],\"usage\":{}}}\n\n",
                    counted()
                )),
                Some("counted, no end") => Reply::Raw(format!(
                    "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"pe\"}}}}]}}\n\ndata: {{\"choices\":[],\"usage\":{}}}\n\n",
                    counted()
                )),
                Some(asked) if asked.starts_with("counted ") => {
                    let odd = match asked {
                        "counted too high" => r#""total_tokens":1e30"#.to_owned(),
                        "counted with a NUL" => r#""note":"\u0000""#.to_owned(),
                        // 126 levels with the usage itself, which `serde_json` reads alone but not inside another object.
                        "counted too deep" => {
                            format!(r#""note":{}{}"#, "[".repeat(125), "]".repeat(125))
                        }
                        // The name `serde_json` gives a number of its own. PostgreSQL puts the shorter key first.
                        "counted with a number's key" => format!(
                            r#""note":{{"{}":1,"$serde_json::private::Number":"x"}}"#,
                            "k".repeat(40)
                        ),
                        _ => panic!("no answer for {asked:?}"),
                    };
                    Reply::Raw(format!(
                        "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":11,\"completion_tokens\":3,{odd}}}}}\n\ndata: [DONE]\n\n"
                    ))
                }
                Some("no end") => Reply::Broken(vec!["pears".into()]),
                Some("long") => Reply::Status(
                    400,
                    json!({"error": {"message": "maximum context length exceeded"}}).to_string(),
                ),
                Some("denied") => Reply::Status(
                    401,
                    json!({"error": {"message": format!("bad key {KEY}")}}).to_string(),
                ),
                _ => Reply::Stream(vec!["pears ".into(), "apples".into()], None),
            }
    });
    let core = Core::start(&db, &magpie);
    let scratch = Scratch::new(name);
    let bin = lina_node::stand_in(&scratch.0);
    Harness {
        db,
        magpie,
        store,
        core,
        scratch,
        bin,
    }
}

/// The usage the gateway gives a request that asks for `counted`.
fn counted() -> Value {
    json!({"prompt_tokens": 11, "completion_tokens": 3, "total_tokens": 14, "cost": 0.25,
        "prompt_tokens_details": {"cached_tokens": 4}, "completion_tokens_details": {"reasoning_tokens": 2}})
}

/// A chat event whose lines are `length` bytes long, with `model` behind its text when it names one. The text and what
/// follows it are on one line, on two lines of the event, or in two events of which neither is whole.
fn event_of(shape: &str, length: usize, model: Option<&str>) -> String {
    let named = model.map_or(String::new(), |m| format!(",\"model\":\"{m}\""));
    let between = match shape {
        "one-line" => "",
        "two-line" => "\ndata: ",
        _ => "\n\ndata: ",
    };
    let head = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"";
    let tail = format!("\"}}}}]{between}{named}}}");
    let text = "p".repeat(length - head.len() - tail.len());
    format!("{head}{text}{tail}")
}

struct Taken {
    h: Harness,
    node: super::ScriptedRunner,
    token: String,
    run: String,
    claim: String,
    given: Value,
}

async fn taken(name: &str) -> Taken {
    let h = harness(name).await;
    let (_, token) = h.join("box").await;
    let node = h.scripted(&token);
    take(h, node, token).await
}

/// Queues a run and claims it.
async fn take(h: Harness, node: super::ScriptedRunner, token: String) -> Taken {
    let opts = TaskOpts {
        tool: Some("lina-engine"),
        ..TaskOpts::default()
    };
    h.queue_one("ship", opts).await;
    let answer = node
        .poll_and_start(
            json!({"room":1,"tools":["lina-engine"],"claims":[],"facts":super::facts()}),
        )
        .await;

    let given = answer["run"].clone();
    let run = given["run"].as_str().unwrap().to_owned();
    let claim = given["claim"].as_str().unwrap().to_owned();
    Taken {
        h,
        node,
        token,
        run,
        claim,
        given,
    }
}

fn request(content: &str) -> Value {
    json!({
        "model": "model-a", "stream": true, "messages": [{"role": "user", "content": content}],
        "max_completion_tokens": 100, "reasoning_effort": "low"
    })
}

/// The relay at the path contracts/openapi/platform-node.yaml gives the operation nodeModelChat, so every test below asks the
/// endpoint as documented, through the core's own router.
fn documented_relay(run: &str) -> String {
    let spec: Value = serde_norway::from_str(include_str!(
        "../../../contracts/openapi/platform-node.yaml"
    ))
    .unwrap();
    let (path, _) = spec["paths"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, item)| item["post"]["operationId"] == "nodeModelChat")
        .expect("the node API documents the model relay");
    path.replace("{run}", run)
}

async fn relay(t: &Taken, bearer: Option<&str>, run: &str, body: &Value) -> reqwest::Response {
    let mut sent = t
        .node
        .client
        .post(format!("{}{}", t.node.base, documented_relay(run)))
        .header("x-lina-probe", "machine-header")
        .json(body);
    if let Some(bearer) = bearer {
        sent = sent.bearer_auth(bearer);
    }
    sent.send().await.unwrap()
}

fn chat_requests(h: &Harness) -> Vec<super::magpie::Request> {
    h.magpie
        .requests()
        .into_iter()
        .filter(|r| r.path.ends_with("/chat/completions"))
        .collect()
}

async fn refused(response: reqwest::Response) -> (StatusCode, String) {
    let status = response.status();
    let body: Value = response.json().await.unwrap();
    (status, body["error"]["code"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn the_poll_hands_out_the_agents_models_with_no_address_and_no_key() {
    let t = taken("worker_model_poll").await;
    let engine = &t.given["engine"];
    let models = engine["models"].as_array().unwrap();
    assert_eq!(models.len(), 1, "{engine}");
    assert_eq!(models[0]["id"], "model-a");
    assert_eq!(models[0]["api"], "openai-completions");
    assert!(models[0].get("base_url").is_none() && models[0].get("api_key").is_none());
    assert_eq!(engine["model"], "model-a");
    assert!(engine["effort"].is_string());
    assert_eq!(engine["subagents"]["depth"], 1);
    assert_eq!(engine["subagents"]["at_once"], 4);
    assert!(engine["tool_limit"].is_u64());
    assert_eq!(engine["resume"], false);

    let answer = t.given.to_string();
    assert!(!answer.contains(KEY) && !answer.contains(&t.h.magpie.base_url()));
}

#[tokio::test]
async fn the_claim_streams_the_gateways_answer_under_the_cores_own_key() {
    let t = taken("worker_model_stream").await;
    let response = relay(&t, Some(&t.claim), &t.run, &request("count")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let text = response.text().await.unwrap();
    assert!(text.contains("pears ") && text.contains("apples"), "{text}");
    let sent = chat_requests(&t.h);
    assert_eq!(sent.len(), 1);
    let gateway = &sent[0];
    assert_eq!(gateway.headers["authorization"], format!("Bearer {KEY}"));
    assert_eq!(gateway.headers["session-id"], t.run);
    assert!(!gateway.headers.contains_key("x-lina-probe"));
    assert!(
        gateway
            .headers
            .values()
            .all(|v| !v.contains(&t.claim) && !v.contains(&t.token))
    );
    assert_eq!(gateway.body["model"], "model-a");
    assert_eq!(
        gateway.body["stream_options"],
        json!({"include_usage": true})
    );
}

#[tokio::test]
async fn a_request_the_claim_may_not_make_never_reaches_the_gateway() {
    let t = taken("worker_model_refused").await;
    let other = uuid::Uuid::new_v4().to_string();
    let with = |key: &str, value: Value| {
        let mut body = request("count");
        body[key] = value;
        body
    };
    let unauthorized = (StatusCode::UNAUTHORIZED, "unauthorized".to_owned());
    let stale = (StatusCode::CONFLICT, "stale_claim".to_owned());
    let invalid = (
        StatusCode::UNPROCESSABLE_ENTITY,
        "invalid_model_request".to_owned(),
    );
    let good = request("count");
    assert_eq!(
        refused(relay(&t, None, &t.run, &good).await).await,
        unauthorized
    );

    assert_eq!(
        refused(relay(&t, Some(&t.token), &t.run, &good).await).await,
        unauthorized
    );
    assert_eq!(
        refused(relay(&t, Some(&other), &t.run, &good).await).await,
        stale
    );
    assert_eq!(
        refused(relay(&t, Some(&t.claim), &other, &good).await).await,
        stale
    );
    assert_eq!(
        refused(relay(&t, Some(&t.claim), &t.run, &with("model", json!("model-b"))).await).await,
        (StatusCode::FORBIDDEN, "model_not_allowed".to_owned())
    );
    for body in [
        with("base_url", json!("http://127.0.0.1:1")),
        with("stream", json!(false)),
        with("messages", json!([])),
        with("reasoning_effort", json!("loud")),
        with("max_completion_tokens", json!(10_000_000)),
    ] {
        assert_eq!(
            refused(relay(&t, Some(&t.claim), &t.run, &body).await).await,
            invalid
        );
    }
    assert!(chat_requests(&t.h).is_empty());
}

#[tokio::test]
async fn the_gateways_refusals_reach_the_engine_without_the_cores_key() {
    let t = taken("worker_model_gateway").await;
    let limited = relay(&t, Some(&t.claim), &t.run, &request("limited")).await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limited.headers()["retry-after"], "7");
    let long = relay(&t, Some(&t.claim), &t.run, &request("long")).await;
    assert_eq!(long.status(), StatusCode::BAD_REQUEST);
    let body = long.text().await.unwrap();
    assert!(body.contains("maximum context length"), "{body}");
    let denied = relay(&t, Some(&t.claim), &t.run, &request("denied")).await;
    assert_eq!(denied.status(), StatusCode::BAD_GATEWAY);
    assert!(!denied.text().await.unwrap().contains(KEY));
}

#[tokio::test]
async fn the_claim_stops_working_when_the_run_ends() {
    let t = taken("worker_model_ended").await;
    let first = relay(&t, Some(&t.claim), &t.run, &request("count")).await;
    assert_eq!(first.status(), StatusCode::OK);
    first.text().await.unwrap();
    assert_eq!(
        t.node.end(&t.run, &t.claim, ENDED).await,
        StatusCode::NO_CONTENT
    );
    let after = relay(&t, Some(&t.claim), &t.run, &request("count")).await;
    assert_eq!(
        refused(after).await,
        (StatusCode::CONFLICT, "stale_claim".to_owned())
    );
    assert_eq!(chat_requests(&t.h).len(), 1);
}

/// One HTTP request of an engine that names it, as agent-runtime/lina/host.ts sends it.
async fn ask(t: &Taken, id: Uuid, content: &str) -> reqwest::Response {
    asking(t, id, content).send().await.unwrap()
}

fn asking(t: &Taken, id: Uuid, content: &str) -> reqwest::RequestBuilder {
    t.node
        .client
        .post(format!("{}{}", t.node.base, documented_relay(&t.run)))
        .bearer_auth(&t.claim)
        .header("x-lina-request", id.to_string())
        .header("x-lina-request-by", "subagent")
        .json(&request(content))
}

fn report_body(t: &Taken, id: Uuid, model: &str) -> Value {
    json!({
        "claim": t.claim, "request_id": id, "model": model, "subagent": true,
        "input": 120, "output": 30, "cache_read": 0, "cache_write": 0, "prompt_tokens": 120,
        "started_at": 1_700_000_000_000_u64, "duration_ms": 25, "first_token_ms": null,
        "failed": false, "measured": true, "provided": ["input", "output"],
    })
}

async fn send_report(t: &Taken, body: &Value) -> StatusCode {
    t.node
        .client
        .post(format!("{}/runs/{}/usage", t.node.base, t.run))
        .bearer_auth(&t.token)
        .json(body)
        .send()
        .await
        .unwrap()
        .status()
}

async fn report(t: &Taken, id: Uuid, model: &str) -> StatusCode {
    send_report(t, &report_body(t, id, model)).await
}

/// The run's reservations, by request id.
async fn on_the_way(t: &Taken) -> Value {
    let run: Uuid = t.run.parse().unwrap();
    let sql = "SELECT requests FROM goals.runs WHERE run_id = $1";
    t.h.shared(async |tx| Ok(tx.query_one(sql, &[&run]).await?.get(0)))
        .await
}

type Row = (
    Option<Uuid>,
    String,
    bool,
    Option<String>,
    Option<i16>,
    Option<i64>,
);

/// Each row of the run: its request, purpose, whether it failed, its kind, its status and its tokens.
async fn rows(t: &Taken) -> Vec<Row> {
    let run: Uuid = t.run.parse().unwrap();
    let (db, connection) = tokio_postgres::connect(&t.h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let sql =
        "SELECT request_id, purpose, failed, failure, status, (usage ->> 'total_tokens')::bigint
        FROM public.model_calls WHERE run_id = $1 ORDER BY call_id";
    let rows = db.query(sql, &[&run]).await.unwrap();
    let row =
        |r: &tokio_postgres::Row| (r.get(0), r.get(1), r.get(2), r.get(3), r.get(4), r.get(5));
    rows.iter().map(row).collect()
}

async fn stop(t: &Taken) {
    let run = RunId(t.run.parse().unwrap());
    assert!(
        t.h.shared(async |tx| goals::run_cancel(tx, run).await)
            .await
    );
}

async fn seen_going_out(t: &Taken, id: Uuid) {
    eventually("the relay did not note the request", async || {
        (on_the_way(t).await[id.to_string()]["sent"] == true).then_some(())
    })
    .await;
}

async fn settled(t: &Taken, count: usize) -> Vec<Row> {
    eventually("the ended run's requests were not settled", async || {
        let rows = rows(t).await;
        (rows.len() >= count && on_the_way(t).await == json!({})).then_some(rows)
    })
    .await
}

fn cut_off(id: Uuid, status: Option<i16>) -> Row {
    (Some(id), "subagent".into(), true, None, status, None)
}

fn answered(id: Uuid, tokens: Option<i64>) -> Row {
    (Some(id), "subagent".into(), false, None, None, tokens)
}

/// What the owner's usage page shows of the purpose `subagent`.
async fn shown(t: &Taken) -> Value {
    let page = t
        .node
        .client
        .get(format!(
            "{}/api/lina/usage/agents",
            lina_node::base(&t.h.core)
        ))
        .header("x-lina-token", super::server::TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let page: Value = page.json().await.unwrap();
    page["purposes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["purpose"] == "subagent")
        .unwrap()
        .clone()
}

async fn seen_to_end(t: &Taken, id: Uuid) {
    eventually("the relay did not see the answer end", async || {
        (on_the_way(t).await[id.to_string()]["answered"] == true).then_some(())
    })
    .await;
}

#[tokio::test]
async fn a_request_reported_before_a_cancel_keeps_its_one_row() {
    let t = taken("requests_reported").await;
    let id = Uuid::new_v4();
    ask(&t, id, "count").await.text().await.unwrap();
    assert_eq!(on_the_way(&t).await[id.to_string()]["model"], "model-a");
    assert_eq!(report(&t, id, "model-b").await, StatusCode::CONFLICT);
    assert!(rows(&t).await.is_empty());
    assert_eq!(report(&t, id, "model-a").await, StatusCode::NO_CONTENT);
    assert_eq!(on_the_way(&t).await, json!({}));
    stop(&t).await;
    assert_eq!(report(&t, id, "model-a").await, StatusCode::CONFLICT);
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(rows(&t).await, [answered(id, Some(150))]);
}

/// lina#1825: an external agent names none of its requests, and each one still lands in the run's ledger.
/// lina#1825: a tool that routes its models is handed the run's relay, and its call lands in the run's ledger under
/// the goal agent's model.
#[tokio::test]
async fn a_tool_that_routes_its_models_is_counted_in_the_runs_ledger() {
    let h = harness("routed_tool").await;
    let (_, token) = h.join("box").await;
    let bin = h.dir("routed-bin");
    fs::create_dir_all(&bin).unwrap();
    lina_node::install(&bin, "lina-routed-stand-in", ROUTED);
    let _runner = lina_node::Runner::start(&h.dir("routed-node"), &h.core, &token, 1, &bin, &[]);
    let opts = TaskOpts {
        tool: Some("routed-stand-in"),
        ..TaskOpts::default()
    };
    let (_, _, run) = h.queue_one("routed", opts).await;
    let (db, connection) = tokio_postgres::connect(&h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let sql = "SELECT count(*) FROM public.model_calls WHERE run_id = $1 AND model = 'model-a'";
    let counted = eventually("the tool's call was not counted", async || {
        let n: i64 = db.query_one(sql, &[&run.0]).await.unwrap().get(0);
        (n > 0).then_some(n)
    })
    .await;
    assert_eq!(counted, 1);
}

// lina#1827: a run on a tool other than the engine keeps the version line that tool printed when the run started.
#[tokio::test]
async fn a_run_records_the_version_of_the_tool_it_started_on() {
    let h = harness("tool_version").await;
    let (_, token) = h.join("box").await;
    let bin = h.dir("version-bin");
    fs::create_dir_all(&bin).unwrap();
    lina_node::install(&bin, "lina-routed-stand-in", ROUTED);
    let _runner = lina_node::Runner::start(&h.dir("version-node"), &h.core, &token, 1, &bin, &[]);
    let opts = TaskOpts {
        tool: Some("routed-stand-in"),
        ..TaskOpts::default()
    };
    let (_, _, run) = h.queue_one("versioned", opts).await;
    let (db, connection) = tokio_postgres::connect(&h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let sql = "SELECT started_runtime->>'tool_version' FROM goals.runs WHERE run_id = $1 AND started_runtime IS NOT NULL";
    let version = eventually("the run's start was not recorded", async || {
        db.query_opt(sql, &[&run.0])
            .await
            .unwrap()
            .map(|row| row.get::<_, Option<String>>(0))
    })
    .await;
    assert_eq!(version.as_deref(), Some("routed 1"));
}

#[tokio::test]
async fn a_request_that_names_no_id_still_leaves_one_row_of_the_run() {
    let t = taken("requests_unnamed").await;
    let response = relay(&t, Some(&t.claim), &t.run, &request("count")).await;
    let text = response.text().await.unwrap();
    assert!(text.contains("apples"), "{text}");
    stop(&t).await;
    let rows = settled(&t, 1).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].0.is_some() && !rows[0].2, "{rows:?}");
}

/// lina#2038: the relay's own reading is all the core has of a call its caller never reports.
#[tokio::test]
async fn a_request_with_no_report_keeps_the_usage_the_gateway_gave_but_no_count_so_far() {
    let t = taken("requests_counted").await;
    for content in ["counted", "counted half", "counted, no end"] {
        let answer = relay(&t, Some(&t.claim), &t.run, &request(content)).await;
        answer.bytes().await.unwrap();
    }
    stop(&t).await;
    settled(&t, 3).await;
    let run: Uuid = t.run.parse().unwrap();
    let sql = "SELECT failed, usage FROM public.model_calls WHERE run_id = $1
        ORDER BY failed, usage IS NULL";
    let (db, connection) = tokio_postgres::connect(&t.h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let got: Vec<(bool, Option<Value>)> = db
        .query(sql, &[&run])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        got,
        [
            (false, Some(counted())),
            (true, Some(counted())),
            (true, None)
        ]
    );
}

/// lina#2038: a usage that can be stored and not read back would stop the core each time it settles the run.
async fn settles_with_its_count(name: &str, content: &str) {
    let t = taken(name).await;
    let id = Uuid::new_v4();
    let answer = ask(&t, id, content).await;
    assert!(answer.text().await.unwrap().contains("[DONE]"));
    seen_to_end(&t, id).await;
    stop(&t).await;
    eventually("the ended run's request was not settled", async || {
        (!rows(&t).await.is_empty()).then_some(())
    })
    .await;
    assert_eq!(shown(&t).await["today"], 14);
}

#[tokio::test]
async fn a_usage_that_nests_too_deep_to_read_back_settles_with_its_count() {
    settles_with_its_count("requests_counted_deep", "counted too deep").await;
}

#[tokio::test]
async fn a_usage_with_a_key_that_cannot_be_read_back_settles_with_its_count() {
    settles_with_its_count("requests_counted_key", "counted with a number's key").await;
}

/// lina#2038: HTTP lets a gateway answer up to 999, and the ledger holds no status past 599.
#[tokio::test]
async fn a_status_the_ledger_cannot_hold_does_not_keep_the_runs_requests_from_settling() {
    let t = taken("requests_odd_status").await;
    let [odd, whole] = [(); 2].map(|()| Uuid::new_v4());
    ask(&t, odd, "odd status").await.text().await.unwrap();
    ask(&t, whole, "counted").await.text().await.unwrap();
    seen_to_end(&t, whole).await;
    stop(&t).await;
    let rows = settled(&t, 2).await;
    for want in [cut_off(odd, None), answered(whole, Some(14))] {
        assert!(rows.contains(&want), "{want:?} is missing from {rows:?}");
    }
}

#[tokio::test]
async fn a_run_whose_requests_cannot_be_read_does_not_keep_the_next_from_settling() {
    let t = taken("requests_unreadable").await;
    ask(&t, Uuid::new_v4(), "count").await.text().await.unwrap();
    let run: Uuid = t.run.parse().unwrap();
    let sql = "UPDATE goals.runs SET requests = requests ||
        jsonb_build_object('deep', (repeat('[', 200) || repeat(']', 200))::jsonb) WHERE run_id = $1";
    t.h.shared(async |tx| Ok(tx.execute(sql, &[&run]).await?))
        .await;
    stop(&t).await;
    let next = take(t.h, t.node, t.token).await;
    let id = Uuid::new_v4();
    ask(&next, id, "counted").await.text().await.unwrap();
    stop(&next).await;
    assert_eq!(settled(&next, 1).await, [answered(id, Some(14))]);
}

/// lina#2038: a number no sum can cast would fail the usage page for good, and PostgreSQL refuses a NUL with the note
/// it is in.
#[tokio::test]
async fn a_usage_the_ledger_cannot_hold_whole_still_settles_as_answered_and_is_counted() {
    let t = taken("requests_counted_oddly").await;
    for content in ["counted too high", "counted with a NUL"] {
        let answer = ask(&t, Uuid::new_v4(), content).await;
        assert!(answer.text().await.unwrap().contains("[DONE]"));
    }
    stop(&t).await;
    settled(&t, 2).await;
    let parts = shown(&t).await;
    assert_eq!(
        [
            &parts["today"],
            &parts["unmeasured"]["today"],
            &parts["failed"]["today"]
        ],
        [&json!(28), &json!(0), &json!(0)],
        "{parts}"
    );
}

#[tokio::test]
async fn a_reported_request_is_one_row_and_one_count_whether_the_report_or_the_gateways_usage_is_first()
 {
    let mut t = taken("requests_counted_once").await;
    let (open, gate) = mpsc::channel::<()>();
    let mut gate = Some(gate);
    let magpie = Magpie::answering(move |request| {
        if request.body["messages"][0]["content"] != "held" {
            return Reply::Stream(vec!["pears".into()], Some(counted()));
        }
        Reply::GatedRaw(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"pe\"}}]}\n\n".into(),
            gate.take().unwrap(),
            format!(
                "data: {{\"choices\":[],\"usage\":{}}}\n\ndata: [DONE]\n\n",
                counted()
            ),
        )
    });
    t.h.core = {
        drop(t.h.core);
        Core::start(&t.h.db, &magpie)
    };
    t.h.magpie = magpie;
    t.node = t.h.scripted(&t.token);
    let [report_first, usage_first, unreported] = [(); 3].map(|()| Uuid::new_v4());

    let held = ask(&t, report_first, "held").await;
    assert_eq!(
        report(&t, report_first, "model-a").await,
        StatusCode::NO_CONTENT
    );
    open.send(()).unwrap();
    assert!(held.text().await.unwrap().contains("[DONE]"));

    for id in [usage_first, unreported] {
        ask(&t, id, "count").await.text().await.unwrap();
        seen_to_end(&t, id).await;
        assert_eq!(on_the_way(&t).await[id.to_string()]["usage"], counted());
    }
    assert_eq!(
        report(&t, usage_first, "model-a").await,
        StatusCode::NO_CONTENT
    );
    stop(&t).await;
    // The row of the unreported request shows that a settling pass ran.
    let mut got = settled(&t, 3).await;
    let mut want = vec![
        answered(report_first, Some(150)),
        answered(usage_first, Some(150)),
        answered(unreported, Some(14)),
    ];
    got.sort();
    want.sort();
    assert_eq!(got, want);
    let run: Uuid = t.run.parse().unwrap();
    let sql =
        "SELECT t.goal_id FROM goals.runs r JOIN goals.tasks t USING (task_id) WHERE r.run_id = $1";
    let goal =
        t.h.shared(async |tx| Ok(tx.query_one(sql, &[&run]).await?.get(0)))
            .await;
    let receipt = lina_core::serve::goal_receipt(&t.h.store, goals::GoalId(goal))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt["tokens"], 314, "{receipt}");
}

#[tokio::test]
async fn a_cancel_leaves_one_row_for_each_request_that_went_out_and_had_no_report() {
    let t = taken("requests_cut_off").await;
    let [whole, refused, half] = [(); 3].map(|()| Uuid::new_v4());
    ask(&t, whole, "count").await.text().await.unwrap();
    assert_eq!(
        ask(&t, refused, "overloaded").await.status(),
        StatusCode::BAD_GATEWAY
    );
    let open = ask(&t, half, "half").await;
    assert_eq!(open.status(), StatusCode::OK);
    let again = ask(&t, half, "half").await;
    assert_eq!(
        self::refused(again).await,
        (StatusCode::CONFLICT, "request_repeated".to_owned())
    );
    for id in [whole, refused, half] {
        seen_going_out(&t, id).await;
    }
    seen_to_end(&t, whole).await;
    stop(&t).await;
    drop(open);
    for id in [whole, refused, half] {
        assert_eq!(report(&t, id, "model-a").await, StatusCode::CONFLICT);
    }
    let mut got = settled(&t, 3).await;
    let mut want = vec![
        answered(whole, None),
        cut_off(refused, Some(529)),
        cut_off(half, None),
    ];
    got.sort();
    want.sort();
    assert_eq!(got, want);
    let parts = shown(&t).await;
    assert_eq!(
        (&parts["unmeasured"]["today"], &parts["failed"]["today"]),
        (&json!(1), &json!(2)),
        "an answer that ended is not shown as failed: {parts}"
    );
    let late = ask(&t, Uuid::new_v4(), "count").await;
    assert_eq!(
        self::refused(late).await,
        (StatusCode::CONFLICT, "stale_claim".to_owned())
    );
    assert_eq!(chat_requests(&t.h).len(), 3);
    // A second settling of the same request, as after a lost answer of the store, adds nothing.
    let run: Uuid = t.run.parse().unwrap();
    let again =
        json!({whole.to_string(): {"model": "model-a", "by": "subagent", "at": 1, "sent": true}});
    let sql = "UPDATE goals.runs SET requests = requests || $2 WHERE run_id = $1";
    t.h.shared(async |tx| Ok(tx.execute(sql, &[&run, &again]).await?))
        .await;
    assert_eq!(settled(&t, 3).await.len(), 3);
}

#[tokio::test]
async fn a_request_the_gateway_has_but_has_not_answered_is_kept_when_the_run_is_cancelled() {
    let mut t = taken("requests_unanswered").await;
    let (open, gate) = mpsc::channel::<()>();
    let mut gate = Some(gate);
    let magpie = Magpie::answering(move |_| Reply::GatedCalls(vec![], gate.take().unwrap()));
    t.h.core = {
        drop(t.h.core);
        Core::start(&t.h.db, &magpie)
    };
    t.h.magpie = magpie;
    t.node = t.h.scripted(&t.token);
    let id = Uuid::new_v4();
    {
        let asking = ask(&t, id, "count");
        tokio::pin!(asking);
        tokio::select! {
            _ = &mut asking => panic!("the gateway answered"),
            () = seen_going_out(&t, id) => {}
        }
        assert_eq!(chat_requests(&t.h).len(), 1);
        stop(&t).await;
    }
    assert_eq!(settled(&t, 1).await, [cut_off(id, None)]);
    drop(open);
}

#[tokio::test]
async fn a_core_that_restarts_settles_what_went_out_and_leaves_what_nobody_saw_go_out_uncounted() {
    let mut t = taken("requests_restart").await;
    let (went, unseen) = (Uuid::new_v4(), Uuid::new_v4());
    let open = ask(&t, went, "half").await;
    seen_going_out(&t, went).await;
    // As the store stands when a core stops between the reservation and the send.
    let reserved =
        json!({unseen.to_string(): {"model": "model-a", "by": "run", "at": 1, "generation": 1}});
    let run: Uuid = t.run.parse().unwrap();
    let sql = "UPDATE goals.runs SET requests = requests || $2 WHERE run_id = $1";
    t.h.shared(async |tx| Ok(tx.execute(sql, &[&run, &reserved]).await?))
        .await;
    t.h.core = {
        drop(t.h.core);
        Core::start(&t.h.db, &t.h.magpie)
    };
    drop(open);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(rows(&t).await.is_empty(), "the run still runs");
    stop(&t).await;
    let got = eventually("the request that went out has no row", async || {
        Some(rows(&t).await).filter(|rows| !rows.is_empty())
    })
    .await;
    assert_eq!(got, [cut_off(went, None)]);
    assert_eq!(on_the_way(&t).await, reserved);
    assert_eq!(chat_requests(&t.h).len(), 1, "nothing is sent again");
}

/// The gateway's own log says what it received. One request is there when the core is killed; the store holds the note
/// of the other back, as a slow or stuck write does.
#[tokio::test]
async fn a_core_killed_around_a_send_counts_what_the_gateway_received_once_and_nothing_else() {
    let mut t = taken("requests_kill").await;
    let (db, connection) = tokio_postgres::connect(&t.h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    db.batch_execute(
        "CREATE FUNCTION goals.test_holds_the_note() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            IF (SELECT count(*) FROM jsonb_each(NEW.requests) AS e WHERE e.value ? 'sent')
                > (SELECT count(*) FROM jsonb_each(OLD.requests) AS e WHERE e.value ? 'sent')
            THEN PERFORM pg_advisory_xact_lock(1502); END IF;
            RETURN NEW; END $$;
        CREATE TRIGGER test_holds_the_note BEFORE UPDATE OF requests ON goals.runs
            FOR EACH ROW EXECUTE FUNCTION goals.test_holds_the_note()",
    )
    .await
    .unwrap();
    let received = |t: &Taken| -> Vec<String> {
        let asked = chat_requests(&t.h);
        asked
            .iter()
            .map(|r| {
                r.body["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    };
    let asked = [(Uuid::new_v4(), "half"), (Uuid::new_v4(), "count")];
    let open = ask(&t, asked[0].0, asked[0].1).await;
    db.execute("SELECT pg_advisory_lock(1502)", &[])
        .await
        .unwrap();
    let waiting = tokio::spawn(asking(&t, asked[1].0, asked[1].1).send());
    let held = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND objid = 1502 AND NOT granted";
    eventually("the note is not held back", async || {
        let held: i64 = db.query_one(held, &[]).await.unwrap().get(0);
        (held == 1).then_some(())
    })
    .await;
    // Long enough for a body that does not wait for its note to arrive.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(on_the_way(&t).await[asked[1].0.to_string()]["sent"].is_null());
    let pid = t.h.core.pid().to_string();
    let killed = std::process::Command::new("kill")
        .args(["-KILL", &pid])
        .status();
    assert!(killed.unwrap().success());
    db.execute("SELECT pg_advisory_unlock(1502)", &[])
        .await
        .unwrap();
    t.h.core = Core::start(&t.h.db, &t.h.magpie);
    drop((open, waiting));
    let got = received(&t);
    stop(&t).await;
    let want: Vec<Row> = asked
        .iter()
        .filter(|(_, content)| got.iter().any(|c| c == content))
        .map(|(id, _)| cut_off(*id, None))
        .collect();
    eventually("a request the gateway received has no row", async || {
        (rows(&t).await == want).then_some(())
    })
    .await;
    // Settling passes again.
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(rows(&t).await, want);
    assert_eq!(received(&t), got, "nothing is sent again");
    assert_eq!(got, ["half"], "a request left before its note was stored");
}

#[tokio::test]
async fn a_run_that_waits_for_a_limit_keeps_its_requests_for_its_next_claim_to_report() {
    let mut t = taken("requests_limit_wait").await;
    let [id, whole] = [(); 2].map(|()| Uuid::new_v4());
    ask(&t, id, "limited").await.text().await.unwrap();
    seen_going_out(&t, id).await;
    ask(&t, whole, "counted").await.text().await.unwrap();
    seen_to_end(&t, whole).await;
    let run: Uuid = t.run.parse().unwrap();
    let sql = "UPDATE goals.runs SET state = 'queued', claim = NULL, lease_until = NULL WHERE run_id = $1";
    t.h.shared(async |tx| Ok(tx.execute(sql, &[&run]).await?))
        .await;
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert!(rows(&t).await.is_empty());
    let kept = on_the_way(&t).await;
    assert_eq!(kept[id.to_string()]["status"], 429);
    assert_eq!(kept[whole.to_string()]["usage"], counted());
    let next = Uuid::new_v4();
    let sql = "UPDATE goals.runs SET state = 'running', claim = $2, claim_generation = claim_generation + 1,
        lease_until = now() + interval '90 seconds' WHERE run_id = $1";
    t.h.shared(async |tx| Ok(tx.execute(sql, &[&run, &next]).await?))
        .await;
    assert_eq!(report(&t, id, "model-a").await, StatusCode::CONFLICT);
    t.claim = next.to_string();
    for id in [id, id, whole] {
        assert_eq!(report(&t, id, "model-a").await, StatusCode::NO_CONTENT);
    }
    assert_eq!(on_the_way(&t).await, json!({}));
    let want = [id, whole].map(|id| answered(id, Some(150)));
    assert_eq!(rows(&t).await, want);
}

/// Runs `first` and `second` while a connection of its own holds the queue of the store's writers, and lets them go
/// once both wait in it: the two truly contend, and `first` wins.
async fn in_turn<A, B>(
    t: &Taken,
    first: impl Future<Output = A>,
    second: impl Future<Output = B>,
) -> (A, B) {
    let (db, connection) = tokio_postgres::connect(&t.h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let lock = "SELECT pg_advisory_lock(hashtextextended('public.events', 0))";
    db.execute(lock, &[]).await.unwrap();
    let waiting = async |count: i64| {
        let sql = "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted
            AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
            AND pid NOT IN (
                SELECT pid FROM pg_stat_activity
                WHERE query LIKE '%/* dispatch */%' OR query LIKE '%/* activity */%'
            )";
        eventually("the writers do not wait for each other", async || {
            let waits: i64 = db.query_one(sql, &[]).await.unwrap().get(0);
            (waits >= count).then_some(())
        })
        .await;
    };
    let (a, b, ()) = tokio::join!(
        first,
        async {
            waiting(1).await;
            second.await
        },
        async {
            waiting(2).await;
            let unlock = "SELECT pg_advisory_unlock(hashtextextended('public.events', 0))";
            db.execute(unlock, &[]).await.unwrap();
        }
    );
    (a, b)
}

#[tokio::test]
async fn a_report_and_a_cancel_that_contend_leave_one_row_whichever_wins() {
    for report_wins in [true, false] {
        let t = taken(&format!("requests_race_{report_wins}")).await;
        let id = Uuid::new_v4();
        ask(&t, id, "count").await.text().await.unwrap();
        seen_to_end(&t, id).await;
        let want = if report_wins {
            let (status, ()) = in_turn(&t, report(&t, id, "model-a"), stop(&t)).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            answered(id, Some(150))
        } else {
            let ((), status) = in_turn(&t, stop(&t), report(&t, id, "model-a")).await;
            assert_eq!(status, StatusCode::CONFLICT);
            answered(id, None)
        };
        assert_eq!(
            settled(&t, 1).await,
            std::slice::from_ref(&want),
            "{report_wins}"
        );
        assert_eq!(report(&t, id, "model-a").await, StatusCode::CONFLICT);
        // Two more passes of the settling find nothing to write.
        tokio::time::sleep(Duration::from_secs(21)).await;
        assert_eq!(rows(&t).await, [want]);
    }
}

#[tokio::test]
async fn an_end_with_measurements_keeps_them_and_the_request_left_behind_is_one_row() {
    let t = taken("requests_end").await;
    let id = Uuid::new_v4();
    ask(&t, id, "overloaded").await.text().await.unwrap();
    seen_going_out(&t, id).await;
    let end = json!({"claim": t.claim, "cause": "exit", "exit_code": 0, "result": ENDED, "head": null,
        "resources": {"class_key": "cargo test", "peak_anon_mib": 1732, "cpu_secs": 4.25, "wall_secs": 2.5}});
    let url = format!("{}/runs/{}/end", t.node.base, t.run);
    let send = t.node.client.post(url).bearer_auth(&t.token).json(&end);
    assert_eq!(send.send().await.unwrap().status(), StatusCode::NO_CONTENT);
    assert_eq!(settled(&t, 1).await, [cut_off(id, Some(529))]);
    let run: Uuid = t.run.parse().unwrap();
    let sql = "SELECT peak_anon_mib FROM goals.run_usage WHERE run_id = $1";
    let kept: Vec<i32> =
        t.h.shared(async |tx| {
            let rows = tx.query(sql, &[&run]).await?;
            Ok(rows.iter().map(|r| r.get(0)).collect())
        })
        .await;
    assert_eq!(kept, [1732]);
}

#[tokio::test]
async fn a_run_whose_core_stops_again_and_again_still_asks_and_keeps_each_request_nobody_saw_go_out()
 {
    let mut t = taken("requests_restarts").await;
    let run: Uuid = t.run.parse().unwrap();
    let mut reported = Vec::new();
    for turn in 1..=3_usize {
        // As a core leaves the store when it stops before it saw the request go out.
        let left = json!({Uuid::new_v4().to_string(): {"model": "model-a", "by": "run", "at": 1, "generation": turn}});
        let claim = Uuid::new_v4();
        let sql = "UPDATE goals.runs SET requests = requests || $2, claim = $3,
            claim_generation = claim_generation + 1, lease_until = now() + interval '90 seconds' WHERE run_id = $1";
        t.h.shared(async |tx| Ok(tx.execute(sql, &[&run, &left, &claim]).await?))
            .await;
        t.claim = claim.to_string();
        t.h.core = {
            drop(t.h.core);
            Core::start(&t.h.db, &t.h.magpie)
        };
        t.node = t.h.scripted(&t.token);
        let id = Uuid::new_v4();
        ask(&t, id, "count").await.text().await.unwrap();
        assert_eq!(report(&t, id, "model-a").await, StatusCode::NO_CONTENT);
        reported.push(answered(id, Some(150)));
        assert_eq!(on_the_way(&t).await.as_object().unwrap().len(), turn);
    }
    let kept = on_the_way(&t).await;
    stop(&t).await;
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(rows(&t).await, reported);
    assert_eq!(on_the_way(&t).await, kept);
}

#[tokio::test]
async fn an_empty_answer_counts_as_one_a_closing_event_alone_does_not_and_a_report_comes_first() {
    let t = taken("requests_empty").await;
    let [empty, only_done, no_end, reported] = [(); 4].map(|()| Uuid::new_v4());
    for (id, content) in [
        (empty, "empty"),
        (only_done, "only done"),
        (no_end, "no end"),
        (reported, "only done"),
    ] {
        let answer = ask(&t, id, content).await;
        assert_eq!(answer.status(), StatusCode::OK);
        let _ = answer.bytes().await;
        eventually("the relay is not done with the request", async || {
            on_the_way(&t).await[id.to_string()]["ms"]
                .is_u64()
                .then_some(())
        })
        .await;
    }
    let mut failed = report_body(&t, reported, "model-a");
    for (key, value) in [
        ("failed", json!(true)),
        ("failure", json!("unknown")),
        ("measured", json!(false)),
        ("provided", json!([])),
        ("prompt_tokens", json!(null)),
        ("input", json!(0)),
        ("output", json!(0)),
    ] {
        failed[key] = value;
    }
    assert_eq!(send_report(&t, &failed).await, StatusCode::NO_CONTENT);
    stop(&t).await;
    let mut got = settled(&t, 4).await;
    let kind = Some("unknown".to_owned());
    let mut want = vec![
        answered(empty, None),
        cut_off(only_done, None),
        cut_off(no_end, None),
        (Some(reported), "subagent".into(), true, kind, None, None),
    ];
    got.sort();
    want.sort();
    assert_eq!(got, want);
}

#[tokio::test]
async fn a_run_not_yet_started_or_restored_may_not_ask_and_leaves_no_request_nor_row() {
    let t = taken("requests_start_gate").await;
    let run: Uuid = t.run.parse().unwrap();
    let set = async |sql: &str| {
        t.h.shared(async |tx| Ok(tx.execute(sql, &[&run]).await?))
            .await
    };
    // Each returns the id it was refused for.
    let refused_with_nothing = async |why: &str| {
        let id = Uuid::new_v4();
        assert_eq!(
            refused(ask(&t, id, "count").await).await,
            (StatusCode::CONFLICT, "stale_claim".to_owned()),
            "{why}"
        );
        assert_eq!(on_the_way(&t).await, json!({}), "{why}");
        assert!(rows(&t).await.is_empty(), "{why}");
        id
    };
    set("UPDATE goals.runs SET start_accepted = false, started_runtime = NULL, runtime_offer = '{}' WHERE run_id = $1")
        .await;
    let id = refused_with_nothing("a start the core has not accepted").await;
    assert_eq!(report(&t, id, "model-a").await, StatusCode::CONFLICT);
    assert!(rows(&t).await.is_empty());
    set("UPDATE goals.runs SET runtime_offer = NULL WHERE run_id = $1").await;
    set("UPDATE goals.runs SET resume_revision = 1, restored_claim = NULL WHERE run_id = $1").await;
    // The usage report path has no restore gate, on main as with #1442; only asking is gated here.
    refused_with_nothing("a resume the node has not restored").await;
    set("UPDATE goals.runs SET resume_revision = NULL WHERE run_id = $1").await;
    let id = Uuid::new_v4();
    ask(&t, id, "count").await.text().await.unwrap();
    assert_eq!(report(&t, id, "model-a").await, StatusCode::NO_CONTENT);
    assert_eq!(rows(&t).await, [answered(id, Some(150))]);
    assert_eq!(on_the_way(&t).await, json!({}));
}

#[tokio::test]
async fn a_request_a_stop_cut_off_keeps_the_model_its_answer_named_and_none_it_did_not() {
    let t = taken("requests_named").await;
    let [whole, half, other, plain, reported] = [(); 5].map(|()| Uuid::new_v4());
    for (id, content) in [
        (whole, "named"),
        (half, "named half"),
        (other, "named other"),
        (plain, "count"),
        (reported, "named"),
    ] {
        let _ = ask(&t, id, content).await.bytes().await;
        eventually("the relay is not done with the request", async || {
            on_the_way(&t).await[id.to_string()]["ms"]
                .is_u64()
                .then_some(())
        })
        .await;
    }
    let mut body = report_body(&t, reported, "model-a");
    body["response_model"] = json!("model-a-2026-12");
    assert_eq!(send_report(&t, &body).await, StatusCode::NO_CONTENT);
    stop(&t).await;
    settled(&t, 5).await;
    let run: Uuid = t.run.parse().unwrap();
    let sql = "SELECT request_id, failed, response_model, (usage ->> 'total_tokens')::bigint FROM public.model_calls
        WHERE run_id = $1";
    let (db, connection) = tokio_postgres::connect(&t.h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let mut got: Vec<(Uuid, bool, Option<String>, Option<i64>)> = db
        .query(sql, &[&run])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    got.sort();
    let named = Some("model-a-2026-12".to_owned());
    let mut want = vec![
        (whole, false, named.clone(), None),
        (half, true, named.clone(), None),
        (other, false, None, None),
        (plain, false, None, None),
        (reported, false, named, Some(150)),
    ];
    want.sort();
    assert_eq!(got, want);
    assert_eq!(report(&t, whole, "model-a").await, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_stop_while_the_relay_still_streams_settles_the_request_with_what_the_relay_saw() {
    let t = taken("requests_named_live").await;
    let id = Uuid::new_v4();
    let mut held = ask(&t, id, "named held").await;
    assert!(held.chunk().await.unwrap().is_some());
    stop(&t).await;
    // A settling pass comes before the relay's next claim check, which ends the stream.
    let got = settled(&t, 1).await;
    let run: Uuid = t.run.parse().unwrap();
    let (db, connection) = tokio_postgres::connect(&t.h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let sql = "SELECT response_model FROM public.model_calls WHERE run_id = $1";
    let named: Option<String> = db.query_one(sql, &[&run]).await.unwrap().get(0);
    assert_eq!(
        (got, named.as_deref()),
        (vec![cut_off(id, None)], Some("model-a-2026-12"))
    );
    drop(held);
}

#[tokio::test]
async fn an_event_of_any_length_names_the_model_of_a_request_settled_after_a_stop() {
    let t = taken("requests_named_long").await;
    const OLD: usize = 64 * 1024;
    let named = Some("model-a-2026-12");
    let asked = [
        ("one-line", OLD, named),
        ("one-line", OLD + 1, named),
        ("one-line", OLD + 2, named),
        ("one-line", 3 * 1024 * 1024, named),
        ("one-line", OLD + 1, None),
        ("two-line", OLD, named),
        ("two-line", OLD + 1, named),
        ("two-line", 3 * 1024 * 1024, named),
        ("two-line", OLD + 1, None),
        ("halved", OLD + 1, named),
    ]
    .map(|(shape, length, model)| (Uuid::new_v4(), shape, length, model));
    for (id, shape, length, model) in asked {
        let content = format!("{shape} event of {length} {}", model.unwrap_or_default());
        let answer = ask(&t, id, content.trim_end()).await.bytes().await.unwrap();
        assert!(answer.len() > length, "the engine gets the whole event");
        seen_to_end(&t, id).await;
    }
    stop(&t).await;
    settled(&t, asked.len()).await;
    let run: Uuid = t.run.parse().unwrap();
    let (db, connection) = tokio_postgres::connect(&t.h.db.owner_dsn(), tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let sql =
        "SELECT request_id, model, response_model, failed FROM public.model_calls WHERE run_id = $1
        ORDER BY request_id";
    let read = async || -> Vec<(Uuid, String, Option<String>, bool)> {
        let rows = db.query(sql, &[&run]).await.unwrap();
        rows.iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect()
    };
    let mut want = asked.map(|(id, shape, _, model)| {
        let model = model.filter(|_| shape != "halved").map(str::to_owned);
        (id, "model-a".into(), model, false)
    });
    want.sort();
    assert_eq!(read().await, want);
    // Settling passes again.
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(read().await, want);
}
