use reqwest::StatusCode;
use serde_json::{Value, json};

use super::magpie::{Magpie, Reply};
use super::server::{Core, KEY};
use super::{Harness, Scratch, TaskOpts, env, lina_node};

const ENDED: &str = "result: done\nstands: It is shipped.\nnext: Nothing.\n";

async fn harness(name: &str) -> Harness {
    let (db, store, _) = env(name).await;
    db.lina_core(&["agent", "set", "alpha", "--model", "model-a"]);
    let magpie =
        Magpie::answering(
            |request| match request.body["messages"][0]["content"].as_str() {
                Some("limited") => Reply::Limited(7),
                Some("long") => Reply::Status(
                    400,
                    json!({"error": {"message": "maximum context length exceeded"}}).to_string(),
                ),
                Some("denied") => Reply::Status(
                    401,
                    json!({"error": {"message": format!("bad key {KEY}")}}).to_string(),
                ),
                _ => Reply::Stream(vec!["pears ".into(), "apples".into()], None),
            },
        );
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
    let opts = TaskOpts {
        tool: Some("lina-engine"),
        ..TaskOpts::default()
    };
    h.queue_one("ship", opts).await;
    let response = node
        .client
        .post(format!("{}/poll", node.base))
        .bearer_auth(&token)
        .json(&json!({"room": 1, "tools": ["lina-engine"], "claims": [], "facts": super::facts()}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let answer: Value = response.json().await.unwrap();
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

/// The relay at the path docs/api/platform-node.yaml gives the operation nodeModelChat, so every test below asks the
/// endpoint as documented, through the core's own router.
fn documented_relay(run: &str) -> String {
    let spec: Value =
        serde_norway::from_str(include_str!("../../../../docs/api/platform-node.yaml")).unwrap();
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
