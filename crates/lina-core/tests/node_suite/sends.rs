//! The core's answer to a node's outbound gate about a send that is not listed for a run (lina#619).

use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use super::lina_node;
use super::{Harness, LEASE, TaskOpts};

async fn ask(
    h: &Harness,
    token: &str,
    run: &str,
    claim: &str,
    body: &Value,
) -> (StatusCode, Value) {
    let resp = reqwest::Client::new()
        .post(format!(
            "{}/api/lina/node/runs/{run}/sends",
            lina_node::base(&h.core)
        ))
        .bearer_auth(token)
        .header("x-lina-claim", claim)
        .json(body)
        .send()
        .await
        .unwrap();
    (resp.status(), resp.json().await.unwrap_or(Value::Null))
}

async fn decisions(h: &Harness) -> Vec<(String, String, Value)> {
    h.shared(async |tx| {
        Ok(tx
            .query(
                "SELECT kind, what, evidence FROM permissions.decisions ORDER BY decision_id",
                &[],
            )
            .await?
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect())
    })
    .await
}

#[tokio::test]
async fn an_unlisted_send_is_refused_with_a_decision_row_and_only_under_the_claim_that_holds_the_run()
 {
    let h = Harness::with_args("sends_refused", &["--lease", LEASE]).await;
    let (_, token) = h.join("box").await;
    h.queue_one("ship", TaskOpts::default()).await;
    let given = h.scripted(&token).poll(1, &[]).await;
    let (run, claim) = (
        given["run"]["run"].as_str().unwrap(),
        given["run"]["claim"].as_str().unwrap(),
    );
    assert!(given["run"]["outbound"]["hosts"].is_array());
    let send = json!({"host": "https://other.example.com:443", "size": 1234});

    let (status, body) = ask(&h, &token, run, &Uuid::new_v4().to_string(), &send).await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::CONFLICT, &json!("stale_claim"))
    );
    let (status, _) = ask(&h, "not-a-token", run, claim, &send).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, body) = ask(
        &h,
        &token,
        run,
        claim,
        &json!({"host": "other.example.com", "size": 1}),
    )
    .await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid_host"))
    );
    assert_eq!(decisions(&h).await, []);

    let (status, body) = ask(&h, &token, run, claim, &send).await;
    assert_eq!(
        (status, &body["answer"]),
        (StatusCode::OK, &json!("refuse"))
    );
    assert!(body["reason"].as_str().is_some_and(|r| !r.is_empty()));
    let (status, body) = ask(
        &h,
        &token,
        run,
        claim,
        &json!({"host": "http://other.example.com:8080", "size": null}),
    )
    .await;
    assert_eq!(
        (status, &body["answer"]),
        (StatusCode::OK, &json!("refuse"))
    );
    assert_eq!(
        decisions(&h).await,
        [
            (
                "refused".to_owned(),
                format!("a send from run {run} to https://other.example.com:443"),
                json!({"run": run, "host": "https://other.example.com:443", "size": 1234})
            ),
            (
                "refused".to_owned(),
                format!("a send from run {run} to http://other.example.com:8080"),
                json!({"run": run, "host": "http://other.example.com:8080", "size": null})
            ),
        ]
    );
}
