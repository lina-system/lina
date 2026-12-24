//! What ending a sign-in leaves behind, and the check of its old access.

use super::turns::{Account, soon};
use super::*;
use crate::services::mcp::{NotEnded, Registry, check, disconnect, ended};
use crate::store::Store;
use axum::{extract::State, response::Response};
use futures_util::{FutureExt as _, future::join};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    pin::pin,
    sync::Mutex,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
};

/// The status an engine request through `route` is answered with.
async fn status(route: &ProxyRouteGrant) -> StatusCode {
    let request = crate::http_client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(&route.proxy_url)
        .bearer_auth(&route.bearer)
        .json(&json!({"jsonrpc":"2.0","id":7,"method":"ping"}));
    soon(request.send()).await.unwrap().status()
}

#[tokio::test]
async fn a_disconnection_that_cannot_be_written_names_the_agent_and_still_clears_the_others() {
    let a = Account::start().await;
    let alpha = a.record.grant_id;
    // Files are written in the order of the IDs, so this one comes after the one that fails.
    let mut other = a.record.clone();
    other.grant_id = uuid::Uuid::from_u128(u128::MAX);
    other.key.agent = "beta".into();
    a.rt.store.commit(&other).unwrap();
    let mut routes = Vec::new();
    for record in [&a.record, &other] {
        routes.push(a.rt.proxy.issue_session_route_async(record).await.unwrap());
    }
    let begun = a.begin_sign_in().await;

    let failing = alpha.to_string();
    a.rt.store
        .set_write_hook(Some(Box::new(move |path: &std::path::Path| {
            if path.to_str().unwrap().contains(&failing) {
                return Err(std::io::Error::other("disk full"));
            }
            Ok(())
        })));
    let store = Store::unconnected();
    let Err(NotEnded::NotCleared(left)) = disconnect(&a.rt, &store, "mail", "default").await else {
        panic!("a file that is not cleared is no success");
    };
    assert_eq!(left, BTreeSet::from(["alpha".to_owned()]));
    for route in &routes {
        assert_eq!(status(route).await, StatusCode::FORBIDDEN);
    }
    let saved = |id| a.rt.store.get_by_id(id).unwrap().unwrap();
    assert!(saved(alpha).active);
    let cleared = saved(other.grant_id);
    assert!(!cleared.active && cleared.tokens.access_token.is_empty());

    a.rt.store.set_write_hook(None);
    let refused = soon(a.finish_sign_in(&begun)).await.unwrap().unwrap_err();
    assert_eq!(refused.code, "account_conflict");

    let Ok(again) = disconnect(&a.rt, &store, "mail", "default").await else {
        panic!("the repeat clears the file");
    };
    let ended = again["ended"].as_array().unwrap();
    assert_eq!(ended.len(), 2, "{again}");
    // The repeat joins the ending the first call began.
    let id = json!(cleared.ended.unwrap().id);
    assert!(ended.iter().all(|one| one["id"] == id), "{again}");
    let cleared = saved(alpha);
    assert!(!cleared.active && cleared.tokens.refresh_token.is_none());
    a.end();
}

#[tokio::test]
async fn an_ending_leaves_the_list_after_a_new_sign_in_or_thirty_days() {
    const DAY: i64 = 24 * 60 * 60;
    let a = Account::start().await;
    let mut grant = a.record.clone();
    grant.active = false;
    grant.ended = Some(ending::Ended {
        id: uuid::Uuid::new_v4(),
        at: 1_000,
        access_expires_at: None,
        revoke: None,
        check: None,
    });
    let listed = |signed_in: &[GrantKey], now| ending::listed([&grant], signed_in, now).len();
    assert_eq!(listed(&[], 1_000 + 30 * DAY - 1), 1);
    assert_eq!(listed(&[], 1_000 + 30 * DAY), 0);

    let mut again = grant.key.clone();
    again.registration = Some(uuid::Uuid::new_v4());
    assert_eq!(listed(std::slice::from_ref(&again), 1_000), 0);
    let others = ["agent", "route", "account"].map(|part| {
        let mut other = again.clone();
        match part {
            "agent" => other.agent = "beta".into(),
            "route" => other.route = "calendar".into(),
            _ => other.account = "work".into(),
        }
        other
    });
    assert_eq!(listed(&others, 1_000), 1);
    a.end();
}

