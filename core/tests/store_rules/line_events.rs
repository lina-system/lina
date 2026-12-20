//! The history of the brain's lines (migration 0181): each writer leaves its row in the same transaction as its
//! change, the owner's rights alone write the table, and a row goes with its line.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

const ROOM_A: &str = "messages:discord:room-a";
const ROOM_B: &str = "messages:discord:room-b";
const SAIL: &str = "the sailboat is red";

async fn msg(o: &Client, uid: &str, room: &str) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, scope, role, content, content_sha256, conversation_id) VALUES ($1, 'messages', 'agents', 'user', $3, 'x', $2) RETURNING message_id";
    one(o, q, &[&uid, &room, &format!("seen in {uid}")]).await
}

async fn ch_msg(o: &Client, key: &str) -> i64 {
    let q = "WITH account AS (INSERT INTO memory.channel_accounts (channel, key) VALUES ('signal', 'me') ON CONFLICT (channel, key) DO UPDATE SET key = excluded.key RETURNING account_id),
                  room AS (INSERT INTO memory.channel_rooms (account_id, key) SELECT account_id, 'room' FROM account ON CONFLICT (account_id, key) DO UPDATE SET key = excluded.key RETURNING room_id, account_id)
             INSERT INTO memory.channel_messages (room_id, key, sender, ts, text, live) SELECT room_id, $1, account_id, now(), 'the sailboat is red', true FROM room RETURNING message_id";
    one(o, q, &[&key]).await
}

async fn page(a: &Client) -> String {
    one(a, "SELECT memory.page_of('person:soren', false)", &[]).await
}

async fn add(a: &Client, p: &str, t: &str, s: &[i64]) -> Option<i64> {
    one(
        a,
        "SELECT memory.add_line($1, NULL, current_date, $2, $3)",
        &[&p, &t, &s],
    )
    .await
}

async fn events(o: &Client) -> Vec<(String, Vec<i64>, Option<i64>)> {
    q3(
        o,
        "SELECT kind, sources, channel_source FROM memory.line_events ORDER BY event_id",
        &[],
    )
    .await
}

fn ev(k: &str, s: &[i64], c: Option<i64>) -> (String, Vec<i64>, Option<i64>) {
    (k.to_owned(), s.to_vec(), c)
}

#[tokio::test]
async fn the_same_add_line_twice_writes_added_then_repeated_and_nothing_else() {
    let (db, o) = open_owner("line_events_add").await;
    let (first, later) = (
        msg(&o, "messages:first", ROOM_A).await,
        msg(&o, "messages:later", ROOM_B).await,
    );
    let alpha = agent(&db, "alpha").await;
    let p = page(&alpha).await;
    let line = add(&alpha, &p, SAIL, &[first]).await.unwrap();
    check! {
        add(&alpha, &p, SAIL, &[later]).await => None;
        events(&o).await => [ev("added", &[first], None), ev("repeated", &[later], None)];
        count_of(&o, "SELECT count(*) FROM memory.line_events WHERE line_id = $1", &[&line]).await => 2;
    }
}

#[tokio::test]
async fn a_channel_line_records_its_channel_source_when_added_and_when_repeated() {
    let (db, o) = open_owner("line_events_channel").await;
    let (first, later) = (ch_msg(&o, "one").await, ch_msg(&o, "two").await);
    let alpha = agent(&db, "alpha").await;
    let p = page(&alpha).await;
    let call = "SELECT memory.add_channel_line($1, NULL, current_date, $2, $3)";
    let line: i64 = one(&alpha, call, &[&p, &SAIL, &first]).await;
    let again: Option<i64> = one(&alpha, call, &[&p, &SAIL, &later]).await;
    check! {
        again => None;
        events(&o).await => [ev("added", &[], Some(first)), ev("repeated", &[], Some(later))];
        q1::<i64>(&o, "SELECT message_id FROM memory.line_channel_sources WHERE line_id = $1", &[&line]).await => [first];
    }
}

#[tokio::test]
async fn each_confirmation_writes_confirmed_with_its_message() {
    let (db, o) = open_owner("line_events_confirm").await;
    let (first, later) = (
        msg(&o, "messages:first", ROOM_A).await,
        msg(&o, "messages:later", ROOM_B).await,
    );
    let (pier, pier_by) = (
        msg(&o, "messages:pier", ROOM_A).await,
        msg(&o, "messages:pier-by", ROOM_B).await,
    );
    let alpha = agent(&db, "alpha").await;
    let p = page(&alpha).await;
    seq! {
        add(&alpha, &p, SAIL, &[first]).await.unwrap(); add(&alpha, &p, SAIL, &[later]).await;
        exec(&alpha, "SELECT memory.confirm_repeated()").await; exec(&alpha, "SELECT memory.confirm_repeated()").await;
    }
    check! { events(&o).await => [ev("added", &[first], None), ev("repeated", &[later], None), ev("confirmed", &[later], None)]; }
    let line = add(&alpha, &p, "the pier closes at dusk", &[pier])
        .await
        .unwrap();
    seq! { run(&alpha, "SELECT memory.confirm_line($1, $2)", &[&line, &pier_by]).await; assert_eq!(events(&o).await.pop().unwrap(), ev("confirmed", &[pier_by], None)); }
}

#[tokio::test]
async fn set_compiled_writes_replaced_with_the_old_text_cut_and_nothing_for_the_same_text() {
    let (db, o) = open_owner("line_events_compiled").await;
    let alpha = agent(&db, "alpha").await;
    let p = page(&alpha).await;
    let long = "a".repeat(400);
    table! { |t| { run(&alpha, "SELECT memory.set_compiled($1, $2)", &[&p, &t]).await; }; long.as_str(); "short"; "short"; }
    let q = "SELECT line_id, kind, before, after FROM memory.line_events WHERE page_slug = $1 ORDER BY event_id";
    let rows: Vec<(Option<i64>, String, String, String)> = o
        .query(q, &[&p])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let rep = "replaced".to_owned();
    check! { rows => [(None, rep.clone(), String::new(), "a".repeat(300)), (None, rep, "a".repeat(300), "short".to_owned())]; }
}

#[tokio::test]
async fn an_agent_cannot_touch_the_history_or_call_write_line() {
    let (db, o) = open_owner("line_events_grants").await;
    let first = msg(&o, "messages:first", ROOM_A).await;
    let alpha = agent(&db, "alpha").await;
    let p = page(&alpha).await;
    add(&alpha, &p, SAIL, &[first]).await.unwrap();
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "SELECT * FROM memory.line_events"; "INSERT INTO memory.line_events (page_slug, kind) VALUES ('x', 'added')";
        "UPDATE memory.line_events SET kind = 'added'"; "DELETE FROM memory.line_events";
        "SELECT memory.write_line('x', NULL, current_date, 'x', '{}', NULL, '{}', 'used', NULL, NULL)";
    }
}

#[tokio::test]
async fn deleting_a_source_message_deletes_its_lines_events() {
    let (db, o) = open_owner("line_events_cascade").await;
    let first = msg(&o, "messages:first", ROOM_A).await;
    let alpha = agent(&db, "alpha").await;
    let p = page(&alpha).await;
    seq! {
        add(&alpha, &p, SAIL, &[first]).await.unwrap();
        assert_eq!(events(&o).await.len(), 1);
        run(&o, "DELETE FROM talk.messages WHERE message_id = $1", &[&first]).await;
        assert_eq!(events(&o).await, []);
    }
}
