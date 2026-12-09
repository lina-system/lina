//! Sources and spans (migrations 0192 and 0195): an original an agent read is kept whole, a span of it reads back only while
//! both digests hold, a line cites a span, and forgetting a source takes its spans and the lines that cite them.

use sha2::{Digest, Sha256};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::{agent, connect, support};

/// Korean, accented Latin and CJK beside ASCII: a byte offset and a character offset differ from the first word on.
const BODY: &str = "안녕하세요, the café sells ñandú pies at 3 € each / 가나다라 日本語 end";
const REFERENCE_BYTES: i64 = 8 * 1024 * 1024 + 1;

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn chars(text: &str, start: usize, end: usize) -> String {
    text.chars().skip(start).take(end - start).collect()
}

struct World {
    owner: Client,
    a: Client,
    b: Client,
    a_turn: String,
    a_message: i64,
    b_turn: String,
    b_message: i64,
    // Last, so the connections close before the database goes.
    _database: support::Database,
}

/// A turn and a stored message in it for each of two agents, and a connection for each.
async fn world(name: &str) -> World {
    let database = support::database(name);
    database.lina_core(&["agent", "set", "a", "--model", "test-model"]);
    database.lina_core(&["agent", "set", "b", "--model", "test-model"]);
    let owner = connect(&database.owner_dsn()).await;
    let mut turns = Vec::new();
    for who in ["a", "b"] {
        let conversation: String = owner
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await
            .unwrap()
            .get(0);
        let turn: String = owner
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await
            .unwrap()
            .get(0);
        owner
            .execute(
                "INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt)
                 VALUES ($1::text::uuid, $2, 'app', 'x')",
                &[&conversation, &who],
            )
            .await
            .unwrap();
        owner
            .execute(
                "INSERT INTO memory.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
                 VALUES ($1::text::uuid, $2, $3::text::uuid, 'complete', 'm', 'medium')",
                &[&turn, &who, &conversation],
            )
            .await
            .unwrap();
        let message: i64 = owner
            .query_one(
                "INSERT INTO memory.messages (uid, source, agent_id, role, content, content_sha256, turn_id)
                 VALUES ('agent:' || $1::text || ':tool', 'agent', $1, 'tool', 'result', 'x', $2::text::uuid)
                 RETURNING message_id",
                &[&who, &turn],
            )
            .await
            .unwrap()
            .get(0);
        turns.push((turn, message));
    }
    let b = turns.pop().unwrap();
    let a = turns.pop().unwrap();
    World {
        owner,
        a: agent(&database, "a").await,
        b: agent(&database, "b").await,
        a_turn: a.0,
        a_message: a.1,
        b_turn: b.0,
        b_message: b.1,
        _database: database,
    }
}

/// What the core does for a held text: one row, written by the agent's own connection.
async fn keep(
    client: &Client,
    who: &str,
    turn: &str,
    message: i64,
    origin: &str,
    body: &str,
) -> i64 {
    client
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ($1, $2::text::uuid, $3, 'web_page', $4, $5, $6, $7) RETURNING source_id",
            &[
                &who,
                &turn,
                &message,
                &origin,
                &digest(body),
                &(body.len() as i64),
                &body,
            ],
        )
        .await
        .unwrap()
        .get(0)
}

async fn keep_reference(client: &Client, who: &str, turn: &str, message: i64) -> i64 {
    client
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ($1, $2::text::uuid, $3, 'file', '/data/huge.log', $4, $5, NULL) RETURNING source_id",
            &[&who, &turn, &message, &digest("huge"), &REFERENCE_BYTES],
        )
        .await
        .unwrap()
        .get(0)
}

async fn add_span(client: &Client, source: i64, start: i32, end: i32) -> Result<i64, SqlState> {
    client
        .query_one(
            "SELECT memory.add_span($1, $2, $3)",
            &[&source, &start, &end],
        )
        .await
        .map(|row| row.get(0))
        .map_err(|error| error.code().unwrap().clone())
}