/// An MCP server, and what it was asked.
struct Server {
    url: String,
    answer: Mutex<fn(&Value) -> Response>,
    asked: Mutex<Vec<(HeaderMap, Value)>>,
    /// Told of each request.
    reached: Notify,
    /// A test that locks this holds back the answers.
    held: tokio::sync::Mutex<()>,
}

async fn answer(
    State(server): State<Arc<Server>>,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> Response {
    server
        .asked
        .lock()
        .unwrap()
        .push((headers, message.clone()));
    server.reached.notify_one();
    let _answering = server.held.lock().await;
    let answer = *server.answer.lock().unwrap();
    answer(&message)
}

fn refuse(_: &Value) -> Response {
    StatusCode::UNAUTHORIZED.into_response()
}

fn accept(message: &Value) -> Response {
    Json(json!({"jsonrpc":"2.0", "id":message["id"], "result":{}})).into_response()
}

impl Server {
    async fn start() -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(Self {
            url: format!("http://{}/mcp", listener.local_addr().unwrap()),
            answer: Mutex::new(refuse),
            asked: Mutex::default(),
            reached: Notify::new(),
            held: tokio::sync::Mutex::default(),
        });
        let mock = Router::new()
            .route("/mcp", post(answer))
            .with_state(Arc::clone(&server));
        tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        server
    }

    fn answers(&self, answer: fn(&Value) -> Response) {
        *self.answer.lock().unwrap() = answer;
    }

    fn methods(&self) -> Vec<Value> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .map(|(_, body)| body["method"].clone())
            .collect()
    }

    /// The values of `name` in each request.
    fn header(&self, name: &str) -> Vec<Option<String>> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .map(|(headers, _)| Some(headers.get(name)?.to_str().unwrap().to_owned()))
            .collect()
    }
}

/// The ID of each agent's ending in an answer.
fn endings(answer: &Value) -> BTreeMap<String, uuid::Uuid> {
    let rows = answer["ended"].as_array().unwrap();
    rows.iter()
        .map(|row| {
            let id = serde_json::from_value(row["id"].clone()).unwrap();
            (row["agent"].as_str().unwrap().to_owned(), id)
        })
        .collect()
}

/// A core whose agents sign in to the server `mail`, `alpha` unless a test names another.
struct Client {
    home: PathBuf,
    rt: McpOAuthRuntime,
}

impl Client {
    async fn start() -> Self {
        let home = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir_all(&home).unwrap();
        let rt = McpOAuthRuntime::new(home.clone());
        rt.proxy.start().await.unwrap();
        Self { home, rt }
    }

    fn configure(&self, url: &str, headers: Value) {
        let mail = json!({"url":url, "auth":"oauth", "headers":headers});
        let file = json!({"mcpServers":{"mail":mail}}).to_string();
        fs::write(self.home.join("mcp.json"), file).unwrap();
    }

    async fn sign_in(&self, url: &str, expires_at: Option<i64>) -> GrantRecord {
        self.sign_in_as("alpha", url, expires_at).await
    }

    async fn sign_in_as(&self, agent: &str, url: &str, expires_at: Option<i64>) -> GrantRecord {
        let key = GrantKey::new(agent, "mail", "default");
        let grant_id = self.rt.store.ensure_grant_id(&key).unwrap();
        let stored = self.rt.store.get_by_id(grant_id).unwrap();
        let previous = stored.map_or(0, |grant| grant.generation);
        let record = GrantRecord {
            grant_id,
            key,
            upstream_url: url.to_owned(),
            token_endpoint: None,
            revocation_endpoint: None,
            client_id: None,
            client_secret: None,
            sign_in: None,
            generation: previous + 1,
            active: true,
            ended: None,
            tokens: TokenPair {
                access_token: "old-access".into(),
                refresh_token: None,
                expires_at,
            },
        };
        self.rt
            .proxy
            .publish(record.clone(), previous)
            .await
            .unwrap();
        record
    }

    /// Disconnects the account and returns the ID of each agent's ending.
    async fn disconnect(&self) -> BTreeMap<String, uuid::Uuid> {
        let store = Store::unconnected();
        let Ok(answer) = soon(disconnect(&self.rt, &store, "mail", "default")).await else {
            panic!("the account is disconnected");
        };
        endings(&answer)
    }

    fn stored(&self, record: &GrantRecord) -> GrantRecord {
        self.rt.store.get_by_id(record.grant_id).unwrap().unwrap()
    }

    /// The ending the list shows.
    fn ended(&self) -> Value {
        let Ok(mut rows) = ended(&self.rt, &[]) else {
            panic!("the list is readable");
        };
        assert_eq!(rows.len(), 1);
        rows.pop().unwrap()
    }

