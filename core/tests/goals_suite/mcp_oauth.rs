use crate::{
    api_json, api_req, db_init,
    magpie::Magpie,
    open_goal, open_todo, owner,
    server::{Core, KEY, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN, owner_args},
    shared,
    support::Database,
    tmp_dir,
};
use axum::{Json, Router, http::StatusCode, routing::post};
use reqwest::Method;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
    sync::Notify,
    time::timeout,
};

/// Bounds each wait for a signal. It is shorter than the core's own limit on a token request.
const WAIT: Duration = Duration::from_secs(10);
const PUBLIC: &str = "https://core.example.org";
/// Whois names another person's device at this address.
const FOREIGN_ADDRESS: &str = "100.64.0.3";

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

/// What the mock OAuth server was asked: each address registered with it and each token request.
#[derive(Clone, Default)]
struct Provider {
    registered: Arc<Mutex<Vec<Value>>>,
    exchanged: Arc<Mutex<Vec<String>>>,
    /// Told of each token request.
    asked: Arc<Notify>,
    /// A test that locks this holds back the answer to a token request.
    held: Arc<tokio::sync::Mutex<()>>,
    /// The status a registration of an address other than a loopback one gets, 0 to accept it.
    refuses: Arc<AtomicU16>,
    /// Told of each MCP request.
    used: Arc<Notify>,
    /// The body of each revocation.
    revoked: Arc<Mutex<Vec<String>>>,
}

impl Provider {
    /// Serves the mock and writes two servers into `home`: the core registers a client itself for `mail`, and `own`
    /// has a client registered by hand.
    async fn start(home: &Path) -> Self {
        let asked = Self::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let endpoints = json!({
            "authorization_endpoint": "https://example.org/login",
            "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register"),
            "revocation_endpoint": format!("{base}/revoke")
        });
        let mut own = endpoints.clone();
        own["client_id"] = "own".into();
        let (registered, tokens) = (asked.registered.clone(), asked.clone());
        let (refuses, used) = (asked.refuses.clone(), asked.used.clone());
        let revoked = asked.revoked.clone();
        let mock = Router::new()
            .route(
                "/metadata",
                axum::routing::get(move || async move { Json(endpoints) }),
            )
            .route(
                "/register",
                post(move |Json(body): Json<Value>| async move {
                    registered
                        .lock()
                        .unwrap()
                        .push(body["redirect_uris"].clone());
                    let address = body["redirect_uris"][0].as_str().unwrap();
                    let status = match refuses.load(Ordering::SeqCst) {
                        status if status > 0 && !address.starts_with("http://") => status,
                        _ => 200,
                    };
                    (
                        StatusCode::from_u16(status).unwrap(),
                        Json(json!({"client_id":"mail"})),
                    )
                }),
            )
            .route(
                "/token",
                post(move |body: String| async move {
                    tokens.exchanged.lock().unwrap().push(body);
                    tokens.asked.notify_one();
                    let _answering = tokens.held.lock().await;
                    Json(json!({"access_token":"sample-access","refresh_token":"sample-refresh"}))
                }),
            )
            // Takes every revocation and repeats it.
            .route(
                "/revoke",
                post(move |body: String| async move {
                    revoked.lock().unwrap().push(body.clone());
                    body
                }),
            )
            // Refuses every token and repeats it.
            .route(
                "/mcp",
                post(move |headers: axum::http::HeaderMap| async move {
                    used.notify_one();
                    let sent = headers["authorization"].to_str().unwrap().to_owned();
                    (StatusCode::UNAUTHORIZED, sent)
                }),
            );
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let url = format!("{base}/mcp");
        let servers = json!({
            "mail": {"url":url, "auth":"oauth", "oauth":{"metadata_url":format!("{base}/metadata")}},
            "own": {"url":url, "auth":"oauth", "oauth":own}
        });
        fs::write(
            home.join("mcp.json"),
            json!({"mcpServers":servers}).to_string(),
        )
        .unwrap();
        asked
    }

    fn exchanged(&self) -> Vec<String> {
        self.exchanged.lock().unwrap().clone()
    }
}

fn signing_in(name: &str) -> (Database, std::path::PathBuf) {
    let db = db_init(name, &["alpha"]);
    db.lina_core(&["agent", "set", "alpha", "--mcp-servers", "mail,own"]);
    (db, tmp_dir(name))
}

/// A core at [`PUBLIC`] whose owner writes from two devices, `phone` and `stranger`.
fn public_core(db: &Database, magpie: &Magpie, home: &Path) -> Core {
    let mut args = owner_args(home);
    *args.iter_mut().find(|s| s.as_str() == "phone").unwrap() = "phone,stranger".into();
    args.extend(["--public-url".into(), PUBLIC.into()]);
    Core::launch(
        db,
        magpie,
        &[("LINA_HOME", home.to_str().unwrap())],
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    )
}

/// The owner's browser: it follows no redirect, so a test sees the answer to the callback itself.
async fn browser(origin: &str, target: &str, from: &str) -> reqwest::Response {
    lina_core::http_client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .get(format!("{origin}{target}"))
        .header("x-forwarded-for", from)
        .send()
        .await
        .unwrap()
}

