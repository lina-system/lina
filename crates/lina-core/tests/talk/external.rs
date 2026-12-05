//! External messages (lina#1221): `lina-core keep` stores each message of the collectors' spool raw, once, masked,
//! and graded external, each read back from the store.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::support::{self, Database};

use super::owner;

/// A message as a collector writes it, with these fields changed.
fn message(changes: Value) -> Value {
    let identity = json!(["discord", "room-a", "1"]).to_string();
    let mut message = json!({
        "source": "discord", "room_id": "room-a", "native_id": "1",
        "uid": format!("{:x}", Sha256::digest(identity)), "account": "synthetic-account",
        "room_name": "Synthetic room", "author_id": "writer", "author_name": "Writer",
        "ts": "2026-01-02T03:04:05Z", "edited_ts": null, "deleted": 0,
        "reply_to_uid": null, "thread_root_uid": null, "text": "synthetic hello",
        "attachments": [], "raw": {"private": "must never persist"}, "ingest_path": "live",
    });
    for (key, value) in changes.as_object().unwrap() {
        message[key] = value.clone();
    }
    message
}

/// A fresh spool file of this test.
fn spool(name: &str) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-spool"));
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder.join("events.jsonl")
}

/// Appends one event line, as the collector does.
fn append(spool: &Path, number: u32, message: Value) {
    let event = json!({
        "version": 1, "event_id": format!("{number:032x}"), "ingested_at": "2026-01-02T03:04:06Z",
        "messages": [message],
    });
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(spool)
        .unwrap();
    writeln!(file, "{event}").unwrap();
}

fn keep(database: &Database, spool: &Path) -> String {
    database.lina_core(&["keep", spool.to_str().unwrap()])
}

/// (uid, content) of every external row, oldest first.
async fn rows(database: &Database) -> Vec<(String, String)> {
    owner(database)
        .await
        .query(
            "SELECT uid, content FROM memory.messages WHERE source = 'messages' ORDER BY message_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect()
}

#[tokio::test]
async fn a_second_read_stores_nothing_and_an_edit_is_a_new_version() {
    let database = support::database("external_versions");
    let spool = spool("external_versions");
    append(&spool, 1, message(json!({})));
    assert_eq!(
        keep(&database, &spool).trim(),
        "lina-core: read 1 lines, stored 1 rows"
    );
    let first = rows(&database).await;
    assert_eq!(
        keep(&database, &spool).trim(),
        "lina-core: read 0 lines, stored 0 rows"
    );
    assert_eq!(rows(&database).await, first);

    append(&spool, 2, message(json!({"text": "edited hello"})));
    keep(&database, &spool);
    let rows = rows(&database).await;
    let base = &first[0].0;
    assert_eq!(rows[0], (base.clone(), "synthetic hello".to_owned()));
    let (version, text) = &rows[1];
    let digest = version.strip_prefix(&format!("{base}#")).unwrap();
    assert!(digest.len() == 16 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(text, "edited hello");
    assert_eq!(rows.len(), 2);
}

#[tokio::test]
async fn a_secret_is_masked_before_the_row_is_stored() {
    let database = support::database("external_secret");
    let spool = spool("external_secret");
    let fake = "ghp_".to_owned() + "SyntheticCredential1234567890abcdefABCD";
    append(
        &spool,
        1,
        message(json!({
            "text": format!("credential {fake}"),
            "author_name": fake,
            "attachments": [{"caption": fake, "url": format!("https://example.test/?token={fake}")}],
        })),
    );
    keep(&database, &spool);
    let row = owner(&database)
        .await
        .query_one(
            "SELECT content, native::text FROM memory.messages WHERE source = 'messages'",
            &[],
        )
        .await
        .unwrap();
    let (content, native): (String, String) = (row.get(0), row.get(1));
    assert!(content.starts_with("credential "), "{content}");
    assert!(
        !content.contains(&fake) && !native.contains(&fake),
        "{native}"
    );
}

#[tokio::test]
async fn a_kept_row_is_outside_external_shared_and_of_no_agent() {
    let database = support::database("external_grade");
    let spool = spool("external_grade");
    append(&spool, 1, message(json!({})));
    keep(&database, &spool);
    let row = owner(&database)
        .await
        .query_one(
            "SELECT speaker, grade, scope, agent_id FROM memory.messages WHERE source = 'messages'",
            &[],
        )
        .await
        .unwrap();
    let kept: (String, String, String, Option<String>) =
        (row.get(0), row.get(1), row.get(2), row.get(3));
    assert_eq!(
        kept,
        (
            "outside".to_owned(),
            "external".to_owned(),
            "agents".to_owned(),
            None
        )
    );
}
