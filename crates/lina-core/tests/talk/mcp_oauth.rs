//! OAuth of the MCP client (lina#1252): an HTTP server with `auth: "oauth"` is sent the token `lina mcp login` stored
//! under `<LINA_HOME>/mcp-tokens/`, and a refused token is refreshed once and stored for the next core.

use std::collections::BTreeMap;
use std::fs;
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use url::form_urlencoded;

use crate::magpie::{Magpie, Reply};
use crate::support;
use crate::support::Database;

use super::mcp::{
    REDACTED, call, content, core, home, logged, offered, parsed, post_raw, read_request, respond,
};
use super::{alpha, data, frames, owner, turns};

/// The access token stored before each test.
const ACCESS: &str = "access-token-stored-111";
/// The access token the token endpoint hands out.
const FRESH: &str = "access-token-fresh-222";
const REFRESH: &str = "refresh-token-333";
const CLIENT_ID: &str = "lina-test-client";
const CLIENT_SECRET: &str = "client-secret-444";

/// A Streamable HTTP MCP server on a local port, in this process, that takes one access token as a bearer, with its
/// token endpoint at `/token` on the same origin. Its one tool, `whoami`, answers with the token it was sent. A refusal
/// and a refused refresh quote the token, as a careless server's body may.
struct Signed {
    address: SocketAddr,
    state: Arc<State>,
}

#[derive(Default)]
struct State {
    /// The one access token it takes; a refresh makes it `FRESH`.
    accepted: Mutex<String>,
    /// Requests to the token endpoint.
    refreshes: AtomicUsize,
    /// Requests it refused for their token.
    refused: AtomicUsize,
    /// When set, every token and every refresh is refused.
    closed: AtomicBool,
    /// When set, the token endpoint answers only after `LATE`.
    late: AtomicBool,
}

/// How long a late token endpoint takes: longer than the one-second timeout of a call.
const LATE: Duration = Duration::from_secs(3);

impl Signed {
    fn start(accepted: &str) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(State {
            accepted: Mutex::new(accepted.to_owned()),
            ..State::default()
        });
        let shared = Arc::clone(&state);
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let state = Arc::clone(&shared);
                thread::spawn(move || connection(socket, &state));
            }
        });
        Self { address, state }
    }

    /// Its entry of mcp.json.
    fn entry(&self) -> Value {
        json!({"url": format!("http://{}/mcp", self.address), "auth": "oauth", "timeout": 10})
    }

    fn refreshes(&self) -> usize {
        self.state.refreshes.load(Ordering::SeqCst)
    }

    fn refused(&self) -> usize {
        self.state.refused.load(Ordering::SeqCst)
    }
}

/// The requests of one connection, until the client closes it.
fn connection(socket: TcpStream, state: &State) {
    let mut reader = BufReader::new(socket);
    while let Some((_, path, headers, body)) = read_request(&mut reader) {
        let socket = reader.get_mut();
        if path == "/token" {
            token(socket, state, &headers, &body);
            continue;
        }
        let bearer = headers
            .get("authorization")
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or_default();
        if state.closed.load(Ordering::SeqCst) || bearer != *state.accepted.lock().unwrap() {
            state.refused.fetch_add(1, Ordering::SeqCst);
            let refusal = json!({"error": format!("token {bearer} expired")});
            respond(socket, 401, "application/json", &[], &refusal.to_string());
            continue;
        }
        let message: Value = serde_json::from_slice(&body).unwrap_or_default();
        // A notification has no id and no answer.
        let Some(id) = message.get("id") else {
            respond(socket, 202, "text/plain", &[], "");
            continue;
        };
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mcp-fixture-oauth", "version": "0"},
            }),
            "tools/list" => json!({"tools": [{"name": "whoami",
                "description": "Says which token signed the call.",
                "inputSchema": {"type": "object", "properties": {}}}]}),
            _ => content(&format!("signed in as {bearer}")),
        };
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
        respond(socket, 200, "application/json", &[], &reply.to_string());
    }
}

