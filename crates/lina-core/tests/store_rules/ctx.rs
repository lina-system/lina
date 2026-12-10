//! The rules of schema ctx (migrations 0007, 0008, 0011, 0012): LCM-X's tables on the store, read as lina_app.

use tokio_postgres::Client;
use tokio_postgres::error::SqlState;

use crate::*;

async fn place(c: &Client, texts: &[String]) {
    let sql = "WITH texts AS (SELECT t, n FROM unnest($1::text[]) WITH ORDINALITY AS u(t, n)),
                    rows AS (INSERT INTO memory.messages (uid, source, agent_id, session_id, role, content, content_sha256, ts)
                             SELECT 'agent:' || public.lina_current_agent() || ':' || n, 'agent', public.lina_current_agent(), 's1', 'user', t, encode(sha256(convert_to(t, 'UTF8')), 'hex'), now() FROM texts RETURNING uid, content_sha256)
               INSERT INTO ctx.lcm_messages (store_id, session_id, text_uid, content_sha256, timestamp)
               SELECT split_part(uid, ':', 3)::bigint, 's1', uid, content_sha256, extract(epoch FROM now()) FROM rows";
    run(c, sql, &[&texts]).await;
}

async fn filled(db: &support::Database, id: &str, hits: &str) -> Client {
    let c = agent(db, id).await;
    let texts: Vec<String> = (0..1500)
        .map(|n| format!("filler row {n} about nothing much"))
        .chain(std::iter::repeat_n(hits.to_owned(), 3))
        .collect();
    seq! { place(&c, &texts).await; exec(&connect(&db.owner_dsn()).await, "ANALYZE memory.messages, ctx.lcm_messages").await; }
    c
}

#[tokio::test]
async fn ctx_sqlite_master_lists_every_ctx_table_but_the_stores_own() {
    let (db, o) = open_owner("ctx_sqlite_master").await;
    let q = "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'ctx' AND table_name <> ALL(ARRAY['sqlite_master', 'lcm_messages', 'lcm_id_sequences', 'lcm_summary_vector_keys', 'lcm_chunk_vectors_pending', 'lcm_data_version'])";
    let mut ctx_tables = query_strs(&o, q).await;
    let listed = query_strs(
        &agent(&db, "doctor").await,
        "SELECT name FROM ctx.sqlite_master WHERE type = 'table' ORDER BY name COLLATE \"C\"",
    )
    .await;
    ctx_tables.sort();
    assert_eq!(listed, ctx_tables);
    table! { |r| { assert!(listed.iter().any(|name| name == r), "{r}"); }; "messages"; "metadata"; "summary_nodes"; "lcm_lifecycle_state"; "lcm_migration_state"; "messages_fts"; "nodes_fts"; }
}

#[tokio::test]
async fn lina_app_analyzes_ctx_and_vec_tables_and_no_other_relation() {
    let (db, o) = open_owner("ctx_lcm_analyze").await;
    let analyzed = async |t: &str| {
        one::<bool>(&o, "SELECT EXISTS (SELECT 1 FROM pg_stat_user_tables WHERE schemaname || '.' || relname = $1 AND last_analyze IS NOT NULL)", &[&t]).await
    };
    let a = agent(&db, "analyze").await;
    let q = "SELECT ctx.lcm_analyze($1::text::regclass)";
    table! { |t| { seq! { run(&a, q, &[&t]).await; assert!(analyzed(t).await, "{t}"); } }; "ctx.lcm_messages"; "vec.chunks"; }
    table! { |o| { assert_eq!(err_code(a.execute(q, &[&o]).await), SqlState::INSUFFICIENT_PRIVILEGE, "{o}"); }; "memory.messages"; "pg_catalog.pg_class"; "ctx.messages_fts"; }
    check! { analyzed("memory.messages").await => false; }
}

#[tokio::test]
async fn lcm_like_match_reads_the_trigram_index_under_row_level_security() {
    let db = support::database("ctx_like_match_trigram");
    let alpha = filled(&db, "alpha", "회의록을 정리했다").await;
    seq! { place(&agent(&db, "beta").await, &["회의록을 정리했다".into()]).await; exec(&alpha, "BEGIN; SET LOCAL enable_seqscan = off").await; }
    let mut found: Vec<i64> = q1(
        &alpha,
        "SELECT ctx.lcm_like_match(ARRAY['%회의록을%', '%정리했다%'])",
        &[],
    )
    .await;
    let scans: i64 = one(
        &alpha,
        "SELECT pg_stat_get_xact_numscans('memory.messages_content_trgm'::regclass)",
        &[],
    )
    .await;
    seq! { exec(&alpha, "COMMIT").await; found.sort(); }
    check! { found => [1501, 1502, 1503]; scans > 0 => true; }
}

#[tokio::test]
async fn lcm_fts_match_reads_the_porter_index_under_row_level_security() {
    let db = support::database("ctx_fts_match_porter");
    let a = filled(&db, "recall", "the cobalt incident report").await;
    exec(&a, "BEGIN; SET LOCAL enable_seqscan = off").await;
    let mut found: Vec<i64> = q1(
        &a,
        "SELECT ctx.lcm_fts_match('messages_fts_stem', to_tsquery('ctx.lcm_porter', 'cobalt'))",
        &[],
    )
    .await;
    let scans: i64 = one(
        &a,
        "SELECT pg_stat_get_xact_numscans('memory.messages_content_lcm_porter'::regclass)",
        &[],
    )
    .await;
    seq! { exec(&a, "COMMIT").await; found.sort(); }
    check! { found => [1501, 1502, 1503]; scans > 0 => true; }
}

