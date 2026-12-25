//! Sources and spans (migrations 0192 and 0195): an original an agent read is kept whole, a span of it reads back only while
//! both digests hold, a line cites a span, and forgetting a source takes its spans and the lines that cite them.

use sha2::{Digest, Sha256};
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

const BODY: &str = "안녕하세요, the café sells ñandú pies at 3 € each / 가나다라 日本語 end";
const REFERENCE_BYTES: i64 = 8 * 1024 * 1024 + 1;

fn digest(t: &str) -> String {
    base16ct::lower::encode_string(&Sha256::digest(t.as_bytes()))
}
fn chars(t: &str, s: usize, e: usize) -> String {
    t.chars().skip(s).take(e - s).collect()
}

struct World {
    o: Client,
    a: Client,
    b: Client,
    a_turn: String,
    a_msg: i64,
    _db: support::Database,
}

async fn world(name: &str) -> World {
    let db = support::database(name);
    table! { |w| { db.lina_core(&["agent", "set", w, "--model", "test-model"]); }; "a"; "b"; }
    let o = connect(&db.owner_dsn()).await;
    let sql = "WITH c AS (INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), $1, 'app', 'x') RETURNING conversation_id),
                    t AS (INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) SELECT gen_random_uuid(), $1, conversation_id, 'complete', 'm', 'medium' FROM c RETURNING turn_id)
               INSERT INTO talk.messages (uid, source, agent_id, role, content, content_sha256, turn_id) SELECT 'agent:' || $1 || ':tool', 'agent', $1, 'tool', 'result', 'x', turn_id FROM t RETURNING turn_id::text, message_id";
    let (a_turn, a_msg): (String, i64) = r2(&o, sql, &[&"a"]).await;
    let _b = o.query_one(sql, &[&"b"]).await.unwrap();
    World {
        o,
        a: agent(&db, "a").await,
        b: agent(&db, "b").await,
        a_turn,
        a_msg,
        _db: db,
    }
}

async fn keep(c: &Client, who: &str, turn: &str, msg: i64, orig: &str, body: &str) -> i64 {
    let q = "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body) VALUES ($1, $2::text::uuid, $3, 'web_page', $4, $5, $6, $7) RETURNING source_id";
    one(
        c,
        q,
        &[
            &who,
            &turn,
            &msg,
            &orig,
            &digest(body),
            &(body.len() as i64),
            &body,
        ],
    )
    .await
}

async fn keep_a(w: &World) -> i64 {
    keep(
        &w.a,
        "a",
        &w.a_turn,
        w.a_msg,
        "https://example.com/menu",
        BODY,
    )
    .await
}

async fn keep_ref(w: &World) -> i64 {
    let q = "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body) VALUES ('a', $1::text::uuid, $2, 'file', '/data/huge.log', $3, $4, NULL) RETURNING source_id";
    one(
        &w.a,
        q,
        &[&w.a_turn, &w.a_msg, &digest("huge"), &REFERENCE_BYTES],
    )
    .await
}

async fn add_span(c: &Client, src: i64, s: i32, e: i32) -> Result<i64, SqlState> {
    c.query_one("SELECT memory.add_span($1, $2, $3)", &[&src, &s, &e])
        .await
        .map(|r| r.get(0))
        .map_err(|e| e.code().unwrap().clone())
}

async fn read_span(c: &Client, span: i64) -> Vec<(String, Option<String>)> {
    q2(c, "SELECT state, text FROM memory.read_span($1)", &[&span]).await
}

async fn cnt(o: &Client, q: &str, id: i64) -> i64 {
    count_of(o, q, &[&id]).await
}

