//! The store rules of the memory pages: what is shared and what only the owner writes.

use tokio_postgres::error::SqlState;

use crate::*;

#[tokio::test]
async fn a_page_frontmatter_holding_a_status_is_refused() {
    let (_db, o) = open_owner("brain_checks").await;
    refused! { &o, SqlState::CHECK_VIOLATION =>
        r#"INSERT INTO memory.pages (slug, page_id, path, type, title, compiled_truth, content_sha256, frontmatter) VALUES ('x', 8, 'x.md', 'concept', 'x', '', 'x', '{"status": "open"}')"#;
    }
}

#[tokio::test]
async fn pages_page_vectors_and_extracted_lines_are_shared_and_read_only() {
    let (db, o) = open_owner("brain_shared_and_own").await;
    let seed = format!(
        "INSERT INTO memory.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('미나', 7, 'people/미나.md', 'person', '미나', '', 'x'); INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('page', 7, '*', 'm', 1024, {VECTOR});"
    );
    exec(&o, &seed).await;
    let alpha = agent(&db, "alpha").await;
    check! {
        query_strs(&alpha, "SELECT slug FROM memory.pages").await => ["미나"];
        query_strs(&alpha, "SELECT kind || '|' || item_id FROM memory.embeddings").await => ["page|7"];
        query_strs(&alpha, "SELECT source_ref FROM memory.extracted").await.is_empty() => true;
    }
    let pv = format!(
        "INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('page', 9, '*', 'm', 1024, {VECTOR})"
    );
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO memory.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('y', 9, 'y.md', 'idea', 'y', '', 'y')";
        &pv;
        "INSERT INTO memory.extracted (source_ref, outcome, page_slug) VALUES ('msg:messages:x', 'written', '미나')";
    }
}

#[tokio::test]
async fn a_page_vector_goes_when_its_page_goes_or_its_file_or_its_text_changes() {
    let (_db, o) = open_owner("brain_page_vector").await;
    let pv = format!(
        "INSERT INTO memory.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('page', 7, '*', 'm', 1024, {VECTOR})"
    );
    exec(&o, &format!("INSERT INTO memory.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('미나', 7, 'people/미나.md', 'person', '미나', '', 'x'); {pv};")).await;
    let vecs = "SELECT count(*)::text FROM memory.embeddings WHERE kind = 'page'";
    seq! { exec(&o, "UPDATE memory.pages SET path = 'people/mina.md' WHERE slug = '미나'").await; assert_eq!(query_strs(&o, vecs).await, ["1"]); }
    table! { |u| { seq! { exec(&o, u).await; assert_eq!(query_strs(&o, vecs).await, ["0"], "{u}"); if !u.starts_with("DELETE") { exec(&o, &pv).await; }; } };
        "UPDATE memory.pages SET title = 'Mina', content_sha256 = 'x' WHERE slug = '미나'";
        "UPDATE memory.pages SET content_sha256 = 'y' WHERE slug = '미나'";
        "DELETE FROM memory.pages WHERE slug = '미나'";
    }
}