    /// Disconnects the account and returns what the check that follows found: its outcome, why and expired.
    async fn checked(&self) -> [Value; 3] {
        self.disconnect().await;
        soon(self.rt.proxy.checked.notified()).await;
        let check = &self.ended()["check"];
        ["outcome", "why", "expired"].map(|part| check[part].clone())
    }

    fn end(self) {
        fs::remove_dir_all(self.home).unwrap();
    }
}

#[tokio::test]
async fn the_check_tells_refused_accepted_and_unchecked_apart() {
    let c = Client::start().await;
    let server = Server::start().await;
    let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let nowhere = format!("http://{}/mcp", closed.local_addr().unwrap());
    drop(closed);
    let streamed: fn(&Value) -> Response = |message| {
        // An empty event, a notification and a request of the server that has the same ID come before the answer.
        let notification = json!({"jsonrpc":"2.0", "method":"notifications/message"});
        let request = json!({"jsonrpc":"2.0", "id":message["id"], "method":"ping"});
        let result = json!({"jsonrpc":"2.0", "id":message["id"], "result":{}});
        let body =
            format!("data:\n\ndata: {notification}\n\ndata: {request}\n\ndata: {result}\n\n");
        ([("content-type", "text/event-stream")], body).into_response()
    };
    let error: fn(&Value) -> Response = |message| {
        let error = json!({"code":-32603, "message":"failed"});
        Json(json!({"jsonrpc":"2.0", "id":message["id"], "error":error})).into_response()
    };
    let unclear = json!(["unchecked", "unclear", null]);
    let far = Some(i64::MAX);
    type Case<'a> = (&'a String, Option<i64>, fn(&Value) -> Response, Value);
    let cases: [Case<'_>; 9] = [
        (&server.url, far, refuse, json!(["refused", null, false])),
        (&server.url, Some(1), refuse, json!(["refused", null, true])),
        (&server.url, None, refuse, json!(["refused", null, null])),
        (&server.url, far, accept, json!(["accepted", null, null])),
        (&server.url, far, streamed, json!(["accepted", null, null])),
        (
            &server.url,
            far,
            |_| StatusCode::FORBIDDEN.into_response(),
            unclear.clone(),
        ),
        (
            &server.url,
            far,
            |_| StatusCode::SERVICE_UNAVAILABLE.into_response(),
            unclear.clone(),
        ),
        (&server.url, far, error, unclear),
        (
            &nowhere,
            far,
            refuse,
            json!(["unchecked", "unreachable", null]),
        ),
    ];
    for (n, (url, expires_at, answer, found)) in cases.into_iter().enumerate() {
        c.configure(url, json!({}));
        c.sign_in(url, expires_at).await;
        server.answers(answer);
        assert_eq!(json!(c.checked().await), found, "case {n}");
        let remaining = if found[0] == "unchecked" {
            json!(["check", "at_provider"])
        } else {
            json!(["at_provider"])
        };
        assert_eq!(c.ended()["remaining"], remaining, "case {n}");
    }
    let sent = server.header("authorization");
    assert!(
        sent.iter()
            .all(|sent| sent.as_deref() == Some("Bearer old-access"))
    );
    c.end();
}

#[tokio::test]
async fn a_server_of_the_older_revision_is_asked_with_initialize() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    let older: [fn(&Value) -> Response; 2] = [
        |message| match message["method"].as_str() {
            Some("initialize") => accept(message),
            _ => StatusCode::NOT_FOUND.into_response(),
        },
        |message| match message["method"].as_str() {
            Some("initialize") => refuse(message),
            _ => StatusCode::BAD_REQUEST.into_response(),
        },
    ];
    for (answer, outcome) in older.into_iter().zip(["accepted", "refused"]) {
        c.sign_in(&server.url, None).await;
        server.answers(answer);
        assert_eq!(c.checked().await[0], outcome);
    }
    assert_eq!(
        server.methods(),
        [
            "server/discover",
            "initialize",
            "server/discover",
            "initialize"
        ]
    );
    c.end();
}

#[tokio::test]
async fn the_check_sends_its_entrys_headers_to_the_address_of_the_sign_in() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(
        &server.url,
        json!({"X-Tenant":"mail", "Authorization":"ignored"}),
    );
    c.sign_in(&server.url, None).await;
    assert_eq!(c.checked().await[0], "refused");
    assert_eq!(server.header("x-tenant"), [Some("mail".to_owned())]);
    assert_eq!(
        server.header("authorization"),
        [Some("Bearer old-access".to_owned())]
    );
    c.end();
}