#[tokio::test]
async fn a_span_reads_back_with_both_digests_and_a_changed_source_never_gives_other_text() {
    let w = world("sources_read_back").await;
    let src = keep_a(&w).await;
    let wanted = chars(BODY, 3, 20);
    let span = add_span(&w.a, src, 3, 20).await.unwrap();
    let q = "SELECT s.sha256, p.sha256, s.body FROM memory.spans AS p JOIN memory.sources AS s USING (source_id) WHERE p.span_id = $1";
    check! { read_span(&w.a, span).await => [("ok".into(), Some(wanted.clone()))]; r3::<String, String, String>(&w.o, q, &[&span]).await => (digest(BODY), digest(&wanted), BODY.into()); }
    let changed = BODY.replacen("café", "cafe", 1);
    let short = chars(BODY, 0, 5);
    seq! {
        run(&w.o, "UPDATE memory.sources SET body = $1", &[&changed]).await;
        assert_eq!(read_span(&w.a, span).await, [("mismatch".into(), None)]);
        run(&w.o, "UPDATE memory.sources SET sha256 = $1", &[&digest(&changed)]).await;
        assert_eq!(read_span(&w.a, span).await, [("mismatch".into(), None)]);
        run(&w.o, "UPDATE memory.sources SET body = $1, sha256 = $2, bytes = $3", &[&short, &digest(&short), &(short.len() as i64)]).await;
        assert_eq!(read_span(&w.a, span).await, [("mismatch".into(), None)]);
    }
}

#[tokio::test]
async fn a_source_kept_by_reference_is_not_held_and_takes_no_span() {
    let w = world("sources_reference").await;
    let src = keep_ref(&w).await;
    let q = "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256) VALUES ($1, 'a', 0, 4, $2) RETURNING span_id";
    let span: i64 = one(&w.o, q, &[&src, &digest("huge")]).await;
    check! { add_span(&w.a, src, 0, 4).await => Err(SqlState::OBJECT_NOT_IN_PREREQUISITE_STATE); read_span(&w.a, span).await => [("not_held".into(), None)]; }
}

#[tokio::test]
async fn a_span_takes_only_the_callers_source_and_a_range_inside_it_and_once() {
    let w = world("sources_add_span").await;
    let src = keep_a(&w).await;
    let len = BODY.chars().count() as i32;
    check! { BODY.len() as i32 > len => true; add_span(&w.b, src, 0, 4).await => Err(SqlState::INSUFFICIENT_PRIVILEGE); }
    table! { |(s, e)| { assert_eq!(add_span(&w.a, src, s, e).await, Err(SqlState::INVALID_PARAMETER_VALUE), "{s}..{e}"); }; (0, len + 1); (5, 5); (6, 5); (-1, 3); }
    let last = add_span(&w.a, src, len - 3, len).await.unwrap();
    let first = add_span(&w.a, src, 0, 5).await.unwrap();
    check! {
        read_span(&w.a, last).await => [("ok".into(), Some(chars(BODY, (len - 3) as usize, len as usize)))];
        add_span(&w.a, src, 0, 5).await => Ok(first);
        cnt(&w.o, "SELECT count(*) FROM memory.spans WHERE source_id = $1", src).await => 2;
    }
}

#[tokio::test]
async fn forgetting_a_source_removes_its_spans_and_the_lines_that_cite_them() {
    let w = world("sources_forget").await;
    let src = keep_a(&w).await;
    let span = add_span(&w.a, src, 0, 5).await.unwrap();
    let page: String = one(&w.a, "SELECT memory.page_of('person:soren', false)", &[]).await;
    let line = async |t: &str, srcs: &[i64], sp: &[i64]| {
        one::<i64>(
            &w.a,
            "SELECT memory.add_line($1, NULL, '2026-01-02'::date, $2, $3, $4)",
            &[&page, &t, &srcs, &sp],
        )
        .await
    };
    let cites_span = line("the cafe opens early", &[w.a_msg], &[span]).await;
    let cites_msg = line("the tool answered", &[w.a_msg], &[]).await;
    check! {
        run(&w.a, "DELETE FROM memory.sources", &[]).await => 1;
        cnt(&w.o, "SELECT count(*) FROM memory.spans WHERE span_id = $1", span).await => 0;
        cnt(&w.o, "SELECT count(*) FROM memory.lines WHERE line_id = $1", cites_span).await => 0;
        cnt(&w.o, "SELECT count(*) FROM memory.lines WHERE line_id = $1", cites_msg).await => 1;
        cnt(&w.o, "SELECT count(*) FROM memory.line_sources WHERE line_id = $1", cites_msg).await => 1;
    }
}

