use super::*;
use axum::extract::State;
use std::{path::PathBuf, time::Duration};

struct Provider {
    home: PathBuf,
    rt: McpOAuthRuntime,
    record: GrantRecord,
    calls: Arc<Calls>,
}

async fn refresh(State(c): State<Arc<Calls>>) -> axum::response::Response {
    match c.refresh.fetch_add(1, SeqCst) {
        0 => Json(json!({"access_token":"renewed-value","expires_in":30})).into_response(),
        1 => StatusCode::BAD_REQUEST.into_response(),
        _ => Json(json!({"access_token":"expired-value","expires_in":0})).into_response(),
    }
}

/// Down for the first refresh, back for the second, and refusing the third.
async fn recovering(State(c): State<Arc<Calls>>) -> axum::response::Response {
    match c.refresh.fetch_add(1, SeqCst) {
        0 => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        1 => Json(json!({"access_token":"renewed-value","expires_in":3600})).into_response(),
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// Holds the first refresh until the test releases it.
async fn held(State(c): State<Arc<Calls>>) -> axum::response::Response {
    if c.refresh.fetch_add(1, SeqCst) == 0 {
        c.started.notify_one();
        c.release.notified().await;
    }
    Json(json!({"access_token":"renewed-value","expires_in":3600})).into_response()
}

async fn list(
    State(c): State<Arc<Calls>>,
    headers: HeaderMap,
    Json(req): Json<Value>,
) -> axum::response::Response {
    // The check of the old access after a sign-out.
    if req["method"] == "server/discover" {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    c.calls.fetch_add(1, SeqCst);
    if req["method"] != "resources/list" || req["params"]["cursor"] != "saved-position" {
        return StatusCode::BAD_REQUEST.into_response();
    }
    if req["id"] == 5 && headers["authorization"] == "Bearer initial-value" {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if req["id"] == 4 {
        let ready = stream::once(async {
            Event::default().json_data(json!({"method":"notifications/progress"}))
        });
        let result = stream::once(async move {
            c.release.notified().await;
            Event::default()
                .json_data(json!({"id":4,"result":{"resources":[],"nextCursor":"stream-position"}}))
        });
        return Sse::new(ready.chain(result)).into_response();
    }
    if req["id"] == 3 {
        c.started.notify_one();
        c.release.notified().await;
    } else if headers["authorization"] != "Bearer renewed-value" || req["id"] == 2 {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(json!({"jsonrpc":"2.0","id":req["id"],"result":{"resources":[],"nextCursor":"new-position"}})).into_response()
}

impl Provider {
    async fn start() -> Self {
        Self::with_token_endpoint(post(refresh)).await
    }

    async fn with_token_endpoint(token: axum::routing::MethodRouter<Arc<Calls>>) -> Self {
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&home).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(Calls::default());
        let mock = Router::new()
            .route("/token", token)
            .route("/recovering", post(recovering))
            .route("/held", post(held))
            .route("/mcp", post(list))
            .with_state(calls.clone());
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let rt = McpOAuthRuntime::new(home.clone());
        rt.proxy.start().await.unwrap();
        let url = format!("{base}/mcp");
        fs::write(
            home.join("mcp.json"),
            json!({"mcpServers":{"library":{"url":url,"auth":"oauth"}}}).to_string(),
        )
        .unwrap();
        let key = GrantKey::new("alpha", "library", "default");
        let record = GrantRecord {
            grant_id: rt.store.ensure_grant_id(&key).unwrap(),
            key,
            upstream_url: url,
            token_endpoint: Some(format!("{base}/token")),
            revocation_endpoint: None,
            client_id: None,
            client_secret: None,
            sign_in: None,
            generation: 1,
            active: true,
            ended: None,
            tokens: TokenPair {
                access_token: "initial-value".into(),
                refresh_token: Some("renewal-value".into()),
                expires_at: None,
            },
        };
        Self {
            home,
            rt,
            record,
            calls,
        }
    }

    async fn route(&self) -> proxy::ProxyRouteGrant {
        self.rt
            .proxy
            .issue_session_route_async(&self.record)
            .await
            .unwrap()
    }
}

fn read(route: &proxy::ProxyRouteGrant, id: u64) -> reqwest::RequestBuilder {
    crate::http_client::builder().no_proxy().timeout(Duration::from_secs(10)).build().unwrap()
        .post(&route.proxy_url).bearer_auth(&route.bearer)
        .json(&json!({"jsonrpc":"2.0","id":id,"method":"resources/list","params":{"cursor":"saved-position"}}))
}

/// The JSON-RPC error code a read ends with; None when it succeeds.
async fn code(route: &proxy::ProxyRouteGrant) -> Option<i64> {
    let reply = read(route, 1).send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    reply.json::<Value>().await.unwrap()["error"]["code"].as_i64()
}

fn reply(status: &str, body: &str) -> String {
    let length = body.len();
    format!("HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}")
}

/// A token endpoint that answers each refresh with the next of these raw replies and closes the connection.
async fn answering(replies: [String; 2]) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    tokio::spawn(async move {
        for reply in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut asked = Vec::new();
            // The refresh token is the last field of the form.
            while !asked.ends_with(b"refresh_token=renewal-value") {
                assert!(socket.read_buf(&mut asked).await.unwrap() > 0);
            }
            socket.write_all(reply.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });
    url
}

#[tokio::test]
async fn renew_before_reading_and_preserve_the_provider_outcome() {
    let mut p = Provider::start().await;
    p.record.tokens.expires_at =
        Some(chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp() + 30);
    p.rt.store.commit(&p.record).unwrap();
    let route = p.route().await;
    let (a, b) = tokio::join!(read(&route, 1).send(), read(&route, 2).send());
    assert_eq!(p.calls.refresh.load(SeqCst), 1);
    assert_eq!(p.calls.calls.load(SeqCst), 2);
    assert_eq!(
        a.unwrap().json::<Value>().await.unwrap()["result"]["nextCursor"],
        "new-position"
    );
    assert_eq!(b.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
    let (next, other) = tokio::join!(read(&route, 1).send(), read(&route, 1).send());
    assert_eq!(p.calls.refresh.load(SeqCst), 1);
    for response in [next, other] {
        assert_eq!(
            response.unwrap().json::<Value>().await.unwrap()["result"]["nextCursor"],
            "new-position"
        );
    }
    assert_eq!(p.calls.calls.load(SeqCst), 4);
    p.record.tokens.expires_at = Some(0);
    for generation in [3, 4] {
        p.record.generation = generation;
        p.rt.proxy
            .publish(p.record.clone(), generation - 1)
            .await
            .unwrap();
        let replacement = p.route().await;
        let refused = read(&replacement, 1)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(refused["error"]["code"], -32001);
        assert!(refused.get("result").is_none());
        // The refusal ended the sign-in, so the next request asks nobody.
        let ended = read(&replacement, 1).send().await.unwrap();
        assert_eq!(ended.status(), StatusCode::FORBIDDEN);
        assert_eq!(p.calls.calls.load(SeqCst), 4);
        let saved = p.rt.store.get_by_key(&p.record.key).unwrap().unwrap();
        assert_eq!(saved.generation, generation);
        assert!(saved.tokens == p.record.tokens);
    }
    assert_eq!(p.calls.refresh.load(SeqCst), 3);
    fs::remove_dir_all(p.home).unwrap();
}

/// The token endpoint fails once with `answer`, or never answers, and works again after that.
async fn outage(answer: Option<StatusCode>, expires_in: i64) {
    let token = post(move |State(c): State<Arc<Calls>>| async move {
        if c.refresh.fetch_add(1, SeqCst) > 0 {
            return Json(json!({"access_token":"renewed-value","expires_in":3600})).into_response();
        }
        c.started.notify_one();
        match answer {
            Some(status) => status.into_response(),
            None => std::future::pending().await,
        }
    });
    let now = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now()).timestamp();
    let mut p = Provider::with_token_endpoint(token).await;
    p.record.tokens.expires_at = Some(now + expires_in);
    p.rt.store.commit(&p.record).unwrap();
    let route = p.route().await;

    let first = tokio::spawn(read(&route, 1).timeout(Duration::from_secs(60)).send());
    tokio::time::timeout(Duration::from_secs(5), p.calls.started.notified())
        .await
        .unwrap();
    if answer.is_none() {
        // Past the token client's own time limit, but not past the caller's.
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
    }
    let first = first.await.unwrap().unwrap();
    let asked = p.calls.calls.load(SeqCst);

    let second = read(&route, 1).send().await.unwrap();
    assert_eq!(second.status(), StatusCode::OK, "the later request");
    assert_eq!(
        second.json::<Value>().await.unwrap()["result"]["nextCursor"],
        "new-position"
    );
    assert_eq!(p.calls.refresh.load(SeqCst), 2);
    if expires_in > 0 {
        // The server's own answer to the token that has not expired yet.
        assert_eq!(first.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(asked, 1);
    } else {
        let reply = first.json::<Value>().await.unwrap();
        assert_eq!(reply["error"]["code"], -32002);
        assert_eq!(asked, 0);
    }
    fs::remove_dir_all(p.home).unwrap();
}

#[tokio::test]
async fn a_refresh_answered_503_keeps_the_sign_in() {
    outage(Some(StatusCode::SERVICE_UNAVAILABLE), 0).await;
}

#[tokio::test]
async fn a_refresh_answered_502_keeps_the_sign_in() {
    outage(Some(StatusCode::BAD_GATEWAY), 0).await;
}

#[tokio::test]
async fn a_refresh_answered_429_keeps_the_sign_in() {
    outage(Some(StatusCode::TOO_MANY_REQUESTS), 0).await;
}

#[tokio::test]
async fn a_refresh_answered_408_keeps_the_sign_in() {
    outage(Some(StatusCode::REQUEST_TIMEOUT), 0).await;
}

#[tokio::test]
async fn a_refresh_that_times_out_keeps_the_sign_in() {
    outage(None, 0).await;
}

#[tokio::test]
async fn a_failed_refresh_ahead_of_the_expiry_keeps_the_sign_in() {
    outage(Some(StatusCode::SERVICE_UNAVAILABLE), 30).await;
}

#[tokio::test]
async fn an_invalid_grant_ends_the_sign_in() {
    for status in [StatusCode::BAD_REQUEST, StatusCode::SERVICE_UNAVAILABLE] {
        let token = post(move |State(c): State<Arc<Calls>>| async move {
            c.refresh.fetch_add(1, SeqCst);
            (status, Json(json!({"error":"invalid_grant"})))
        });
        let mut p = Provider::with_token_endpoint(token).await;
        p.record.tokens.expires_at = Some(0);
        p.rt.store.commit(&p.record).unwrap();
        let route = p.route().await;

        let refused = read(&route, 1).send().await.unwrap();
        assert_eq!(
            refused.json::<Value>().await.unwrap()["error"]["code"],
            -32001
        );
        let ended = read(&route, 1).send().await.unwrap();
        assert_eq!(ended.status(), StatusCode::FORBIDDEN);
        assert_eq!(p.calls.refresh.load(SeqCst), 1);
        assert_eq!(p.calls.calls.load(SeqCst), 0);
        fs::remove_dir_all(p.home).unwrap();
    }
}

#[tokio::test]
async fn a_refusal_cut_short_ends_the_sign_in() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut p = Provider::start().await;
    p.record.token_endpoint = Some(format!("http://{}/token", listener.local_addr().unwrap()));
    p.record.tokens.expires_at = Some(0);
    p.rt.store.commit(&p.record).unwrap();
    let route = p.route().await;
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 4096]).await;
            let refusal =
                "HTTP/1.1 400 Bad Request\r\nContent-Length: 99\r\nConnection: close\r\n\r\n{";
            let _ = socket.write_all(refusal.as_bytes()).await;
            let _ = socket.shutdown().await;
            // Closing with unread input would reset the connection and could take the answer with it.
            let _ = socket.read_to_end(&mut Vec::new()).await;
        }
    });

    let refused = read(&route, 1).send().await.unwrap();
    assert_eq!(
        refused.json::<Value>().await.unwrap()["error"]["code"],
        -32001
    );
    let ended = read(&route, 1).send().await.unwrap();
    assert_eq!(ended.status(), StatusCode::FORBIDDEN);
    assert_eq!(p.calls.calls.load(SeqCst), 0);
    fs::remove_dir_all(p.home).unwrap();
}

