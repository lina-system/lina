//! Sign-in and refresh of one account run one at a time, and sign-out waits for neither.

use super::*;
use axum::extract::State;
use std::{
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

/// Bounds each wait for a signal. It is shorter than the core's own limit on a token request.
pub(super) async fn soon<T>(signal: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), signal)
        .await
        .expect("the signal arrives in time")
}

/// The provider's token endpoint and the MCP server that takes any access token but the first.
#[derive(Default)]
pub(super) struct Provider {
    /// The body of each token request.
    asked: Mutex<Vec<String>>,
    /// Told of each token request and each revocation.
    pub(super) reached: Notify,
    /// A test that locks this holds back the answer to a token request or a revocation.
    pub(super) held: tokio::sync::Mutex<()>,
    /// The token endpoint answers 503.
    down: AtomicBool,
    /// The `Authorization` of each MCP request.
    used: Mutex<Vec<String>>,
    /// The body of each revocation.
    revoked: Mutex<Vec<String>>,
    /// What a revocation is answered with, if not 200.
    pub(super) revocation_fails: Mutex<Option<StatusCode>>,
    /// What an MCP request is answered with, if not by its token.
    pub(super) server_fails: Mutex<Option<StatusCode>>,
}

impl Provider {
    /// The grant type of each token request.
    fn asked(&self) -> Vec<&'static str> {
        let asked = self.asked.lock().unwrap();
        asked.iter().map(|body| grant_type(body)).collect()
    }

    pub(super) fn last_used(&self) -> String {
        self.used.lock().unwrap().last().unwrap().clone()
    }

    pub(super) fn revoked(&self) -> Vec<String> {
        self.revoked.lock().unwrap().clone()
    }
}

fn grant_type(body: &str) -> &'static str {
    if body.contains("grant_type=authorization_code") {
        "sign-in"
    } else {
        "refresh"
    }
}

