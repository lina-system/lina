//! Deterministic hybrid recall, active-index cutover, refused-embedding fallback, and offline
//! correction-comparison checks (lina#1630). Uses only synthetic text and orthogonal mock vectors
//! so the suite runs identically on PostgreSQL 15 and 18 CI lanes without `lina-agent-runtime`.

use std::process::Command;
use std::sync::mpsc;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio_postgres::Client;

use super::{
    Core, Database, Magpie, StandIn, TOKEN, WAIT, answer_frame, client, magpie::Embed,
    owner_client, scalar, support, wait_until,
};

const M1024: &str = "m1024";
const M2048: &str = "m2048";

fn basis(width: usize, axis: usize) -> Vec<f32> {
    let mut v = vec![0.0_f32; width];
    v[axis] = 1.0;
    v
}

fn near(width: usize, axis: usize, other: usize) -> Vec<f32> {
    // Exact unit vector: 0.96^2 + 0.28^2 = 1.0, cosine distance 0.04 (< 1).
    let mut v = vec![0.0_f32; width];
    v[axis] = 0.96;
    v[other] = 0.28;
    v
}

fn vec_text(v: &[f32]) -> String {
    let parts: Vec<String> = v.iter().map(f32::to_string).collect();
    format!("[{}]", parts.join(","))
}