#[tokio::test]
async fn a_caller_that_leaves_during_a_refresh_does_not_lose_the_new_tokens() {
    async fn replaces_its_token(State(c): State<Arc<Calls>>) -> axum::response::Response {
        // The refresh token works once, whether or not its answer arrives.
        if c.refresh.fetch_add(1, SeqCst) > 0 {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid_grant"})),
            )
                .into_response();
        }
        c.started.notify_one();
        c.release.notified().await;
        Json(json!({
            "access_token":"renewed-value","refresh_token":"next-renewal-value","expires_in":3600
        }))
        .into_response()
    }
    let mut p = Provider::with_token_endpoint(post(replaces_its_token)).await;
    p.record.tokens.expires_at = Some(0);
    p.rt.store.commit(&p.record).unwrap();
    let route = p.route().await;

    let stopped = tokio::spawn(read(&route, 1).send());
    tokio::time::timeout(Duration::from_secs(5), p.calls.started.notified())
        .await
        .unwrap();
    stopped.abort();
    assert!(stopped.await.unwrap_err().is_cancelled());
    // One more round trip, so the proxy has seen the first connection close.
    let unknown = proxy::ProxyRouteGrant {
        proxy_url: route.proxy_url.clone(),
        bearer: "unknown".into(),
        masks: Arc::clone(&route.masks),
    };
    let turned_away = read(&unknown, 1).send().await.unwrap();
    assert_eq!(turned_away.status(), StatusCode::FORBIDDEN);
    p.calls.release.notify_one();

    let next = read(&route, 1).send().await.unwrap();
    assert_eq!(
        next.json::<Value>().await.unwrap()["result"]["nextCursor"],
        "new-position"
    );
    assert_eq!(p.calls.refresh.load(SeqCst), 1);
    let saved = p.rt.store.get_by_key(&p.record.key).unwrap().unwrap();
    assert_eq!(saved.generation, 2);
    assert_eq!(
        saved.tokens.refresh_token.as_deref(),
        Some("next-renewal-value")
    );
    fs::remove_dir_all(p.home).unwrap();
}

