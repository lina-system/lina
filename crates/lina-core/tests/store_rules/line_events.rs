//! The history of the brain's lines (migration 0181): each writer leaves its row in the same transaction as its
//! change, the owner's rights alone write the table, and a row goes with its line.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{agent, connect, support};

const ROOM_A: &str = "messages:discord:room-a";
const ROOM_B: &str = "messages:discord:room-b";
const SAIL: &str = "the sailboat is red";

async fn message(owner: &Client, uid: &str, room: &str) -> i64 {
    let content = format!("seen in {uid}");
    owner
        .query_one(
            "INSERT INTO memory.messages (uid, source, scope, role, content, content_sha256, conversation_id)
             VALUES ($1, 'messages', 'agents', 'user', $3, 'x', $2)
             RETURNING message_id",
            &[&uid, &room, &content],
        )
        .await
        .unwrap()
        .get(0)
}

async fn channel_message(owner: &Client, key: &str) -> i64 {
    owner
        .query_one(
            "WITH account AS (
                 INSERT INTO channel.accounts (channel, key) VALUES ('signal', 'me')
                 ON CONFLICT (channel, key) DO UPDATE SET key = excluded.key RETURNING account_id
             ), room AS (
                 INSERT INTO channel.rooms (account_id, key) SELECT account_id, 'room' FROM account
                 ON CONFLICT (account_id, key) DO UPDATE SET key = excluded.key RETURNING room_id, account_id
             )
             INSERT INTO channel.messages (room_id, key, sender, ts, text, live)
             SELECT room_id, $1, account_id, now(), 'the sailboat is red', true FROM room
             RETURNING message_id",
            &[&key],
        )
        .await
        .unwrap()
        .get(0)
}

async fn page(alpha: &Client) -> String {
    alpha
        .query_one("SELECT brain.person_page('soren', false)", &[])
        .await
        .unwrap()
        .get(0)
}

async fn add(alpha: &Client, page: &str, text: &str, sources: &[i64]) -> Option<i64> {
    alpha
        .query_one(
            "SELECT brain.add_line($1, NULL, current_date, $2, $3)",
            &[&page, &text, &sources],
        )
        .await
        .unwrap()
        .get(0)
}