#[tokio::test]
async fn an_agent_sees_none_of_another_agents_ctx_messages() {
    let db = support::database("ctx_agent_rows");
    let alpha = agent(&db, "alpha").await;
    place(&alpha, &["alpha only".into()]).await;
    let beta = agent(&db, "beta").await;
    let q = "SELECT (SELECT count(*) FROM ctx.messages WHERE content = 'alpha only'), (SELECT count(*) FROM ctx.lcm_like_match(ARRAY['%alpha only%'])), (SELECT count(*) FROM ctx.lcm_fts_match('messages_fts', to_tsquery('simple', 'alpha')))";
    check! { r3::<i64, i64, i64>(&alpha, q, &[]).await => (1, 1, 1); r3::<i64, i64, i64>(&beta, q, &[]).await => (0, 0, 0); }
}

#[tokio::test]
async fn ctx_text_keys_order_and_walk_bytewise() {
    let db = support::database("ctx_bytewise_keys");
    let a = agent(&db, "bytewise").await;
    let mut keys = [
        "33:0", "331:0", "3310:0", "332:0", "a-b", "a_b", "aB", "Ab", "ab", "a b", "é", "z",
    ]
    .map(str::to_owned);
    seq! { run(&a, "INSERT INTO ctx.metadata (key, value) SELECT unnest($1::text[]), 'walk'", &[&keys.as_slice()]).await; keys.sort(); }
    assert_eq!(
        query_strs(
            &a,
            "SELECT key FROM ctx.metadata WHERE value = 'walk' ORDER BY key"
        )
        .await,
        keys
    );
    let (mut walked, mut cur) = (Vec::new(), String::new());
    loop {
        let p: Vec<String> = q1(
            &a,
            "SELECT key FROM ctx.metadata WHERE value = 'walk' AND key > $1 ORDER BY key LIMIT 3",
            &[&cur],
        )
        .await;
        let Some(last) = p.last() else { break };
        seq! { cur = last.clone(); walked.extend(p); }
    }
    assert_eq!(walked, keys);
}

#[tokio::test]
async fn lcm_x_vectors_are_kept_in_vec_as_1024_wide_float32_and_deleted_with_their_rows() {
    let db = support::database("ctx_lcm_vectors");
    let a = agent(&db, "vec").await;
    seq! {
        place(&a, &["첫 문장. 두 번째 문장.".into()]).await;
        exec(&a, "INSERT INTO ctx.lcm_embedding_profile (identity_hash, provider, model_name, dim, dtype) VALUES ('h1', 'openai', 'qwen3-embedding-8b', 1024, 'float32'), ('h8', 'openai', 'qwen3-embedding-8b', 1024, 'int8')").await;
    }
    const SUMMARY: &str = "ctx.lcm_embedding_vectors (embedded_id, identity_hash, vec)";
    const CHUNK: &str = "ctx.lcm_chunk_vectors (chunk_id, identity_hash, vec)";
    let write = async |into: &str, id: &str, p: &str, w: i32| {
        a.execute(
            &format!(
                "INSERT INTO {into} VALUES ($1, $2, array_fill(0.5::real, ARRAY[$3::int])::vector)"
            ),
            &[&id, &p, &w],
        )
        .await
    };
    let emb = async || {
        q2::<String, String>(
            &a,
            "SELECT kind, model FROM vec.embeddings ORDER BY kind",
            &[],
        )
        .await
    };

    write(SUMMARY, "7", "h1", 1024).await.unwrap();
    table! { |(p, w)| { assert_eq!(err_code(write(SUMMARY, "7", p, w).await), SqlState::INTEGRITY_CONSTRAINT_VIOLATION, "{p} {w}"); }; ("h1", 8); ("h1", 1536); ("h8", 1024); }
    let q_rb = "SELECT vec = array_fill(0.5::real, ARRAY[1024])::vector FROM ctx.lcm_embedding_vectors WHERE embedded_id = '7' AND identity_hash = 'h1'";
    seq! {
        assert!(one::<bool>(&a, q_rb, &[]).await);
        write(CHUNK, "1:1", "h1", 1024).await.unwrap();
        exec(&a, "INSERT INTO ctx.lcm_chunk_meta (chunk_id, identity_hash, store_id, chunk_index, char_start, char_end, token_estimate, embedded_at, archived) VALUES ('1:1', 'h1', 1, 1, 6, 14, 3, 'now', 0)").await;
    }
    let model = "qwen3-embedding-8b".to_owned();
    let c = a.query_one("SELECT c.source, c.chunk_index, c.text, c.message_ids = ARRAY[m.message_id] FROM vec.chunks AS c, memory.messages AS m WHERE m.uid = 'agent:vec:1'", &[]).await.unwrap();
    check! {
        emb().await => [("chunk".to_owned(), model.clone()), ("summary".to_owned(), model)];
        (c.get::<_, String>(0), c.get::<_, i32>(1), c.get::<_, String>(2), c.get::<_, bool>(3)) => ("lcm-x".to_owned(), 1, "두 번째 문장.".to_owned(), true);
    }
    exec(&a, "DELETE FROM ctx.lcm_embedding_vectors WHERE embedded_id = '7' AND identity_hash = 'h1'; DELETE FROM ctx.lcm_chunk_vectors WHERE chunk_id = '1:1' AND identity_hash = 'h1'").await;
    check! { emb().await => []; }
}
