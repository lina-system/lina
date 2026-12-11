//! The pointers talk messages keep to large files (lina#646). The core's own passes name no agent, so row-level
//! security hides every message from them; the store's function is the one way they read a pointer.

use crate::*;

const A: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
const B: &str = "60303ae22b998861bce3b28f33eec1be758a213c86c93c076dbe9f558c11c752";

async fn message(o: &tokio_postgres::Client, uid: &str, agent: &str, native: Option<&str>) {
    let q = "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts, native) VALUES ($1, 'agent', $2, 'user', 'agent', 'private words', 'x', now(), $3::text::jsonb)";
    run(o, q, &[&uid, &agent, &native]).await;
}

fn parts(parts: &str) -> String {
    format!(r#"{{"input": {{"client": "web", "parts": [{parts}]}}}}"#)
}

#[tokio::test]
async fn the_core_reads_the_pointers_of_every_agents_messages_and_nothing_else_of_them() {
    let (db, o) = open_owner("stored_files").await;
    let stored = |sha: &str, size: u64| {
        format!(
            r#"{{"type": "file", "name": "secret-name.mp4", "media_type": "video/mp4", "size": {size}, "sha256": "{sha}"}}"#
        )
    };
    let text = r#"{"type": "text"}"#;
    let inline = format!(
        r#"{{"type": "file", "name": "n.txt", "media_type": "text/plain", "size": 2, "sha256": "{B}", "data": "aGk="}}"#
    );
    message(
        &o,
        "a:one",
        "a",
        Some(&parts(&format!("{text}, {}", stored(A, 9_000_000)))),
    )
    .await;
    message(
        &o,
        "b:two",
        "b",
        Some(&parts(&format!(
            "{}, {}",
            stored(A, 9_000_000),
            stored(B, 10_000_000)
        ))),
    )
    .await;
    message(&o, "a:inline", "a", Some(&parts(&inline))).await;
    message(&o, "a:text", "a", Some(&parts(text))).await;
    message(&o, "a:plain", "a", None).await;
    message(
        &o,
        "a:odd",
        "a",
        Some(r#"{"input": {"parts": "not a list"}}"#),
    )
    .await;

    let core = connect(&db.app_dsn()).await;
    check! { count_of(&core, "SELECT count(*) FROM talk.messages", &[]).await => 0; }
    let mut found: Vec<(String, String, i64)> = q3(
        &core,
        "SELECT uid, sha256, size FROM talk.stored_files()",
        &[],
    )
    .await;
    found.sort();
    let mut want: Vec<(String, String, i64)> = [
        ("a:one", A, 9_000_000),
        ("b:two", A, 9_000_000),
        ("b:two", B, 10_000_000),
    ]
    .map(|(u, s, n)| (u.to_owned(), s.to_owned(), n))
    .to_vec();
    want.sort();
    check! { found => want; }
    let columns = core
        .query("SELECT * FROM talk.stored_files() LIMIT 1", &[])
        .await
        .unwrap();
    let names: Vec<&str> = columns[0].columns().iter().map(|c| c.name()).collect();
    check! { names => ["uid", "sha256", "size"]; }

    let agent_a = agent(&db, "a").await;
    check! { count_of(&agent_a, "SELECT count(*) FROM talk.stored_files()", &[]).await => 3; }
}
