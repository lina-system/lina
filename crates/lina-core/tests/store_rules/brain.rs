//! The brain's store rules (migrations 0014, 0021): what is shared and what only the owner writes.

use tokio_postgres::error::SqlState;

use crate::*;

const BRAIN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0014_brain.sql"
));

#[tokio::test]
async fn migration_0014_applies_on_a_store_holding_memory_and_vector_rows_keeps_them_and_runs_again()
 {
    let (_db, o) = open_owner("brain_0014_populated").await;
    let setup = format!(
        "INSERT INTO memory.messages (uid, source, agent_id, role, content, content_sha256) VALUES ('agent:alpha:1', 'agent', 'alpha', 'user', 'hello', encode(sha256(convert_to('hello', 'UTF8')), 'hex')); INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('chunk', 1, 'alpha', 'm', 1024, {VECTOR}); DROP SCHEMA brain CASCADE;"
    );
    exec(&o, &setup).await;
    let rows = "SELECT message_id::text || '|' || uid || '|' || content FROM memory.messages UNION ALL SELECT kind || '|' || agent_id FROM vec.embeddings";
    let before = query_strs(&o, rows).await;
    seq! { exec(&o, BRAIN).await; exec(&o, BRAIN).await; }
    check! { query_strs(&o, rows).await => before; query_strs(&o, "SELECT count(*)::text FROM brain.pages").await => ["0"]; }
}

#[tokio::test]
async fn a_page_frontmatter_holding_a_status_is_refused() {
    let (_db, o) = open_owner("brain_checks").await;
    refused! { &o, SqlState::CHECK_VIOLATION =>
        r#"INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256, frontmatter) VALUES ('x', 8, 'x.md', 'concept', 'x', '', 'x', '{"status": "open"}')"#;
    }
}

#[tokio::test]
async fn pages_page_vectors_and_extracted_lines_are_shared_and_read_only() {
    let (db, o) = open_owner("brain_shared_and_own").await;
    let seed = format!(
        "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('미나', 7, 'people/미나.md', 'person', '미나', '', 'x'); INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('page', 7, '*', 'm', 1024, {VECTOR});"
    );
    exec(&o, &seed).await;
    let alpha = agent(&db, "alpha").await;
    check! {
        query_strs(&alpha, "SELECT slug FROM brain.pages").await => ["미나"];
        query_strs(&alpha, "SELECT kind || '|' || item_id FROM vec.embeddings").await => ["page|7"];
        query_strs(&alpha, "SELECT source_ref FROM brain.extracted").await.is_empty() => true;
    }
    let pv = format!(
        "INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('page', 9, '*', 'm', 1024, {VECTOR})"
    );
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('y', 9, 'y.md', 'idea', 'y', '', 'y')";
        &pv;
        "INSERT INTO brain.extracted (source_ref, outcome, page_slug) VALUES ('msg:messages:x', 'written', '미나')";
    }
}

#[tokio::test]
async fn a_page_vector_goes_when_its_page_goes_or_its_file_or_its_text_changes() {
    let (_db, o) = open_owner("brain_page_vector").await;
    let pv = format!(
        "INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('page', 7, '*', 'm', 1024, {VECTOR})"
    );
    exec(&o, &format!("INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('미나', 7, 'people/미나.md', 'person', '미나', '', 'x'); {pv};")).await;
    let vecs = "SELECT count(*)::text FROM vec.embeddings WHERE kind = 'page'";
    seq! { exec(&o, "UPDATE brain.pages SET path = 'people/mina.md' WHERE slug = '미나'").await; assert_eq!(query_strs(&o, vecs).await, ["1"]); }
    table! { |u| { seq! { exec(&o, u).await; assert_eq!(query_strs(&o, vecs).await, ["0"], "{u}"); if !u.starts_with("DELETE") { exec(&o, &pv).await; }; } };
        "UPDATE brain.pages SET title = 'Mina', content_sha256 = 'x' WHERE slug = '미나'";
        "UPDATE brain.pages SET content_sha256 = 'y' WHERE slug = '미나'";
        "DELETE FROM brain.pages WHERE slug = '미나'";
    }
}