async fn token(State(p): State<Arc<Provider>>, body: String) -> axum::response::Response {
    let by = grant_type(&body);
    p.asked.lock().unwrap().push(body);
    p.reached.notify_one();
    let _answering = p.held.lock().await;
    if p.down.load(SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(json!({"access_token":format!("{by}-access"), "refresh_token":format!("{by}-token")}))
        .into_response()
}

async fn revoke(State(p): State<Arc<Provider>>, body: String) -> StatusCode {
    p.revoked.lock().unwrap().push(body);
    p.reached.notify_one();
    let _answering = p.held.lock().await;
    p.revocation_fails.lock().unwrap().unwrap_or(StatusCode::OK)
}

async fn mcp(
    State(p): State<Arc<Provider>>,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> axum::response::Response {
    let used = headers["authorization"].to_str().unwrap().to_owned();
    p.used.lock().unwrap().push(used.clone());
    if let Some(status) = *p.server_fails.lock().unwrap() {
        return status.into_response();
    }
    if used == "Bearer first-access" {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(json!({"jsonrpc":"2.0","id":message["id"],"result":{"used":used}})).into_response()
}

pub(super) struct Account {
    pub(super) home: PathBuf,
    pub(super) rt: McpOAuthRuntime,
    pub(super) record: GrantRecord,
    pub(super) provider: Arc<Provider>,
}

impl Account {
    /// An account that is signed in with a token the MCP server no longer takes.
    pub(super) async fn start() -> Self {
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&home).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let provider = Arc::new(Provider::default());
        let mock = Router::new()
            .route("/token", post(token))
            .route("/revoke", post(revoke))
            .route("/mcp", post(mcp))
            .with_state(provider.clone());
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let url = format!("{base}/mcp");
        let token_endpoint = format!("{base}/token");
        let mail = json!({"url":url, "auth":"oauth", "oauth":{
            "authorization_endpoint":"https://example.org/login",
            "token_endpoint":token_endpoint, "client_id":"mail"
        }});
        fs::write(
            home.join("mcp.json"),
            json!({"mcpServers":{"mail":mail}}).to_string(),
        )
        .unwrap();
        let rt = McpOAuthRuntime::new(home.clone());
        rt.proxy.start().await.unwrap();
        let key = GrantKey::new("alpha", "mail", "default");
        let record = GrantRecord {
            grant_id: rt.store.ensure_grant_id(&key).unwrap(),
            key,
            upstream_url: url,
            token_endpoint: Some(token_endpoint),
            revocation_endpoint: None,
            client_id: Some("mail".into()),
            client_secret: None,
            sign_in: None,
            generation: 1,
            active: true,
            ended: None,
            tokens: TokenPair {
                access_token: "first-access".into(),
                refresh_token: Some("first-token".into()),
                expires_at: None,
            },
        };
        rt.store.commit(&record).unwrap();
        Self {
            home,
            rt,
            record,
            provider,
        }
    }

    pub(super) fn stored(&self) -> GrantRecord {
        self.rt.store.get_by_key(&self.record.key).unwrap().unwrap()
    }

    /// A session's route to the grant that is stored now. It exists only if that grant is also the live one.
    pub(super) async fn route(&self) -> Result<ProxyRouteGrant, String> {
        let stored = self.stored();
        self.rt.proxy.issue_session_route_async(&stored).await
    }

    pub(super) async fn begin_sign_in(&self) -> StartFlowResponse {
        let request = serde_json::from_value(json!({"agent":"alpha","route":"mail"})).unwrap();
        self.rt.relay.start("owner", request).await.unwrap()
    }

    pub(super) fn finish_sign_in(
        &self,
        flow: &StartFlowResponse,
    ) -> JoinHandle<Result<relay::CompleteFlowResponse, relay::RelayError>> {
        let relay = Arc::clone(&self.rt.relay);
        let flow_id = flow.flow_id;
        let query = format!("state={}&code=sample-code", flow.state);
        tokio::spawn(async move {
            let request = CompleteFlowRequest { query };
            relay.complete("owner", flow_id, request).await
        })
    }

    pub(super) fn end(self) {
        fs::remove_dir_all(self.home).unwrap();
    }
}

/// Sends an engine request. With the first access token it makes the proxy refresh.
pub(super) fn ask(route: &ProxyRouteGrant) -> JoinHandle<Value> {
    let request = crate::http_client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(&route.proxy_url)
        .bearer_auth(&route.bearer)
        .json(&json!({"jsonrpc":"2.0","id":7,"method":"ping"}));
    tokio::spawn(async move { request.send().await.unwrap().json().await.unwrap() })
}

#[tokio::test]
async fn a_refresh_waits_for_a_running_sign_in_and_asks_for_nothing() {
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    let flow = a.begin_sign_in().await;
    let answering = a.provider.held.lock().await;
    let signing_in = a.finish_sign_in(&flow);
    soon(a.provider.reached.notified()).await;
    let asking = ask(&route);
    soon(a.rt.proxy.queued.notified()).await;
    drop(answering);
    assert_eq!(soon(signing_in).await.unwrap().unwrap().generation, 2);
    // The new sign-in ends the sessions of the old one, so this request does not go on with the new grant.
    assert_eq!(soon(asking).await.unwrap()["error"]["code"], -32001);
    assert_eq!(a.stored().tokens.access_token, "sign-in-access");
    let reply = soon(ask(&a.route().await.unwrap())).await.unwrap();
    assert!(reply["result"].is_object(), "{reply}");
    assert_eq!(a.provider.last_used(), "Bearer sign-in-access");
    assert_eq!(a.provider.asked(), ["sign-in"]);
    a.end();
}

#[tokio::test]
async fn a_sign_in_waits_for_a_running_refresh_and_replaces_its_grant() {
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    let flow = a.begin_sign_in().await;
    let answering = a.provider.held.lock().await;
    let asking = ask(&route);
    soon(a.provider.reached.notified()).await;
    let signing_in = a.finish_sign_in(&flow);
    soon(a.rt.proxy.queued.notified()).await;
    assert_eq!(a.provider.asked(), ["refresh"]);
    drop(answering);
    assert_eq!(soon(signing_in).await.unwrap().unwrap().generation, 3);
    // The sign-in may end this request at any point, so its answer is left open.
    let _ = soon(asking).await;
    let stored = a.stored();
    assert_eq!(stored.generation, 3);
    assert_eq!(stored.tokens.access_token, "sign-in-access");
    let reply = soon(ask(&a.route().await.unwrap())).await.unwrap();
    assert!(reply["result"].is_object(), "{reply}");
    assert_eq!(a.provider.last_used(), "Bearer sign-in-access");
    assert_eq!(a.provider.asked(), ["refresh", "sign-in"]);
    a.end();
}

#[tokio::test]
async fn sign_out_waits_for_neither_and_the_late_answer_is_discarded() {
    for running in ["refresh", "sign-in"] {
        let a = Account::start().await;
        let route = a.route().await.unwrap();
        let flow = a.begin_sign_in().await;
        let answering = a.provider.held.lock().await;
        let mut asking = None;
        let mut signing_in = None;
        if running == "refresh" {
            asking = Some(ask(&route));
        } else {
            signing_in = Some(a.finish_sign_in(&flow));
        }
        soon(a.provider.reached.notified()).await;
        let signed_out = soon(a.rt.proxy.revoke_grant(a.record.grant_id)).await;
        assert!(signed_out.unwrap(), "{running}");
        let left = a.stored();
        assert!(!left.active && left.tokens.access_token.is_empty());
        drop(answering);
        if let Some(asking) = asking {
            assert_eq!(soon(asking).await.unwrap()["error"]["code"], -32001);
        }
        if let Some(signing_in) = signing_in {
            assert!(soon(signing_in).await.unwrap().is_err());
            let ended = a.rt.relay.status("owner", flow.flow_id).unwrap();
            assert_eq!(ended.status, FlowStatus::Failed);
        }
        assert_eq!(a.provider.asked(), [running]);
        // Only what the check of the old access found may have come in since.
        let mut stored = a.stored();
        stored.ended.as_mut().unwrap().check = None;
        assert!(stored == left, "{running}");
        assert!(a.route().await.is_err(), "{running}");
        a.end();
    }
}

#[tokio::test]
async fn the_check_after_a_sign_out_tries_the_tokens_of_a_late_refresh() {
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    let answering = a.provider.held.lock().await;
    let asking = ask(&route);
    soon(a.provider.reached.notified()).await;
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    drop(answering);
    soon(asking).await.unwrap();
    soon(a.rt.proxy.checked.notified()).await;
    assert_eq!(a.provider.last_used(), "Bearer refresh-access");
    a.end();
}

#[tokio::test]
async fn a_repeated_sign_out_keeps_the_held_tokens_of_a_late_refresh() {
    let mut a = Account::start().await;
    let token_endpoint = a.record.token_endpoint.as_ref().unwrap();
    a.record.revocation_endpoint = Some(token_endpoint.replace("/token", "/revoke"));
    a.rt.store.commit(&a.record).unwrap();
    let route = a.route().await.unwrap();
    let answering = a.provider.held.lock().await;
    let asking = ask(&route);
    soon(a.provider.reached.notified()).await;
    a.rt.store
        .set_write_hook(Some(Box::new(|_| Err(std::io::Error::other("disk full")))));
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.is_err());
    a.rt.store.set_write_hook(None);
    drop(answering);
    soon(asking).await.unwrap();
    // The file still has the tokens from before the refresh.
    assert_eq!(a.stored().tokens.access_token, "first-access");
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    soon(a.rt.proxy.checked.notified()).await;
    assert_eq!(a.provider.last_used(), "Bearer refresh-access");
    let id = a.stored().ended.unwrap().id;
    assert!(soon(crate::services::mcp::revoke(&a.rt, id)).await.is_ok());
    assert!(a.provider.revoked()[0].starts_with("token=refresh-token&"));
    a.end();
}

#[tokio::test]
async fn a_sign_out_ends_a_first_sign_in_that_has_not_ended() {
    for running in [false, true] {
        let a = Account::start().await;
        let file =
            a.rt.store
                .grants_dir()
                .join(format!("{}.json", a.record.grant_id));
        fs::remove_file(file).unwrap();
        let flow = a.begin_sign_in().await;
        assert_eq!(flow.grant_id, a.record.grant_id);
        let answering = a.provider.held.lock().await;
        let mut signing_in = None;
        if running {
            signing_in = Some(a.finish_sign_in(&flow));
            soon(a.provider.reached.notified()).await;
        }
        let signed_out = soon(a.rt.proxy.revoke_grant(a.record.grant_id)).await;
        assert!(signed_out.unwrap());
        drop(answering);
        let signing_in = signing_in.unwrap_or_else(|| a.finish_sign_in(&flow));
        assert!(soon(signing_in).await.unwrap().is_err(), "{running}");
        let ended = a.rt.relay.status("owner", flow.flow_id).unwrap();
        assert_eq!(ended.status, FlowStatus::Failed);
        assert!(!a.stored().active && a.stored().tokens.access_token.is_empty());
        assert!(a.route().await.is_err(), "{running}");

        let again = a.begin_sign_in().await;
        assert_eq!(
            soon(a.finish_sign_in(&again))
                .await
                .unwrap()
                .unwrap()
                .generation,
            2
        );
        assert!(a.route().await.is_ok());
        a.end();
    }
}

#[tokio::test]
async fn a_sign_out_that_cannot_be_written_still_ends_a_begun_sign_in() {
    let a = Account::start().await;
    let grant_id = a.record.grant_id;
    a.route().await.unwrap();
    for (signed_out, generation) in [(1, 3), (2, 6)] {
        let begun = a.begin_sign_in().await;
        a.rt.store
            .set_write_hook(Some(Box::new(|_| Err(std::io::Error::other("disk full")))));
        for _ in 0..signed_out {
            assert!(a.rt.proxy.revoke_grant(grant_id).await.is_err());
        }
        a.rt.store.set_write_hook(None);
        assert!(a.route().await.is_err());
        let refused = soon(a.finish_sign_in(&begun)).await.unwrap().unwrap_err();
        assert_eq!(refused.code, "account_conflict");
        assert!(a.route().await.is_err());

        // A sign-in that begins after the sign-out works, however often that failed.
        let again = a.begin_sign_in().await;
        let completed = soon(a.finish_sign_in(&again)).await.unwrap().unwrap();
        assert_eq!(completed.generation, generation);
        assert!(a.route().await.is_ok());
    }

    // The same when the file is ahead of memory.
    let mut ahead = a.stored();
    ahead.generation = 10;
    a.rt.store.commit(&ahead).unwrap();
    let begun = a.begin_sign_in().await;
    a.rt.store
        .set_write_hook(Some(Box::new(|_| Err(std::io::Error::other("disk full")))));
    assert!(a.rt.proxy.revoke_grant(grant_id).await.is_err());
    a.rt.store.set_write_hook(None);
    let refused = soon(a.finish_sign_in(&begun)).await.unwrap().unwrap_err();
    assert_eq!(refused.code, "account_conflict");

    // A sign-in that is already with the provider is refused when its answer comes.
    let running = a.begin_sign_in().await;
    let asked = a.provider.asked().len();
    let answering = a.provider.held.lock().await;
    let signing_in = a.finish_sign_in(&running);
    while a.provider.asked().len() == asked {
        soon(a.provider.reached.notified()).await;
    }
    a.rt.store
        .set_write_hook(Some(Box::new(|_| Err(std::io::Error::other("disk full")))));
    assert!(a.rt.proxy.revoke_grant(grant_id).await.is_err());
    a.rt.store.set_write_hook(None);
    drop(answering);
    let refused = soon(signing_in).await.unwrap().unwrap_err();
    assert_eq!(refused.code, "grant_commit_failed");
    assert!(a.route().await.is_err());

    let again = a.begin_sign_in().await;
    let completed = soon(a.finish_sign_in(&again)).await.unwrap().unwrap();
    assert_eq!(completed.generation, 13);
    assert_eq!(a.provider.asked(), ["sign-in"; 4]);
    a.end();
}

#[tokio::test]
async fn a_refresh_leaves_a_begun_sign_in_valid_but_a_sign_in_or_sign_out_ends_it() {
    let a = Account::start().await;
    let first = a.begin_sign_in().await;
    let second = a.begin_sign_in().await;
    let route = a.route().await.unwrap();
    let reply = soon(ask(&route)).await.unwrap();
    assert!(reply["result"].is_object(), "{reply}");
    let completed = soon(a.finish_sign_in(&first)).await.unwrap().unwrap();
    assert_eq!(completed.generation, 3);
    let third = a.begin_sign_in().await;
    let refused = soon(a.finish_sign_in(&second)).await.unwrap().unwrap_err();
    assert_eq!(refused.code, "account_conflict");
    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
    let refused = soon(a.finish_sign_in(&third)).await.unwrap().unwrap_err();
    assert_eq!(refused.code, "account_conflict");
    assert_eq!(a.provider.asked(), ["refresh", "sign-in"]);
    assert!(!a.stored().active);
    a.end();
}

#[tokio::test]
async fn a_failed_sign_in_says_why() {
    for (case, code) in [
        ("declined", "declined"),
        ("removed before", "connection_changed"),
        ("removed during", "connection_changed"),
        ("signed out before", "account_changed"),
        ("signed out during", "account_changed"),
        ("no token", "exchange_failed"),
        ("disk full", "not_saved"),
        ("unreadable", "not_saved"),
    ] {
        let a = Account::start().await;
        let config = a.home.join("mcp.json");
        let remove = || fs::write(&config, json!({"mcpServers":{}}).to_string()).unwrap();
        if case == "no token" {
            let file = fs::read_to_string(&config).unwrap();
            fs::write(&config, file.replace("/token", "/nowhere")).unwrap();
        }
        let flow = a.begin_sign_in().await;
        match case {
            "removed before" => remove(),
            "signed out before" => {
                assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
            }
            "disk full" => {
                a.rt.store
                    .set_write_hook(Some(Box::new(|_| Err(std::io::Error::other("disk full")))));
            }
            "unreadable" => {
                let file = format!("{}.json", a.record.grant_id);
                fs::write(a.rt.store.grants_dir().join(file), "{").unwrap();
            }
            _ => {}
        }
        if case == "declined" {
            let query = format!("state={}&error=access_denied", flow.state);
            let declined = CompleteFlowRequest { query };
            let refused = a.rt.relay.complete("owner", flow.flow_id, declined).await;
            assert_eq!(refused.unwrap_err().code, "oauth_error");
        } else {
            let answering = a.provider.held.lock().await;
            let signing_in = a.finish_sign_in(&flow);
            if case.ends_with("during") {
                soon(a.provider.reached.notified()).await;
                if case == "removed during" {
                    remove();
                } else {
                    assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
                }
            }
            drop(answering);
            assert!(soon(signing_in).await.unwrap().is_err(), "{case}");
        }
        let status = json!(a.rt.relay.status("owner", flow.flow_id).unwrap());
        assert_eq!(status["status"], "failed", "{case}");
        assert_eq!(status["error_code"], code, "{case}");
        a.end();
    }
}

#[tokio::test]
async fn a_refresh_is_not_sent_while_its_grant_cannot_be_stored() {
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    let file =
        a.rt.store
            .grants_dir()
            .join(format!("{}.json", a.record.grant_id));
    let before = fs::read(&file).unwrap();
    a.rt.store
        .set_write_hook(Some(Box::new(|_| Err(std::io::Error::other("disk full")))));
    let reply = soon(ask(&route)).await.unwrap();
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["error"]["code"], -32002);
    assert!(a.provider.asked().is_empty());
    assert!(fs::read(&file).unwrap() == before);

    a.rt.store.set_write_hook(None);
    let reply = soon(ask(&route)).await.unwrap();
    assert!(reply["result"].is_object(), "{reply}");
    assert_eq!(a.provider.asked(), ["refresh"]);
    assert_eq!(a.stored().tokens.access_token, "refresh-access");
    a.end();
}

