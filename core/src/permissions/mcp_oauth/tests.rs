use super::*;
use crate::wire::servers::read_for_agent;
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode, header::ACCEPT_ENCODING},
    response::{IntoResponse, Sse, sse::Event},
    routing::post,
};
use futures_util::{StreamExt, stream};
use serde_json::{Value, json};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering::SeqCst},
};
use tokio::sync::{Barrier, Notify};

#[derive(Default)]
struct Calls {
    calls: AtomicUsize,
    refresh: AtomicUsize,
    started: Notify,
    release: Notify,
}
#[tokio::test]
async fn engine_routes_and_refresh_lifetime() {
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&home).unwrap();
    let calls = Arc::new(Calls::default());
    let c = calls.clone();
    let t = calls.clone();
    let pair = Arc::new(Barrier::new(2));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mock = Router::new()
        .route(
            "/mcp",
            post(move |headers: HeaderMap, Json(request): Json<Value>| {
                let c = c.clone();
                let pair = pair.clone();
                async move {
                    if !headers.get_all(ACCEPT_ENCODING).iter().eq(["identity"]) {
                        return StatusCode::NOT_ACCEPTABLE.into_response();
                    }
                    // The check of the old access after a sign-out.
                    if request["method"] == "server/discover" {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    if request["method"] == "initialize" {
                        let values = |name: &str| {
                            headers
                                .get_all(name)
                                .iter()
                                .map(|v| v.to_str().unwrap())
                                .collect::<Vec<_>>()
                        };
                        return Json(json!({
                            "version": values("mcp-protocol-version"),
                            "type": values("content-type"),
                            "accept": values("accept"),
                            "tenant": values("x-tenant"),
                            "authorized": values("authorization") == ["Bearer first-access"]
                        }))
                        .into_response();
                    }
                    if request["method"] == "tools/list" {
                        return ([("content-encoding", "gzip")], "unexpected encoding")
                            .into_response();
                    }
                    if request["method"] == "tools/call" {
                        let events = stream::once(async {
                            json!({
                                "jsonrpc": "2.0", "method": "notifications/progress",
                                "params": {"progressToken": 7, "progress": 1}
                            })
                        })
                        .chain(stream::once(async {
                            tokio::time::sleep(std::time::Duration::from_secs(61)).await;
                            json!({"jsonrpc":"2.0","id":7,"result":{"content":[]}})
                        }))
                        .map(|value| Event::default().json_data(value));
                        return Sse::new(events).into_response();
                    }
                    let n = c.calls.fetch_add(1, SeqCst);
                    if n < 2 {
                        pair.wait().await;
                    }
                    if headers["authorization"] == "Bearer next-access" && n < 4 {
                        return Json(json!({"result":"next-access"})).into_response();
                    }
                    StatusCode::UNAUTHORIZED.into_response()
                }
            }),
        )
        .route(
            "/token",
            post(move || {
                let t = t.clone();
                async move {
                    if t.refresh.fetch_add(1, SeqCst) == 1 {
                        t.started.notify_one();
                        t.release.notified().await;
                    }
                    Json(json!({"access_token":"next-access","refresh_token":"next-refresh"}))
                }
            }),
        );
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let rt = McpOAuthRuntime::new(home.clone());
    rt.proxy.start().await.unwrap();
    let url = format!("{base}/mcp");
    let entry = json!({"url":url,"auth":"oauth","headers":{
        "Accept-Encoding":"br", "Authorization":"ignored", "X-Tenant":"mail",
        "McP-PrOtOcOl-VeRsIoN":"1999-01-01", "CoNtEnT-TyPe":"application/json; charset=utf-8",
        "ACCEPT":"text/plain"
    }});
    let config = home.join("mcp.json");
    fs::write(
        &config,
        json!({"mcpServers":{"my mail":entry,"my_mail":entry}}).to_string(),
    )
    .unwrap();
    let names = ["my mail".to_owned(), "my_mail".to_owned()];
    let mut ids = vec![];
    for name in &names {
        let key = GrantKey::new("alpha", name, "default");
        let grant_id = rt.store.ensure_grant_id(&key).unwrap();
        ids.push(grant_id);
        rt.store
            .commit(&GrantRecord {
                grant_id,
                key,
                upstream_url: url.clone(),
                token_endpoint: Some(format!("{base}/token")),
                revocation_endpoint: None,
                client_id: None,
                client_secret: None,
                sign_in: None,
                generation: 1,
                tokens: TokenPair {
                    access_token: "first-access".into(),
                    refresh_token: Some("first-refresh".into()),
                    expires_at: None,
                },
                active: true,
                ended: None,
            })
            .unwrap();
    }
    let prepared = read_for_agent(&home, "alpha", &names, Some(&rt)).await;
    let wire = serde_json::to_value(&prepared.servers).unwrap();
    assert_eq!(prepared.servers.len(), 2);
    assert!(!wire.to_string().contains("first-") && !wire.to_string().contains(&base));
    let a = wire[0]["url"].as_str().unwrap();
    let b = wire[1]["url"].as_str().unwrap();
    let auth = wire[0]["headers"]["Authorization"].as_str().unwrap();
    assert!(auth.starts_with("Bearer lina_mcp_"));
    let http = crate::http_client::builder()
        .no_proxy()
        .default_headers(HeaderMap::from_iter([(
            ACCEPT_ENCODING,
            "gzip, deflate, br, zstd".parse().unwrap(),
        )]))
        .build()
        .unwrap();
    let request = |url: &str| {
        http.post(url)
            .header("Authorization", auth)
            .json(&json!({"id":7}))
    };
    for bad in [
        request(a).header("Host", "invalid.example"),
        request(b),
        http.post(a).bearer_auth("wrong"),
        request(&format!("{a}/unknown")),
    ] {
        assert_eq!(bad.send().await.unwrap().status(), 403)
    }
    assert_eq!(calls.calls.load(SeqCst), 0);
    for version in [Some("2025-11-25"), None] {
        let mut init = http
            .post(a)
            .header("Authorization", auth)
            .header("Accept", "application/json")
            .header("Accept", "text/event-stream")
            .json(&json!({"id":1,"method":"initialize"}));
        if let Some(value) = version {
            init = init.header("MCP-Protocol-Version", value);
        }
        let received = init.send().await.unwrap().json::<Value>().await.unwrap();
        assert_eq!(
            received,
            json!({
                "version":version.as_slice(), "type":["application/json"],
                "accept":["application/json","text/event-stream"], "tenant":["mail"], "authorized":true
            })
        );
    }
    let (one, two) = tokio::join!(request(a).send(), request(a).send());
    for result in [one, two] {
        let body = result
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(body["result"], crate::permissions::redact::SECRET);
    }
    assert_eq!(calls.refresh.load(SeqCst), 1);
    for (id, generation) in [(ids[0], 2), (ids[1], 1)] {
        assert_eq!(
            rt.store.get_by_id(id).unwrap().unwrap().generation,
            generation
        );
    }
    let view =
        prepared.access["my mail"].card("first-access first-refresh next-access next-refresh");
    assert_eq!(view.matches(crate::permissions::redact::SECRET).count(), 4);

    let encoded = http
        .post(a)
        .header("Authorization", auth)
        .json(&json!({"jsonrpc":"2.0", "id":6, "method":"tools/list"}))
        .send()
        .await
        .unwrap();
    assert_eq!(encoded.status(), StatusCode::BAD_GATEWAY);
    assert!(encoded.bytes().await.unwrap().is_empty());

    let mut long_call = http
        .post(a)
        .header("Authorization", auth)
        .json(&json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {"name": "slow", "_meta": {"progressToken": 7}}
        }))
        .send()
        .await
        .unwrap();
    let progress = long_call.chunk().await.unwrap().unwrap();
    assert!(
        std::str::from_utf8(&progress)
            .unwrap()
            .contains("notifications/progress")
    );
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(62)).await;
    tokio::time::resume();
    assert!(long_call.text().await.unwrap().contains("\"result\""));

    let pending = tokio::spawn(request(a).send());
    tokio::time::timeout(std::time::Duration::from_secs(5), calls.started.notified())
        .await
        .unwrap();
    rt.proxy.revoke_grant(ids[0]).await.unwrap();
    calls.release.notify_one();
    let response = pending.await.unwrap().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"]["code"],
        -32001
    );
    assert_eq!(request(a).send().await.unwrap().status(), 403);
    assert!(!rt.store.get_by_id(ids[0]).unwrap().unwrap().active);
    let other = || {
        http.post(b)
            .header(
                "Authorization",
                wire[1]["headers"]["Authorization"].as_str().unwrap(),
            )
            .json(&json!({"id":8}))
    };
    let rejected = other().send().await.unwrap();
    assert_eq!(rejected.status(), 200);
    assert_eq!(
        rejected.json::<Value>().await.unwrap()["error"]["code"],
        -32001
    );
    assert_eq!(calls.refresh.load(SeqCst), 3);
    fs::write(config, "{}").unwrap();
    assert_eq!(
        http.post(b)
            .header(
                "Authorization",
                wire[1]["headers"]["Authorization"].as_str().unwrap()
            )
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(calls.calls.load(SeqCst), 7);
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn relay_uses_only_current_owner_flows_and_never_reports_provider_secrets() {
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&home).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let reflected = ["old/secret+\"key", "new/secret+\"key", "one-use/code+\"key"]
        .into_iter()
        .flat_map(redact::expand_variants)
        .collect::<Vec<_>>();
    let message = reflected.join(" ");
    let mock = Router::new().route(
        "/token",
        post(move || async move {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({"access_token":"new/secret+\"key","error_description":message})),
            )
        }),
    );
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let rt = McpOAuthRuntime::new(home.clone());
    let url = format!("{base}/mcp");
    let configure = |endpoint: &str| {
        fs::write(home.join("mcp.json"),json!({"mcpServers":{"mail":{"url":url,"auth":"oauth","oauth":{"authorization_endpoint":endpoint,"token_endpoint":format!("{base}/token"),"client_id":"mail"}}}}).to_string()).unwrap()
    };
    let start = || {
        rt.relay.start(
            "owner",
            serde_json::from_value(json!({"agent":"alpha","route":"mail"})).unwrap(),
        )
    };
    configure("http://example.org/login");
    assert!(start().await.is_err());
    configure("https://example.org/login");
    let key = GrantKey::new("alpha", "mail", "default");
    let grant_id = rt.store.ensure_grant_id(&key).unwrap();
    rt.store
        .commit(&GrantRecord {
            grant_id,
            key,
            upstream_url: url.clone(),
            token_endpoint: None,
            revocation_endpoint: None,
            client_id: None,
            client_secret: None,
            sign_in: None,
            generation: 1,
            tokens: TokenPair {
                access_token: "old/secret+\"key".into(),
                refresh_token: None,
                expires_at: None,
            },
            active: true,
            ended: None,
        })
        .unwrap();
    let flow = start().await.unwrap();
    let complete = |owner: &'static str| {
        rt.relay.complete(
            owner,
            flow.flow_id,
            CompleteFlowRequest {
                query: format!("state={}&code=one-use%2Fcode%2B%22key", flow.state),
            },
        )
    };
    assert_eq!(complete("other").await.unwrap_err().status, 403);
    let failed = complete("owner").await.unwrap_err();
    assert_eq!(failed.status, 502);
    let status = rt.relay.status("owner", flow.flow_id).unwrap();
    let shown = format!("{failed:?} {status:?} {:?}", rt.relay.last_diagnostic());
    for variant in reflected {
        assert!(!shown.contains(&variant));
    }
    assert_eq!(complete("owner").await.unwrap_err().status, 409);
    let flow = start().await.unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(601)).await;
    assert_eq!(
        rt.relay
            .complete(
                "owner",
                flow.flow_id,
                CompleteFlowRequest {
                    query: format!("state={}&code=sample", flow.state)
                }
            )
            .await
            .unwrap_err()
            .status,
        410
    );
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn large_tool_arguments_reach_the_server_and_replay_once() {
    use axum::body::{Body, Bytes};
    use sha2::{Digest, Sha256};
    use std::sync::Mutex;
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&home).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let received = Arc::new(Mutex::new(Vec::new()));
    let seen = received.clone();
    let mock = Router::new()
        .route(
            "/mcp",
            post(move |headers: HeaderMap, body: Body| {
                let seen = seen.clone();
                async move {
                    let mut hash = Sha256::new();
                    let mut stream = body.into_data_stream();
                    while let Some(chunk) = stream.next().await {
                        hash.update(chunk.unwrap());
                    }
                    let mut calls = seen.lock().unwrap();
                    calls.push(hash.finalize());
                    if calls.len() == 2 {
                        return StatusCode::UNAUTHORIZED.into_response();
                    }
                    Json(json!({"result":headers["authorization"].to_str().unwrap()}))
                        .into_response()
                }
            }),
        )
        .route(
            "/token",
            post(|| async { Json(json!({"access_token":"renewed-access"})) }),
        );
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let rt = McpOAuthRuntime::new(home.clone());
    rt.proxy.start().await.unwrap();
    let url = format!("{base}/mcp");
    fs::write(
        home.join("mcp.json"),
        json!({"mcpServers":{"mail":{"url":url,"auth":"oauth"}}}).to_string(),
    )
    .unwrap();
    let key = GrantKey::new("alpha", "mail", "default");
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
            access_token: "initial-access".into(),
            refresh_token: Some("sample-refresh".into()),
            expires_at: None,
        },
    };
    rt.store.commit(&record).unwrap();
    let route = rt.proxy.issue_session_route_async(&record).await.unwrap();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let addr = rt.proxy.bound_addr().unwrap();
    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    let grant_id = record.grant_id;
    let head = format!(
        "POST /mcp/{grant_id} HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer invalid\r\nContent-Length: 67108865\r\n\r\n"
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    let mut status = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        BufReader::new(socket).read_line(&mut status),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(status.starts_with("HTTP/1.1 403"));
    assert!(received.lock().unwrap().is_empty());
    let client = crate::http_client::builder().no_proxy().build().unwrap();
    let mut expected = Vec::new();
    for size in [(2 << 20) + 1, (64 << 20) + 1] {
        let mut bytes = br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"inspect","arguments":{"document":""#.to_vec();
        let end = br#""}}}"#;
        bytes.resize(size - end.len(), b'x');
        bytes.extend_from_slice(end);
        let digest = Sha256::digest(&bytes);
        expected.push(digest);
        if size > 64 << 20 {
            expected.push(digest);
        }
        let response = client
            .post(&route.proxy_url)
            .bearer_auth(&route.bearer)
            .header("content-type", "application/json")
            .body(Bytes::from(bytes))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200, "{size} bytes");
        let answer = response.json::<Value>().await.unwrap();
        assert_eq!(
            answer["result"],
            format!("Bearer {}", crate::permissions::redact::SECRET)
        );
        assert_eq!(*received.lock().unwrap(), expected);
    }
    fs::remove_dir_all(home).unwrap();
}