/// The token endpoint: a refresh with the stored refresh token and the client's secret, in the body or as HTTP Basic,
/// gets `FRESH`.
fn token(socket: &mut TcpStream, state: &State, headers: &BTreeMap<String, String>, body: &[u8]) {
    state.refreshes.fetch_add(1, Ordering::SeqCst);
    if state.late.load(Ordering::SeqCst) {
        thread::sleep(LATE);
    }
    let form: BTreeMap<String, String> = form_urlencoded::parse(body).into_owned().collect();
    let basic = headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Basic "))
        .and_then(|encoded| STANDARD.decode(encoded).ok())
        .and_then(|pair| String::from_utf8(pair).ok());
    let secret = basic
        .as_deref()
        .and_then(|pair| pair.split_once(':'))
        .map(|(_, secret)| secret)
        .or(form.get("client_secret").map(String::as_str));
    let field = |name: &str| form.get(name).map(String::as_str);
    if state.closed.load(Ordering::SeqCst)
        || field("grant_type") != Some("refresh_token")
        || field("refresh_token") != Some(REFRESH)
        || field("client_id") != Some(CLIENT_ID)
        || secret != Some(CLIENT_SECRET)
    {
        let refusal = json!({"error": "invalid_grant",
            "error_description": format!("refresh token {REFRESH} of client {CLIENT_SECRET} refused")});
        respond(socket, 400, "application/json", &[], &refusal.to_string());
        return;
    }
    *state.accepted.lock().unwrap() = FRESH.to_owned();
    let answer = json!({"access_token": FRESH, "token_type": "Bearer", "expires_in": 3600});
    respond(socket, 200, "application/json", &[], &answer.to_string());
}