#[tokio::test]
async fn an_unreachable_provider_keeps_the_grant_and_a_refusal_ends_it() {
    let mut p = Provider::start().await;
    p.record.tokens.expires_at = Some(0);

    // Nothing listens on this port any more, so the request never reaches a provider.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let provider = p
        .record
        .token_endpoint
        .replace(format!("http://{address}/token"));
    p.rt.store.commit(&p.record).unwrap();
    let route = p.route().await;
    for _ in 0..2 {
        assert_eq!(code(&route).await, Some(-32002));
    }

    // The same session reads again once the provider is back, without a new sign-in.
    p.record.token_endpoint = provider.map(|url| url.replace("/token", "/recovering"));
    p.record.generation = 2;
    p.rt.proxy.publish(p.record.clone(), 1).await.unwrap();
    let route = p.route().await;
    assert_eq!(code(&route).await, Some(-32002));
    assert_eq!(code(&route).await, None);
    assert_eq!(p.calls.refresh.load(SeqCst), 2);

    p.record.generation = 4;
    p.rt.proxy.publish(p.record.clone(), 3).await.unwrap();
    let route = p.route().await;
    assert_eq!(code(&route).await, Some(-32001));
    assert_eq!(
        read(&route, 1).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(p.calls.refresh.load(SeqCst), 3);
    fs::remove_dir_all(p.home).unwrap();
}

#[tokio::test]
async fn only_a_reply_that_refuses_ends_the_grant() {
    let mut p = Provider::start().await;
    p.record.tokens.expires_at = Some(0);
    let cut = "HTTP/1.1 200 OK\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{\"access";
    let refusal = r#"{"error":"invalid_grant"}"#;
    for (first, ends) in [
        (cut.to_owned(), false),
        (reply("200 OK", "<p>Down for maintenance</p>"), false),
        (reply("200 OK", r#"{"status":"maintenance"}"#), false),
        (reply("403 Forbidden", "<p>Blocked</p>"), false),
        (reply("503 Service Unavailable", refusal), true),
        (reply("403 Forbidden", refusal), true),
        (reply("200 OK", r#"{"error":"bad_refresh_token"}"#), true),
    ] {
        let renewed = reply(
            "200 OK",
            r#"{"access_token":"renewed-value","expires_in":3600}"#,
        );
        p.record.token_endpoint = Some(answering([first.clone(), renewed]).await);
        let saved = p.rt.store.get_by_key(&p.record.key).unwrap();
        let previous = saved.map_or(0, |saved| saved.generation);
        p.record.generation = previous + 1;
        p.rt.proxy
            .publish(p.record.clone(), previous)
            .await
            .unwrap();
        let route = p.route().await;
        let expected = if ends { -32001 } else { -32002 };
        assert_eq!(code(&route).await, Some(expected), "{first}");
        if ends {
            let next = read(&route, 1).send().await.unwrap();
            assert_eq!(next.status(), StatusCode::FORBIDDEN, "{first}");
        } else {
            assert_eq!(code(&route).await, None, "{first}");
        }
        assert_eq!(p.rt.proxy.stands(p.record.grant_id).await, !ends, "{first}");
    }
    fs::remove_dir_all(p.home).unwrap();
}

#[tokio::test]
async fn a_server_switched_off_during_a_refresh_keeps_its_sign_in() {
    let mut p = Provider::start().await;
    p.record.tokens.expires_at = Some(0);
    p.record.token_endpoint = p
        .record
        .token_endpoint
        .map(|url| url.replace("/token", "/held"));
    p.rt.store.commit(&p.record).unwrap();
    let route = p.route().await;
    let config = p.home.join("mcp.json");
    let on = fs::read_to_string(&config).unwrap();
    let mut off: Value = serde_json::from_str(&on).unwrap();
    off["mcpServers"]["library"]["disabled"] = json!(true);
    let switched = async {
        tokio::time::timeout(Duration::from_secs(5), p.calls.started.notified())
            .await
            .unwrap();
        fs::write(&config, off.to_string()).unwrap();
        p.calls.release.notify_one();
    };
    let (first, ()) = tokio::join!(code(&route), switched);
    assert_eq!(first, Some(-32002));
    fs::write(&config, on).unwrap();
    assert_eq!(code(&route).await, None);
    assert_eq!(p.calls.refresh.load(SeqCst), 2);
    fs::remove_dir_all(p.home).unwrap();
}

#[tokio::test]
async fn only_the_same_login_can_finish_pending_reads_after_a_grant_change() {
    enum Change {
        Refresh,
        SignIn,
        Account,
        Revoke,
    }
    for change in [
        Change::Refresh,
        Change::SignIn,
        Change::Account,
        Change::Revoke,
    ] {
        let mut p = Provider::start().await;
        p.rt.store.commit(&p.record).unwrap();
        let route = p.route().await;
        let mut streaming = read(&route, 4).send().await.unwrap();
        let progress = streaming.chunk().await.unwrap().unwrap();
        assert!(
            std::str::from_utf8(&progress)
                .unwrap()
                .contains("notifications/progress")
        );
        let pending = tokio::spawn(read(&route, 3).send());
        tokio::time::timeout(Duration::from_secs(5), p.calls.started.notified())
            .await
            .unwrap();
        match change {
            Change::Refresh => {
                let renewal = read(&route, 5).send().await.unwrap();
                assert_eq!(renewal.status(), StatusCode::OK);
                assert_eq!(p.calls.refresh.load(SeqCst), 1);
            }
            Change::Revoke => {
                assert!(p.rt.proxy.revoke_grant(p.record.grant_id).await.unwrap());
            }
            Change::Account => {
                let config = json!({"mcpServers":{"library":{
                    "url":p.record.upstream_url,"auth":"oauth","account":"another"
                }}});
                fs::write(p.home.join("mcp.json"), config.to_string()).unwrap();
            }
            Change::SignIn => {
                p.record.generation += 1;
                p.record.tokens.access_token = "replacement-value".into();
                p.rt.proxy.publish(p.record, 1).await.unwrap();
            }
        }
        p.calls.release.notify_waiters();
        let reply = pending
            .await
            .unwrap()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        if matches!(change, Change::Refresh) {
            let stream = streaming.text().await;
            assert_eq!(
                reply["result"]["nextCursor"],
                "new-position",
                "stream completed: {}",
                stream.is_ok()
            );
            assert!(stream.unwrap().contains("stream-position"));
            fs::remove_dir_all(p.home).unwrap();
            continue;
        }
        assert!(reply.get("result").is_none());
        assert_eq!(reply["error"]["code"], -32001);
        assert_eq!(
            read(&route, 1).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let interrupted = streaming.bytes().await.unwrap_err();
        assert!(!interrupted.is_timeout());
        assert_eq!(p.calls.refresh.load(SeqCst), 0);
        assert_eq!(p.calls.calls.load(SeqCst), 2);
        fs::remove_dir_all(p.home).unwrap();
    }
}
