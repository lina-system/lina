use lina_core::store::Store;
use tokio_postgres::Client;

use crate::{db_init, owner, store};

#[rustfmt::skip]
const CORPUS: &[(&str, &str, &str, &str, bool)] = &[
    ("a:canned", "a", "user", "복숭아통조림을 샀다", false), ("a:particle", "a", "assistant", "어제 복숭아를 먹었다", false),
    ("a:blossom", "a", "user", "숭아꽃이 핀 길", false), ("a:orange", "a", "user", "귤 한 상자와 감귤 농장", false),
    ("a:decomposed", "a", "user", "복숭아통조림", true), ("a:spaced", "a", "user", "복 숭 아 통조림", false),
    ("*:fruit", "*", "user", "복숭아와 귤을 팔았다", false), ("b:canned", "b", "user", "복숭아통조림 b의 것", false),
    ("b:orange", "b", "user", "귤 b의 것", false), ("b:blossom", "b", "user", "숭아 b의 것", false),
    ("a:tool", "a", "tool", "복숭아 귤 숭아 tool output", false), ("*:tool", "*", "tool", "복숭아 귤 숭아 shared tool output", false),
    ("a:forgotten", "a", "user", "복숭아 귤 숭아 forgotten", false),
];

async fn insert(o: &Client, uid: &str, agent: &str, role: &str, content: &str, nfd: bool) {
    let scope = if agent == "*" { "agents" } else { "agent" };
    ex! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) VALUES ($1, 'agent', $2, $3, $4, CASE WHEN $6 THEN normalize($5, NFD) ELSE $5 END, 'x', now())", uid, agent, role, scope, content, nfd };
}

async fn corpus(o: &Client) {
    for &(u, a, r, c, n) in CORPUS {
        insert(o, u, a, r, c, n).await;
    }
    batch! { o, "UPDATE talk.messages SET forgotten_at = now() WHERE uid = 'a:forgotten';
         INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) VALUES ('a:long', 'agent', 'a', 'assistant', 'agent', repeat('x ', 15000) || '복숭아통조림 귤', 'x', now());
         INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) SELECT 'bulk:' || who || ':' || i, 'agent', who, 'user', 'agent', i || '번째 귤 복숭아통조림 ' || who, 'x', now() FROM generate_series(1, 12) AS i, unnest(ARRAY['a', 'b']) AS who;
         INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) SELECT 'filler:' || i, 'agent', CASE WHEN i % 2 = 0 THEN 'a' ELSE 'b' END, 'user', 'agent', repeat(md5(i::text), 4), 'x', now() FROM generate_series(1, 6000) AS i;
         ANALYZE talk.messages;" };
}

async fn scanned(o: &Client, term: &str) -> Vec<String> {
    let mut uids: Vec<String> = rows! { o, "SELECT uid FROM talk.messages WHERE (agent_id = 'a' OR scope = 'agents') AND role IS DISTINCT FROM 'tool' AND forgotten_at IS NULL AND strpos(lower(normalize(content, NFC)), $1) > 0", term };
    uids.sort();
    uids
}

async fn found(s: &Store, agent: &str, q: &str) -> Vec<String> {
    let mut uids: Vec<_> = srows! { s, agent, "SELECT ref FROM memory.search(ARRAY[$1]::text[], NULL, NULL, 50)", q => |r| r.get::<_, String>(0).strip_prefix("msg:").unwrap().to_owned() };
    uids.sort();
    uids
}

#[tokio::test]
async fn a_search_finds_the_rows_a_plain_scan_finds_for_short_terms_compound_words_and_particles() {
    let db = db_init("search_scan", &["a", "b"]);
    let o = owner(&db).await;
    corpus(&o).await;
    let s = store(&db, 1).await;
    for (query, term, own) in [
        ("귤", "귤", "a:orange"),
        ("숭아", "숭아", "a:decomposed"),
        ("복숭아를", "복숭아", "a:decomposed"),
    ] {
        let exp = scanned(&o, term).await;
        ok! { (10..50).contains(&exp.len()), "{term} should match a few dozen rows" };
        for v in ["*:fruit", "a:long", own] {
            ok! { exp.contains(&v.to_owned()), "{v} not in scan of {term}" };
        }
        for h in [
            "b:canned",
            "b:orange",
            "b:blossom",
            "a:tool",
            "*:tool",
            "a:forgotten",
        ] {
            ok! { !exp.contains(&h.to_owned()), "{h} in scan of {term}" };
        }
        eq! { found(&s, "a", query).await, exp, "{query}" };
    }
}

#[tokio::test]
async fn a_search_for_a_short_term_a_compound_word_or_a_particle_word_is_answered_from_the_gram_index()
 {
    let db = db_init("search_index", &["a", "b"]);
    let o = owner(&db).await;
    corpus(&o).await;
    batch! { o, "SET lina.agent_id = 'a'" };
    let scans = async || -> i64 {
        q1! { o, "SELECT idx_scan FROM pg_stat_user_indexes WHERE schemaname = 'talk' AND indexrelname = 'messages_grams'" }
    };
    for q in ["귤", "숭아", "복숭아를"] {
        let before = scans().await;
        ok! { !o.query("SELECT ref FROM memory.search(ARRAY[$1]::text[], NULL, NULL, 50)", &[&q]).await.unwrap().is_empty(), "{q} found nothing" };
        batch! { o, "SELECT pg_stat_force_next_flush()" };
        ok! { scans().await > before, "{q} was not answered from the gram index" };
    }
}

