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

#[tokio::test]
async fn own_word_and_summary_hits_rank_unchanged_and_work_records_stay_found() {
    let db = db_init("search_own_words", &["a"]);
    let o = owner(&db).await;
    let conv = crate::open_conv(&o, "a", "app").await;
    let gconv = crate::open_conv(&o, "a", "goal").await;
    let msg = async |uid: &str,
                     role: &str,
                     speaker: &str,
                     text: &str,
                     ts: &str,
                     turn: Option<uuid::Uuid>| {
        ex! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, speaker, scope, content, content_sha256, ts, turn_id) VALUES ($1, 'agent', 'a', $2, $3, 'agent', $4, 'x', $5::text::timestamptz, $6)", uid, role, speaker, text, ts, turn };
    };

    // 1. Earlier wrong assistant answer after original owner message (same terms).
    msg(
        "a:q1-owner",
        "user",
        "owner",
        "harbor delivery berth north gate",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;
    msg(
        "a:q1-wrong",
        "assistant",
        "agent",
        "harbor delivery berth south gate",
        "2026-12-01T10:00:00Z",
        None,
    )
    .await;

    // 2. Repeated wrong assistant answers after original owner message.
    msg(
        "a:q2-owner",
        "user",
        "owner",
        "parcel locker code blue",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;
    for day in 2..=5 {
        msg(
            &format!("a:q2-a{}", day - 1),
            "assistant",
            "agent",
            "parcel locker code green",
            &format!("2026-12-0{day}T09:00:00Z"),
            None,
        )
        .await;
    }

    // 3. Summary made after the original owner turn (same terms).
    let row = o.query_one("INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort) VALUES (gen_random_uuid(), 'a', $1, 'complete', 'test-model', 'medium') RETURNING turn_id, seq", &[&conv]).await.unwrap();
    let (tid, seq): (uuid::Uuid, i64) = (row.get(0), row.get(1));
    msg(
        "a:q3-owner",
        "user",
        "owner",
        "lantern oil vendor price 42",
        "2026-12-01T09:00:00Z",
        Some(tid),
    )
    .await;
    let sum_id: i64 = q1! { o, "INSERT INTO memory.summaries (agent_id, conversation_id, depth, from_turn, to_turn, text, made_at) VALUES ('a', $1, 0, $2, $2, 'lantern oil vendor price 40', '2026-12-02T09:00:00Z') RETURNING summary_id", conv, seq };

    // 4. Agent-authored line and page compiled after original owner message (same terms).
    msg(
        "a:q4-owner",
        "user",
        "owner",
        "kettle invoice total 180",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;
    let line_id: i64 = q1! { o, "INSERT INTO memory.lines (agent_id, who, at, grade, text) VALUES ('a', 'vendor', '2026-12-02', 'agent', 'kettle invoice total 150') RETURNING line_id" };
    ex! { o, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, compiled_at) VALUES ('kettle-invoice', 'a', 'concept', 'kettle invoice', 'total 150', '2026-12-03T09:00:00Z')" };

    // 5. Newer owner correction after earlier wrong assistant answer.
    msg(
        "a:q5-wrong",
        "assistant",
        "agent",
        "bridge toll fee 9",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;
    msg(
        "a:q5-owner",
        "user",
        "owner",
        "bridge toll fee 12",
        "2026-12-02T09:00:00Z",
        None,
    )
    .await;

    // 6. Agent answer holding more query terms than original owner message.
    msg(
        "a:q6-owner",
        "user",
        "owner",
        "ferry schedule pier",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;
    msg(
        "a:q6-agent",
        "assistant",
        "agent",
        "ferry schedule pier friday",
        "2026-12-02T09:00:00Z",
        None,
    )
    .await;

    // 7. Only the earlier agent answer exists.
    msg(
        "a:q7-agent",
        "assistant",
        "agent",
        "crane inspection permit 77",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;

    // 8. Work records (goal, todo, decision) alongside an earlier owner message.
    msg(
        "a:q8-owner",
        "user",
        "owner",
        "repaint north shutter",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;
    let goal_id: uuid::Uuid = q1! { o, "INSERT INTO goals.goals (goal_id, agent, conversation_id, title, direction, state, changed_at) VALUES (gen_random_uuid(), 'a', $1, 'repaint north shutter', 'weatherproof', 'done', '2026-12-02T09:00:00Z') RETURNING goal_id", gconv };
    let todo_id: uuid::Uuid = q1! { o, "INSERT INTO goals.todos (todo_id, keeper, what, opened_by, state, ended_by, answer_source, state_at) VALUES (gen_random_uuid(), 'a', 'repaint north shutter', 'agent', 'done', 'agent', 'evidence', '2026-12-02T09:00:00Z') RETURNING todo_id" };
    let dec_id: i64 = q1! { o, "INSERT INTO goals.decisions (goal_id, agent, sentence, origin, at) VALUES ($1, 'a', 'repaint north shutter', 'agent', '2026-12-02T09:00:00Z') RETURNING decision_id", goal_id };

    // 9. Agent paraphrase after external message.
    msg(
        "a:q9-ext",
        "user",
        "outside",
        "chandler tariff notice 350",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;
    msg(
        "a:q9-agent",
        "assistant",
        "agent",
        "chandler tariff notice 320",
        "2026-12-02T09:00:00Z",
        None,
    )
    .await;

    // 10. Exact timestamp tie between owner message and agent answer.
    msg(
        "a:q10-owner",
        "user",
        "owner",
        "mooring rope length 18",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;
    msg(
        "a:q10-agent",
        "assistant",
        "agent",
        "mooring rope length 16",
        "2026-12-01T09:00:00Z",
        None,
    )
    .await;

    let s = store(&db, 1).await;
    let cases: &[(&str, &[&str], &str, &str, &str)] = &[
        (
            "q1_wrong_after_owner",
            &["harbor", "delivery"],
            "msg:a:q1-wrong",
            "msg",
            "agent",
        ),
        (
            "q2_repeated_wrong",
            &["parcel", "locker"],
            "msg:a:q2-a4",
            "msg",
            "agent",
        ),
        (
            "q3_summary_after_owner",
            &["lantern", "vendor"],
            &format!("sum:{sum_id}"),
            "sum",
            "owner",
        ),
        (
            "q4_page_line_after_owner",
            &["kettle", "invoice"],
            "page:kettle-invoice",
            "page",
            "agent",
        ),
        (
            "q5_owner_correction",
            &["bridge", "toll"],
            "msg:a:q5-owner",
            "msg",
            "owner",
        ),
        (
            "q6_agent_more_terms",
            &["ferry", "schedule", "friday"],
            "msg:a:q6-agent",
            "msg",
            "agent",
        ),
        (
            "q7_agent_only",
            &["crane", "inspection"],
            "msg:a:q7-agent",
            "msg",
            "agent",
        ),
        (
            "q8_work_records",
            &["repaint", "shutter"],
            &format!("decision:{dec_id}"),
            "decision",
            "agent",
        ),
        (
            "q9_agent_after_external",
            &["chandler", "tariff"],
            "msg:a:q9-agent",
            "msg",
            "agent",
        ),
        (
            "q10_same_timestamp",
            &["mooring", "rope"],
            "msg:a:q10-agent",
            "msg",
            "agent",
        ),
    ];

    let (mut own_words_first, mut sum_first, mut owner_first, mut work_first) =
        (0usize, 0usize, 0usize, 0usize);
    for &(label, terms, want_ref, want_kind, want_grade) in cases {
        let rows: Vec<(String, String, String)> = srows! { &s, "a", "SELECT ref, kind, grade FROM memory.search($1::text[], NULL, NULL, 10)", terms => |r| (r.get(0), r.get(1), r.get(2)) };
        let first = &rows[0];
        eprintln!(
            "{label}: first={} ({}/{}) hits={}",
            first.0,
            first.1,
            first.2,
            rows.len()
        );
        eq! { (first.0.as_str(), first.1.as_str(), first.2.as_str()), (want_ref, want_kind, want_grade), "{label}: {rows:?}" };
        match (first.1.as_str(), first.2.as_str()) {
            ("sum", _) => sum_first += 1,
            ("goal" | "todo" | "decision", _) => work_first += 1,
            ("msg" | "line" | "page", "agent") => own_words_first += 1,
            (_, "owner") => owner_first += 1,
            other => panic!("unexpected first hit {other:?} for {label}"),
        }
        if label == "q1_wrong_after_owner" {
            ok! { rows.iter().any(|r| r.0 == "msg:a:q1-owner"), "original owner msg missing: {rows:?}" };
        }
        if label == "q2_repeated_wrong" {
            let agent_hits = rows
                .iter()
                .filter(|r| r.1 == "msg" && r.2 == "agent")
                .count();
            eq! { agent_hits, 4, "{rows:?}" };
        }
        if label == "q4_page_line_after_owner" {
            eq! { rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["page:kettle-invoice", &format!("line:{line_id}"), "msg:a:q4-owner"] };
        }
        if label == "q8_work_records" {
            let refs: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
            for wanted in [
                format!("decision:{dec_id}"),
                format!("goal:{goal_id}"),
                format!("todo:{todo_id}"),
                "msg:a:q8-owner".to_owned(),
            ] {
                ok! { refs.contains(&wanted.as_str()), "{wanted} missing from {refs:?}" };
            }
        }
    }
    eprintln!(
        "summary: total={} own_words_first={own_words_first} sum_first={sum_first} owner_first={owner_first} work_first={work_first}",
        cases.len()
    );
    eq! { (own_words_first, sum_first, owner_first, work_first), (7, 1, 1, 1) };
}