#[tokio::test]
async fn a_line_cites_a_span_is_external_and_its_use_state_only_rises() {
    let w = world("sources_line").await;
    let src = keep_a(&w).await;
    let span = add_span(&w.a, src, 0, 5).await.unwrap();
    let (b_turn, b_msg): (String, i64) = r2(
        &w.o,
        "SELECT turn_id::text, message_id FROM talk.messages WHERE agent_id = 'b'",
        &[],
    )
    .await;
    let other = keep(&w.b, "b", &b_turn, b_msg, "https://example.com/menu", BODY).await;
    let other_span = add_span(&w.b, other, 0, 5).await.unwrap();
    let page: String = one(&w.a, "SELECT memory.page_of('person:soren', false)", &[]).await;
    let add = async |t: &str, s: &str, sp: &[i64]| {
        one::<Option<i64>>(
            &w.a,
            "SELECT memory.add_line($1, NULL, '2026-01-02'::date, $2, ARRAY[$3::bigint], $4, $5)",
            &[&page, &t, &w.a_msg, &sp, &s],
        )
        .await
    };
    let st = async |line: i64| {
        r2::<String, String>(
            &w.o,
            "SELECT use_state, grade FROM memory.lines WHERE line_id = $1",
            &[&line],
        )
        .await
    };
    let line = add("the cafe opens early", "read", &[span]).await.unwrap();
    let rows: Vec<(i64, Option<i64>)> = q2(&w.o, "SELECT message_id, span_id FROM memory.line_sources WHERE line_id = $1 ORDER BY span_id NULLS FIRST", &[&line]).await;
    check! { rows => [(w.a_msg, None), (w.a_msg, Some(span))]; st(line).await => ("read".into(), "external".into()); }
    table! { |(t, s, exp)| { check! { add(t, s, &[span]).await => None; st(line).await.0 => exp; } };
        ("the cafe opens early", "read", "read"); ("The cafe opens early", "used", "used"); ("the cafe opens early", "read", "used");
    }
    let plain: i64 = one(&w.a, "SELECT memory.add_line($1, NULL, '2026-01-02'::date, 'the till was empty', ARRAY[$2::bigint])", &[&page, &w.a_msg]).await;
    let read = add("the kitchen closes at ten", "read", &[span])
        .await
        .unwrap();
    seq! {
        assert_eq!(st(plain).await.0, "used"); assert_eq!(st(read).await.0, "read");
        run(&w.a, "SELECT memory.use_line($1)", &[&read]).await; assert_eq!(st(read).await.0, "used");
        run(&w.a, "SELECT memory.use_line($1)", &[&read]).await; assert_eq!(st(read).await.0, "used");
    }
    let priv_page: String = one(&w.a, "SELECT memory.page_of('person:soren', true)", &[]).await;
    let own: i64 = one(&w.a, "SELECT memory.add_line($1, NULL, '2026-01-02'::date, 'a private note', '{}', ARRAY[$2::bigint], 'read')", &[&priv_page, &span]).await;
    let borrow =
        "SELECT memory.add_line($1, NULL, '2026-01-02'::date, 'borrowed', '{}', ARRAY[$2::bigint])";
    check! {
        err_code(w.b.execute("SELECT memory.use_line($1)", &[&own]).await) => SqlState::INSUFFICIENT_PRIVILEGE;
        st(own).await.0 => "read";
        err_code(w.a.query_one(borrow, &[&page, &other_span]).await) => SqlState::INSUFFICIENT_PRIVILEGE;
        count_of(&w.o, "SELECT count(*) FROM memory.lines WHERE text = 'borrowed'", &[]).await => 0;
    }
}

