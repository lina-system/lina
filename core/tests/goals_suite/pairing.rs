use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::StreamExt as _;
use lina_core::outgoing;
use lina_core::permissions::PairingId;
use p256::SecretKey;
use p256::elliptic_curve::Generate as _;
use p256::elliptic_curve::sec1::ToSec1Point as _;
use reqwest::Method;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::net::{TcpListener, TcpStream};
use tokio_postgres::NoTls;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};
use uuid::Uuid;

use crate::magpie::Magpie;
use crate::server::{Core, OTHER_ADDRESS, OWNER_ADDRESS, TOKEN, owner_args, stand_in};
use crate::{
    api_json, api_req, db_init, open_todo, owner, start_gated, store, support, tmp_dir, urgent,
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const WAIT: Duration = Duration::from_secs(10);

fn ws_url(core: &Core, suffix: &str) -> String {
    let base = core
        .agents
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/agents")
        .unwrap();
    format!("ws://{base}/events{suffix}")
}

fn core_addr(core: &Core) -> &str {
    core.agents
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/api/lina/agents")
        .unwrap()
}

async fn ws_connect(core: &Core, suffix: &str, token: Option<&str>) -> Result<Socket, WsError> {
    let mut req = ws_url(core, suffix).into_client_request().unwrap();
    if let Some(t) = token {
        req.headers_mut().insert("x-lina-token", t.parse().unwrap());
    }
    connect_async(req).await.map(|(s, _)| s)
}

async fn next_ws_json(socket: &mut Socket) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for events ws frame");
        match tokio::time::timeout(left, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => return serde_json::from_str(&text).unwrap(),
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            other => panic!("unexpected ws frame while waiting for text: {other:?}"),
        }
    }
}

async fn next_ws_change(socket: &mut Socket) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for non-empty batch");
        match tokio::time::timeout(left, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let v: Value = serde_json::from_str(&text).unwrap();
                if v["events"].as_array().is_some_and(|a| !a.is_empty()) {
                    return v;
                }
            }
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            other => panic!("unexpected ws frame while waiting for change: {other:?}"),
        }
    }
}

async fn expect_closed_1008(socket: &mut Socket, pre_cursor: &str) {
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for 1008 close");
        match tokio::time::timeout(left, socket.next()).await {
            Ok(Some(Ok(Message::Close(Some(frame))))) => {
                eq! { frame.code, CloseCode::Policy, "expected 1008 Policy close, got {frame:?}" };
                return;
            }
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            Ok(Some(Ok(Message::Text(text)))) => {
                // An idle keepalive at the unchanged pre-removal cursor can be buffered before
                // removal commits on a slow runner; any new event or cursor advance must fail.
                let v: Value = serde_json::from_str(&text).unwrap();
                let is_pre_removal_idle = v["cursor"].as_str() == Some(pre_cursor)
                    && v["events"].as_array().is_some_and(Vec::is_empty)
                    && v.get("resync").is_none();
                if !is_pre_removal_idle {
                    panic!("removed pairing socket received a batch instead of closing: {text}");
                }
            }
            other => panic!("expected Close(1008), got {other:?}"),
        }
    }
}

async fn pair_device(core: &Core, name: &str) -> (String, String) {
    let (st, started) = api_json(
        core,
        Method::POST,
        "/pairings",
        Some(OWNER_ADDRESS),
        Some(&json!({"name": name})),
    )
    .await;
    eq! { st, 200, "{started}" };
    let code = started["code"].as_str().unwrap().to_owned();
    let (st, paired) = pair(core, &code).await;
    eq! { st, 200, "{paired}" };
    (
        paired["id"].as_str().unwrap().to_owned(),
        paired["token"].as_str().unwrap().to_owned(),
    )
}

async fn issue_ticket(core: &Core, token: &str) -> String {
    let r = api_req(Method::POST, core, "/events/ticket", Some(token), None)
        .send()
        .await
        .unwrap();
    eq! { r.status().as_u16(), 200 };
    let body: Value = r.json().await.unwrap();
    body["ticket"].as_str().unwrap().to_owned()
}

async fn remove_pairing(core: &Core, id: &str) -> (u16, Value) {
    api_json(
        core,
        Method::POST,
        &format!("/pairings/{id}/remove"),
        Some(OWNER_ADDRESS),
        Some(&json!({})),
    )
    .await
}