#[tokio::test]
async fn a_changed_entry_gives_the_check_neither_address_nor_headers() {
    let c = Client::start().await;
    let (server, other) = (Server::start().await, Server::start().await);
    c.configure(&server.url, json!({"X-Tenant":"mail"}));
    c.sign_in(&server.url, None).await;
    c.configure(&other.url, json!({"X-Tenant":"other"}));
    let [outcome, why, _] = c.checked().await;
    assert_eq!((outcome, why), (json!("unchecked"), json!("entry_changed")));
    assert_eq!(server.header("x-tenant"), [None]);
    assert!(other.methods().is_empty());
    c.end();
}

#[tokio::test]
async fn a_check_that_hangs_leaves_the_route_closed() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    let record = c.sign_in(&server.url, None).await;
    let route = c.rt.proxy.issue_session_route_async(&record).await.unwrap();
    let answering = server.held.lock().await;
    c.disconnect().await;
    assert_eq!(status(&route).await, StatusCode::FORBIDDEN);
    soon(server.reached.notified()).await;
    assert_eq!(status(&route).await, StatusCode::FORBIDDEN);
    assert_eq!(c.ended()["check"], Value::Null);
    drop(answering);
    soon(c.rt.proxy.checked.notified()).await;
    assert_eq!(c.ended()["check"]["outcome"], "refused");
    assert_eq!(server.methods(), ["server/discover"]);
    c.end();
}

#[tokio::test]
async fn the_old_access_is_gone_after_ten_minutes() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    c.sign_in(&server.url, None).await;
    server.answers(|_| StatusCode::SERVICE_UNAVAILABLE.into_response());
    assert_eq!(c.checked().await[1], "unclear");
    let id = serde_json::from_value(c.ended()["id"].clone()).unwrap();
    assert!(soon(check(&c.rt, id)).await.is_ok());
    assert_eq!(server.methods().len(), 2);

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(601)).await;
    tokio::time::resume();
    assert!(matches!(
        soon(check(&c.rt, id)).await,
        Err(NotEnded::AccessGone)
    ));
    assert_eq!(server.methods().len(), 2);
    assert_eq!(c.ended()["remaining"], json!(["at_provider"]));
    c.end();
}

/// Moves the clock on while nothing is under way.
async fn later(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

#[tokio::test]
async fn a_later_ending_has_its_own_ten_minutes_and_joins_only_one_that_is_held() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    server.answers(|_| StatusCode::SERVICE_UNAVAILABLE.into_response());
    c.sign_in_as("alpha", &server.url, None).await;
    c.sign_in_as("beta", &server.url, None).await;
    let first = c.disconnect().await;
    let id = first["alpha"];
    assert_eq!(first["beta"], id);
    assert!(soon(check(&c.rt, id)).await.is_ok());

    // The copy of alpha is still held, so the ending of beta's new sign-in joins it.
    later(300).await;
    c.sign_in_as("beta", &server.url, None).await;
    assert_eq!(c.disconnect().await["beta"], id);
    assert!(soon(check(&c.rt, id)).await.is_ok());

    // Now the copy of alpha is gone, and that of beta is not.
    later(301).await;
    server.answers(refuse);
    let before = server.methods().len();
    let Ok(tried) = soon(check(&c.rt, id)).await else {
        panic!("the old access of beta is still held");
    };
    assert_eq!(server.methods().len(), before + 1);
    for row in tried["ended"].as_array().unwrap() {
        let outcome = if row["agent"] == "beta" {
            "refused"
        } else {
            "unchecked"
        };
        assert_eq!(row["check"]["outcome"], outcome, "{row}");
        assert_eq!(row["remaining"], json!(["at_provider"]), "{row}");
    }

    // Nothing of that ending is held any more, so the next one is an ending of its own.
    c.sign_in_as("beta", &server.url, None).await;
    let last = c.disconnect().await;
    assert_eq!(last["alpha"], id);
    assert_ne!(last["beta"], id);
    c.end();
}