#[tokio::test]
async fn disabling_or_removing_a_server_stops_its_open_route() {
    let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&home).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let mock = Router::new().route("/mcp", post(|| async { Json(json!({"result":{}})) }));
    tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
    let rt = McpOAuthRuntime::new(home.clone());
    rt.proxy.start().await.unwrap();
    let configure = |servers: Value| {
        fs::write(
            home.join("mcp.json"),
            json!({"mcpServers":servers}).to_string(),
        )
        .unwrap();
    };
    let enabled = json!({"mail":{"url":url,"auth":"oauth"}});
    configure(enabled.clone());
    let key = GrantKey::new("alpha", "mail", "default");
    let record = GrantRecord {
        grant_id: rt.store.ensure_grant_id(&key).unwrap(),
        key,
        upstream_url: url.clone(),
        token_endpoint: None,
        revocation_endpoint: None,
        client_id: None,
        client_secret: None,
        sign_in: None,
        generation: 1,
        active: true,
        ended: None,
        tokens: TokenPair {
            access_token: "initial-access".into(),
            refresh_token: None,
            expires_at: None,
        },
    };
    rt.store.commit(&record).unwrap();
    let client = crate::http_client::builder().no_proxy().build().unwrap();
    for stopped in [
        json!({"mail":{"url":url,"auth":"oauth","disabled":true}}),
        json!({}),
    ] {
        let route = rt.proxy.issue_session_route_async(&record).await.unwrap();
        let call = async || {
            client
                .post(&route.proxy_url)
                .bearer_auth(&route.bearer)
                .json(&json!({"jsonrpc":"2.0","id":7,"method":"ping"}))
                .send()
                .await
                .unwrap()
                .status()
        };
        assert_eq!(call().await, 200);
        configure(stopped.clone());
        assert_eq!(call().await, 403, "{stopped}");
        configure(enabled.clone());
        assert_eq!(call().await, 403, "{stopped}, then enabled again");
    }
    fs::remove_dir_all(home).unwrap();
}

#[path = "endings.rs"]
mod endings;
#[path = "renewal.rs"]
mod renewal;
#[path = "revocations.rs"]
mod revocations;
#[path = "turns.rs"]
mod turns;