#[tokio::test]
async fn a_request_that_waits_during_an_outage_shares_it_unless_a_sign_out_ended_its_session() {
    for (signed_out, code) in [(false, -32002), (true, -32001)] {
        let a = Account::start().await;
        a.provider.down.store(true, SeqCst);
        let route = a.route().await.unwrap();
        let answering = a.provider.held.lock().await;
        let first = ask(&route);
        soon(a.provider.reached.notified()).await;
        let waiting = ask(&route);
        soon(a.rt.proxy.queued.notified()).await;
        if signed_out {
            assert!(a.rt.proxy.revoke_grant(a.record.grant_id).await.unwrap());
        }
        drop(answering);
        for asking in [first, waiting] {
            let reply = soon(asking).await.unwrap();
            assert_eq!(reply["error"]["code"], code, "{signed_out}: {reply}");
        }
        assert_eq!(a.provider.asked(), ["refresh"], "{signed_out}");
        if signed_out {
            // The check that follows a sign-out writes into the folder that ends here.
            soon(a.rt.proxy.checked.notified()).await;
        }
        a.end();
    }
}

#[tokio::test]
async fn a_refresh_works_from_the_grant_that_is_stored_when_its_turn_comes() {
    // The same generation with another refresh token: that token is sent.
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    let mut changed = a.record.clone();
    changed.tokens.refresh_token = Some("changed-token".into());
    a.rt.store.commit(&changed).unwrap();
    let reply = soon(ask(&route)).await.unwrap();
    assert!(reply["result"].is_object(), "{reply}");
    let sent = a.provider.asked.lock().unwrap().concat();
    assert!(sent.contains("refresh_token=changed-token"));
    a.end();

    // A newer generation: it is used as it is, and its token stays hidden from the engine.
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    let mut newer = a.record.clone();
    newer.generation = 5;
    newer.tokens.access_token = "newer-access".into();
    a.rt.store.commit(&newer).unwrap();
    let reply = soon(ask(&route)).await.unwrap();
    assert!(reply["result"].is_object(), "{reply}");
    assert!(!reply.to_string().contains("newer-access"));
    assert_eq!(a.provider.last_used(), "Bearer newer-access");
    assert!(a.provider.asked().is_empty());
    a.end();

    // Signed out in the store: nothing is sent.
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    assert!(a.rt.store.revoke(a.record.grant_id).unwrap());
    let reply = soon(ask(&route)).await.unwrap();
    assert_eq!(reply["error"]["code"], -32001);
    assert!(a.provider.asked().is_empty());
    a.end();
}

