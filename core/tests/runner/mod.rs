use serde_json::{Value, json};

pub async fn poll_and_start(poll: reqwest::RequestBuilder, mut request: Value) -> Value {
    request["build"] = json!(lina_core::VERSION);
    let resp = poll
        .try_clone()
        .unwrap()
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let mut answer: Value = resp.json().await.unwrap();
    if let Some(p) = answer.get("prepare").filter(|v| v.is_object()) {
        assert!(answer["run"].is_null());
        let checkout = p["repo"].as_str().map(|_| "a".repeat(40));
        let engine = p["tool"] == "lina-engine";
        let observed = json!({"engine":engine.then_some("test-engine"),"protocol":engine.then_some(1),"node":lina_core::VERSION,"setup":p["setup"],"kit":p["kit"],"checkout":checkout});
        let body = json!({"start":{"run":p["run"],"claim":p["claim"],"observed":observed}});
        let receipt = poll.json(&body).send().await.unwrap();
        assert_eq!(receipt.status(), reqwest::StatusCode::OK);
        answer["run"] = receipt.json::<Value>().await.unwrap()["run"].take();
    }
    answer
}
