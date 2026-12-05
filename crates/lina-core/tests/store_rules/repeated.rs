//! A repeated line (migration 0176): the page keeps one text and gains the later source, with the date it was
//! seen. Two rooms confirm the line; one room twice does not. A search still returns the line once.

use tokio_postgres::Client;

use crate::{agent, connect, support};

const ROOM_A: &str = "messages:discord:room-a";
const ROOM_B: &str = "messages:discord:room-b";
const SAIL: &str = "the sailboat is red";
const PIER: &str = "the pier closes at dusk";

async fn message(owner: &Client, uid: &str, room: &str, content: &str) -> i64 {
    let row = owner
        .query_one(
            "INSERT INTO memory.messages (uid, source, scope, role, content, content_sha256, conversation_id)
             VALUES ($1, 'messages', 'agents', 'user', $2, 'x', $3)
             RETURNING message_id, grade",
            &[&uid, &content, &room],
        )
        .await
        .unwrap();
    assert_eq!(row.get::<_, String>(1), "external");
    row.get(0)
}

async fn add(alpha: &Client, page: &str, at: &str, text: &str, source: i64) -> Option<i64> {
    alpha
        .query_one(
            "SELECT brain.add_line($1, NULL, $2::text::date, $3, ARRAY[$4::bigint])",
            &[&page, &at, &text, &source],
        )
        .await
        .unwrap()
        .get(0)
}

async fn uids(owner: &Client, line: i64) -> Vec<String> {
    owner
        .query(
            "SELECT m.uid FROM brain.line_sources AS s JOIN memory.messages AS m USING (message_id)
             WHERE s.line_id = $1 ORDER BY m.message_id",
            &[&line],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

async fn seen(owner: &Client, line: i64) -> Vec<(String, String)> {
    owner
        .query(
            "SELECT m.uid, s.seen::text FROM brain.line_sources AS s
             JOIN memory.messages AS m USING (message_id)
             WHERE s.line_id = $1 ORDER BY s.seen, m.message_id",
            &[&line],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

async fn confirmed(owner: &Client, text: &str) -> Option<i64> {
    owner
        .query_one(
            "SELECT confirmed_by FROM brain.lines WHERE text = $1",
            &[&text],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn a_repeated_line_keeps_its_second_source_and_two_rooms_confirm_it() {
    let database = support::database("repeated_line");
    let owner = connect(&database.owner_dsn()).await;
    let first = message(
        &owner,
        "messages:first",
        ROOM_A,
        "painted beside the north shed",
    )
    .await;
    let later = message(
        &owner,
        "messages:later",
        ROOM_B,
        "the neighbour dried the hull overnight",
    )
    .await;
    let pier = message(&owner, "messages:pier", ROOM_A, "the pier gate stuck").await;
    let pier_again = message(
        &owner,
        "messages:pier-again",
        ROOM_A,
        "someone oiled the pier gate",
    )
    .await;
    let copied = message(
        &owner,
        "messages:copied",
        ROOM_A,
        "the marina log says the red hull was hauled out on monday morning",
    )
    .await;
    let copy = message(
        &owner,
        "messages:copy",
        ROOM_B,
        "yesterday the marina log says the red hull was hauled out on monday",
    )
    .await;
    let alpha = agent(&database, "alpha").await;
    let page: String = alpha
        .query_one("SELECT brain.person_page('soren', false)", &[])
        .await
        .unwrap()
        .get(0);

    let line = add(&alpha, &page, "2026-01-02", SAIL, first).await.unwrap();
    assert_eq!(
        add(&alpha, &page, "2026-01-04", "The Sailboat Is Red", later).await,
        None
    );
    assert_eq!(add(&alpha, &page, "2026-02-01", SAIL, later).await, None);

    let row = owner
        .query_one(
            "SELECT count(*)::bigint, min(text), min(at)::text FROM brain.lines WHERE page_slug = $1 AND memory.fold(text) = memory.fold($2)",
            &[&page, &SAIL],
        )
        .await
        .unwrap();
    assert_eq!(
        (
            row.get::<_, i64>(0),
            row.get::<_, String>(1),
            row.get::<_, String>(2)
        ),
        (1, SAIL.to_owned(), "2026-01-02".to_owned())
    );
    assert_eq!(
        uids(&owner, line).await,
        ["messages:first".to_owned(), "messages:later".to_owned()]
    );
    assert_eq!(
        seen(&owner, line).await,
        [
            ("messages:first".to_owned(), "2026-01-02".to_owned()),
            ("messages:later".to_owned(), "2026-01-04".to_owned()),
        ]
    );
    let hits: i64 = alpha
        .query_one(
            "SELECT count(*) FROM memory.search(ARRAY['sailboat']::text[], NULL, NULL, 50) AS hit
             WHERE hit.kind = 'line'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(hits, 1);

    let pier_line = add(&alpha, &page, "2026-01-02", PIER, pier).await.unwrap();
    assert_eq!(
        add(&alpha, &page, "2026-01-03", PIER, pier_again).await,
        None
    );
    assert_eq!(
        uids(&owner, pier_line).await,
        ["messages:pier".to_owned(), "messages:pier-again".to_owned()]
    );
    let copy_line = add(
        &alpha,
        &page,
        "2026-01-02",
        "the red hull was hauled out",
        copied,
    )
    .await
    .unwrap();
    assert_eq!(
        add(
            &alpha,
            &page,
            "2026-01-05",
            "The Red Hull Was Hauled Out",
            copy
        )
        .await,
        None
    );
    assert_eq!(
        uids(&owner, copy_line).await,
        ["messages:copied".to_owned(), "messages:copy".to_owned()]
    );

    alpha
        .execute("SELECT brain.confirm_repeated()", &[])
        .await
        .unwrap();
    alpha
        .execute("SELECT brain.confirm_repeated()", &[])
        .await
        .unwrap();
    assert_eq!(confirmed(&owner, SAIL).await, Some(later));
    assert_eq!(confirmed(&owner, PIER).await, None);
    assert_eq!(confirmed(&owner, "the red hull was hauled out").await, None);
}