/// Stores what `lina mcp login` would for the server `web`: the token `ACCESS` with `REFRESH`, this client and, when
/// given, the server's metadata. The token file is readable by all, as a file a person copied in may be.
fn sign_in(home: &Path, client: Value, meta: Option<Value>) {
    let dir = home.join("mcp-tokens");
    fs::create_dir_all(&dir).unwrap();
    let tokens = json!({"access_token": ACCESS, "token_type": "Bearer", "expires_in": 3600,
        "refresh_token": REFRESH, "scope": "mcp", "expires_at": 1.0, "hermes_issuer": "http://issuer.test"});
    fs::write(dir.join("web.json"), tokens.to_string()).unwrap();
    fs::set_permissions(dir.join("web.json"), fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(dir.join("web.client.json"), client.to_string()).unwrap();
    if let Some(meta) = meta {
        fs::write(dir.join("web.meta.json"), meta.to_string()).unwrap();
    }
}

/// A turn that calls `whoami` once and then answers.
fn whoami() -> Vec<Reply> {
    vec![
        Reply::Calls(vec![call("call_who", "mcp__web__whoami", json!({}))]),
        Reply::Stream(vec!["Done.".into()], None),
    ]
}

/// Asserts that no token and no client secret is in these lines of the core, these talk responses, or the stored
/// messages.
async fn no_secret(database: &Database, stderr: &[String], bodies: &[String]) {
    let rows: Vec<String> = owner(database)
        .await
        .query(
            "SELECT coalesce(content, '') || coalesce(tool_calls::text, '') FROM memory.messages",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let places = [
        ("stderr", stderr.join("\n")),
        ("talk response", bodies.join("\n")),
        ("rows", rows.join("\n")),
    ];
    for (name, secret) in [
        ("the stored access token", ACCESS),
        ("the refreshed access token", FRESH),
        ("the refresh token", REFRESH),
        ("the client secret", CLIENT_SECRET),
    ] {
        for (place, text) in &places {
            assert!(!text.contains(secret), "{name} is in the {place}");
        }
    }
}

#[tokio::test]
async fn a_stored_token_signs_the_calls() {
    let database = support::database("mcp_oauth_stored");
    alpha(&database);
    let server = Signed::start(ACCESS);
    let home = home("mcp_oauth_stored", json!({"web": server.entry()}));
    sign_in(&home, json!({"client_id": CLIENT_ID}), None);
    let magpie = Magpie::start(whoami());
    let core = core(&database, &magpie, &home);

    let body = post_raw(&core, "alpha", "Who am I?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        parsed(&sent[1].body),
        [(
            "call_who".to_owned(),
            json!({"result": format!("signed in as {REDACTED}")})
        )]
    );
    assert_eq!((server.refused(), server.refreshes()), (0, 0));
    assert_eq!(data(&frames(&body), "run.completed").len(), 1);
    assert_eq!(turns(&database).await, ["complete"]);
    no_secret(&database, &core.stderr(), &[body]).await;
}

#[tokio::test]
async fn a_refused_token_is_refreshed_once_and_kept_for_the_next_core() {
    let database = support::database("mcp_oauth_refresh");
    alpha(&database);
    // It takes only the token its endpoint hands out, so the stored one is refused as expired.
    let server = Signed::start(FRESH);
    let home = home("mcp_oauth_refresh", json!({"web": server.entry()}));
    sign_in(
        &home,
        json!({"client_id": CLIENT_ID, "client_secret": CLIENT_SECRET,
            "token_endpoint_auth_method": "client_secret_basic"}),
        Some(json!({"token_endpoint": format!("http://{}/token", server.address)})),
    );
    let signed_in = json!({"result": format!("signed in as {REDACTED}")});
    let magpie = Magpie::start(whoami());
    let core = core(&database, &magpie, &home);

    let first = post_raw(&core, "alpha", "Who am I?").await;

    assert_eq!(
        parsed(&magpie.requests()[1].body),
        [("call_who".to_owned(), signed_in.clone())]
    );
    assert_eq!((server.refused(), server.refreshes()), (1, 1));
    let file = home.join("mcp-tokens/web.json");
    let stored: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
    assert!(
        stored["access_token"] == FRESH,
        "the stored access token is not the refreshed one"
    );
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "the token file has mode {mode:o}");
    let mut stderr = core.stderr();
    drop(core);

    let magpie = Magpie::start(whoami());
    let core = super::mcp::core(&database, &magpie, &home);
    let second = post_raw(&core, "alpha", "Who am I now?").await;

    // The conversation goes on, so the request holds the first turn's result too.
    assert_eq!(
        parsed(&magpie.requests()[1].body).last(),
        Some(&("call_who".to_owned(), signed_in))
    );
    assert_eq!((server.refused(), server.refreshes()), (1, 1));
    assert_eq!(turns(&database).await, ["complete", "complete"]);
    stderr.extend(core.stderr());
    no_secret(&database, &stderr, &[first, second]).await;
}

#[tokio::test]
async fn a_refresh_whose_call_timed_out_is_still_stored() {
    let database = support::database("mcp_oauth_late");
    alpha(&database);
    let server = Signed::start(ACCESS);
    let mut entry = server.entry();
    entry["timeout"] = json!(1);
    let home = home("mcp_oauth_late", json!({"web": entry}));
    sign_in(
        &home,
        json!({"client_id": CLIENT_ID, "client_secret": CLIENT_SECRET}),
        None,
    );
    let magpie = Magpie::start(whoami());
    let core = core(&database, &magpie, &home);
    // The stored token expires once the server started, and the refresh outlasts the call.
    *server.state.accepted.lock().unwrap() = FRESH.to_owned();
    server.state.late.store(true, Ordering::SeqCst);

    post_raw(&core, "alpha", "Who am I?").await;

    assert_eq!(
        parsed(&magpie.requests()[1].body),
        [(
            "call_who".to_owned(),
            json!({"error": "mcp server 'web': the call timed out after 1s"})
        )]
    );
    let file = home.join("mcp-tokens/web.json");
    let deadline = Instant::now() + LATE + Duration::from_secs(5);
    loop {
        let stored: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        if stored["access_token"] == FRESH {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the stored access token is still the old one"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(server.refreshes(), 1);
}

#[tokio::test]
async fn a_server_that_refuses_every_token_is_an_error_result() {
    let database = support::database("mcp_oauth_refused");
    alpha(&database);
    let server = Signed::start(ACCESS);
    // No metadata: the refresh goes to /token on the server's origin.
    let home = home("mcp_oauth_refused", json!({"web": server.entry()}));
    sign_in(
        &home,
        json!({"client_id": CLIENT_ID, "client_secret": CLIENT_SECRET}),
        None,
    );
    let magpie = Magpie::start(whoami());
    let core = core(&database, &magpie, &home);
    server.state.closed.store(true, Ordering::SeqCst);

    let body = post_raw(&core, "alpha", "Who am I?").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        parsed(&sent[1].body),
        [(
            "call_who".to_owned(),
            json!({"error": "mcp server 'web': it needs a sign-in: the server refused the stored token and it could \
                not be refreshed"})
        )]
    );
    assert_eq!((server.refused(), server.refreshes()), (1, 1));
    assert_eq!(data(&frames(&body), "run.completed").len(), 1);
    assert_eq!(turns(&database).await, ["complete"]);
    no_secret(&database, &core.stderr(), &[body]).await;
}

#[tokio::test]
async fn a_server_with_no_stored_token_does_not_start() {
    let database = support::database("mcp_oauth_missing");
    alpha(&database);
    let home = home(
        "mcp_oauth_missing",
        json!({"web": {"url": "http://127.0.0.1:9/mcp", "auth": "oauth"}}),
    );
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Hello.".into()], None)]);
    let core = core(&database, &magpie, &home);

    let body = post_raw(&core, "alpha", "Hello.").await;

    logged(
        &core,
        "mcp server 'web' did not start: it needs a sign-in: no token is stored for it",
    )
    .await;
    let sent = magpie.requests();
    let tools = offered(&sent[0].body);
    assert!(
        tools.iter().all(|name| !name.starts_with("mcp__web__")),
        "{tools:?}"
    );
    assert_eq!(data(&frames(&body), "run.completed").len(), 1);
    assert_eq!(turns(&database).await, ["complete"]);
}