/// Holds the row of a pairing, so its removal waits there. The events lock would not do: the dispatcher takes it too, and
/// a test that sees the dispatcher wait goes on before the removal has begun.
async fn lock_pairing(dsn: &str, pairing: &str) -> (tokio_postgres::Client, i32) {
    let (client, conn) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client.batch_execute("BEGIN").await.unwrap();
    let pid: i32 = client
        .query_one(
            "SELECT pg_backend_pid() FROM permissions.pairings WHERE pairing_id::text = $1 FOR UPDATE",
            &[&pairing],
        )
        .await
        .unwrap()
        .get(0);
    (client, pid)
}

/// Holds the events lock, where a device that has passed the first look at its code waits before it may take the code.
async fn lock_events(dsn: &str) -> (tokio_postgres::Client, i32) {
    let (client, conn) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    client
        .batch_execute("BEGIN; SELECT pg_advisory_xact_lock(hashtextextended('public.events', 0));")
        .await
        .unwrap();
    let pid: i32 = client
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .unwrap()
        .get(0);
    (client, pid)
}

/// Counts only callers that have read or changed the pairings in their transaction: the dispatcher waits on the events
/// lock too, without having done either.
async fn wait_for_blocked_callers(dsn: &str, holder_pid: i32, callers: i64) {
    let (client, conn) = tokio_postgres::connect(dsn, NoTls).await.unwrap();
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let deadline = Instant::now() + WAIT;
    loop {
        let waiting: i64 = client
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid))
                   AND EXISTS (SELECT FROM pg_locks l WHERE l.pid = pg_stat_activity.pid AND l.granted
                       AND l.relation = 'permissions.pairings'::regclass)",
                &[&holder_pid],
            )
            .await
            .unwrap()
            .get(0);
        if waiting >= callers {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {callers} callers to block on the pairings"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn pair(core: &Core, code: &str) -> (u16, Value) {
    let r = api_req(Method::POST, core, "/pair", None, None)
        .json(&json!({"code": code}))
        .send()
        .await
        .unwrap();
    (r.status().as_u16(), r.json().await.unwrap())
}