/// Every event in the table, oldest first: its kind, sources and channel source.
async fn events(owner: &Client) -> Vec<(String, Vec<i64>, Option<i64>)> {
    owner
        .query(
            "SELECT kind, sources, channel_source FROM brain.line_events ORDER BY event_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect()
}

fn event(kind: &str, sources: &[i64], channel: Option<i64>) -> (String, Vec<i64>, Option<i64>) {
    (kind.to_owned(), sources.to_vec(), channel)
}

#[tokio::test]
async fn the_same_add_line_twice_writes_added_then_repeated_and_nothing_else() {
    let database = support::database("line_events_add");
    let owner = connect(&database.owner_dsn()).await;
    let first = message(&owner, "messages:first", ROOM_A).await;
    let later = message(&owner, "messages:later", ROOM_B).await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;

    let line = add(&alpha, &page, SAIL, &[first]).await.unwrap();
    assert_eq!(add(&alpha, &page, SAIL, &[later]).await, None);

    assert_eq!(
        events(&owner).await,
        [
            event("added", &[first], None),
            event("repeated", &[later], None)
        ]
    );
    let on_line: i64 = owner
        .query_one(
            "SELECT count(*) FROM brain.line_events WHERE line_id = $1",
            &[&line],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(on_line, 2);
}

#[tokio::test]
async fn a_channel_line_records_its_channel_source_when_added_and_when_repeated() {
    let database = support::database("line_events_channel");
    let owner = connect(&database.owner_dsn()).await;
    let first = channel_message(&owner, "one").await;
    let later = channel_message(&owner, "two").await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;

    let call = "SELECT brain.add_channel_line($1, NULL, current_date, $2, $3)";
    let line: i64 = alpha
        .query_one(call, &[&page, &SAIL, &first])
        .await
        .unwrap()
        .get(0);
    let again: Option<i64> = alpha
        .query_one(call, &[&page, &SAIL, &later])
        .await
        .unwrap()
        .get(0);

    assert_eq!(again, None);
    assert_eq!(
        events(&owner).await,
        [
            event("added", &[], Some(first)),
            event("repeated", &[], Some(later))
        ]
    );
    let kept: Vec<i64> = owner
        .query(
            "SELECT message_id FROM brain.line_channel_sources WHERE line_id = $1",
            &[&line],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(kept, [first]);
}

#[tokio::test]
async fn each_confirmation_writes_confirmed_with_its_message() {
    let database = support::database("line_events_confirm");
    let owner = connect(&database.owner_dsn()).await;
    let first = message(&owner, "messages:first", ROOM_A).await;
    let later = message(&owner, "messages:later", ROOM_B).await;
    let pier = message(&owner, "messages:pier", ROOM_A).await;
    let pier_by = message(&owner, "messages:pier-by", ROOM_B).await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;

    add(&alpha, &page, SAIL, &[first]).await.unwrap();
    add(&alpha, &page, SAIL, &[later]).await;
    for _ in 0..2 {
        alpha
            .execute("SELECT brain.confirm_repeated()", &[])
            .await
            .unwrap();
    }
    assert_eq!(
        events(&owner).await,
        [
            event("added", &[first], None),
            event("repeated", &[later], None),
            event("confirmed", &[later], None),
        ]
    );

    let line = add(&alpha, &page, "the pier closes at dusk", &[pier])
        .await
        .unwrap();
    alpha
        .execute("SELECT brain.confirm_line($1, $2)", &[&line, &pier_by])
        .await
        .unwrap();
    let last = events(&owner).await.pop().unwrap();
    assert_eq!(last, event("confirmed", &[pier_by], None));
}

#[tokio::test]
async fn set_compiled_writes_replaced_with_the_old_text_cut_and_nothing_for_the_same_text() {
    let database = support::database("line_events_compiled");
    let owner = connect(&database.owner_dsn()).await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    let long = "a".repeat(400);

    for text in [long.as_str(), "short", "short"] {
        alpha
            .execute("SELECT brain.set_compiled($1, $2)", &[&page, &text])
            .await
            .unwrap();
    }

    let rows: Vec<(Option<i64>, String, String, String)> = owner
        .query(
            "SELECT line_id, kind, before, after FROM brain.line_events WHERE page_slug = $1 ORDER BY event_id",
            &[&page],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2), row.get(3)))
        .collect();
    assert_eq!(
        rows,
        [
            (None, "replaced".to_owned(), String::new(), "a".repeat(300)),
            (
                None,
                "replaced".to_owned(),
                "a".repeat(300),
                "short".to_owned()
            ),
        ]
    );
}

#[tokio::test]
async fn an_agent_cannot_touch_the_history_or_call_write_line() {
    let database = support::database("line_events_grants");
    let owner = connect(&database.owner_dsn()).await;
    let first = message(&owner, "messages:first", ROOM_A).await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    add(&alpha, &page, SAIL, &[first]).await.unwrap();

    for statement in [
        "SELECT * FROM brain.line_events",
        "INSERT INTO brain.line_events (page_slug, kind) VALUES ('x', 'added')",
        "UPDATE brain.line_events SET kind = 'added'",
        "DELETE FROM brain.line_events",
        "SELECT brain.write_line('x', NULL, current_date, 'x', '{}', NULL, '{}', 'used', NULL, NULL)",
    ] {
        let code = alpha
            .batch_execute(statement)
            .await
            .unwrap_err()
            .code()
            .unwrap()
            .clone();
        assert_eq!(code, SqlState::INSUFFICIENT_PRIVILEGE, "{statement}");
    }
}

#[tokio::test]
async fn deleting_a_source_message_deletes_its_lines_events() {
    let database = support::database("line_events_cascade");
    let owner = connect(&database.owner_dsn()).await;
    let first = message(&owner, "messages:first", ROOM_A).await;
    let alpha = agent(&database, "alpha").await;
    let page = page(&alpha).await;
    add(&alpha, &page, SAIL, &[first]).await.unwrap();
    assert_eq!(events(&owner).await.len(), 1);

    owner
        .execute(
            "DELETE FROM memory.messages WHERE message_id = $1",
            &[&first],
        )
        .await
        .unwrap();

    assert_eq!(events(&owner).await, []);
}