#[tokio::test]
async fn on_one_connection_a_search_never_returns_another_agents_row_but_returns_the_shared_one() {
    let db = db_init("search_scope", &["a", "b"]);
    let o = owner(&db).await;
    for (u, a, c) in [
        ("a:peach", "a", "복숭아 a의 것"),
        ("b:peach", "b", "복숭아 b의 것"),
        ("*:peach", "*", "복숭아 모두의 것"),
    ] {
        insert(&o, u, a, "user", c, false).await;
    }
    let s = store(&db, 1).await;
    let read = async |a: &str| sc! { &s, a, |tx| Ok((tx.query_one("SELECT pg_backend_pid()", &[]).await?.get::<_, i32>(0), trows! { tx, "SELECT ref FROM memory.search(ARRAY['복숭아'], NULL, NULL, 50) ORDER BY ref COLLATE \"C\"" => |r| r.get::<_, String>(0) })) };
    let ((pa, as_a), (pb, as_b)) = (read("a").await, read("b").await);
    eq! { (pa, as_a, as_b), (pb, vec!["msg:*:peach".into(), "msg:a:peach".into()], vec!["msg:*:peach".into(), "msg:b:peach".into()]) };
}

fn vector(head: &[f32]) -> String {
    vector_of(2048, head)
}

fn vector_of(width: usize, head: &[f32]) -> String {
    let mut v = vec![0.0_f32; width];
    v[..head.len()].copy_from_slice(head);
    format!("{v:?}")
}

#[tokio::test]
async fn on_one_connection_the_vector_leg_never_returns_another_agents_row_but_returns_the_shared_one()
 {
    let db = db_init("search_vector_scope", &["a", "b"]);
    let o = owner(&db).await;
    insert(&o, "a:peach", "a", "user", "복숭아 a의 것", false).await;
    insert(&o, "*:peach", "*", "user", "복숭아 모두의 것", false).await;
    ex! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) VALUES ('a:plum', 'agent', 'a', 'user', 'agents', '자두 모두가 읽는 a의 것', 'x', now())" };
    let s = store(&db, 1).await;
    for width in [1024, 2048] {
        let query = vector_of(width, &[1.0]);
        for (uid, emb) in [
            ("a:peach", &query),
            ("*:peach", &vector_of(width, &[0.6, 0.8])),
            ("a:plum", &vector_of(width, &[0.0, 1.0])),
        ] {
            let mid: i64 = q1! { o, "SELECT message_id FROM talk.messages WHERE uid = $1", uid };
            sc! { &s, "a", |tx| { tx.execute("SELECT memory.put_vector('msg', $1, 'm', $2::text::vector, md5(content)) FROM talk.messages WHERE message_id = $1", &[&mid, emb]).await?; Ok(()) } };
        }
        let read = async |a: &str| srows! { &s, a, "SELECT ref FROM memory.search(ARRAY['귤'], $1::text::vector, 'm', 50)", query => |r| r.get::<_, String>(0) };
        eq! { (read("b").await, read("a").await), (vec!["msg:*:peach".into(), "msg:a:plum".into()], vec!["msg:a:peach".into(), "msg:*:peach".into(), "msg:a:plum".into()]) };
    }
}

#[tokio::test]
async fn hits_that_tie_come_in_the_byte_order_of_their_references_whatever_the_databases_collation()
{
    let db = db_init("search_tie_order", &["a", "b"]);
    let o = owner(&db).await;
    for (uid, content) in [
        ("a:x-b", "자두 하나"),
        ("a:xa", "자두 둘"),
        ("a:y-b", "귤 하나"),
        ("a:ya", "자두 셋"),
    ] {
        ex! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) VALUES ($1, 'agent', 'a', 'user', 'agent', $2, 'x', '2026-01-01T00:00:00Z')", uid, content };
    }
    let s = store(&db, 1).await;
    let (near, far) = (vector(&[1.0]), vector(&[0.0, 1.0]));
    let search = async |term: &str, query: &str| {
        sc! { &s, "a", |tx| {
            for (uid, emb) in [("a:x-b", &near), ("a:xa", &near), ("a:ya", &far)] {
                tx.execute("SELECT memory.put_vector('msg', message_id, 'm', $2::text::vector, md5(content)) FROM talk.messages WHERE uid = $1", &[&uid, emb]).await?;
            }
            Ok(trows! { tx, "SELECT ref FROM memory.search(ARRAY[$1], $2::text::vector, 'm', 2)", term, query => |r| r.get::<_, String>(0) })
        } }
    };
    eq! { search("포도", &near).await, ["msg:a:x-b", "msg:a:xa"] };
    eq! { search("귤", &far).await, ["msg:a:y-b", "msg:a:ya"] };
}