#[tokio::test]
async fn the_app_role_cannot_change_a_source_or_write_a_span_and_another_agent_cannot_read_them() {
    let w = world("sources_grants").await;
    let src = keep_a(&w).await;
    let span = add_span(&w.a, src, 0, 5).await.unwrap();
    refused! { &w.a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE memory.sources SET body = 'other'";
        "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256) SELECT source_id, agent_id, 0, 2, sha256 FROM memory.sources";
        "UPDATE memory.spans SET end_char = 9"; "DELETE FROM memory.spans";
    }
    check! {
        w.b.query("SELECT 1 FROM memory.sources", &[]).await.unwrap().len() => 0;
        w.b.query("SELECT 1 FROM memory.spans", &[]).await.unwrap().len() => 0;
        read_span(&w.b, span).await.is_empty() => true; run(&w.b, "DELETE FROM memory.sources", &[]).await => 0;
        cnt(&w.o, "SELECT count(*) FROM memory.sources WHERE source_id = $1", src).await => 1;
    }
}

#[tokio::test]
async fn source_entries_follow_their_source_agent_and_holder() {
    let w = world("sources_entries").await;
    let src = keep_a(&w).await;
    let entry = |who: &str| {
        format!(
            "INSERT INTO memory.source_entries (source_id, n, agent_id, entry_key, revision, title, start_char, end_char) VALUES ({src}, 0, '{who}', 'urn:1', repeat('0', 64), 'Menu', 0, 5)"
        )
    };
    assert_refused(&w.b, &entry("a"), SqlState::INSUFFICIENT_PRIVILEGE).await;
    assert_refused(&w.b, &entry("b"), SqlState::FOREIGN_KEY_VIOLATION).await;
    run(&w.a, &entry("a"), &[]).await;
    run(&w.a, "INSERT INTO memory.source_reads (agent_id, turn_id, message_id, call_id, address, outcome, source_id) VALUES ('a', $1::text::uuid, $2, 'c', 'https://example.com/menu', 'read', $3)", &[&w.a_turn, &w.a_msg, &src]).await;
    refused! { &w.a, SqlState::INSUFFICIENT_PRIVILEGE =>
        "UPDATE memory.source_entries SET title = 'other'"; "DELETE FROM memory.source_entries";
        "UPDATE memory.source_reads SET outcome = 'empty'"; "DELETE FROM memory.source_reads";
    }
    let seen = async |c: &Client| {
        let entries = count_of(c, "SELECT count(*) FROM memory.source_entries", &[]).await;
        let reads = count_of(c, "SELECT count(*) FROM memory.source_reads", &[]).await;
        (entries, reads)
    };
    assert_eq!((seen(&w.a).await, seen(&w.b).await), ((1, 1), (0, 0)));
    let person: i64 = one(&w.o, "INSERT INTO memory.people (name, owner) VALUES ('Second Person', false) RETURNING person_id", &[]).await;
    let as_holder = "SELECT set_config('lina.holder', $1, false)";
    let _: String = one(&w.a, as_holder, &[&format!("roster:{person}")]).await;
    assert_eq!(seen(&w.a).await, (0, 0));
    let _: String = one(&w.a, as_holder, &[&""]).await;
    run(&w.a, "DELETE FROM memory.sources", &[]).await;
    assert_eq!(seen(&w.o).await, (0, 0));
}

#[tokio::test]
async fn a_source_has_its_body_unless_it_is_above_the_limit_and_goes_with_its_message() {
    let w = world("sources_held").await;
    let (held, reference) = (keep_a(&w).await, keep_ref(&w).await);
    table! { |row| {
        let q = format!("INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body) SELECT agent_id, turn_id, message_id, kind, 'elsewhere', sha256, b.bytes, b.body FROM memory.sources, (VALUES {row}) AS b(bytes, body) WHERE source_id = {held}");
        assert_refused(&w.a, &q, SqlState::CHECK_VIOLATION).await;
    }; "(8388608, NULL)".into(); format!("({REFERENCE_BYTES}, 'text')"); }
    let dup = format!(
        "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body) SELECT agent_id, turn_id, message_id, kind, origin, sha256, bytes, body FROM memory.sources WHERE source_id = {held}"
    );
    seq! { assert_refused(&w.a, &dup, SqlState::UNIQUE_VIOLATION).await; run(&w.a, "DELETE FROM talk.messages WHERE message_id = $1", &[&w.a_msg]).await; }
    table! { |s| { assert_eq!(cnt(&w.o, "SELECT count(*) FROM memory.sources WHERE source_id = $1", s).await, 0); }; held; reference; }
}
