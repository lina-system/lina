//! A repeated line (migration 0176): the page keeps one text and gains the later source, with the date it was
//! seen. Two rooms confirm the line; one room twice does not. A search still returns the line once.

use tokio_postgres::Client;

use crate::*;

const ROOM_A: &str = "messages:discord:room-a";
const ROOM_B: &str = "messages:discord:room-b";
const SAIL: &str = "the sailboat is red";
const PIER: &str = "the pier closes at dusk";

async fn msg(o: &Client, uid: &str, room: &str, content: &str) -> i64 {
    let q = "INSERT INTO talk.messages (uid, source, scope, role, content, content_sha256, conversation_id) VALUES ($1, 'messages', 'agents', 'user', $2, 'x', $3) RETURNING message_id, grade";
    let (id, g): (i64, String) = r2(o, q, &[&uid, &content, &room]).await;
    assert_eq!(g, "external");
    id
}

async fn add(a: &Client, p: &str, at: &str, t: &str, s: i64) -> Option<i64> {
    one(
        a,
        "SELECT memory.add_line($1, NULL, $2::text::date, $3, ARRAY[$4::bigint])",
        &[&p, &at, &t, &s],
    )
    .await
}

async fn uids(o: &Client, l: i64) -> Vec<String> {
    q1(o, "SELECT m.uid FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id) WHERE s.line_id = $1 ORDER BY m.message_id", &[&l]).await
}

async fn seen(o: &Client, l: i64) -> Vec<(String, String)> {
    q2(o, "SELECT m.uid, s.seen::text FROM memory.line_sources AS s JOIN talk.messages AS m USING (message_id) WHERE s.line_id = $1 ORDER BY s.seen, m.message_id", &[&l]).await
}

#[tokio::test]
async fn a_repeated_line_keeps_its_second_source_and_two_rooms_confirm_it() {
    let (db, owner) = open_owner("repeated_line").await;
    let first = msg(
        &owner,
        "messages:first",
        ROOM_A,
        "painted beside the north shed",
    )
    .await;
    let later = msg(
        &owner,
        "messages:later",
        ROOM_B,
        "the neighbour dried the hull overnight",
    )
    .await;
    let pier = msg(&owner, "messages:pier", ROOM_A, "the pier gate stuck").await;
    let pier_again = msg(
        &owner,
        "messages:pier-again",
        ROOM_A,
        "someone oiled the pier gate",
    )
    .await;
    let copied = msg(
        &owner,
        "messages:copied",
        ROOM_A,
        "the marina log says the red hull was hauled out on monday morning",
    )
    .await;
    let copy = msg(
        &owner,
        "messages:copy",
        ROOM_B,
        "yesterday the marina log says the red hull was hauled out on monday",
    )
    .await;
    let alpha = agent(&db, "alpha").await;
    let page: String = one(&alpha, "SELECT memory.page_of('person:soren', false)", &[]).await;

    let line = add(&alpha, &page, "2026-01-02", SAIL, first).await.unwrap();
    let sql = "SELECT count(*)::bigint, min(text), min(at)::text FROM memory.lines WHERE page_slug = $1 AND memory.fold(text) = memory.fold($2)";
    let q_hit = "SELECT count(*) FROM memory.search(ARRAY['sailboat']::text[], NULL, NULL, 50) AS hit WHERE hit.kind = 'line'";
    let pier_line = add(&alpha, &page, "2026-01-02", PIER, pier).await.unwrap();
    let copy_line = add(
        &alpha,
        &page,
        "2026-01-02",
        "the red hull was hauled out",
        copied,
    )
    .await
    .unwrap();
    let q_conf = "SELECT confirmed_by FROM memory.lines WHERE text = $1";
    check! {
        add(&alpha, &page, "2026-01-04", "The Sailboat Is Red", later).await => None;
        add(&alpha, &page, "2026-02-01", SAIL, later).await => None;
        r3::<i64, String, String>(&owner, sql, &[&page, &SAIL]).await => (1, SAIL.to_owned(), "2026-01-02".to_owned());
        uids(&owner, line).await => ["messages:first".to_owned(), "messages:later".to_owned()];
        seen(&owner, line).await => [("messages:first".to_owned(), "2026-01-02".to_owned()), ("messages:later".to_owned(), "2026-01-04".to_owned())];
        count_of(&alpha, q_hit, &[]).await => 1;
        add(&alpha, &page, "2026-01-03", PIER, pier_again).await => None;
        uids(&owner, pier_line).await => ["messages:pier".to_owned(), "messages:pier-again".to_owned()];
        add(&alpha, &page, "2026-01-05", "The Red Hull Was Hauled Out", copy).await => None;
        uids(&owner, copy_line).await => ["messages:copied".to_owned(), "messages:copy".to_owned()];
    }
    seq! { exec(&alpha, "SELECT memory.confirm_repeated()").await; exec(&alpha, "SELECT memory.confirm_repeated()").await; }
    check! {
        one::<Option<i64>>(&owner, q_conf, &[&SAIL]).await => Some(later);
        one::<Option<i64>>(&owner, q_conf, &[&PIER]).await => None;
        one::<Option<i64>>(&owner, q_conf, &[&"the red hull was hauled out"]).await => None;
    }
}