async fn refusal(response: reqwest::Response) -> (u16, String) {
    let status = response.status().as_u16();
    let body = response.json::<Value>().await.unwrap();
    (status, body["error"]["code"].as_str().unwrap().to_owned())
}

#[tokio::test]
async fn the_owner_browser_callback_finishes_sign_in_without_a_paste() {
    let (db, dir) = signing_in("mcp_callback");
    let provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    let mut core = public_core(&db, &magpie, &dir);
    let origin = core
        .agents
        .strip_suffix("/api/lina/agents")
        .unwrap()
        .to_owned();
    let call =
        |method, path: String| api_req(method, &core, &path, Some(TOKEN), Some(OWNER_ADDRESS));
    let start = async || {
        call(Method::POST, "/oauth/flows".into())
            .json(&json!({"agent":"alpha","route":"mail"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    let status = async |flow: &Value| {
        let path = format!("/oauth/flows/{}", flow["flow_id"].as_str().unwrap());
        call(Method::GET, path)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    // `iss` is a URL the provider sends unencoded.
    let answer = |flow: &Value, code: &str| {
        let state = flow["state"].as_str().unwrap();
        format!("/oauth/callback?iss=https://example.org&state={state}&code={code}")
    };
    let refused = async |target: &str, from| refusal(browser(&origin, target, from).await).await;

    let flow = start().await;
    assert_eq!(flow["redirect_mode"], "server");
    assert_eq!(status(&flow).await["status"], "pending");
    let target = answer(&flow, "sample-code");
    for (target, from, expected) in [
        (target.as_str(), FOREIGN_ADDRESS, (403, "not_owner_device")),
        (target.as_str(), OTHER_ADDRESS, (403, "owner_mismatch")),
        (
            "/oauth/callback?state=other&code=sample-code",
            OWNER_ADDRESS,
            (404, "unknown_flow"),
        ),
        (
            "/oauth/callback?code=sample-code",
            OWNER_ADDRESS,
            (404, "unknown_flow"),
        ),
    ] {
        let (status, code) = refused(target, from).await;
        assert_eq!((status, code.as_str()), expected, "{from}");
    }
    assert_eq!(status(&flow).await["status"], "pending");
    assert!(provider.exchanged().is_empty());

    let done = browser(&origin, &target, OWNER_ADDRESS).await;
    assert_eq!(done.status(), StatusCode::SEE_OTHER);
    assert_eq!(done.headers()["location"], "/oauth/done");
    assert_eq!(done.headers()["cache-control"], "no-store");
    assert_eq!(done.headers()["referrer-policy"], "no-referrer");
    let page = browser(&origin, "/oauth/done", OWNER_ADDRESS).await;
    assert_eq!(page.status(), StatusCode::OK);
    let finished = status(&flow).await;
    assert_eq!(finished["status"], "completed");
    let exchanged = provider.exchanged();
    assert_eq!(exchanged.len(), 1);
    for sent in [
        "code=sample-code",
        "code_verifier=",
        "redirect_uri=https%3A%2F%2Fcore.example.org%2Foauth%2Fcallback",
    ] {
        assert!(exchanged[0].contains(sent), "{sent}");
    }
    assert_eq!(
        refused(&target, OWNER_ADDRESS).await,
        (409, "flow_already_used".into())
    );

    let cancelled = start().await;
    let path = format!(
        "/oauth/flows/{}/cancel",
        cancelled["flow_id"].as_str().unwrap()
    );
    let reply = call(Method::POST, path).send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(
        refused(&answer(&cancelled, "late-code"), OWNER_ADDRESS).await,
        (409, "flow_cancelled".into())
    );

    let declined = start().await;
    let denial = format!(
        "/oauth/callback?error=access_denied&state={}",
        declined["state"].as_str().unwrap()
    );
    assert_eq!(
        refused(&denial, OWNER_ADDRESS).await,
        (400, "oauth_error".into())
    );
    assert_eq!(status(&declined).await["status"], "failed");
    assert_eq!(provider.exchanged().len(), 1);

    // A browser that cannot reach the core still leaves the address to paste.
    let pasted = start().await;
    let path = format!(
        "/oauth/flows/{}/complete",
        pasted["flow_id"].as_str().unwrap()
    );
    let target = answer(&pasted, "pasted-code");
    let paste = async |query: &str| {
        call(Method::POST, path.clone())
            .json(&json!({"query":query}))
            .send()
            .await
            .unwrap()
    };
    assert_eq!(
        refusal(paste(&format!("{PUBLIC}{target}")).await).await,
        (400, "invalid_callback_query".into())
    );
    let reply = paste(target.split_once('?').unwrap().1).await;
    assert_eq!(reply.status(), StatusCode::OK);

    let shown = format!("{finished} {:?}", core.stop_reading());
    for secret in [
        "sample-code",
        "late-code",
        "pasted-code",
        "sample-access",
        "sample-refresh",
    ] {
        assert!(!shown.contains(secret), "{secret}");
    }
}

/// Sends a request of the owner's page, such as `GET /path`, and closes the page once `reached` is told. Returns when
/// the core has ended that connection, and the request with it.
async fn close_once(reached: &Notify, host: &str, line: &str, body: &str) {
    let request = format!(
        "{line} HTTP/1.1\r\nhost: {host}\r\nx-forwarded-for: {OWNER_ADDRESS}\r\nx-lina-client: web\r\n\
         x-lina-token: {TOKEN}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut page = TcpStream::connect(host).await.unwrap();
    page.write_all(request.as_bytes()).await.unwrap();
    timeout(WAIT, reached.notified())
        .await
        .expect("the request gets that far");
    page.shutdown().await.unwrap();
    let mut answer = Vec::new();
    timeout(WAIT, page.read_to_end(&mut answer))
        .await
        .expect("the core ends a closed page's connection")
        .unwrap();
    assert!(answer.is_empty(), "the closed page got an answer");
}

#[tokio::test]
async fn a_page_closed_during_the_exchange_still_finishes_the_sign_in() {
    let (db, dir) = signing_in("mcp_closed_page");
    let provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    let core = public_core(&db, &magpie, &dir);
    let origin = core.agents.strip_suffix("/api/lina/agents").unwrap();
    let host = origin.strip_prefix("http://").unwrap();
    let call = |method, path: &str| api_req(method, &core, path, Some(TOKEN), Some(OWNER_ADDRESS));
    for pasted in [false, true] {
        let flow = call(Method::POST, "/oauth/flows")
            .json(&json!({"agent":"alpha","route":"mail"}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let path = format!("/oauth/flows/{}", flow["flow_id"].as_str().unwrap());
        let query = format!("state={}&code=sample-code", flow["state"].as_str().unwrap());
        let callback = format!("/oauth/callback?{query}");
        let (line, body) = if pasted {
            let body = json!({"query":query}).to_string();
            (format!("POST /api/lina{path}/complete"), body)
        } else {
            (format!("GET {callback}"), String::new())
        };
        let answering = provider.held.lock().await;
        close_once(&provider.asked, host, &line, &body).await;
        let reloaded = browser(origin, &callback, OWNER_ADDRESS).await;
        assert_eq!(
            refusal(reloaded).await,
            (409, "flow_already_used".into()),
            "{line}"
        );
        drop(answering);
        let ended = timeout(WAIT, async {
            loop {
                let reply = call(Method::GET, &path).send().await.unwrap();
                let status = reply.json::<Value>().await.unwrap()["status"].take();
                if status != "pending" {
                    break status;
                }
            }
        })
        .await
        .expect("the flow ends after its page closed");
        assert_eq!(ended, "completed", "{line}");
    }
    assert_eq!(provider.exchanged().len(), 2);
}

#[tokio::test]
async fn a_connection_is_signed_in_only_at_the_address_its_account_signed_in_to() {
    let (db, dir) = signing_in("mcp_rows");
    db.lina_core(&["agent", "set", "alpha", "--mcp-servers", "exa,mail"]);
    let _provider = Provider::start(&dir).await;
    let config = dir.join("mcp.json");
    let mut file: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    // No turn connects to this built-in search entry, so it is no connection.
    file["mcpServers"]["exa"] = json!({"url":"https://mcp.exa.ai/mcp"});
    fs::write(&config, file.to_string()).unwrap();
    let magpie = Magpie::start(vec![]);
    let core = public_core(&db, &magpie, &dir);
    let call =
        |method, path: &str| api_req(method, &core, path, Some(TOKEN), Some(OWNER_ADDRESS)).send();
    let sign_in = async || {
        let reply = call(Method::GET, "/mcp/connections").await.unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let view = reply.json::<Value>().await.unwrap();
        let rows = view["connections"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{view}");
        assert_eq!(rows[0]["route"], "mail");
        rows[0]["sign_in"].as_str().unwrap().to_owned()
    };
    assert_eq!(sign_in().await, "needed");
    let flow = api_req(
        Method::POST,
        &core,
        "/oauth/flows",
        Some(TOKEN),
        Some(OWNER_ADDRESS),
    )
    .json(&json!({"agent":"alpha","route":"mail"}))
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    let state = flow["state"].as_str().unwrap();
    let origin = core.agents.strip_suffix("/api/lina/agents").unwrap();
    let target = format!("/oauth/callback?state={state}&code=sample-code");
    let done = browser(origin, &target, OWNER_ADDRESS).await;
    assert_eq!(done.status(), StatusCode::SEE_OTHER);
    assert_eq!(sign_in().await, "signed_in");

    let mut moved = file.clone();
    moved["mcpServers"]["mail"]["url"] = json!("https://other.example.org/mcp");
    fs::write(&config, moved.to_string()).unwrap();
    assert_eq!(sign_in().await, "needed");
    fs::write(&config, file.to_string()).unwrap();
    assert_eq!(sign_in().await, "signed_in");

    // A file that cannot be read is an error, not a list of servers nobody defined.
    fs::write(&config, "{").unwrap();
    let reply = call(Method::GET, "/mcp/connections").await.unwrap();
    assert_eq!(refusal(reply).await, (500, "connections_unreadable".into()));
}

#[tokio::test]
async fn each_redirect_mode_registers_its_own_address() {
    let (db, dir) = signing_in("mcp_modes");
    let provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    let core = public_core(&db, &magpie, &dir);
    let server = "https://core.example.org/oauth/callback";
    let [ip, localhost, link] = [
        "http://127.0.0.1:43123/callback",
        "http://localhost:43123/callback",
        "lina://oauth/callback",
    ];
    for (route, asked, mode, address) in [
        ("mail", None, "server", server),
        ("mail", Some("server"), "server", server),
        ("mail", Some("loopback_ip"), "loopback_ip", ip),
        (
            "mail",
            Some("loopback_localhost"),
            "loopback_localhost",
            localhost,
        ),
        ("mail", Some("deep_link"), "deep_link", link),
        ("mail", Some("manual_paste"), "manual_paste", ip),
        ("own", None, "loopback_ip", ip),
        ("own", Some("server"), "server", server),
    ] {
        let mut body = json!({"agent":"alpha","route":route});
        if let Some(asked) = asked {
            body["redirect_mode"] = asked.into();
        }
        let flow = api_req(
            Method::POST,
            &core,
            "/oauth/flows",
            Some(TOKEN),
            Some(OWNER_ADDRESS),
        )
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
        let named = format!("{route} {asked:?}");
        assert_eq!(flow["redirect_mode"], mode, "{named}");
        assert_eq!(flow["redirect_uri"], address, "{named}");
        assert_eq!(
            flow["redirect_candidates"],
            json!([server, ip, localhost, link])
        );
        let link = url::Url::parse(flow["authorize_url"].as_str().unwrap()).unwrap();
        let sent = link.query_pairs().find(|(k, _)| k == "redirect_uri");
        assert_eq!(sent.unwrap().1, address, "{named}");
        let registered = provider.registered.lock().unwrap().pop();
        let expected = (route == "mail").then(|| json!([address]));
        assert_eq!(registered, expected, "{named}");
    }
}

#[tokio::test]
async fn a_provider_that_refuses_the_callback_page_is_told_apart_from_a_wrong_setting() {
    let (db, dir) = signing_in("mcp_refused_page");
    let provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    let core = public_core(&db, &magpie, &dir);
    let start = async |mode: Option<&str>| {
        let mut body = json!({"agent":"alpha","route":"mail"});
        if let Some(mode) = mode {
            body["redirect_mode"] = mode.into();
        }
        let path = "/oauth/flows";
        api_req(Method::POST, &core, path, Some(TOKEN), Some(OWNER_ADDRESS))
            .json(&body)
            .send()
            .await
            .unwrap()
    };
    for (status, code) in [(400, "registration_refused"), (500, "invalid_config")] {
        provider.refuses.store(status, Ordering::SeqCst);
        assert_eq!(refusal(start(None).await).await, (400, code.into()));
    }
    assert_eq!(start(Some("loopback_ip")).await.status(), StatusCode::OK);
}

/// A core in this process, so a test can move its clock. Returns its origin.
async fn core_here(db: &Database, magpie: &Magpie, dir: std::path::PathBuf) -> String {
    let owner = owner_args(&dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let core = lina_core::serve::Core {
        app: None,
        cors: None,
        engine: "unused".into(),
        engine_limit: lina_core::serve::DEFAULT_ENGINE_LIMIT,
        forge: None,
        forge_sync: None,
        goal_driver: false,
        hold: Duration::from_secs(1800),
        large_files: lina_core::large_files::LargeFiles::built_in(dir.join("large-files")),
        lease: Duration::from_secs(90),
        model: lina_core::model::Magpie::new(&magpie.base_url(), KEY).unwrap(),
        owner: lina_core::serve::Owner::new(
            owner[1].clone(),
            vec![owner[3].clone()],
            owner[5].clone(),
        )
        .unwrap()
        .with_local_proxy(owner[7].parse().unwrap()),
        owner_store: lina_core::store::OwnerStore::connect(db.owner_dsn().parse().unwrap(), 2)
            .await
            .unwrap(),
        preview_life: Duration::from_secs(1800),
        public_url: None,
        screen_summaries: None,
        secrets: None,
        spool: None,
        stall: lina_core::goals::STALL,
        store: crate::store(db, 8).await,
        ticket_life: Duration::from_secs(30),
        token: TOKEN.into(),
        tool_limit: Duration::from_secs(60),
        home: dir,
    };
    tokio::spawn(lina_core::serve::serve(listener, core));
    origin
}

async fn start_at(origin: &str, body: Value) -> reqwest::Response {
    lina_core::http_client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{origin}/api/lina/oauth/flows"))
        .header("x-lina-token", TOKEN)
        .header("x-forwarded-for", OWNER_ADDRESS)
        .json(&body)
        .send()
        .await
        .unwrap()
}

/// Starts a sign-in of `alpha` to `mail`, lets it expire and opens the callback the provider sends back too late.
async fn late_callback(origin: &str) -> reqwest::Response {
    let flow = start_at(origin, json!({"agent":"alpha","route":"mail"}))
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(601)).await;
    tokio::time::resume();
    let state = flow["state"].as_str().unwrap();
    let target = format!("/oauth/callback?state={state}&code=sample-code");
    browser(origin, &target, OWNER_ADDRESS).await
}

#[tokio::test]
async fn the_browser_callback_refuses_an_expired_flow() {
    let (db, dir) = signing_in("mcp_expired");
    let provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    let origin = core_here(&db, &magpie, dir).await;
    let no_page = json!({"agent":"alpha","route":"mail","redirect_mode":"server"});
    assert_eq!(
        refusal(start_at(&origin, no_page).await).await,
        (400, "no_public_url".into())
    );
    let late = late_callback(&origin).await;
    assert_eq!(refusal(late).await, (410, "flow_expired".into()));
    assert!(provider.exchanged().is_empty());
}

#[tokio::test]
async fn an_expired_callback_leaves_the_step_waiting() {
    let (db, dir) = signing_in("mcp_expired_wait");
    let _provider = Provider::start(&dir).await;
    let store = crate::store(&db, 2).await;
    let goal = open_goal(&store, "alpha", "Order chairs", None).await;
    let agent = lina_core::store::AgentId::new("alpha");
    let wait = shared(&store, async |tx| {
        let account = Some("default");
        lina_core::goals::connection::wait(tx, goal, &agent, "mail", account, None).await
    })
    .await
    .unwrap()
    .0;
    let magpie = Magpie::start(vec![]);
    let origin = core_here(&db, &magpie, dir).await;
    let late = late_callback(&origin).await;
    // Before the body is read: a sign-in that works is answered with a redirect, which has none.
    assert_eq!(late.status().as_u16(), 410);
    assert_eq!(refusal(late).await, (410, "flow_expired".into()));
    // A guard only: no sign-in ends the wait, so this holds after one that works too.
    let state: String = owner(&db)
        .await
        .query_one("SELECT state FROM goals.todos WHERE todo_id = $1", &[&wait])
        .await
        .unwrap()
        .get(0);
    assert_eq!(state, "open");
}

/// `alpha` and `beta`, each with `servers` on its list.
fn two_agents(name: &str, servers: &str) -> (Database, std::path::PathBuf) {
    let db = db_init(name, &["alpha", "beta"]);
    for agent in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", agent, "--mcp-servers", servers]);
    }
    (db, tmp_dir(name))
}

/// Changes the servers in `mcp.json`.
fn change_servers(home: &Path, change: impl FnOnce(&mut Value)) {
    let path = home.join("mcp.json");
    let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    change(&mut file["mcpServers"]);
    fs::write(path, file.to_string()).unwrap();
}

async fn owner_post(core: &Core, path: &str, body: Value) -> (u16, Value) {
    api_json(core, Method::POST, path, Some(OWNER_ADDRESS), Some(&body)).await
}

async fn owner_get(core: &Core, path: &str) -> (u16, Value) {
    api_json(core, Method::GET, path, Some(OWNER_ADDRESS), None).await
}

async fn begin(core: &Core, agent: &str, route: &str, account: &str) -> Value {
    let key = json!({"agent":agent, "route":route, "account":account});
    let (status, flow) = owner_post(core, "/oauth/flows", key).await;
    assert_eq!(status, 200, "{flow}");
    flow
}

async fn finish(core: &Core, flow: &Value) -> (u16, Value) {
    let path = format!(
        "/oauth/flows/{}/complete",
        flow["flow_id"].as_str().unwrap()
    );
    let query = format!("state={}&code=sample-code", flow["state"].as_str().unwrap());
    owner_post(core, &path, json!({"query":query})).await
}

async fn sign_in(core: &Core, agent: &str, route: &str, account: &str) {
    let flow = begin(core, agent, route, account).await;
    let (status, done) = finish(core, &flow).await;
    assert_eq!(status, 200, "{done}");
}

async fn listing(core: &Core) -> Value {
    let (status, view) = owner_get(core, "/mcp/connections").await;
    assert_eq!(status, 200, "{view}");
    view
}

/// Whether `agent` is signed in to `route`; null when the server is not on its list.
fn signed_in(view: &Value, agent: &str, route: &str) -> Value {
    let rows = view["connections"].as_array().unwrap();
    rows.iter()
        .find(|row| row["agent"] == agent && row["route"] == route)
        .map_or(Value::Null, |row| row["sign_in"].clone())
}

fn agents_of(ended: &Value) -> Vec<&str> {
    let mut agents: Vec<_> = ended
        .as_array()
        .unwrap()
        .iter()
        .map(|one| one["agent"].as_str().unwrap())
        .collect();
    agents.sort_unstable();
    agents
}

/// The answer without what the check of the old access changes, since that ends at a time of its own.
fn unchecked(mut answer: Value) -> Value {
    for one in answer["ended"].as_array_mut().unwrap() {
        let one = one.as_object_mut().unwrap();
        one.remove("check").unwrap();
        one.remove("remaining").unwrap();
    }
    answer
}

const DISCONNECT: &str = "/mcp/connections/disconnect";
const REMOVE: &str = "/mcp/connections/remove";

#[tokio::test]
async fn a_disconnection_ends_every_agent_of_one_account_and_leaves_the_other_account() {
    let (db, dir) = two_agents("mcp_disconnect", "mail,own");
    let _provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    let core = public_core(&db, &magpie, &dir);
    sign_in(&core, "alpha", "mail", "default").await;
    sign_in(&core, "beta", "mail", "default").await;
    sign_in(&core, "alpha", "own", "default").await;
    change_servers(&dir, |servers| servers["mail"]["account"] = json!("work"));
    sign_in(&core, "alpha", "mail", "work").await;

    let unknown = json!({"route":"mail", "account":"wrok"});
    let (status, refused) = owner_post(&core, DISCONNECT, unknown).await;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (404, &json!("unknown_connection"))
    );

    let old = json!({"route":"mail", "account":"default"});
    let (status, done) = owner_post(&core, DISCONNECT, old).await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(agents_of(&done["ended"]), ["alpha", "beta"]);
    for one in done["ended"].as_array().unwrap() {
        assert_eq!(one["id"], done["ended"][0]["id"]);
        assert_eq!(one["account"], "default");
    }
    let view = listing(&core).await;
    assert_eq!(signed_in(&view, "alpha", "mail"), "signed_in");
    assert_eq!(signed_in(&view, "alpha", "own"), "signed_in");
    assert_eq!(agents_of(&view["ended"]), ["alpha", "beta"]);
}

#[tokio::test]
async fn a_repeated_disconnection_ends_a_sign_in_begun_since() {
    let (db, dir) = signing_in("mcp_disconnect_again");
    let provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    let core = public_core(&db, &magpie, &dir);
    sign_in(&core, "alpha", "mail", "default").await;
    let account = json!({"route":"mail", "account":"default"});
    let first = owner_post(&core, DISCONNECT, account.clone()).await;
    assert_eq!(first.0, 200, "{first:?}");
    assert_eq!(agents_of(&first.1["ended"]), ["alpha"]);

    let begun = begin(&core, "alpha", "mail", "default").await;
    let (status, again) = owner_post(&core, DISCONNECT, account).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(unchecked(again), unchecked(first.1));
    let (status, refused) = finish(&core, &begun).await;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (409, &json!("account_conflict"))
    );
    assert_eq!(provider.exchanged().len(), 1);

    sign_in(&core, "alpha", "mail", "default").await;
    let view = listing(&core).await;
    assert_eq!(signed_in(&view, "alpha", "mail"), "signed_in");
    assert_eq!(view["ended"], json!([]));
}

#[tokio::test]
async fn removing_one_agent_leaves_the_others_signed_in_and_a_repeat_changes_nothing() {
    let (db, dir) = two_agents("mcp_remove", "mail,notes");
    db.lina_core(&["agent", "set", "alpha", "--mcp-servers", "mail,notes,chat"]);
    let _provider = Provider::start(&dir).await;
    change_servers(&dir, |servers| servers["notes"] = json!({"command":"true"}));
    let store = crate::store(&db, 2).await;
    let card = open_todo(&store, "alpha", crate::new_todo(None, None, "Connect chat"))
        .await
        .unwrap()
        .0;
    let owner = owner(&db).await;
    owner
        .execute(
            "INSERT INTO permissions.mcp_registrations (registration_id, agent_id, route, url, account, oauth)
             VALUES ($1, 'alpha', 'chat', 'https://example.org/mcp', 'default', '{}')",
            &[&card],
        )
        .await
        .unwrap();
    let magpie = Magpie::start(vec![]);
    let core = public_core(&db, &magpie, &dir);
    sign_in(&core, "alpha", "mail", "default").await;
    sign_in(&core, "beta", "mail", "default").await;
    let remove = |route: &str| owner_post(&core, REMOVE, json!({"agent":"alpha", "route":route}));

    let (status, done) = remove("mail").await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["removed"], true);
    assert_eq!(agents_of(&done["ended"]), ["alpha"]);
    let after = listing(&core).await;
    assert_eq!(signed_in(&after, "alpha", "mail"), Value::Null);
    assert_eq!(signed_in(&after, "beta", "mail"), "signed_in");

    let (status, again) = remove("mail").await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(again["removed"], false);
    assert_eq!(unchecked(again)["ended"], unchecked(done)["ended"]);
    assert_eq!(unchecked(listing(&core).await), unchecked(after));

    // Removing a server that needs no sign-in ends none.
    let (status, done) = remove("notes").await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done, json!({"removed":true, "ended":[]}));
    assert_eq!(
        signed_in(&listing(&core).await, "beta", "notes"),
        "not_needed"
    );
    let (status, refused) = remove("notes").await;
    assert_eq!(
        (status, &refused["error"]["code"]),
        (404, &json!("unknown_connection"))
    );

    // A connection made in chat belongs to one agent, so its registration ends too.
    let (status, done) = remove("chat").await;
    assert_eq!(status, 200, "{done}");
    assert_eq!(done, json!({"removed":true, "ended":[]}));
    let revoked: bool = owner
        .query_one(
            "SELECT revoked_at IS NOT NULL FROM permissions.mcp_registrations WHERE registration_id = $1",
            &[&card],
        )
        .await
        .unwrap()
        .get(0);
    assert!(revoked);
}

/// Stands between the core and its connections to the database. Once `armed`, it holds back the next statement with
/// `text` in it, tells `reached` and waits for `release`. Its test needs a second thread: `Core::launch` holds one until the
/// core has started, and the core starts only once the gate lets it through to the database.
#[derive(Clone)]
struct Gate {
    text: &'static str,
    armed: Arc<AtomicBool>,
    reached: Arc<Notify>,
    release: Arc<Notify>,
}

impl Gate {
    fn before(text: &'static str) -> Self {
        Self {
            text,
            armed: Arc::default(),
            reached: Arc::default(),
            release: Arc::default(),
        }
    }

    /// Returns the connection string that goes through the gate.
    async fn start(&self, dsn: &str) -> String {
        let port = dsn.parse::<tokio_postgres::Config>().unwrap().get_ports()[0];
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let own = listener.local_addr().unwrap().port();
        let gate = self.clone();
        tokio::spawn(async move {
            while let Ok((core, _)) = listener.accept().await {
                let database = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
                let gate = gate.clone();
                tokio::spawn(async move { gate.pass(core, database).await });
            }
        });
        dsn.replace(&format!("port={port}"), &format!("port={own}"))
    }

    async fn pass(&self, core: TcpStream, database: TcpStream) -> std::io::Result<()> {
        let (mut from_core, mut to_core) = core.into_split();
        let (mut from_database, mut to_database) = database.into_split();
        tokio::spawn(async move { tokio::io::copy(&mut from_database, &mut to_core).await });
        let text = self.text.as_bytes();
        let mut bytes = vec![0; 64 * 1024];
        loop {
            let read = from_core.read(&mut bytes).await?;
            if read == 0 {
                return Ok(());
            }
            let asks = bytes[..read].windows(text.len()).any(|part| part == text);
            if asks && self.armed.swap(false, Ordering::SeqCst) {
                self.reached.notify_one();
                self.release.notified().await;
            }
            to_database.write_all(&bytes[..read]).await?;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_in_that_finishes_during_a_removal_is_ended_too() {
    let (db, dir) = signing_in("mcp_remove_during");
    let _provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    // The settings lock.
    let gate = Gate::before("'public.events'");
    let dsn = gate.start(&db.owner_dsn()).await;
    let args = owner_args(&dir);
    let core = Core::launch(
        &db,
        &magpie,
        &[
            ("LINA_HOME", dir.to_str().unwrap()),
            ("LINA_STORE_OWNER_DSN", &dsn),
        ],
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    sign_in(&core, "alpha", "mail", "default").await;
    gate.armed.store(true, Ordering::SeqCst);
    let removal = owner_post(&core, REMOVE, json!({"agent":"alpha", "route":"mail"}));
    let meanwhile = async {
        timeout(WAIT, gate.reached.notified())
            .await
            .expect("the removal asks for the settings lock");
        let view = listing(&core).await;
        assert_eq!(signed_in(&view, "alpha", "mail"), "needed");
        let flow = begin(&core, "alpha", "mail", "default").await;
        assert_eq!(finish(&core, &flow).await.0, 200);
        gate.release.notify_one();
        flow
    };
    let ((status, done), flow) = tokio::join!(removal, meanwhile);
    assert_eq!(status, 200, "{done}");
    assert_eq!(done["removed"], true);
    assert_cleared(&dir, &flow);
}

/// The file of the grant that `flow` signed in to is ended and has no token.
fn assert_cleared(home: &Path, flow: &Value) {
    let file = format!(
        "mcp-tokens/grants/{}.json",
        flow["grant_id"].as_str().unwrap()
    );
    let grant: Value = serde_json::from_slice(&fs::read(home.join(file)).unwrap()).unwrap();
    assert_eq!(grant["active"], false);
    assert_eq!(grant["tokens"], json!({"access_token":""}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sign_out_clears_the_tokens_before_it_waits_for_the_database_and_outlives_its_page() {
    let (db, dir) = signing_in("mcp_sign_out_waits");
    let provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    // The query that finds where a server is defined.
    let gate = Gate::before("FROM allowed a");
    let dsn = gate.start(&db.app_dsn()).await;
    let args = owner_args(&dir);
    let core = Core::launch(
        &db,
        &magpie,
        &[
            ("LINA_HOME", dir.to_str().unwrap()),
            ("LINA_STORE_DSN", &dsn),
        ],
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let flow = begin(&core, "alpha", "mail", "default").await;
    assert_eq!(finish(&core, &flow).await.0, 200);
    let origin = core.agents.strip_suffix("/api/lina/agents").unwrap();
    let host = origin.strip_prefix("http://").unwrap();
    let line = format!(
        "POST /api/lina/oauth/grants/{}/revoke",
        flow["grant_id"].as_str().unwrap()
    );
    gate.armed.store(true, Ordering::SeqCst);
    close_once(&gate.reached, host, &line, "").await;
    assert_cleared(&dir, &flow);

    // The check of the old access comes last, so the sign-out went on to its end without the page.
    gate.release.notify_one();
    timeout(WAIT, provider.used.notified())
        .await
        .expect("the core tries the old access");
}

/// The bytes of every file below `folder`.
fn all_files(folder: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(all_files(&path));
        } else {
            files.push((path.clone(), fs::read(path).unwrap()));
        }
    }
    files.sort();
    files
}

#[tokio::test]
async fn no_token_is_left_in_files_answers_or_logs_after_a_disconnection() {
    let (db, dir) = signing_in("mcp_no_token");
    let provider = Provider::start(&dir).await;
    let magpie = Magpie::start(vec![]);
    let mut core = public_core(&db, &magpie, &dir);
    sign_in(&core, "alpha", "mail", "default").await;
    let account = json!({"route":"mail", "account":"default"});
    let impact = owner_get(&core, "/mcp/connections/impact?route=mail").await;
    let disconnected = owner_post(&core, DISCONNECT, account).await;
    // Answers once the check the core began by itself has ended: 409 if that was before.
    let id = disconnected.1["ended"][0]["id"].as_str().unwrap();
    let checked = owner_post(&core, &format!("/mcp/ended/{id}/check"), json!({})).await;
    assert!([200, 409].contains(&checked.0), "{checked:?}");
    // Answers once the check after it has ended.
    let revoked = owner_post(&core, &format!("/mcp/ended/{id}/revoke"), json!({})).await;
    assert_eq!(revoked.1["ended"][0]["revoke"]["outcome"], "taken");
    let asked = provider.revoked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("token=sample-refresh"));
    let view = listing(&core).await;
    assert_eq!(view["ended"][0]["check"]["outcome"], "refused", "{view}");
    let answers = [
        impact,
        disconnected,
        (200, checked.1),
        revoked,
        (200, view),
        owner_post(&core, REMOVE, json!({"agent":"alpha", "route":"mail"})).await,
        owner_get(&core, "/agents/alpha/talk").await,
    ];
    for (status, answer) in &answers {
        assert_eq!(*status, 200, "{answer}");
    }
    let files = all_files(&dir.join("mcp-tokens"));
    assert_eq!(files.len(), 2, "the index and one grant");
    let files: Vec<_> = files
        .iter()
        .map(|(_, bytes)| String::from_utf8_lossy(bytes))
        .collect();
    let left = format!("{answers:?} {files:?} {:?}", core.stop_reading());
    for secret in ["sample-code", "sample-access", "sample-refresh"] {
        assert!(!left.contains(secret), "{secret}");
    }
}

#[tokio::test]
async fn the_impact_changes_nothing_and_names_agents_steps_and_shared_clients() {
    let (db, dir) = two_agents("mcp_impact", "mail,twin");
    let _provider = Provider::start(&dir).await;
    // Another server of the same provider, used as the client the core registers for `mail`.
    change_servers(&dir, |servers| {
        servers["twin"] = servers["own"].clone();
        servers["twin"]["oauth"]["client_id"] = json!("mail");
    });
    let store = crate::store(&db, 2).await;
    let mut waits = Vec::new();
    for agent in ["alpha", "beta"] {
        let goal = open_goal(&store, agent, "Order chairs", None).await;
        let agent = lina_core::store::AgentId::new(agent);
        let wait = shared(&store, async |tx| {
            let account = Some("default");
            lina_core::goals::connection::wait(tx, goal, &agent, "mail", account, None).await
        })
        .await;
        waits.push(wait.unwrap().0);
    }
    let magpie = Magpie::start(vec![]);
    let core = public_core(&db, &magpie, &dir);
    sign_in(&core, "alpha", "mail", "default").await;
    sign_in(&core, "beta", "twin", "default").await;
    let before = (listing(&core).await, all_files(&dir.join("mcp-tokens")));

    let (status, view) = owner_get(&core, "/mcp/connections/impact?route=mail").await;
    assert_eq!(status, 200, "{view}");
    let expected = [
        (
            "alpha",
            "signed_in",
            json!([{"agent":"beta", "route":"twin", "account":"default"}]),
        ),
        ("beta", "needed", json!([])),
    ];
    let rows: Vec<Value> = expected
        .into_iter()
        .zip(&waits)
        .map(|((agent, sign_in, shares), wait)| {
            json!({"agent":agent, "account":"default", "sign_in":sign_in, "tools":null,
                "waiting_steps":[wait], "revocation_offered":sign_in == "signed_in",
                "shares_client_with":shares})
        })
        .collect();
    assert_eq!(view["connections"], json!(rows));
    let one = "/mcp/connections/impact?route=mail&account=default&agent=beta";
    assert_eq!(
        owner_get(&core, one).await.1["connections"],
        json!([rows[1]])
    );
    for (query, expected) in [
        ("?route=mail&account=other", (404, "unknown_connection")),
        ("?route=mail&agent=nobody", (404, "unknown_connection")),
        ("?account=default", (400, "missing_route")),
    ] {
        let (status, refused) = owner_get(&core, &format!("/mcp/connections/impact{query}")).await;
        assert_eq!(
            (status, &refused["error"]["code"]),
            (expected.0, &json!(expected.1))
        );
    }
    let after = (listing(&core).await, all_files(&dir.join("mcp-tokens")));
    assert!(before == after);
}