async fn read_span(client: &Client, span: i64) -> Vec<(String, Option<String>)> {
    client
        .query("SELECT state, text FROM memory.read_span($1)", &[&span])
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

async fn count(client: &Client, sql: &str, id: i64) -> i64 {
    client.query_one(sql, &[&id]).await.unwrap().get(0)
}

async fn refused(client: &Client, sql: &str) -> SqlState {
    client
        .batch_execute(sql)
        .await
        .unwrap_err()
        .code()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn a_span_reads_back_with_both_digests_and_a_changed_source_never_gives_other_text() {
    let w = world("sources_read_back").await;
    let source = keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_message,
        "https://example.com/menu",
        BODY,
    )
    .await;
    let wanted = chars(BODY, 3, 20);
    let span = add_span(&w.a, source, 3, 20).await.unwrap();

    assert_eq!(
        read_span(&w.a, span).await,
        [("ok".to_owned(), Some(wanted.clone()))]
    );
    let stored = w
        .owner
        .query_one(
            "SELECT s.sha256, p.sha256, s.body FROM memory.spans AS p JOIN memory.sources AS s USING (source_id)
             WHERE p.span_id = $1",
            &[&span],
        )
        .await
        .unwrap();
    assert_eq!(stored.get::<_, String>(0), digest(BODY));
    assert_eq!(stored.get::<_, String>(1), digest(&wanted));
    assert_eq!(stored.get::<_, String>(2), BODY);

    // The body changes and its digest is left: the source no longer matches.
    let changed = BODY.replacen("café", "cafe", 1);
    w.owner
        .execute("UPDATE memory.sources SET body = $1", &[&changed])
        .await
        .unwrap();
    assert_eq!(read_span(&w.a, span).await, [("mismatch".to_owned(), None)]);

    // The digest is made to fit the new body, but the passage the span selected is not the same one any more.
    w.owner
        .execute(
            "UPDATE memory.sources SET sha256 = $1",
            &[&digest(&changed)],
        )
        .await
        .unwrap();
    assert_eq!(read_span(&w.a, span).await, [("mismatch".to_owned(), None)]);

    // A body now shorter than the range is a mismatch too, not a shorter text.
    let short = chars(BODY, 0, 5);
    w.owner
        .execute(
            "UPDATE memory.sources SET body = $1, sha256 = $2, bytes = $3",
            &[&short, &digest(&short), &(short.len() as i64)],
        )
        .await
        .unwrap();
    assert_eq!(read_span(&w.a, span).await, [("mismatch".to_owned(), None)]);
}

#[tokio::test]
async fn a_source_kept_by_reference_is_not_held_and_takes_no_span() {
    let w = world("sources_reference").await;
    let source = keep_reference(&w.a, "a", &w.a_turn, w.a_message).await;
    assert_eq!(
        add_span(&w.a, source, 0, 4).await,
        Err(SqlState::OBJECT_NOT_IN_PREREQUISITE_STATE)
    );

    // A span the store owner wrote on it reads as not held, with no text.
    let span: i64 = w
        .owner
        .query_one(
            "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
             VALUES ($1, 'a', 0, 4, $2) RETURNING span_id",
            &[&source, &digest("huge")],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(read_span(&w.a, span).await, [("not_held".to_owned(), None)]);
}

#[tokio::test]
async fn a_span_takes_only_the_callers_source_and_a_range_inside_it_and_once() {
    let w = world("sources_add_span").await;
    let source = keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_message,
        "https://example.com/menu",
        BODY,
    )
    .await;
    let length = BODY.chars().count() as i32;
    assert!(
        BODY.len() as i32 > length,
        "the body must have multi-byte characters"
    );

    assert_eq!(
        add_span(&w.b, source, 0, 4).await,
        Err(SqlState::INSUFFICIENT_PRIVILEGE)
    );
    for (start, end) in [(0, length + 1), (5, 5), (6, 5), (-1, 3)] {
        assert_eq!(
            add_span(&w.a, source, start, end).await,
            Err(SqlState::INVALID_PARAMETER_VALUE),
            "{start}..{end}"
        );
    }

    // The last character is in range, and its offsets count characters, not bytes.
    let last = add_span(&w.a, source, length - 3, length).await.unwrap();
    assert_eq!(
        read_span(&w.a, last).await,
        [(
            "ok".to_owned(),
            Some(chars(BODY, (length - 3) as usize, length as usize))
        )]
    );
    let first = add_span(&w.a, source, 0, 5).await.unwrap();
    assert_eq!(add_span(&w.a, source, 0, 5).await, Ok(first));
    assert_eq!(
        count(
            &w.owner,
            "SELECT count(*) FROM memory.spans WHERE source_id = $1",
            source
        )
        .await,
        2
    );
}

#[tokio::test]
async fn forgetting_a_source_removes_its_spans_and_the_lines_that_cite_them() {
    let w = world("sources_forget").await;
    let source = keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_message,
        "https://example.com/menu",
        BODY,
    )
    .await;
    let span = add_span(&w.a, source, 0, 5).await.unwrap();
    let page: String =
        w.a.query_one("SELECT brain.person_page('soren', false)", &[])
            .await
            .unwrap()
            .get(0);
    let line = |text: &'static str, sources: Vec<i64>, spans: Vec<i64>| {
        let (a, page) = (&w.a, &page);
        async move {
            a.query_one(
                "SELECT brain.add_line($1, NULL, '2026-01-02'::date, $2, $3, $4)",
                &[page, &text, &sources, &spans],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
        }
    };
    let cites_span = line("the cafe opens early", vec![w.a_message], vec![span]).await;
    let cites_message = line("the tool answered", vec![w.a_message], vec![]).await;

    assert_eq!(
        w.a.execute("DELETE FROM memory.sources", &[])
            .await
            .unwrap(),
        1
    );

    assert_eq!(
        count(
            &w.owner,
            "SELECT count(*) FROM memory.spans WHERE span_id = $1",
            span
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &w.owner,
            "SELECT count(*) FROM brain.lines WHERE line_id = $1",
            cites_span
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &w.owner,
            "SELECT count(*) FROM brain.lines WHERE line_id = $1",
            cites_message
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &w.owner,
            "SELECT count(*) FROM brain.line_sources WHERE line_id = $1",
            cites_message
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_line_cites_a_span_is_external_and_its_use_state_only_rises() {
    let w = world("sources_line").await;
    let source = keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_message,
        "https://example.com/menu",
        BODY,
    )
    .await;
    let span = add_span(&w.a, source, 0, 5).await.unwrap();
    let other = keep(
        &w.b,
        "b",
        &w.b_turn,
        w.b_message,
        "https://example.com/menu",
        BODY,
    )
    .await;
    let other_span = add_span(&w.b, other, 0, 5).await.unwrap();
    let page: String =
        w.a.query_one("SELECT brain.person_page('soren', false)", &[])
            .await
            .unwrap()
            .get(0);
    let add = |text: &'static str, state: &'static str, spans: Vec<i64>| {
        let (a, page, message) = (&w.a, &page, w.a_message);
        async move {
            a.query_one(
                "SELECT brain.add_line($1, NULL, '2026-01-02'::date, $2, ARRAY[$3::bigint], $4, $5)",
                &[page, &text, &message, &spans, &state],
            )
            .await
            .unwrap()
            .get::<_, Option<i64>>(0)
        }
    };
    let state = |line: i64| {
        let owner = &w.owner;
        async move {
            let row = owner
                .query_one(
                    "SELECT use_state, grade FROM brain.lines WHERE line_id = $1",
                    &[&line],
                )
                .await
                .unwrap();
            (row.get::<_, String>(0), row.get::<_, String>(1))
        }
    };

    let line = add("the cafe opens early", "read", vec![span])
        .await
        .unwrap();
    let rows = w
        .owner
        .query(
            "SELECT message_id, span_id FROM brain.line_sources WHERE line_id = $1 ORDER BY span_id NULLS FIRST",
            &[&line],
        )
        .await
        .unwrap();
    // The message is cited with the span, and the span's own row has the source's message.
    let rows: Vec<(i64, Option<i64>)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(rows, [(w.a_message, None), (w.a_message, Some(span))]);
    assert_eq!(
        state(line).await,
        ("read".to_owned(), "external".to_owned())
    );

    // Said again as read it stays read; said as used it rises; said as read again it does not fall.
    assert_eq!(add("the cafe opens early", "read", vec![span]).await, None);
    assert_eq!(state(line).await.0, "read");
    assert_eq!(add("The cafe opens early", "used", vec![span]).await, None);
    assert_eq!(state(line).await.0, "used");
    assert_eq!(add("the cafe opens early", "read", vec![span]).await, None);
    assert_eq!(state(line).await.0, "used");

    // A five-argument call is a used line; use_line raises a read one, and only the caller's or shared lines.
    let plain: i64 = w
        .a
        .query_one(
            "SELECT brain.add_line($1, NULL, '2026-01-02'::date, 'the till was empty', ARRAY[$2::bigint])",
            &[&page, &w.a_message],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(state(plain).await.0, "used");
    let read = add("the kitchen closes at ten", "read", vec![span])
        .await
        .unwrap();
    assert_eq!(state(read).await.0, "read");
    w.a.execute("SELECT brain.use_line($1)", &[&read])
        .await
        .unwrap();
    assert_eq!(state(read).await.0, "used");
    w.a.execute("SELECT brain.use_line($1)", &[&read])
        .await
        .unwrap();
    assert_eq!(state(read).await.0, "used");
    let private: String =
        w.a.query_one("SELECT brain.person_page('soren', true)", &[])
            .await
            .unwrap()
            .get(0);
    let own: i64 = w
        .a
        .query_one(
            "SELECT brain.add_line($1, NULL, '2026-01-02'::date, 'a private note', '{}', ARRAY[$2::bigint], 'read')",
            &[&private, &span],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(
        w.b.execute("SELECT brain.use_line($1)", &[&own])
            .await
            .unwrap_err()
            .code(),
        Some(&SqlState::INSUFFICIENT_PRIVILEGE)
    );
    assert_eq!(state(own).await.0, "read");

    // Another agent's span cannot be cited.
    let refused_span = w
        .a
        .query_one(
            "SELECT brain.add_line($1, NULL, '2026-01-02'::date, 'borrowed', '{}', ARRAY[$2::bigint])",
            &[&page, &other_span],
        )
        .await
        .unwrap_err();
    assert_eq!(refused_span.code(), Some(&SqlState::INSUFFICIENT_PRIVILEGE));
    let borrowed: i64 = w
        .owner
        .query_one(
            "SELECT count(*) FROM brain.lines WHERE text = 'borrowed'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(borrowed, 0);
}

#[tokio::test]
async fn the_app_role_cannot_change_a_source_or_write_a_span_and_another_agent_cannot_read_them() {
    let w = world("sources_grants").await;
    let source = keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_message,
        "https://example.com/menu",
        BODY,
    )
    .await;
    let span = add_span(&w.a, source, 0, 5).await.unwrap();

    assert_eq!(
        refused(&w.a, "UPDATE memory.sources SET body = 'other'").await,
        SqlState::INSUFFICIENT_PRIVILEGE
    );
    for write in [
        "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256)
         SELECT source_id, agent_id, 0, 2, sha256 FROM memory.sources",
        "UPDATE memory.spans SET end_char = 9",
        "DELETE FROM memory.spans",
    ] {
        assert_eq!(
            refused(&w.a, write).await,
            SqlState::INSUFFICIENT_PRIVILEGE,
            "{write}"
        );
    }

    assert_eq!(
        w.b.query("SELECT 1 FROM memory.sources", &[])
            .await
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        w.b.query("SELECT 1 FROM memory.spans", &[])
            .await
            .unwrap()
            .len(),
        0
    );
    assert!(read_span(&w.b, span).await.is_empty());
    // Another agent cannot forget it either.
    assert_eq!(
        w.b.execute("DELETE FROM memory.sources", &[])
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        count(
            &w.owner,
            "SELECT count(*) FROM memory.sources WHERE source_id = $1",
            source
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_source_has_its_body_unless_it_is_above_the_limit_and_goes_with_its_message() {
    let w = world("sources_held").await;
    let held = keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_message,
        "https://example.com/menu",
        BODY,
    )
    .await;
    let reference = keep_reference(&w.a, "a", &w.a_turn, w.a_message).await;

    // A small original with no body, and a body said to be above the limit, are both refused.
    for row in [
        "(8388608, NULL)".to_owned(),
        format!("({REFERENCE_BYTES}, 'text')"),
    ] {
        let insert = format!(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             SELECT agent_id, turn_id, message_id, kind, 'elsewhere', sha256, b.bytes, b.body
             FROM memory.sources, (VALUES {row}) AS b(bytes, body) WHERE source_id = {held}"
        );
        assert_eq!(
            refused(&w.a, &insert).await,
            SqlState::CHECK_VIOLATION,
            "{row}"
        );
    }
    // The same original again in the turn is one row.
    assert_eq!(
        refused(
            &w.a,
            &format!(
                "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
                 SELECT agent_id, turn_id, message_id, kind, origin, sha256, bytes, body
                 FROM memory.sources WHERE source_id = {held}"
            )
        )
        .await,
        SqlState::UNIQUE_VIOLATION
    );

    w.a.execute(
        "DELETE FROM memory.messages WHERE message_id = $1",
        &[&w.a_message],
    )
    .await
    .unwrap();
    for source in [held, reference] {
        assert_eq!(
            count(
                &w.owner,
                "SELECT count(*) FROM memory.sources WHERE source_id = $1",
                source
            )
            .await,
            0
        );
    }
}