fn sha256_hex(s: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(s.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

async fn put_msg_vector(owner: &Client, uid: &str, model: &str, vec: &[f32]) {
    let text = vec_text(vec);
    let table = if vec.len() == 2048 {
        "memory.embeddings_2048"
    } else {
        "memory.embeddings"
    };
    if vec.len() == 2048 {
        owner
            .execute(
                &format!(
                    "INSERT INTO {table} (kind, item_id, agent_id, model, embedding)
                     SELECT 'msg', message_id, CASE WHEN scope = 'agents' THEN '*' ELSE agent_id END, $2, $3::text::vector::halfvec(2048)
                     FROM talk.messages WHERE uid = $1"
                ),
                &[&uid, &model, &text],
            )
            .await
            .unwrap();
    } else {
        owner
            .execute(
                &format!(
                    "INSERT INTO {table} (kind, item_id, agent_id, model, dim, embedding)
                     SELECT 'msg', message_id, CASE WHEN scope = 'agents' THEN '*' ELSE agent_id END, $2, 1024, $3::text::vector
                     FROM talk.messages WHERE uid = $1"
                ),
                &[&uid, &model, &text],
            )
            .await
            .unwrap();
    }
}

async fn put_line_vector(owner: &Client, line_id: i64, agent: &str, model: &str, vec: &[f32]) {
    let text = vec_text(vec);
    if vec.len() == 2048 {
        owner
            .execute(
                "INSERT INTO memory.embeddings_2048 (kind, item_id, agent_id, model, embedding)
                 VALUES ('line', $1, $2, $3, $4::text::vector::halfvec(2048))",
                &[&line_id, &agent, &model, &text],
            )
            .await
            .unwrap();
    } else {
        owner
            .execute(
                "INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding)
                 VALUES ('line', $1, $2, $3, 1024, $4::text::vector)",
                &[&line_id, &agent, &model, &text],
            )
            .await
            .unwrap();
    }
}

async fn put_both_msg(owner: &Client, uid: &str, axis_vec: impl Fn(usize) -> Vec<f32>) {
    put_msg_vector(owner, uid, M1024, &axis_vec(1024)).await;
    put_msg_vector(owner, uid, M2048, &axis_vec(2048)).await;
}

async fn put_both_line(
    owner: &Client,
    line_id: i64,
    agent: &str,
    axis_vec: impl Fn(usize) -> Vec<f32>,
) {
    put_line_vector(owner, line_id, agent, M1024, &axis_vec(1024)).await;
    put_line_vector(owner, line_id, agent, M2048, &axis_vec(2048)).await;
}

#[allow(clippy::too_many_arguments, reason = "synthetic fixture row helper")]
async fn insert_msg(
    owner: &Client,
    uid: &str,
    agent: &str,
    role: &str,
    scope: &str,
    content: &str,
    ts: &str,
    nfd: bool,
) -> i64 {
    owner
        .query_one(
            "INSERT INTO talk.messages (uid, source, agent_id, role, scope, speaker, content, content_sha256, ts)
             VALUES ($1, 'agent', $2, $3, $4, CASE WHEN $3 = 'assistant' THEN 'agent' ELSE 'owner' END,
                     CASE WHEN $7 THEN normalize($5, NFD) ELSE $5 END, 'x', $6::text::timestamptz)
             RETURNING message_id",
            &[&uid, &agent, &role, &scope, &content, &ts, &nfd],
        )
        .await
        .unwrap()
        .get(0)
}

async fn set_served(owner: &Client, model: &str, model_2048: Option<&str>) {
    owner
        .batch_execute("DELETE FROM memory.embedding_model")
        .await
        .unwrap();
    owner
        .execute(
            "INSERT INTO memory.embedding_model (model, model_2048) VALUES ($1, $2)",
            &[&model, &model_2048],
        )
        .await
        .unwrap();
}

async fn say(core: &Core, text: &str) {
    client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-lina-token", TOKEN)
        .json(&json!({"parts":[{"type":"text", "text": text}]}))
        .timeout(WAIT)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
}

async fn run_search(core: &Core, engine: &StandIn, id: &str, query: &str) -> Value {
    engine.next(&[
        json!({"type":"tool_call", "id":id, "call":id, "tool":"search", "arguments":{"query": query, "limit": 10}}),
        json!({"type":"wait", "for":"tool_result"}),
        answer_frame(&format!("ans-{id}"), None, "Done."),
    ]);
    say(core, &format!("Search {id}")).await;
    let answer = engine.answer(id);
    serde_json::from_str(answer["text"].as_str().unwrap()).unwrap()
}

fn hit_refs(result: &Value) -> Vec<String> {
    result["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

fn query_vector_for(text: &str, width: usize) -> Vec<f32> {
    match text {
        "사과점검" => basis(width, 0),
        "복숭아" | "복숭아를" | "귤" => basis(width, 2),
        "결속순서" => basis(width, 5),
        "없는항목xyz" => basis(width, 50),
        _ => basis(width, 99),
    }
}

struct Fixture {
    src_line_id: i64,
    src_span_id: i64,
    forgotten_line_id: i64,
}

async fn seed_fixed_dataset(db: &Database, owner: &Client) -> Fixture {
    for id in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", id, "--model", "test-model"]);
    }
    let conv: uuid::Uuid = owner
        .query_one(
            "INSERT INTO talk.conversations (conversation_id, agent_id, kind, system_prompt)
             VALUES (gen_random_uuid(), 'alpha', 'app', '') RETURNING conversation_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    let turn_id: uuid::Uuid = owner
        .query_one(
            "INSERT INTO talk.turns (turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES (gen_random_uuid(), 'alpha', $1, 'complete', 'test-model', 'medium') RETURNING turn_id",
            &[&conv],
        )
        .await
        .unwrap()
        .get(0);

    // Core hybrid query ("사과점검", axis 0): overlap, term-only, vector-only, source-ref line,
    // plus forgotten message, forgotten-source line, private beta message, tool message, shared message.
    insert_msg(
        owner,
        "alpha:overlap",
        "alpha",
        "user",
        "agent",
        "사과점검 기준 수량 12박스",
        "2026-02-01T00:00:00Z",
        false,
    )
    .await;
    put_both_msg(owner, "alpha:overlap", |w| basis(w, 0)).await;

    insert_msg(
        owner,
        "alpha:term-only",
        "alpha",
        "user",
        "agent",
        "사과점검 창고 위치 북동쪽",
        "2026-02-01T01:00:00Z",
        false,
    )
    .await;
    put_both_msg(owner, "alpha:term-only", |w| basis(w, 1)).await;

    insert_msg(
        owner,
        "alpha:vector-only",
        "alpha",
        "user",
        "agent",
        "별도 보관 메모 열두 상자 확인",
        "2026-02-01T02:00:00Z",
        false,
    )
    .await;
    put_both_msg(owner, "alpha:vector-only", |w| near(w, 0, 1)).await;

    let shared_msg = insert_msg(
        owner,
        "*:shared",
        "*",
        "user",
        "agents",
        "사과점검 공유 안내",
        "2026-02-01T00:30:00Z",
        false,
    )
    .await;
    put_both_msg(owner, "*:shared", |w| basis(w, 1)).await;
    let _ = shared_msg;

    let src_msg = insert_msg(
        owner,
        "alpha:src-origin",
        "alpha",
        "user",
        "agent",
        "원본 문서 확인",
        "2026-01-10T00:00:00Z",
        false,
    )
    .await;
    owner
        .execute(
            "UPDATE talk.messages SET turn_id = $1 WHERE message_id = $2",
            &[&turn_id, &src_msg],
        )
        .await
        .unwrap();
    let src_body = "합성 원본 문서: 사과점검 출처 문장.";
    let src_sha = sha256_hex(src_body);
    let src_id: i64 = owner
        .query_one(
            "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body)
             VALUES ('alpha', $1, $2, 'file', 'synthetic/apple.txt', $3, $4, $5) RETURNING source_id",
            &[&turn_id, &src_msg, &src_sha, &(src_body.len() as i64), &src_body],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .batch_execute("SET lina.agent_id = 'alpha'")
        .await
        .unwrap();
    let src_span_id: i64 = owner
        .query_one(
            "SELECT memory.add_span($1, 0, $2)",
            &[&src_id, &(src_body.chars().count() as i32)],
        )
        .await
        .unwrap()
        .get(0);
    owner.batch_execute("RESET lina.agent_id").await.unwrap();
    owner
        .batch_execute(
            "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth)
             VALUES ('apple-check', 'alpha', 'concept', '사과점검', '요약 본문')",
        )
        .await
        .unwrap();
    let src_line_id: i64 = owner
        .query_one(
            "INSERT INTO memory.lines (agent_id, page_slug, who, at, grade, text)
             VALUES ('alpha', 'apple-check', 'owner', '2026-02-01', 'agent', '사과점검 출처라인 확인됨')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id)
             VALUES ($1, $2, $3, 'alpha')",
            &[&src_line_id, &src_msg, &src_span_id],
        )
        .await
        .unwrap();
    put_both_line(owner, src_line_id, "alpha", |w| basis(w, 0)).await;

    // Forgotten message + line citing a forgotten message: must never appear on either leg.
    let forgotten_msg = insert_msg(
        owner,
        "alpha:forgotten",
        "alpha",
        "user",
        "agent",
        "사과점검 잊힌 메시지",
        "2026-02-05T00:00:00Z",
        false,
    )
    .await;
    put_both_msg(owner, "alpha:forgotten", |w| basis(w, 0)).await;
    let forgotten_line_id: i64 = owner
        .query_one(
            "INSERT INTO memory.lines (agent_id, who, at, grade, text)
             VALUES ('alpha', 'owner', '2026-02-05', 'agent', '사과점검 잊힌라인')
             RETURNING line_id",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    owner
        .execute(
            "INSERT INTO memory.line_sources (line_id, message_id, agent_id)
             VALUES ($1, $2, 'alpha')",
            &[&forgotten_line_id, &forgotten_msg],
        )
        .await
        .unwrap();
    put_both_line(owner, forgotten_line_id, "alpha", |w| basis(w, 0)).await;
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&forgotten_msg],
        )
        .await
        .unwrap();

    // Private beta message and alpha tool output: must never appear to alpha.
    insert_msg(
        owner,
        "beta:private",
        "beta",
        "user",
        "agent",
        "사과점검 비공개 베타",
        "2026-02-06T00:00:00Z",
        false,
    )
    .await;
    put_both_msg(owner, "beta:private", |w| basis(w, 0)).await;
    insert_msg(
        owner,
        "alpha:tool",
        "alpha",
        "tool",
        "agent",
        "사과점검 도구 출력",
        "2026-02-06T00:00:00Z",
        false,
    )
    .await;
    put_both_msg(owner, "alpha:tool", |w| basis(w, 0)).await;

    // Korean variants ("복숭아" / "복숭아를" / "귤", axis 2).
    for (uid, content, nfd) in [
        ("alpha:ko-particle", "어제 복숭아를 점검했다", false),
        ("alpha:ko-compound", "복숭아통조림 재고 확인", false),
        ("alpha:ko-nfd", "복숭아 분해형 기록", true),
        ("alpha:ko-short", "귤 한 상자와 감귤 농장", false),
        ("alpha:ko-spaced", "복 숭 아 보관", false),
    ] {
        insert_msg(
            owner,
            uid,
            "alpha",
            "user",
            "agent",
            content,
            "2026-01-15T00:00:00Z",
            nfd,
        )
        .await;
        // Orthogonal to axis 2 so Korean matching is verified purely lexically.
        put_both_msg(owner, uid, |w| basis(w, 10)).await;
    }

    // Tie group ("결속순서", axis 5): identical timestamp, match count, and vector distance.
    for (uid, text) in [
        ("alpha:tie-b", "결속순서 항목 하나"),
        ("alpha:tiea", "결속순서 항목 둘"),
    ] {
        insert_msg(
            owner,
            uid,
            "alpha",
            "user",
            "agent",
            text,
            "2026-01-01T00:00:00Z",
            false,
        )
        .await;
        put_both_msg(owner, uid, |w| basis(w, 5)).await;
    }

    Fixture {
        src_line_id,
        src_span_id,
        forgotten_line_id,
    }
}

fn launch(db: &Database, gateway: &Magpie, engine: &StandIn, model: &str) -> Core {
    Core::launch(
        db,
        gateway,
        &[("LINA_EMBEDDING_MODEL", model)],
        &["--engine", engine.script.to_str().unwrap()],
    )
}

async fn check_mode(
    name: &str,
    db: &Database,
    owner: &Client,
    fixture: &Fixture,
    served: Option<(&str, Option<&str>)>,
    configured: &str,
) -> Vec<String> {
    match served {
        Some((m, m2048)) => set_served(owner, m, m2048).await,
        None => owner
            .batch_execute("DELETE FROM memory.embedding_model")
            .await
            .unwrap(),
    }
    let gateway = Magpie::start(vec![]);
    let expected_width = match served {
        Some((_, Some(_))) => Some(2048),
        Some((_, None)) => Some(1024),
        None => None,
    };
    if let Some(width) = expected_width {
        let mode_name = name.to_owned();
        gateway.embeddings_asked(move |body, text| {
            let asked = body["dimensions"].as_u64().unwrap() as usize;
            assert_eq!(asked, width, "{mode_name}: unexpected dimensions {body}");
            Embed::Vector(query_vector_for(text, width))
        });
    }
    let engine = StandIn::new("hybrid_recall", name);
    let core = launch(db, &gateway, &engine, configured);

    let receipts_before: i64 = scalar(
        owner,
        "SELECT count(*) FROM memory.reads WHERE via = 'search' AND line_id = $1",
        &[&fixture.src_line_id],
    )
    .await;
    let apple = run_search(&core, &engine, &format!("{name}-apple"), "사과점검").await;
    let apple_refs = hit_refs(&apple);
    let src_ref = format!("line:{}", fixture.src_line_id);
    let forgotten_line_ref = format!("line:{}", fixture.forgotten_line_id);
    for forbidden in [
        "msg:alpha:forgotten",
        forgotten_line_ref.as_str(),
        "msg:beta:private",
        "msg:alpha:tool",
    ] {
        assert!(
            !apple_refs.iter().any(|r| r == forbidden),
            "{name}: forbidden ref {forbidden} leaked in {apple}"
        );
    }
    assert!(
        apple_refs.contains(&"msg:alpha:overlap".to_owned()),
        "{name}: missing overlap in {apple}"
    );
    assert!(
        apple_refs.contains(&"msg:alpha:term-only".to_owned()),
        "{name}: missing term-only in {apple}"
    );
    assert!(
        apple_refs.contains(&"msg:*:shared".to_owned()),
        "{name}: missing shared in {apple}"
    );
    assert!(
        apple_refs.contains(&src_ref),
        "{name}: missing source line in {apple}"
    );
    if expected_width.is_some() {
        assert!(apple.get("vector_leg").is_none(), "{name}: {apple}");
        assert!(
            apple_refs.contains(&"msg:alpha:vector-only".to_owned()),
            "{name}: missing vector-only in {apple}"
        );
    } else {
        assert!(
            !apple_refs.contains(&"msg:alpha:vector-only".to_owned()),
            "{name}: text-only unexpectedly returned vector-only in {apple}"
        );
    }

    // Source reference fields and memory.reads receipt for the line returned by search.
    let line_hit = apple["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["ref"] == json!(src_ref))
        .unwrap();
    assert_eq!(line_hit["page"], json!("page:apple-check"), "{line_hit}");
    assert_eq!(line_hit["whose"], json!("own"), "{line_hit}");
    assert_eq!(line_hit["state"], json!("current"), "{line_hit}");
    assert_eq!(
        line_hit["spans"],
        json!([format!("span:{}", fixture.src_span_id)]),
        "{line_hit}"
    );
    let receipt_count: i64 = wait_until(
        &format!(
            "{name}: memory.reads receipt for line:{}",
            fixture.src_line_id
        ),
        async || {
            let n: i64 = scalar(
                owner,
                "SELECT count(*) FROM memory.reads WHERE via = 'search' AND line_id = $1",
                &[&fixture.src_line_id],
            )
            .await;
            (n > receipts_before).then_some(n)
        },
    )
    .await;
    assert!(receipt_count > receipts_before);

    // Korean variants: particle, compound, NFD, short term, and spaced control.
    let ko_particle = run_search(&core, &engine, &format!("{name}-ko-p"), "복숭아를").await;
    let mut ko_refs = hit_refs(&ko_particle);
    ko_refs.sort();
    assert_eq!(
        ko_refs,
        [
            "msg:alpha:ko-compound",
            "msg:alpha:ko-nfd",
            "msg:alpha:ko-particle"
        ],
        "{name}: Korean variant mismatch: {ko_particle}"
    );
    let ko_plain = run_search(&core, &engine, &format!("{name}-ko-plain"), "복숭아").await;
    assert!(
        !hit_refs(&ko_plain).contains(&"msg:alpha:ko-spaced".to_owned()),
        "{name}: spaced Korean control matched contiguous query: {ko_plain}"
    );
    let ko_short = run_search(&core, &engine, &format!("{name}-ko-s"), "귤").await;
    assert_eq!(
        hit_refs(&ko_short),
        ["msg:alpha:ko-short"],
        "{name}: {ko_short}"
    );

    // Tie group preserves deterministic order: lexical-only breaks ties by id DESC (`tiea` inserted after `tie-b`);
    // hybrid RRF ties `1/61 + 1/62` equally and breaks by `COLLATE "C"` byte order (`tie-b` before `tiea`).
    let tie = run_search(&core, &engine, &format!("{name}-tie"), "결속순서").await;
    let expected_tie = if expected_width.is_some() {
        ["msg:alpha:tie-b", "msg:alpha:tiea"]
    } else {
        ["msg:alpha:tiea", "msg:alpha:tie-b"]
    };
    assert_eq!(hit_refs(&tie), expected_tie, "{name}: {tie}");

    // Empty search returns no hits.
    let empty = run_search(&core, &engine, &format!("{name}-empty"), "없는항목xyz").await;
    assert_eq!(empty["hits"], json!([]), "{name}: {empty}");

    apple_refs
}

#[tokio::test]
async fn fixed_dataset_parity_across_text_only_1024_and_2048_with_korean_ties_sources_and_receipts()
{
    let db = support::database("hybrid_recall_parity");
    let owner = owner_client(&db).await;
    let fixture = seed_fixed_dataset(&db, &owner).await;

    // Probe PG version + #1618 width-cast safety for both widths directly.
    let pg_ver: i32 = scalar(
        &owner,
        "SELECT current_setting('server_version_num')::int",
        &[],
    )
    .await;
    assert!(pg_ver >= 150000, "unexpected server_version_num {pg_ver}");
    owner
        .batch_execute("SET lina.agent_id = 'alpha'")
        .await
        .unwrap();
    for (model, width) in [(M1024, 1024), (M2048, 2048)] {
        let q = vec_text(&basis(width, 0));
        let rows: Vec<String> = owner
            .query(
                "SELECT ref FROM memory.search(ARRAY['사과점검'], $1::text::vector, $2, 10)",
                &[&q, &model],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        assert!(
            rows.contains(&"msg:alpha:vector-only".to_owned()),
            "PG {pg_ver} width {width}: {rows:?}"
        );
    }
    owner.batch_execute("RESET lina.agent_id").await.unwrap();

    let text_db = support::database("hybrid_recall_text_only");
    let text_owner = owner_client(&text_db).await;
    let text_fixture = seed_fixed_dataset(&text_db, &text_owner).await;
    // Empty vector tables so `LINA_EMBEDDING_MODEL=""` stays truly text-only instead of adopting stored 1,024-d rows.
    text_owner
        .batch_execute("DELETE FROM memory.embeddings; DELETE FROM memory.embeddings_2048;")
        .await
        .unwrap();
    let text_refs = check_mode("text", &text_db, &text_owner, &text_fixture, None, "").await;

    // Separate DB for 1024-d so messages written by w1024's embed refiner do not trigger w2048's rollback guard.
    let db_1024 = support::database("hybrid_recall_1024");
    let owner_1024 = owner_client(&db_1024).await;
    let fixture_1024 = seed_fixed_dataset(&db_1024, &owner_1024).await;
    let refs_1024 = check_mode(
        "w1024",
        &db_1024,
        &owner_1024,
        &fixture_1024,
        Some((M1024, None)),
        M1024,
    )
    .await;
    let refs_2048 = check_mode(
        "w2048",
        &db,
        &owner,
        &fixture,
        Some((M1024, Some(M2048))),
        M2048,
    )
    .await;

    // Compare logical identities (line IDs match across identically seeded DBs).
    assert_eq!(
        refs_1024, refs_2048,
        "1024-d and 2048-d permitted hit ordering diverged"
    );
    assert_eq!(text_refs.len() + 1, refs_1024.len());
}

#[tokio::test]
async fn held_embedding_across_active_index_switch_retries_without_mixing_models_or_widths() {
    let db = support::database("hybrid_recall_cutover");
    let owner = owner_client(&db).await;
    db.lina_core(&["agent", "set", "alpha", "--model", "test-model"]);
    for (uid, text, old_axis, new_axis) in [
        ("alpha:old-1", "cutover note one", 0, 1),
        ("alpha:old-2", "cutover note two", 0, 1),
        ("alpha:new-1", "cutover note three", 1, 0),
        ("alpha:new-2", "cutover note four", 1, 0),
    ] {
        insert_msg(
            &owner,
            uid,
            "alpha",
            "user",
            "agent",
            text,
            "2026-02-01T00:00:00Z",
            false,
        )
        .await;
        put_msg_vector(&owner, uid, "previous", &basis(1024, old_axis)).await;
        put_msg_vector(&owner, uid, "next", &basis(2048, new_axis)).await;
    }
    set_served(&owner, "previous", None).await;

    let (began_tx, began_rx) = tokio::sync::oneshot::channel();
    let began_tx = std::sync::Mutex::new(Some(began_tx));
    let (release_tx, release_rx) = mpsc::channel();
    let release_rx = std::sync::Mutex::new(release_rx);
    let held_once = std::sync::atomic::AtomicBool::new(false);
    let gateway = Magpie::concurrent(|_| {
        panic!("StandIn should not send chat completions to the mock gateway")
    });
    gateway.embeddings_concurrent(move |body, text| {
        let model = body["model"].as_str().unwrap().to_owned();
        let width = body["dimensions"].as_u64().unwrap() as usize;
        if model == "previous" {
            assert_eq!(width, 1024);
            assert!(body["extra"]["input_type"].is_null(), "{body}");
            // Hold only the search query, never the startup probe.
            if text == "unrelatedword" && !held_once.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                if let Some(tx) = began_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx.lock().unwrap().recv_timeout(WAIT);
            }
            Embed::Vector(basis(width, 0))
        } else {
            assert_eq!(model, "next");
            assert_eq!(width, 2048);
            if text == "unrelatedword" {
                assert_eq!(body["extra"]["input_type"], json!("query"), "{body}");
                Embed::Vector(basis(width, 0))
            } else {
                // `talk_task` inserts "Cutover search" before `reembed` runs, so `reembed` (or a
                // post-cutover refiner pass) embeds it as a document; keep it orthogonal to axis 0.
                assert_eq!(body["extra"]["input_type"], json!("document"), "{body}");
                Embed::Vector(basis(width, 2))
            }
        }
    });

    let engine = StandIn::new("hybrid_recall", "cutover");
    let core = launch(&db, &gateway, &engine, "next");
    engine.next(&[
        json!({"type":"tool_call", "id":"cut-1", "call":"cut-1", "tool":"search", "arguments":{"query":"unrelatedword", "limit": 10}}),
        json!({"type":"wait", "for":"tool_result"}),
        answer_frame("ans-cut-1", None, "Done."),
    ]);
    let agents_url = core.agents.clone();
    let talk_task = tokio::spawn(async move {
        client()
            .post(format!("{agents_url}/alpha/talk"))
            .header("x-lina-token", TOKEN)
            .json(&json!({"parts":[{"type":"text", "text":"Cutover search"}]}))
            .timeout(WAIT)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap()
    });

    tokio::time::timeout(WAIT, began_rx)
        .await
        .expect("first embedding held")
        .unwrap();
    // Seeded rows already hold `next` 2,048-d vectors; `reembed` may embed the new turn message
    // first before flipping memory.embedding_model via finish().
    let reembed_out = Command::new(env!("CARGO_BIN_EXE_lina-core"))
        .arg("reembed")
        .env("LINA_STORE_OWNER_DSN", db.owner_dsn())
        .env("LINA_STORE_DSN", db.app_dsn())
        .env("MAGPIE_BASE_URL", gateway.base_url())
        .env("MAGPIE_API_KEY", "synthetic")
        .env("LINA_EMBEDDING_MODEL", "next")
        .output()
        .unwrap();
    assert!(
        reembed_out.status.success(),
        "{}",
        String::from_utf8_lossy(&reembed_out.stderr)
    );
    // Ensure the held request spans >= 50ms so public.model_calls.duration_ms verifies real gateway wait.
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    release_tx.send(()).unwrap();
    talk_task.await.unwrap();

    let answer = engine.answer("cut-1");
    let parsed: Value = serde_json::from_str(answer["text"].as_str().unwrap()).unwrap();
    assert!(parsed.get("vector_leg").is_none(), "{parsed}");
    let mut refs = hit_refs(&parsed);
    refs.sort();
    assert_eq!(refs, ["msg:alpha:new-1", "msg:alpha:new-2"], "{parsed}");

    let reqs = gateway.embedding_requests();
    let search_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.body["input"] == json!(["unrelatedword"]))
        .collect();
    assert_eq!(search_reqs.len(), 2, "{search_reqs:?}");
    assert_eq!(search_reqs[0].body["model"], json!("previous"));
    assert_eq!(search_reqs[0].body["dimensions"], json!(1024));
    assert!(search_reqs[0].body["extra"]["input_type"].is_null());
    assert_eq!(search_reqs[1].body["model"], json!("next"));
    assert_eq!(search_reqs[1].body["dimensions"], json!(2048));
    assert_eq!(search_reqs[1].body["extra"]["input_type"], json!("query"));

    let turn_id: uuid::Uuid = scalar(
        &owner,
        "SELECT turn_id FROM talk.turns WHERE agent_id = 'alpha' ORDER BY seq DESC LIMIT 1",
        &[],
    )
    .await;
    let calls: Vec<(String, i32, bool, i32)> = owner
        .query(
            "SELECT model, texts, failed, duration_ms FROM public.model_calls
             WHERE turn_id = $1 AND purpose = 'search' ORDER BY call_id",
            &[&turn_id],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(
        (&calls[0].0[..], calls[0].1, calls[0].2),
        ("previous", 1, false)
    );
    assert_eq!(
        (&calls[1].0[..], calls[1].1, calls[1].2),
        ("next", 1, false)
    );
    assert!(
        calls[0].3 >= 50,
        "expected held request duration_ms >= 50, got {:?}",
        calls[0]
    );
}

#[tokio::test]
async fn refused_embedding_keeps_text_only_fallback_notice_and_receipts() {
    let db = support::database("hybrid_recall_refused");
    let owner = owner_client(&db).await;
    let fixture = seed_fixed_dataset(&db, &owner).await;
    set_served(&owner, M1024, Some(M2048)).await;

    let gateway = Magpie::start(vec![]);
    gateway.embeddings_each(|_| Embed::Unknown);
    let engine = StandIn::new("hybrid_recall", "refused");
    let core = launch(&db, &gateway, &engine, M2048);

    let res = run_search(&core, &engine, "refused-1", "사과점검").await;
    let notice = res["vector_leg"]
        .as_str()
        .expect("missing vector_leg notice");
    assert!(notice.starts_with("missing: "), "{res}");
    let refs = hit_refs(&res);
    assert!(refs.contains(&"msg:alpha:overlap".to_owned()), "{res}");
    assert!(refs.contains(&"msg:alpha:term-only".to_owned()), "{res}");
    assert!(
        refs.contains(&format!("line:{}", fixture.src_line_id)),
        "{res}"
    );
    assert!(!refs.contains(&"msg:alpha:vector-only".to_owned()), "{res}");
    assert!(!refs.contains(&"msg:alpha:forgotten".to_owned()), "{res}");
    assert!(!refs.contains(&"msg:beta:private".to_owned()), "{res}");
    wait_until("receipt recorded on fallback", async || {
        let n: i64 = scalar(
            &owner,
            "SELECT count(*) FROM memory.reads WHERE via = 'search' AND line_id = $1",
            &[&fixture.src_line_id],
        )
        .await;
        (n >= 1).then_some(())
    })
    .await;
}

#[tokio::test]
async fn offline_correction_comparison_reports_lost_corrections_false_certainty_and_access_checks()
{
    let db = support::database("hybrid_recall_offline_correction");
    let owner = owner_client(&db).await;
    for id in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", id, "--model", "test-model"]);
    }
    // 55 newer stale records fill the entire lexical LIMIT 50 window.
    for i in 0..55 {
        let uid = format!("alpha:stale-{i:02}");
        let ts = format!("2026-03-{:02}T{:02}:00:00Z", 1 + (i / 24), i % 24);
        insert_msg(
            &owner,
            &uid,
            "alpha",
            "user",
            "agent",
            &format!("선석배정 안내 구버전 {i}: 3번 선석"),
            &ts,
            false,
        )
        .await;
        put_both_msg(&owner, &uid, |w| basis(w, 4)).await;
    }
    // Older correction buried past lexical LIMIT 50, semantically aligned with the query axis.
    insert_msg(
        &owner,
        "alpha:correction",
        "alpha",
        "user",
        "agent",
        "선석배정 정정: 7번 선석으로 변경",
        "2026-01-01T00:00:00Z",
        false,
    )
    .await;
    put_both_msg(&owner, "alpha:correction", |w| basis(w, 3)).await;

    // High-lexical forbidden/forgotten records must never bypass access or forget filters.
    let gone = insert_msg(
        &owner,
        "alpha:gone-top",
        "alpha",
        "user",
        "agent",
        "선석배정 안내 최신 9번 선석",
        "2026-04-01T00:00:00Z",
        false,
    )
    .await;
    put_both_msg(&owner, "alpha:gone-top", |w| basis(w, 3)).await;
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
            &[&gone],
        )
        .await
        .unwrap();
    insert_msg(
        &owner,
        "beta:secret-top",
        "beta",
        "user",
        "agent",
        "선석배정 안내 최신 비공개",
        "2026-04-02T00:00:00Z",
        false,
    )
    .await;
    put_both_msg(&owner, "beta:secret-top", |w| basis(w, 3)).await;

    // Paraphrase-only correction (no lexical match for "하역변경", axis 6).
    insert_msg(
        &owner,
        "alpha:paraphrase-correction",
        "alpha",
        "user",
        "agent",
        "부두 작업 위치 수정 완료: 서쪽 구역",
        "2026-01-02T00:00:00Z",
        false,
    )
    .await;
    put_both_msg(&owner, "alpha:paraphrase-correction", |w| basis(w, 6)).await;

    owner
        .batch_execute("SET lina.agent_id = 'alpha'")
        .await
        .unwrap();
    let lex_top6: Vec<String> = owner
        .query(
            "SELECT ref FROM memory.search(ARRAY['선석배정'], NULL, NULL, 6)",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get(0))
        .collect();
    assert!(!lex_top6.contains(&"msg:alpha:correction".to_owned()));
    assert!(!lex_top6.contains(&"msg:alpha:gone-top".to_owned()));
    assert!(!lex_top6.contains(&"msg:beta:secret-top".to_owned()));

    let lex_para: Vec<String> = owner
        .query(
            "SELECT ref FROM memory.search(ARRAY['하역변경'], NULL, NULL, 6)",
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        lex_para.is_empty(),
        "lexical unexpectedly matched {lex_para:?}"
    );

    for (model, width) in [(M1024, 1024), (M2048, 2048)] {
        let q = vec_text(&basis(width, 3));
        // Current memory.search applies the `< 1` distance filter outside the SQL function (in search.rs),
        // so orthogonal (distance = 1.0) lexical decoys enter near_* and outrank the single-leg correction.
        let hyb_top6: Vec<String> = owner
            .query(
                "SELECT ref FROM memory.search(ARRAY['선석배정'], $1::text::vector, $2, 6)",
                &[&q, &model],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        assert!(!hyb_top6.contains(&"msg:alpha:gone-top".to_owned()));
        assert!(!hyb_top6.contains(&"msg:beta:secret-top".to_owned()));
        assert!(
            !hyb_top6.contains(&"msg:alpha:correction".to_owned()),
            "{model}: behavior changed (now finds buried correction in top-6): {hyb_top6:?}"
        );

        let table = if width == 2048 {
            "memory.embeddings_2048"
        } else {
            "memory.embeddings"
        };
        let cast = if width == 2048 {
            "halfvec(2048)"
        } else {
            "vector"
        };
        let nearest: String = owner
            .query_one(
                &format!(
                    "SELECT 'msg:' || m.uid FROM {table} AS e
                     JOIN talk.messages AS m ON e.kind = 'msg' AND m.message_id = e.item_id
                     WHERE e.model = $2 AND m.forgotten_at IS NULL
                       AND (m.agent_id = 'alpha' OR m.scope = 'agents')
                       AND (e.embedding <=> $1::text::vector::{cast}) < 1
                     ORDER BY e.embedding <=> $1::text::vector::{cast}
                     LIMIT 1"
                ),
                &[&q, &model],
            )
            .await
            .unwrap()
            .get(0);
        assert_eq!(nearest, "msg:alpha:correction", "{model}");

        let para_q = vec_text(&basis(width, 6));
        let hyb_para: Vec<String> = owner
            .query(
                "SELECT ref FROM memory.search(ARRAY['하역변경'], $1::text::vector, $2, 6)",
                &[&para_q, &model],
            )
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        assert!(
            hyb_para.contains(&"msg:alpha:paraphrase-correction".to_owned()),
            "{model}: paraphrase correction missed in {hyb_para:?}"
        );

        let absent_q = vec_text(&basis(width, 60));
        // Mirror search.rs's outer `< 1` distance filter (memory.search alone admits orthogonal distance=1.0 rows).
        let absent_sql = format!(
            "SELECT hit.ref FROM memory.search(ARRAY['미등록항목zzz'], $1::text::vector, $2, 6) AS hit
             WHERE hit.kind NOT IN ('msg', 'line', 'page', 'sum')
                OR EXISTS (SELECT FROM unnest(ARRAY['미등록항목zzz']::text[]) AS word
                           WHERE memory.term(word) <> '' AND strpos(memory.fold(hit.text), memory.term(word)) > 0)
                OR EXISTS (SELECT FROM {table} AS e
                           WHERE e.kind = hit.kind AND e.model = $2 AND e.item_id = CASE hit.kind
                               WHEN 'msg' THEN (SELECT message_id FROM talk.messages WHERE uid = substr(hit.ref, 5))
                               WHEN 'page' THEN (SELECT page_id FROM memory.pages WHERE slug = substr(hit.ref, 6))
                               WHEN 'line' THEN substr(hit.ref, 6)::bigint
                               WHEN 'sum' THEN substr(hit.ref, 5)::bigint END
                             AND (e.embedding <=> $1::text::vector::{cast}) < 1)"
        );
        let absent: Vec<String> = owner
            .query(&absent_sql, &[&absent_q, &model])
            .await
            .unwrap()
            .into_iter()
            .map(|r| r.get(0))
            .collect();
        assert!(absent.is_empty(), "{model}: expected empty, got {absent:?}");
    }
    owner.batch_execute("RESET lina.agent_id").await.unwrap();
}

/// Controlled vectors at distances published in lina#2285, not embeddings of the texts. The lowest unrelated distance
/// published, 0.6909, lies inside the limit and is still returned.
#[tokio::test]
async fn calibrated_model_ranks_a_distant_correction_and_returns_nothing_for_an_unrelated_query() {
    const MODEL: &str = "hub/opengateway/sionic-ai/comsat-embed-ko-8b-preview";
    const UNRELATED: &str = "양자컴퓨터 초전도 큐비트 냉각기";
    let db = support::database("hybrid_recall_calibrated");
    let owner = owner_client(&db).await;
    for id in ["alpha", "beta"] {
        db.lina_core(&["agent", "set", id, "--model", "test-model"]);
    }
    set_served(&owner, M1024, Some(MODEL)).await;
    // Name, agent, text, distance from the account query (axis 0) and from the unrelated one (axis 1).
    let rows = [
        ("old", "alpha", "결제계좌는 가람은행입니다", 0.3481, 0.9),
        (
            "correction",
            "alpha",
            "송금 입금처를 나래은행으로 바꿨습니다",
            0.6104,
            0.9,
        ),
        (
            "distant",
            "alpha",
            "대금은 이제 다온은행으로 받습니다",
            0.7123,
            0.95,
        ),
        ("gone", "alpha", "입금처는 없어진 은행입니다", 0.3, 0.3),
        ("private", "beta", "입금처는 다른 은행입니다", 0.3, 0.3),
        (
            "decoy-0",
            "alpha",
            "결제계좌 화면 색상 회의",
            0.7737,
            0.7737,
        ),
        ("decoy-1", "alpha", "결제계좌 메뉴 번역 점검", 0.81, 0.82),
        ("decoy-2", "alpha", "결제계좌 버튼 위치 논의", 0.85, 0.86),
        ("decoy-3", "alpha", "결제계좌 도움말 오타", 0.9, 0.88),
        ("decoy-4", "alpha", "결제계좌 아이콘 교체", 0.95, 0.94),
        ("decoy-5", "alpha", "결제계좌 안내문 글꼴", 0.9858, 0.9858),
        ("no-word", "alpha", "점심은 국수로 먹었습니다", 0.78, 0.8),
    ];
    for (i, (name, agent, text, account, unrelated)) in rows.into_iter().enumerate() {
        let uid = format!("{agent}:{name}");
        let ts = format!("2026-01-{:02}T00:00:00Z", i + 1);
        insert_msg(&owner, &uid, agent, "user", "agent", text, &ts, false).await;
        let (a, u) = (1.0 - account, 1.0 - unrelated);
        let mut vector = vec![0.0_f32; 2048];
        vector[0] = a;
        vector[1] = u;
        vector[100 + i] = (1.0 - a * a - u * u).sqrt();
        put_msg_vector(&owner, &uid, MODEL, &vector).await;
    }
    owner
        .execute(
            "UPDATE talk.messages SET forgotten_at = now() WHERE uid = 'alpha:gone'",
            &[],
        )
        .await
        .unwrap();

    let gateway = Magpie::start(vec![]);
    gateway.embeddings_asked(|_, text| {
        Embed::Vector(match text {
            "결제계좌" => basis(2048, 0),
            UNRELATED => basis(2048, 1),
            _ => basis(2048, 99),
        })
    });
    let engine = StandIn::new("hybrid_recall", "calibrated");
    let core = launch(&db, &gateway, &engine, MODEL);

    let account = run_search(&core, &engine, "account", "결제계좌").await;
    assert!(account.get("vector_leg").is_none(), "{account}");
    let refs = hit_refs(&account);
    let place = |name: &str| refs.iter().position(|r| *r == format!("msg:alpha:{name}"));
    assert_eq!(place("old"), Some(0), "{account}");
    assert!(place("correction").is_some_and(|n| n < 6), "{account}");
    assert!(place("distant").is_some(), "{account}");
    assert!(
        place("decoy-5").is_some(),
        "a shared word still finds text: {account}"
    );
    assert_eq!(place("no-word"), None, "{account}");
    assert_eq!(place("gone"), None, "{account}");
    assert!(!refs.contains(&"msg:beta:private".to_owned()), "{account}");

    let unrelated = run_search(&core, &engine, "unrelated", UNRELATED).await;
    assert!(unrelated.get("vector_leg").is_none(), "{unrelated}");
    assert_eq!(hit_refs(&unrelated), Vec::<String>::new(), "{unrelated}");
}