#[tokio::test]
async fn the_copy_of_a_newer_sign_in_replaces_a_held_one() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    server.answers(|_| StatusCode::SERVICE_UNAVAILABLE.into_response());
    let old = c.sign_in(&server.url, None).await;
    assert_eq!(c.checked().await[0], "unchecked");

    // What a sign-in leaves whose file is in place while the folder could not be synced.
    let mut new = old;
    new.sign_in = Some(uuid::Uuid::new_v4());
    new.generation = 5;
    new.tokens.access_token = "new-access".into();
    c.rt.store.commit(&new).unwrap();
    server.answers(refuse);
    assert_eq!(c.checked().await[0], "refused");
    assert_eq!(
        server.header("authorization"),
        ["old-access", "new-access"].map(|token| Some(format!("Bearer {token}")))
    );
    c.end();
}

/// Holds the account of `record` as it is, so an ending waits.
async fn hold(c: &Client, record: &GrantRecord) -> proxy::HeldSignIn {
    let account = proxy::SignIn {
        proxy: Arc::clone(&c.rt.proxy),
        grant_id: record.grant_id,
        id: record.sign_in,
    };
    account.hold().await.expect("the sign-in is still the same")
}

#[tokio::test]
async fn a_sign_out_whose_caller_is_gone_still_clears_the_tokens() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    let record = c.sign_in(&server.url, None).await;
    let held = hold(&c, &record).await;
    // Asks for the sign-out and drops the request at once.
    let gone = c.rt.proxy.revoke_grant(record.grant_id).now_or_never();
    assert!(gone.is_none());
    drop(held);
    soon(c.rt.proxy.checked.notified()).await;
    let left = c.stored(&record);
    assert!(!left.active && left.tokens.access_token.is_empty());
    c.end();
}

/// A database that lets the core connect once and tells `reached` of its first statement. It never answers that, and
/// closes the connection when `release` is told.
async fn silent_database(reached: Arc<Notify>, release: Arc<Notify>) -> Store {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut core, _) = listener.accept().await.unwrap();
        let length = core.read_u32().await.unwrap() as usize;
        core.read_exact(&mut vec![0; length - 4]).await.unwrap();
        // The login is accepted, and the connection is ready.
        core.write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
            .await
            .unwrap();
        core.read_u8().await.unwrap();
        reached.notify_one();
        release.notified().await;
    });
    let dsn = format!("postgres://lina_app@127.0.0.1:{port}/lina");
    soon(Store::connect(&dsn, 1)).await.unwrap()
}

#[tokio::test]
async fn a_check_waits_for_an_ending_that_does_not_hold_the_old_access_yet() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    server.answers(accept);
    let record = c.sign_in(&server.url, None).await;
    // The same files in a core that asks a database where the server is defined.
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let database = silent_database(Arc::clone(&reached), Arc::clone(&release)).await;
    let mut store = GrantStore::new(c.home.clone());
    store.registry = Some(Registry(database));
    let c = Client {
        home: c.home,
        rt: McpOAuthRuntime::from_store(store, None, None),
    };

    let ending = c.rt.proxy.revoke_grant(record.grant_id);
    let checking = async {
        reached.notified().await;
        let id = c.stored(&record).ended.expect("the ending is written").id;
        assert!(!c.rt.proxy.holds(id, record.grant_id));
        let mut checking = pin!(check(&c.rt, id));
        let early = checking.as_mut().now_or_never();
        assert!(early.is_none(), "the check answers before the ending");
        release.notify_one();
        checking.await
    };
    let (ended, Ok(checked)) = soon(join(ending, checking)).await else {
        panic!("the old access is held once the ending is through");
    };
    assert!(ended.unwrap());
    assert_eq!(checked["ended"][0]["check"]["outcome"], "accepted");
    c.end();
}

#[tokio::test]
async fn two_endings_at_once_end_each_sign_in_once() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    let alpha = c.sign_in_as("alpha", &server.url, None).await;
    let beta = c.sign_in_as("beta", &server.url, None).await;
    let first = if alpha.grant_id < beta.grant_id {
        &alpha
    } else {
        &beta
    };
    let store = Store::unconnected();
    let mut one = Box::pin(disconnect(&c.rt, &store, "mail", "default"));
    let mut other = Box::pin(disconnect(&c.rt, &store, "mail", "default"));
    // Both have begun and wait, in this order, before either has closed anything.
    let held = hold(&c, first).await;
    assert!(one.as_mut().now_or_never().is_none());
    assert!(other.as_mut().now_or_never().is_none());
    drop(held);
    let (Ok(one), Ok(other)) = soon(join(one, other)).await else {
        panic!("both endings succeed");
    };
    let ids = endings(&one);
    assert_eq!(ids.len(), 2);
    assert_eq!(ids["alpha"], ids["beta"]);
    assert_eq!(endings(&other), ids);
    // Answers after a check that is running; there is none left if both have ended.
    assert!(matches!(
        soon(check(&c.rt, ids["alpha"])).await,
        Ok(_) | Err(NotEnded::AccessGone)
    ));
    assert_eq!(server.methods().len(), 2, "one check for each sign-in");
    for record in [&alpha, &beta] {
        let left = c.stored(record);
        assert!(!left.active && left.tokens.access_token.is_empty());
        assert!(left.ended.unwrap().check.is_some());
    }
    c.end();
}

