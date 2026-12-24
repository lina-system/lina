use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::magpie::Magpie;
use crate::server::{Core, TOKEN};
use crate::{db_init, store};

pub(crate) type Socket = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const WAIT: Duration = Duration::from_secs(10);

pub(crate) async fn ws(core: &Core, since: Option<&str>) -> Socket {
    ws_from(core, since, None).await
}

pub(crate) async fn ws_from(core: &Core, since: Option<&str>, from: Option<&str>) -> Socket {
    let base = core
        .agents
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/agents")
        .unwrap();
    let q = since.map_or(String::new(), |s| format!("?since={s}"));
    let mut req = format!("ws://{base}/events{q}")
        .into_client_request()
        .unwrap();
    req.headers_mut()
        .insert("x-lina-token", TOKEN.parse().unwrap());
    if let Some(from) = from {
        req.headers_mut()
            .insert("x-forwarded-for", from.parse().unwrap());
    }
    connect_async(req).await.unwrap().0
}

pub(crate) async fn next_json(socket: &mut Socket) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for events ws frame");
        match tokio::time::timeout(left, socket.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => return serde_json::from_str(&text).unwrap(),
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            other => panic!("unexpected ws frame: {other:?}"),
        }
    }
}

async fn insert_events(s: &lina_core::store::Store, count: i32, prefix: &str) {
    sc! { s, "alpha", |tx| {
        tx.execute(
            "INSERT INTO public.events (source, kind, id) \
             SELECT 'talk', 'message', $2 || '-' || g FROM generate_series(1, $1) AS g",
            &[&count, &prefix],
        )
        .await?;
        Ok(())
    } };
}

fn split_cursor(msg: &Value) -> (String, i64) {
    let cursor = msg["cursor"].as_str().expect("cursor is a string");
    let (boot, seq) = cursor
        .split_once('.')
        .unwrap_or_else(|| panic!("expected <boot>.<seq> cursor, got {cursor:?}"));
    assert!(!boot.is_empty(), "boot id must be non-empty: {cursor:?}");
    (boot.to_owned(), seq.parse().expect("seq is an integer"))
}

#[tokio::test]
async fn a_cursor_from_before_a_restart_gets_a_resync_even_when_in_range() {
    let db = db_init("events_restart_resync", &["alpha"]);
    let s = store(&db, 1).await;
    let magpie = Magpie::start(Vec::new());

    let core1 = Core::start(&db, &magpie);
    let mut sock1 = ws(&core1, None).await;
    let tail1 = next_json(&mut sock1).await;
    eq! { tail1["events"], json!([]) };
    let old_cursor = tail1["cursor"].as_str().unwrap().to_owned();
    let seq1 = s.last_event().await.unwrap();
    drop(sock1);
    drop(core1);

    insert_events(&s, 2, "after").await;
    let last = s.last_event().await.unwrap();
    ok! { (0..=last).contains(&seq1) && last - seq1 <= 500 };

    let core2 = Core::start(&db, &magpie);
    let mut sock2 = ws(&core2, Some(&old_cursor)).await;
    let first = next_json(&mut sock2).await;
    eq! { first["resync"], json!(true), "{first}" };
    let (boot1, _) = split_cursor(&tail1);
    let (boot2, seq2) = split_cursor(&first);
    eq! { seq2, last };
    ne! { boot2, boot1 };

    let mut caught_up = ws(&core2, first["cursor"].as_str()).await;
    let idle = next_json(&mut caught_up).await;
    eq! { idle, json!({"cursor": first["cursor"], "events": []}) };
}

#[tokio::test]
async fn a_cursor_from_the_running_core_up_to_500_behind_gets_only_later_events() {
    let db = db_init("events_within_backlog", &["alpha"]);
    let s = store(&db, 1).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);

    let mut tail_sock = ws(&core, None).await;
    let tail = next_json(&mut tail_sock).await;
    eq! { tail["events"], json!([]) };
    let (boot, _) = split_cursor(&tail);

    insert_events(&s, 2, "early").await;
    let mut mid_sock = ws(&core, tail["cursor"].as_str()).await;
    let mid = next_json(&mut mid_sock).await;
    ok! { mid.get("resync").is_none(), "{mid}" };
    let mid_ids: Vec<&str> = mid["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    eq! { mid_ids, ["early-1", "early-2"] };
    let mid_cursor = mid["cursor"].as_str().unwrap().to_owned();

    insert_events(&s, 500, "bulk").await;
    let last = s.last_event().await.unwrap();
    let mut within = ws(&core, Some(&mid_cursor)).await;
    let batch = next_json(&mut within).await;
    ok! { batch.get("resync").is_none(), "{batch}" };
    eq! { batch["cursor"], json!(format!("{boot}.{last}")) };
    let events = batch["events"].as_array().unwrap();
    eq! { events.len(), 500 };
    eq! { events.first().unwrap()["id"], json!("bulk-1") };
    eq! { events.last().unwrap()["id"], json!("bulk-500") };
}

#[tokio::test]
async fn a_cursor_from_the_running_core_beyond_500_or_ahead_gets_a_resync() {
    let db = db_init("events_beyond_or_ahead", &["alpha"]);
    let s = store(&db, 1).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);

    let mut tail_sock = ws(&core, None).await;
    let tail = next_json(&mut tail_sock).await;
    let (boot, _) = split_cursor(&tail);

    insert_events(&s, 501, "bulk").await;
    let last = s.last_event().await.unwrap();
    let want = json!({"cursor": format!("{boot}.{last}"), "resync": true});

    let mut behind = ws(&core, tail["cursor"].as_str()).await;
    eq! { next_json(&mut behind).await, want };

    let mut ahead = ws(&core, Some(&format!("{boot}.{}", last + 1))).await;
    eq! { next_json(&mut ahead).await, want };
}

#[tokio::test]
async fn an_old_numeric_cursor_gets_a_resync() {
    let db = db_init("events_old_numeric", &["alpha"]);
    let s = store(&db, 1).await;
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&db, &magpie);

    insert_events(&s, 2, "ev").await;
    let last = s.last_event().await.unwrap();
    let mut tail_sock = ws(&core, None).await;
    let tail = next_json(&mut tail_sock).await;
    let tail_cursor = tail["cursor"].as_str().unwrap();

    for since in [(last - 1).to_string(), last.to_string()] {
        let mut sock = ws(&core, Some(&since)).await;
        let msg = next_json(&mut sock).await;
        eq! { msg["resync"], json!(true), "since={since}: {msg}" };
        eq! { msg["cursor"], json!(tail_cursor), "since={since}: {msg}" };
    }
    let (_, tail_seq) = split_cursor(&tail);
    eq! { tail_seq, last };
}