/// Sends an engine request on a connection that the test can close.
async fn ask_on_connection(a: &Account, route: &ProxyRouteGrant) -> TcpStream {
    let address = a.rt.proxy.bound_addr().unwrap();
    let mut engine = TcpStream::connect(address).await.unwrap();
    let body = r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#;
    let request = format!(
        "POST /mcp/{} HTTP/1.1\r\nhost: {address}\r\nauthorization: Bearer {}\r\n\
         content-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        a.record.grant_id,
        route.bearer,
        body.len()
    );
    engine.write_all(request.as_bytes()).await.unwrap();
    engine
}

/// Ends the request without an answer. The proxy closes the connection once it has dropped the request.
async fn hang_up(mut engine: TcpStream) {
    engine.shutdown().await.unwrap();
    let mut answer = Vec::new();
    soon(engine.read_to_end(&mut answer)).await.unwrap();
    assert!(answer.is_empty());
}

#[tokio::test]
async fn a_request_that_is_gone_before_its_turn_asks_for_nothing() {
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    let (id, key) = (a.record.grant_id, &a.record.key);
    let running = a.rt.proxy.begin_sign_in(id, key, 1).await.unwrap();
    let engine = ask_on_connection(&a, &route).await;
    soon(a.rt.proxy.queued.notified()).await;
    hang_up(engine).await;
    // Turns come in order, so this one would come after a refresh that still waits.
    let next = a.rt.proxy.begin_sign_in(id, key, 1);
    let (next, ()) = tokio::join!(soon(next), async { drop(running) });
    next.unwrap();
    assert!(a.provider.asked().is_empty());
    a.end();
}

#[tokio::test]
async fn a_refresh_is_stored_after_the_request_that_needed_it_is_gone() {
    let a = Account::start().await;
    let route = a.route().await.unwrap();
    let answering = a.provider.held.lock().await;
    let engine = ask_on_connection(&a, &route).await;
    soon(a.provider.reached.notified()).await;
    hang_up(engine).await;
    drop(answering);

    // The next request waits for that refresh and needs none of its own.
    let reply = soon(ask(&route)).await.unwrap();
    assert!(reply["result"].is_object(), "{reply}");
    assert_eq!(a.provider.asked(), ["refresh"]);
    let stored = a.stored();
    assert_eq!(stored.generation, 2);
    assert_eq!(stored.tokens.access_token, "refresh-access");
    assert_eq!(
        stored.tokens.refresh_token.as_deref(),
        Some("refresh-token")
    );
    a.end();
}