#[tokio::test]
async fn a_new_sign_in_waits_for_a_running_check_whose_late_result_leaves_it_alone() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    let old = c.sign_in(&server.url, None).await;
    let answering = server.held.lock().await;
    c.disconnect().await;
    soon(server.reached.notified()).await;
    let proxy = &c.rt.proxy;
    let previous = proxy.generation(old.grant_id, &old.key).await.unwrap();
    let mut signing_in = Box::pin(proxy.begin_sign_in(old.grant_id, &old.key, previous));
    assert!(signing_in.as_mut().now_or_never().is_none());
    drop(answering);
    let (turn, before, _) = soon(signing_in).await.unwrap();
    soon(proxy.checked.notified()).await;
    assert!(before.unwrap().ended.unwrap().check.is_some());
    c.sign_in(&server.url, None).await;
    drop(turn);

    // A result that comes even later, after the new grant is stored, changes nothing in it.
    let answering = server.held.lock().await;
    c.disconnect().await;
    soon(server.reached.notified()).await;
    let new = c.sign_in(&server.url, None).await;
    drop(answering);
    soon(proxy.checked.notified()).await;
    assert!(c.stored(&new) == new);
    assert!(proxy.issue_session_route_async(&new).await.is_ok());
    c.end();
}

#[tokio::test]
async fn a_check_whose_ending_a_new_sign_in_replaces_meanwhile_finds_no_such_ending() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    let proxy = &c.rt.proxy;

    // The check waits for a sign-in that is running. The first check found out nothing, so the old access is still held.
    server.answers(|_| StatusCode::SERVICE_UNAVAILABLE.into_response());
    let old = c.sign_in(&server.url, None).await;
    let id = c.disconnect().await["alpha"];
    soon(proxy.checked.notified()).await;
    let previous = proxy.generation(old.grant_id, &old.key).await.unwrap();
    let signing_in = proxy.begin_sign_in(old.grant_id, &old.key, previous);
    let (turn, _, _) = soon(signing_in).await.unwrap();
    let mut checking = Box::pin(check(&c.rt, id));
    assert!(checking.as_mut().now_or_never().is_none());
    let mut new = c.sign_in(&server.url, None).await;
    drop(turn);
    assert!(matches!(soon(checking).await, Err(NotEnded::UnknownEnding)));

    // The check waits for an act on the account, and nothing is held any more.
    server.answers(refuse);
    let id = c.disconnect().await["alpha"];
    soon(proxy.checked.notified()).await;
    let held = hold(&c, &new).await;
    let mut checking = Box::pin(check(&c.rt, id));
    assert!(checking.as_mut().now_or_never().is_none());
    new.generation += 1;
    c.rt.store.commit(&new).unwrap();
    drop(held);
    assert!(matches!(soon(checking).await, Err(NotEnded::UnknownEnding)));
    c.end();
}

#[tokio::test]
async fn a_check_that_cannot_be_stored_keeps_the_old_access_for_a_repeat() {
    let c = Client::start().await;
    let server = Server::start().await;
    c.configure(&server.url, json!({}));
    c.sign_in(&server.url, None).await;
    let answering = server.held.lock().await;
    let id = c.disconnect().await["alpha"];
    soon(server.reached.notified()).await;
    c.rt.store
        .set_write_hook(Some(Box::new(|_| Err(std::io::Error::other("disk full")))));
    drop(answering);
    soon(c.rt.proxy.checked.notified()).await;
    let left = c.ended();
    assert_eq!(left["check"], Value::Null);
    assert_eq!(left["remaining"], json!(["check", "at_provider"]));

    c.rt.store.set_write_hook(None);
    assert!(soon(check(&c.rt, id)).await.is_ok());
    let left = c.ended();
    assert_eq!(left["check"]["outcome"], "refused");
    assert_eq!(left["remaining"], json!(["at_provider"]));
    c.end();
}
