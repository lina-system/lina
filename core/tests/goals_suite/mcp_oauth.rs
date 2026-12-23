use crate::{
    api_req, db_init,
    magpie::Magpie,
    server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN, owner_args},
    tmp_dir,
};
use axum::{Json, Router, http::StatusCode, routing::post};
use reqwest::Method;
use serde_json::{Value, json};
use std::fs;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn owner_completes_a_remote_sign_in_once() {
    let db = db_init("mcp_relay", &["alpha"]);
    db.lina_core(&["agent", "set", "alpha", "--mcp-servers", "mail"]);
    let dir = tmp_dir("mcp_relay");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let metadata = json!({"authorization_endpoint":"https://example.org/login","token_endpoint":format!("{base}/token"),"registration_endpoint":format!("{base}/register")});
    let exchanges = Arc::new(AtomicUsize::new(0));
    let count = exchanges.clone();
    let mock = Router::new()
        .route(
            "/metadata",
            axum::routing::get(move || async move { Json(metadata) }),
        )
        .route(
            "/register",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body["redirect_uris"][0], "http://127.0.0.1:43123/callback");
                Json(json!({"client_id":"mail"}))
            }),
        )
        .route(
            "/token",
            post(move |body: String| async move {
                assert!(body.contains("code_verifier="));
                match count.fetch_add(1, Ordering::SeqCst) {
                    0 => assert!(body.contains("code=sample-code")),
                    1 => assert!(body.contains("code=browser-sample")),
                    _ => panic!("unexpected extra exchange"),
                }
                Json(json!({"access_token":"sample-access","refresh_token":"sample-refresh"}))
            }),
        );
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    fs::write(dir.join("mcp.json"),json!({"mcpServers":{"mail":{"url":format!("{base}/mcp"),"auth":"oauth","oauth":{"metadata_url":format!("{base}/metadata")}}}}).to_string()).unwrap();
    let magpie = Magpie::start(vec![]);
    let mut args = owner_args(&dir);
    let app = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../apps");
    let browser = std::env::var("LINA_TEST_OAUTH_PORT")
        .ok()
        .map(|port| port.parse::<u16>().unwrap());
    if browser.is_some() {
        args.extend(["--app".into(), app.join("dist").to_str().unwrap().into()]);
    }
    let core = Core::launch(
        &db,
        &magpie,
        &[("LINA_HOME", dir.to_str().unwrap())],
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let request = |method, path: &str, from| api_req(method, &core, path, Some(TOKEN), Some(from));
    let owner = |path: &str| request(Method::POST, path, OWNER_ADDRESS);
    let start = "/oauth/flows";
    let key = json!({"agent":"alpha","route":"mail"});
    assert_eq!(
        request(Method::POST, start, OTHER_ADDRESS)
            .json(&key)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    let begin = || owner(start).json(&key).send();
    let flow = begin()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let path = format!("{start}/{}", flow["flow_id"].as_str().unwrap());
    let complete = format!("{path}/complete");
    let state = flow["state"].as_str().unwrap();
    assert!(flow["authorize_url"].as_str().unwrap().contains(state));
    let query = format!("state={state}&code=sample-code");
    for invalid in [
        json!({"query":"code=sample-code"}),
        json!({"query":query,"host":"example.org"}),
        json!({"query":"state=other&code=sample-code"}),
    ] {
        assert_eq!(
            owner(&complete)
                .json(&invalid)
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
    }
    for expected in [200, 409] {
        assert_eq!(
            owner(&complete)
                .json(&json!({"query":query}))
                .send()
                .await
                .unwrap()
                .status(),
            expected
        );
    }
    let status = request(Method::GET, &path, OWNER_ADDRESS)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(status["status"], "completed");
    assert_eq!(
        owner(&format!("{path}/cancel"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let second = begin().await.unwrap().json::<Value>().await.unwrap();
    let cancel = format!("{start}/{}/cancel", second["flow_id"].as_str().unwrap());
    assert_eq!(
        owner(&cancel)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["status"],
        "cancelled"
    );
    if let Some(port) = browser {
        let origin = core.agents.strip_suffix("/api/lina/agents").unwrap();
        let response = lina_core::http_client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(90))
            .build()
            .unwrap()
            .post(format!("http://127.0.0.1:{port}/"))
            .json(&json!({"origin":origin,"owner":OWNER_ADDRESS,"token":TOKEN}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }
    assert_eq!(
        exchanges.load(Ordering::SeqCst),
        if browser.is_some() { 2 } else { 1 }
    );
    let shown = format!("{status} {:?}", core.stderr());
    for secret in [
        "sample-code",
        "browser-sample",
        "sample-access",
        "sample-refresh",
    ] {
        assert!(!shown.contains(secret));
    }
}

#[tokio::test]
async fn only_the_initiating_device_can_confirm_a_lost_cancellation_reply() {
    let db = db_init("mcp_cancel", &["alpha"]);
    db.lina_core(&["agent", "set", "alpha", "--mcp-servers", "mail"]);
    let dir = tmp_dir("mcp_cancel");
    let provider = json!({
        "client_id": "mail",
        "authorization_endpoint": "https://example.org/login",
        "token_endpoint": "http://127.0.0.1/token"
    });
    let mail = json!({"url":"http://127.0.0.1/mcp", "auth":"oauth", "oauth":provider});
    fs::write(
        dir.join("mcp.json"),
        json!({"mcpServers":{"mail":mail}}).to_string(),
    )
    .unwrap();
    let mut args = owner_args(&dir);
    *args.iter_mut().find(|s| s.as_str() == "phone").unwrap() = "phone,stranger".into();
    let magpie = Magpie::start(vec![]);
    let core = Core::launch(
        &db,
        &magpie,
        &[("LINA_HOME", dir.to_str().unwrap())],
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let post = |path: &str, from| api_req(Method::POST, &core, path, Some(TOKEN), Some(from));
    for reply_lost in [false, true] {
        let flow = post("/oauth/flows", OWNER_ADDRESS)
            .json(&json!({"agent":"alpha", "route":"mail"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let id = flow["flow_id"].as_str().unwrap();
        let path = format!("/oauth/flows/{id}/cancel");
        if reply_lost {
            let lost = post(&path, OWNER_ADDRESS).send().await.unwrap();
            assert_eq!(lost.status(), StatusCode::OK);
            drop(lost);
        }
        let other = post(&path, OTHER_ADDRESS).send().await.unwrap();
        assert_eq!(other.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            other.json::<Value>().await.unwrap()["error"]["code"],
            "owner_mismatch"
        );
        let retry = post(&path, OWNER_ADDRESS).send().await.unwrap();
        assert_eq!(retry.status(), StatusCode::OK, "reply_lost={reply_lost}");
        assert_eq!(
            retry.json::<Value>().await.unwrap(),
            json!({"flow_id":id, "status":"cancelled"})
        );
    }
}