async fn names(core: &Core, token: &str) -> Result<Vec<String>, (u16, Value)> {
    let r = api_req(Method::GET, core, "/pairings", Some(token), None)
        .send()
        .await
        .unwrap();
    let (st, body): (u16, Value) = (r.status().as_u16(), r.json().await.unwrap());
    if st != 200 {
        return Err((st, body));
    }
    Ok(body["pairings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().into())
        .collect())
}

#[tokio::test]
async fn each_device_holds_its_own_token_and_one_taken_back_is_refused_on_its_next_call() {
    let db = support::database("pairing");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing");
    let mut devices = Vec::new();
    for name in ["phone", "laptop"] {
        let (st, started) = api_json(
            &core,
            Method::POST,
            "/pairings",
            Some(OWNER_ADDRESS),
            Some(&json!({"name": name})),
        )
        .await;
        eq! { st, 200, "{started}" };
        let code = started["code"].as_str().unwrap().to_owned();
        let (st, paired) = pair(&core, &code).await;
        eq! { (st, &paired["id"]), (200, &started["id"]), "{paired}" };
        devices.push((
            code,
            paired["token"].as_str().unwrap().to_owned(),
            paired["id"].clone(),
        ));
    }
    let [(phone_code, phone, phone_id), (laptop_code, laptop, _)] =
        <[_; 2]>::try_from(devices).unwrap();
    eq! { names(&core, &phone).await.unwrap(), ["phone", "laptop"] };
    let path = format!("/pairings/{}/remove", phone_id.as_str().unwrap());
    let (st, removed) = api_json(
        &core,
        Method::POST,
        &path,
        Some(OWNER_ADDRESS),
        Some(&json!({})),
    )
    .await;
    eq! { (st, &removed["removed"]), (200, &json!(true)), "{removed}" };
    let (st, refused) = names(&core, &phone).await.unwrap_err();
    eq! { (st, &refused["error"]["code"]), (401, &json!("unauthorized")) };
    eq! { names(&core, &laptop).await.unwrap(), ["laptop"] };
    let (st, refused) = pair(&core, &phone_code).await;
    eq! { (st, &refused["error"]["code"]), (401, &json!("bad_code")) };
    for line in core.stderr() {
        for s in [&phone, &laptop, &phone_code, &laptop_code] {
            assert!(!line.contains(s.as_str()), "token or code in core output");
        }
    }
}

async fn start_pairing(core: &Core, name: &str) -> (String, String) {
    let (st, started) = api_json(
        core,
        Method::POST,
        "/pairings",
        Some(OWNER_ADDRESS),
        Some(&json!({"name": name})),
    )
    .await;
    eq! { st, 200, "{started}" };
    (
        started["id"].as_str().unwrap().to_owned(),
        started["code"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn an_expired_code_fails_the_code_check_and_pairs_nothing() {
    let db = support::database("pairing_expired");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing_expired");
    let (id, code) = start_pairing(&core, "phone").await;
    let id = Uuid::parse_str(&id).unwrap();
    let changed = owner(&db)
        .await
        .execute(
            "UPDATE permissions.pairings SET code_until = now() - interval '1 second' WHERE pairing_id = $1",
            &[&id],
        )
        .await
        .unwrap();
    eq! { changed, 1 };
    let (st, refused) = pair(&core, &code).await;
    eq! { (st, &refused["error"]["code"]), (401, &json!("bad_code")), "{refused}" };
    eq! { names(&core, TOKEN).await.unwrap(), Vec::<String>::new() };
}

#[tokio::test]
async fn a_shown_code_outlives_a_newer_one_and_two_devices_racing_for_it_get_one_token() {
    let db = support::database("pairing_race");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing_race");
    let (shown_id, shown) = start_pairing(&core, "phone").await;
    let (_, newer) = start_pairing(&core, "laptop").await;

    // Both redemptions pass the first look at the code before either may take it.
    let dsn = db.owner_dsn();
    let (locker, holder_pid) = lock_events(&dsn).await;
    let (first, second, ()) = tokio::join!(pair(&core, &shown), pair(&core, &shown), async {
        wait_for_blocked_callers(&dsn, holder_pid, 2).await;
        locker.batch_execute("COMMIT").await.unwrap();
    });
    let (won, lost) = if first.0 == 200 {
        (first, second)
    } else {
        (second, first)
    };
    eq! { (won.0, &won.1["id"]), (200, &json!(shown_id)) };
    eq! { (lost.0, &lost.1["error"]["code"]), (401, &json!("bad_code")) };
    eq! { names(&core, TOKEN).await.unwrap(), ["phone"] };
    let (st, _) = pair(&core, &newer).await;
    eq! { st, 200 };
}

#[tokio::test]
async fn a_paired_device_that_is_not_the_owner_s_cannot_approve_and_a_node_code_pairs_nothing() {
    let db = db_init("pairing_rights", &["alpha"]);
    db.lina_core(&["person", "set", "--lina-agent", "alpha"]);
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing_rights");
    let (_, token) = pair_device(&core, "phone").await;
    let call = async |method, path, body: Option<Value>| {
        let mut r = api_req(method, &core, path, Some(&token), Some(OTHER_ADDRESS));
        if let Some(b) = body {
            r = r.json(&b);
        }
        let r = r.send().await.unwrap();
        let status = r.status().as_u16();
        (status, r.json::<Value>().await.unwrap())
    };
    let (st, settings) = call(Method::GET, "/settings", None).await;
    eq! { (st, &settings["writable"]), (200, &json!(false)), "{settings}" };
    let (st, refused) = call(Method::POST, "/pairings", Some(json!({"name": "other"}))).await;
    eq! { (st, &refused["error"]["code"]), (403, &json!("not_owner_device")), "{refused}" };

    let (st, invite) = api_json(
        &core,
        Method::POST,
        "/nodes/invites",
        Some(OWNER_ADDRESS),
        Some(&json!({"name": "box"})),
    )
    .await;
    eq! { st, 200 };
    let node_code = invite["code"].as_str().unwrap();
    let (st, refused) = pair(&core, node_code).await;
    eq! { (st, &refused["error"]["code"]), (401, &json!("bad_code")), "{refused}" };
    eq! { names(&core, TOKEN).await.unwrap(), ["phone"] };
}

#[tokio::test]
async fn removing_a_pairing_closes_its_events_socket_with_1008_and_sends_no_later_batches() {
    let db = support::database("pairing_ws_close");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing_ws_close");
    let (phone_id, phone_tok) = pair_device(&core, "phone").await;

    let mut ws = ws_connect(&core, "", Some(&phone_tok)).await.unwrap();
    let initial = next_ws_json(&mut ws).await;
    eq! { initial["events"], json!([]) };
    let pre_cursor = initial["cursor"].as_str().unwrap().to_owned();

    let (st, body) = remove_pairing(&core, &phone_id).await;
    eq! { (st, &body["removed"]), (200, &json!(true)), "{body}" };

    // Trigger a store event so a still-open socket would receive a batch.
    let _ = pair_device(&core, "after").await;
    expect_closed_1008(&mut ws, &pre_cursor).await;
}

#[tokio::test]
async fn events_socket_closes_1008_if_pairing_is_removed_in_db_before_watch_fires() {
    let db = support::database("pairing_ws_db_removed");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing_ws_db_removed");
    let s = store(&db, 1).await;
    let (phone_id, phone_tok) = pair_device(&core, "phone").await;

    let mut ws = ws_connect(&core, "", Some(&phone_tok)).await.unwrap();
    let initial = next_ws_json(&mut ws).await;
    eq! { initial["events"], json!([]) };
    let pre_cursor = initial["cursor"].as_str().unwrap().to_owned();

    // Wait past GAP (300ms) so the next store event dispatches immediately, then mark the
    // pairing removed in Postgres without firing the in-process revocation watch.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let phone_uuid = Uuid::parse_str(&phone_id).unwrap();
    ex! {
        &s,
        "UPDATE permissions.pairings SET removed_at = now() WHERE pairing_id = $1",
        phone_uuid
    };

    let _ = pair_device(&core, "after").await;
    expect_closed_1008(&mut ws, &pre_cursor).await;
}

#[tokio::test]
async fn disconnecting_during_pair_remove_still_closes_the_removed_pairing_socket() {
    let db = support::database("pairing_remove_disconnect");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing_remove_disconnect");
    let (phone_id, phone_tok) = pair_device(&core, "phone").await;

    let mut ws = ws_connect(&core, "", Some(&phone_tok)).await.unwrap();
    let initial = next_ws_json(&mut ws).await;
    eq! { initial["events"], json!([]) };
    let pre_cursor = initial["cursor"].as_str().unwrap().to_owned();

    // Hold the pairing's row so pair_remove pauses inside its detached task, then drop the
    // HTTP client before releasing the lock.
    let dsn = db.owner_dsn();
    let (locker, holder_pid) = lock_pairing(&dsn, &phone_id).await;
    let mut tcp = TcpStream::connect(core_addr(&core)).await.unwrap();
    let req = format!(
        "POST /api/lina/pairings/{phone_id}/remove HTTP/1.1\r\n\
         Host: {}\r\n\
         x-lina-token: {TOKEN}\r\n\
         x-forwarded-for: {OWNER_ADDRESS}\r\n\
         content-type: application/json\r\n\
         content-length: 2\r\n\
         connection: close\r\n\r\n{{}}",
        core_addr(&core)
    );
    tcp.write_all(req.as_bytes()).await.unwrap();
    tcp.flush().await.unwrap();

    wait_for_blocked_callers(&dsn, holder_pid, 1).await;
    drop(tcp);
    tokio::time::sleep(Duration::from_millis(100)).await;
    locker.batch_execute("ROLLBACK").await.unwrap();
    drop(locker);

    expect_closed_1008(&mut ws, &pre_cursor).await;
    let (st, refused) = names(&core, &phone_tok).await.unwrap_err();
    eq! { (st, &refused["error"]["code"]), (401, &json!("unauthorized")) };
}

#[tokio::test]
async fn a_ticket_redeemed_around_removal_receives_no_batches() {
    let db = support::database("pairing_ticket_race");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing_ticket_race");
    let (phone_id, phone_tok) = pair_device(&core, "phone").await;

    let ticket_before = issue_ticket(&core, &phone_tok).await;
    let ticket_unused = issue_ticket(&core, &phone_tok).await;

    let mut ws_before = ws_connect(&core, &format!("?ticket={ticket_before}"), None)
        .await
        .unwrap();
    let before_initial = next_ws_json(&mut ws_before).await;
    eq! { before_initial["events"], json!([]) };
    let before_cursor = before_initial["cursor"].as_str().unwrap().to_owned();

    let (st, body) = remove_pairing(&core, &phone_id).await;
    eq! { (st, &body["removed"]), (200, &json!(true)), "{body}" };

    // Trigger a change after removal: the ticket-opened socket closes without receiving it.
    let (phone2_id, phone2_tok) = pair_device(&core, "phone2").await;
    expect_closed_1008(&mut ws_before, &before_cursor).await;

    // An unused ticket issued before removal is refused with 401.
    match ws_connect(&core, &format!("?ticket={ticket_unused}"), None).await {
        Err(WsError::Http(r)) => eq! { r.status().as_u16(), 401 },
        other => panic!("expected 401 for revoked ticket, got {other:?}"),
    }

    // Redeem a ticket while removal is in-flight: once removal commits, the socket closes with
    // 1008 and receives no subsequent batches.
    let ticket_race = issue_ticket(&core, &phone2_tok).await;
    let dsn = db.owner_dsn();
    let (locker, holder_pid) = lock_pairing(&dsn, &phone2_id).await;
    let remove_url = format!(
        "{}/pairings/{phone2_id}/remove",
        core.agents.strip_suffix("/agents").unwrap()
    );
    let remove_task = tokio::spawn(async move {
        lina_core::http_client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(remove_url)
            .header("x-lina-token", TOKEN)
            .header("x-forwarded-for", OWNER_ADDRESS)
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    });
    wait_for_blocked_callers(&dsn, holder_pid, 1).await;

    let mut ws_race = ws_connect(&core, &format!("?ticket={ticket_race}"), None)
        .await
        .unwrap();
    let race_initial = next_ws_json(&mut ws_race).await;
    eq! { race_initial["events"], json!([]) };
    let race_cursor = race_initial["cursor"].as_str().unwrap().to_owned();

    locker.batch_execute("ROLLBACK").await.unwrap();
    drop(locker);
    eq! { remove_task.await.unwrap(), 200 };

    let _ = pair_device(&core, "after_race").await;
    expect_closed_1008(&mut ws_race, &race_cursor).await;
}

#[tokio::test]
async fn other_pairings_and_app_token_events_sockets_stay_open_when_one_pairing_is_removed() {
    let db = support::database("pairing_ws_others_stay");
    let magpie = Magpie::start(Vec::new());
    let (core, _) = start_gated(&db, &magpie, "pairing_ws_others_stay");
    let (phone_id, phone_tok) = pair_device(&core, "phone").await;
    let (_laptop_id, laptop_tok) = pair_device(&core, "laptop").await;

    let laptop_ticket = issue_ticket(&core, &laptop_tok).await;
    let mut ws_phone = ws_connect(&core, "", Some(&phone_tok)).await.unwrap();
    let mut ws_laptop = ws_connect(&core, &format!("?ticket={laptop_ticket}"), None)
        .await
        .unwrap();
    let mut ws_app = ws_connect(&core, "", Some(TOKEN)).await.unwrap();

    let phone_initial = next_ws_json(&mut ws_phone).await;
    eq! { phone_initial["events"], json!([]) };
    let phone_cursor = phone_initial["cursor"].as_str().unwrap().to_owned();
    eq! { next_ws_json(&mut ws_laptop).await["events"], json!([]) };
    eq! { next_ws_json(&mut ws_app).await["events"], json!([]) };

    let (st, body) = remove_pairing(&core, &phone_id).await;
    eq! { (st, &body["removed"]), (200, &json!(true)), "{body}" };
    expect_closed_1008(&mut ws_phone, &phone_cursor).await;

    // Trigger a change: both the other pairing's socket and the app token socket stay open and get it.
    let _ = pair_device(&core, "tablet").await;
    let laptop_batch = next_ws_change(&mut ws_laptop).await;
    let app_batch = next_ws_change(&mut ws_app).await;
    ok! { !laptop_batch["events"].as_array().unwrap().is_empty() };
    ok! { !app_batch["events"].as_array().unwrap().is_empty() };
}

#[tokio::test]
async fn removing_a_pairing_ends_its_talk_reply_stream_while_the_turn_still_finishes() {
    let db = support::database("pairing_talk_stream");
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--display-name",
        "Alpha",
    ]);
    let magpie = Magpie::start(Vec::new());
    let dir = tmp_dir("pairing_talk_stream");
    let mut args = owner_args(&dir);
    // Only the stand-in reads the `await:` script below.
    args.extend(["--engine".into(), stand_in().to_str().unwrap().into()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let core = Core::start_with_args(&db, &magpie, &args);
    let (phone_id, phone_tok) = pair_device(&core, "phone").await;

    let gate = dir.join("release");
    let reply_line = json!({
        "type": "message",
        "id": "r1",
        "message": {
            "role": "assistant",
            "content": [{"type": "text", "text": "Still working."}]
        }
    });
    let prompt = format!(
        "await:{}",
        json!([
            {"type": "piece", "answer": "1", "text": "Still "},
            {"type": "wait", "file": gate.to_str().unwrap()},
            {"type": "piece", "answer": "1", "text": "working."},
            {"type": "line", "line": reply_line.to_string()},
        ])
    );

    let mut res = api_req(
        Method::POST,
        &core,
        "/agents/alpha/talk",
        Some(&phone_tok),
        None,
    )
    .json(&json!({"parts": [{"type": "text", "text": prompt}]}))
    .send()
    .await
    .unwrap();
    eq! { res.status().as_u16(), 200 };

    // Read until the stream has started delivering assistant deltas so we revoke mid-stream.
    let mut seen = String::new();
    let deadline = Instant::now() + WAIT;
    while !seen.contains("event: assistant.delta") {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "timed out waiting for talk stream start: {seen}"
        );
        let chunk = tokio::time::timeout(left, res.chunk())
            .await
            .unwrap()
            .unwrap()
            .unwrap_or_else(|| panic!("talk stream ended before delivering initial chunk: {seen}"));
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }

    // Revoke the pairing while the engine is still waiting on the gate file.
    let (st, body) = remove_pairing(&core, &phone_id).await;
    eq! { (st, &body["removed"]), (200, &json!(true)), "{body}" };

    // The talk reply stream must end immediately without waiting for the turn to finish.
    let end_deadline = Instant::now() + WAIT;
    loop {
        let left = end_deadline.saturating_duration_since(Instant::now());
        assert!(
            !left.is_zero(),
            "talk stream did not close after pairing removal"
        );
        match tokio::time::timeout(left, res.chunk())
            .await
            .unwrap()
            .unwrap()
        {
            Some(chunk) => seen.push_str(&String::from_utf8_lossy(&chunk)),
            None => break,
        }
    }
    ok! { !seen.contains("event: run.completed"), "revoked stream should not receive run.completed: {seen}" };
    ok! { !seen.contains("event: assistant.completed"), "revoked stream should not receive assistant.completed: {seen}" };
    ok! { seen.split("event: assistant.delta").skip(1).all(|part| !part.contains("working.")), "revoked stream should not receive frames emitted after removal: {seen}" };

    // Release the engine gate and confirm the turn itself finishes and persists its full reply.
    std::fs::write(&gate, b"go").unwrap();
    let done_deadline = Instant::now() + WAIT;
    loop {
        let (st, history) = api_json(&core, Method::GET, "/agents/alpha/talk", None, None).await;
        eq! { st, 200 };
        let finished = history["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|m| {
                m["role"] == "assistant"
                    && m["content"]
                        .as_str()
                        .is_some_and(|t| t.contains("Still working."))
            });
        if finished {
            break;
        }
        assert!(
            Instant::now() < done_deadline,
            "turn did not finish after pairing removal: {history}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// lina#2146: only the pairing whose device a push went to reads what it says, and no longer once it is removed.
#[tokio::test(flavor = "multi_thread")]
async fn a_push_is_read_only_over_the_session_of_the_pairing_it_was_sent_to() {
    let db = db_init("pairing_push_read", &["alpha"]);
    let s = store(&db, 1).await;
    let magpie = Magpie::start(Vec::new());
    let owned = owner_args(&tmp_dir("pairing_push_read"));
    let args: Vec<&str> = owned.iter().map(String::as_str).collect();
    let core = Core::launch(&db, &magpie, &[], &args);
    let (phone_id, phone) = pair_device(&core, "phone").await;
    let (_, laptop) = pair_device(&core, "laptop").await;
    open_todo(&s, "alpha", urgent("Pick the venue"))
        .await
        .unwrap();
    // Released here, so the new device is given the push without waiting for the core's dispatcher.
    sh! { &s, |tx| outgoing::dispatch_due(tx, outgoing::now_utc(), "UTC").await };
    let pairing = Some(PairingId(Uuid::parse_str(&phone_id).unwrap()));
    let endpoint = "https://push.example/phone";
    sh! { &s, |tx| lina_core::push::push_subscribe(tx, endpoint, &[4; 65], &[7; 16], None, pairing).await };
    let wake: String = q1! { &s, "SELECT wake_id FROM public.pushes" };
    let read = async |tok: Option<&str>, wake: &str| {
        let path = format!("/push/messages/{wake}");
        let r = api_req(Method::GET, &core, &path, tok, None)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json::<Value>().await.unwrap())
    };
    let (status, said) = read(Some(&phone), &wake).await;
    eq! { (status, &said["title"]), (200, &json!("Pick the venue")) };
    for (tok, wake, refused) in [
        (Some(laptop.as_str()), wake.as_str(), 404),
        (Some(TOKEN), &wake, 404),
        (Some(&phone), "not-a-push", 404),
        (Some(&phone), "a%00b", 404),
        (None, &wake, 401),
    ] {
        eq! { read(tok, wake).await.0, refused };
    }
    eq! { remove_pairing(&core, &phone_id).await.0, 200 };
    eq! { read(Some(&phone), &wake).await.0, 401 };
    let left: i64 = q1! { &s, "SELECT count(*) FROM public.push_subscriptions" };
    eq! { left, 0 };
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_pairing_deletes_its_push_subscriptions_and_stops_future_push_notices() {
    let db = support::database("pairing_push_stop");
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--display-name",
        "Alpha",
    ]);
    let s = store(&db, 1).await;
    let magpie = Magpie::start(Vec::new());
    let vapid_key = URL_SAFE_NO_PAD.encode(SecretKey::generate().to_bytes());

    let taken: Arc<Mutex<Vec<String>>> = Arc::default();
    let app = Router::new()
        .route(
            "/{device}",
            post(
                |State(taken): State<Arc<Mutex<Vec<String>>>>,
                 Path(device): Path<String>,
                 _body: Bytes| async move {
                    taken.lock().unwrap().push(device);
                    StatusCode::CREATED
                },
            ),
        )
        .with_state(Arc::clone(&taken));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tmp_dir("pairing_push_stop");
    let owned = owner_args(&dir);
    let args: Vec<&str> = owned.iter().map(String::as_str).collect();
    let core = Core::launch(
        &db,
        &magpie,
        &[("LINA_PUSH_VAPID_PRIVATE_KEY", vapid_key.as_str())],
        &args,
    );

    let (phone_id, phone_tok) = pair_device(&core, "phone").await;
    let (laptop_id, laptop_tok) = pair_device(&core, "laptop").await;

    // Subscribe both devices through the HTTP endpoint using their pairing tokens.
    let sub_body = |name: &str| {
        let key = SecretKey::generate();
        let p256dh = URL_SAFE_NO_PAD.encode(key.public_key().to_sec1_point(false).as_bytes());
        let mut auth = [0u8; 16];
        getrandom::fill(&mut auth).unwrap();
        json!({
            "endpoint": format!("https://fcm.googleapis.com/fcm/send/{name}"),
            "expirationTime": null,
            "keys": {
                "p256dh": p256dh,
                "auth": URL_SAFE_NO_PAD.encode(auth),
            }
        })
    };
    for (name, tok) in [("phone", &phone_tok), ("laptop", &laptop_tok)] {
        let r = api_req(Method::POST, &core, "/push/subscriptions", Some(tok), None)
            .json(&sub_body(name))
            .send()
            .await
            .unwrap();
        eq! { r.status().as_u16(), 200 };
    }

    // Verify pairing_id was recorded on both rows, then point their endpoints at our local push sink.
    let phone_uuid = Uuid::parse_str(&phone_id).unwrap();
    let laptop_uuid = Uuid::parse_str(&laptop_id).unwrap();
    let phone_recorded: Option<Uuid> = q1! {
        &s,
        "SELECT pairing_id FROM public.push_subscriptions WHERE endpoint = 'https://fcm.googleapis.com/fcm/send/phone'"
    };
    let laptop_recorded: Option<Uuid> = q1! {
        &s,
        "SELECT pairing_id FROM public.push_subscriptions WHERE endpoint = 'https://fcm.googleapis.com/fcm/send/laptop'"
    };
    eq! { phone_recorded, Some(phone_uuid) };
    eq! { laptop_recorded, Some(laptop_uuid) };

    let phone_local = format!("{origin}/phone");
    let laptop_local = format!("{origin}/laptop");
    ex! {
        &s,
        "UPDATE public.push_subscriptions SET endpoint = $1 WHERE pairing_id = $2",
        phone_local,
        phone_uuid
    };
    ex! {
        &s,
        "UPDATE public.push_subscriptions SET endpoint = $1 WHERE pairing_id = $2",
        laptop_local,
        laptop_uuid
    };

    // Remove phone: its push subscription is deleted in the same transaction, laptop's remains.
    let (st, body) = remove_pairing(&core, &phone_id).await;
    eq! { (st, &body["removed"]), (200, &json!(true)), "{body}" };

    let remaining: Vec<Option<Uuid>> = sh! { &s, |tx| {
        Ok(tx
            .query("SELECT pairing_id FROM public.push_subscriptions", &[])
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    } };
    eq! { remaining, vec![Some(laptop_uuid)] };

    // Open a todo so the push sender runs a round: laptop receives it, phone does not.
    open_todo(&s, "alpha", urgent("Confirm shipping address"))
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !taken.lock().unwrap().iter().any(|d| d == "laptop") {
        assert!(
            Instant::now() < deadline,
            "laptop did not receive push notice"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let received = taken.lock().unwrap().clone();
    eq! { received, vec!["laptop".to_owned()] };
}

#[tokio::test(flavor = "multi_thread")]
async fn removing_a_pairing_mid_push_sweep_discards_its_already_queued_delivery() {
    let db = support::database("pairing_push_mid_sweep");
    db.lina_core(&[
        "agent",
        "set",
        "alpha",
        "--model",
        "test-model",
        "--display-name",
        "Alpha",
    ]);
    let s = store(&db, 1).await;
    let magpie = Magpie::start(Vec::new());
    let vapid_key = URL_SAFE_NO_PAD.encode(SecretKey::generate().to_bytes());

    #[derive(Clone)]
    struct MidSweepSink {
        taken: Arc<Mutex<Vec<String>>>,
        arrived: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }

    let taken: Arc<Mutex<Vec<String>>> = Arc::default();
    let first_arrived = Arc::new(tokio::sync::Notify::new());
    let release_first = Arc::new(tokio::sync::Notify::new());
    let sink_state = MidSweepSink {
        taken: Arc::clone(&taken),
        arrived: Arc::clone(&first_arrived),
        release: Arc::clone(&release_first),
    };
    let app = Router::new()
        .route(
            "/{device}",
            post(
                |State(sink): State<MidSweepSink>, Path(device): Path<String>, _body: Bytes| async move {
                    if device == "first" {
                        sink.arrived.notify_one();
                        sink.release.notified().await;
                    }
                    sink.taken.lock().unwrap().push(device);
                    StatusCode::CREATED
                },
            ),
        )
        .with_state(sink_state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tmp_dir("pairing_push_mid_sweep");
    let owned = owner_args(&dir);
    let args: Vec<&str> = owned.iter().map(String::as_str).collect();
    let core = Core::launch(
        &db,
        &magpie,
        &[("LINA_PUSH_VAPID_PRIVATE_KEY", vapid_key.as_str())],
        &args,
    );

    let (_a_id, a_tok) = pair_device(&core, "dev-a").await;
    let (_b_id, b_tok) = pair_device(&core, "dev-b").await;

    let sub_body = |name: &str| {
        let key = SecretKey::generate();
        let p256dh = URL_SAFE_NO_PAD.encode(key.public_key().to_sec1_point(false).as_bytes());
        let mut auth = [0u8; 16];
        getrandom::fill(&mut auth).unwrap();
        json!({
            "endpoint": format!("https://fcm.googleapis.com/fcm/send/{name}"),
            "expirationTime": null,
            "keys": {
                "p256dh": p256dh,
                "auth": URL_SAFE_NO_PAD.encode(auth),
            }
        })
    };
    for (name, tok) in [("dev-a", &a_tok), ("dev-b", &b_tok)] {
        let r = api_req(Method::POST, &core, "/push/subscriptions", Some(tok), None)
            .json(&sub_body(name))
            .send()
            .await
            .unwrap();
        eq! { r.status().as_u16(), 200 };
    }

    // Order by subscription_id so we know which pairing sweep() sends to first and which is queued second.
    let ordered: Vec<Uuid> = sh! { &s, |tx| {
        Ok(tx
            .query(
                "SELECT pairing_id FROM public.push_subscriptions ORDER BY subscription_id",
                &[],
            )
            .await?
            .iter()
            .map(|r| r.get(0))
            .collect())
    } };
    eq! { ordered.len(), 2 };
    let (first_uuid, second_uuid) = (ordered[0], ordered[1]);

    let first_local = format!("{origin}/first");
    let second_local = format!("{origin}/second");
    ex! {
        &s,
        "UPDATE public.push_subscriptions SET endpoint = $1 WHERE pairing_id = $2",
        first_local,
        first_uuid
    };
    ex! {
        &s,
        "UPDATE public.push_subscriptions SET endpoint = $1 WHERE pairing_id = $2",
        second_local,
        second_uuid
    };

    // Trigger a single sweep containing both devices, pause while sending to `first`, remove `second`,
    // then let the sweep continue: `second` must not receive its already-queued delivery.
    open_todo(&s, "alpha", urgent("Approve mid-sweep check"))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(20), first_arrived.notified())
        .await
        .expect("push sweep did not reach first device");

    let (st, body) = remove_pairing(&core, &second_uuid.to_string()).await;
    eq! { (st, &body["removed"]), (200, &json!(true)), "{body}" };

    release_first.notify_one();
    let deadline = Instant::now() + Duration::from_secs(10);
    while taken.lock().unwrap().is_empty() {
        assert!(
            Instant::now() < deadline,
            "first device delivery did not complete"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(3500)).await;
    let received = taken.lock().unwrap().clone();
    eq! { received, vec!["first".to_owned()] };
}
