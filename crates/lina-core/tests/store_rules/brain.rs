//! The brain's store rules (migrations 0014, 0019, 0021): what is shared, what is an agent's own, and what only the
//! owner writes.

use tokio_postgres::error::SqlState;

use crate::*;

const BRAIN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0014_brain.sql"
));
const PROPOSALS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../services/store/migrations/0019_brain_proposals.sql"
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
async fn migration_0019_keeps_an_older_proposal_in_its_new_shape_and_runs_again() {
    let (_db, o) = open_owner("brain_0019_older_proposal").await;
    let tables = "SELECT tablename::text FROM pg_tables WHERE schemaname = 'brain' ORDER BY 1";
    // Migrations 0014 and 0019 make tables that migration 0204 drops, so the first run here brings those back.
    seq! {
        exec(&o, "DROP TABLE brain.proposals CASCADE").await; exec(&o, BRAIN).await;
        exec(&o, "INSERT INTO brain.proposals (agent_id, kind, page_slug) VALUES ('alpha', 'merge', 'mina')").await;
        exec(&o, PROPOSALS).await;
    }
    let before = query_strs(&o, tables).await;
    exec(&o, PROPOSALS).await;
    check! { query_strs(&o, "SELECT concat_ws('|', agent_id, phase, kind, target, status, grade) FROM brain.proposals").await => ["alpha|merge|merge|mina|proposed|external"]; query_strs(&o, tables).await => before; }
}

#[tokio::test]
async fn a_page_frontmatter_holding_a_status_and_a_proposal_of_an_unknown_status_are_refused() {
    let (_db, o) = open_owner("brain_checks").await;
    refused! { &o, SqlState::CHECK_VIOLATION =>
        r#"INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256, frontmatter) VALUES ('x', 8, 'x.md', 'concept', 'x', '', 'x', '{"status": "open"}')"#;
        "INSERT INTO brain.proposals (agent_id, phase, kind, status) VALUES ('beta', 'x', 'x', 'open')";
    }
}

#[tokio::test]
async fn pages_page_vectors_and_extracted_lines_are_shared_and_read_only_and_proposals_are_an_agents_own()
 {
    let (db, o) = open_owner("brain_shared_and_own").await;
    let seed = format!(
        "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('미나', 7, 'people/미나.md', 'person', '미나', '', 'x'); INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('page', 7, '*', 'm', 1024, {VECTOR}); INSERT INTO brain.proposals (agent_id, phase, kind, target) VALUES ('beta', 'consolidate', 'merge', '미나');"
    );
    exec(&o, &seed).await;
    let alpha = agent(&db, "alpha").await;
    check! {
        query_strs(&alpha, "SELECT slug FROM brain.pages").await => ["미나"];
        query_strs(&alpha, "SELECT kind || '|' || item_id FROM vec.embeddings").await => ["page|7"];
        query_strs(&alpha, "SELECT agent_id FROM brain.proposals").await.is_empty() => true;
    }
    exec(
        &alpha,
        "INSERT INTO brain.proposals (agent_id, phase, kind) VALUES ('alpha', 'drift', 'timeline')",
    )
    .await;
    check! { query_strs(&alpha, "SELECT agent_id FROM brain.proposals").await => ["alpha"]; query_strs(&alpha, "SELECT source_ref FROM brain.extracted").await.is_empty() => true; }
    let pv = format!(
        "INSERT INTO vec.embeddings (kind, item_id, agent_id, model, dim, embedding) VALUES ('page', 9, '*', 'm', 1024, {VECTOR})"
    );
    refused! { &alpha, SqlState::INSUFFICIENT_PRIVILEGE =>
        "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256) VALUES ('y', 9, 'y.md', 'idea', 'y', '', 'y')";
        &pv; "INSERT INTO brain.proposals (agent_id, phase, kind) VALUES ('beta', 'drift', 'timeline')";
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

#[tokio::test]
async fn an_agent_reads_only_its_own_cycle_counters_writes_no_cycle_and_never_touches_the_cycle_lock()
 {
    let (db, o) = open_owner("brain_cycles").await;
    exec(&o, "INSERT INTO brain.proposals (agent_id, phase, kind, status) VALUES ('alpha', 'merge', 'merge', 'accepted'), ('beta', 'drift', 'x', 'rejected'); INSERT INTO brain.dream_cycles (agent_id, finished_at) VALUES ('alpha', now()), ('beta', now());").await;
    let beta = agent(&db, "beta").await;
    check! {
        query_strs(&beta, "SELECT concat_ws('|', agent_id, phase, rejected, acceptance_rate) FROM brain.proposal_acceptance").await => ["beta|drift|1|0.000"];
        query_strs(&beta, "SELECT agent_id FROM brain.dream_metrics").await => ["beta"];
    }
    refused! { &beta, SqlState::INSUFFICIENT_PRIVILEGE => "INSERT INTO brain.dream_cycles (agent_id) VALUES ('beta')"; "SELECT * FROM brain.cycle_lock"; }
}
