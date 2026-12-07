//! `lina-core data lines` against a throwaway store (lina#104): the conversations from before the engine get the lines
//! the engine opens them from, and no row the store held changes.

mod conversations;
mod support;

use std::fs;
use std::path::PathBuf;

use lina_core::store::{AgentId, Store};
use lina_core::wire::before;
use serde_json::Value;
use tokio_postgres::Client;

/// Every row of the tables the conversations live in, in a fixed order, as text.
async fn rows(owner: &Client) -> Vec<String> {
    let mut all = Vec::new();
    for (table, key) in [
        ("memory.messages", "message_id"),
        ("memory.turns", "turn_id"),
        ("memory.conversations", "conversation_id"),
        ("memory.summaries", "summary_id"),
    ] {
        let rows = owner
            .query(
                &format!("SELECT row_to_json(t)::text FROM {table} AS t ORDER BY {key}"),
                &[],
            )
            .await
            .unwrap();
        all.extend(rows.iter().map(|row| row.get::<_, String>(0)));
    }
    all
}

async fn session_lines(owner: &Client) -> Vec<String> {
    owner
        .query(
            "SELECT conversation_id::text || ' ' || seq || ' ' || line FROM memory.session_lines
             ORDER BY conversation_id, seq",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

fn parsed(line: &str) -> Value {
    serde_json::from_str(line).unwrap()
}

#[tokio::test]
async fn lines_are_written_once_and_no_row_changes() {
    let database = support::database("backfill_once");
    let seeded = conversations::seed(&database).await;
    let before = rows(&seeded.owner).await;

    let printed = database.lina_core(&["data", "lines"]);

    assert_eq!(rows(&seeded.owner).await, before, "a stored row changed");
    for conversation in [seeded.long, seeded.stale, seeded.short, seeded.goal] {
        assert!(
            printed.contains(&conversation.to_string()),
            "{conversation} is not in:\n{printed}"
        );
    }
    assert!(
        printed
            .ends_with("4 conversations written, 1 of them with a stale summary block left out\n"),
        "{printed}"
    );
    assert!(
        printed.contains("1 call arguments not a JSON object"),
        "{printed}"
    );
    let written = session_lines(&seeded.owner).await;

    let again = database.lina_core(&["data", "lines"]);
    assert_eq!(
        again,
        "0 conversations written, 0 of them with a stale summary block left out\n"
    );
    assert_eq!(session_lines(&seeded.owner).await, written);
    assert_eq!(rows(&seeded.owner).await, before);
}

#[tokio::test]
async fn a_long_conversation_opens_from_its_summary_block() {
    let database = support::database("backfill_long");
    let seeded = conversations::seed(&database).await;
    database.lina_core(&["data", "lines"]);

    let lines = conversations::lines(&seeded.owner, seeded.long).await;
    assert_eq!(
        lines[0].len(),
        255,
        "the title slot is 256 bytes with its newline"
    );
    assert_eq!(parsed(&lines[0])["type"], "title");
    let header = parsed(&lines[1]);
    assert_eq!(
        (&header["type"], &header["version"], &header["id"]),
        (
            &"session".into(),
            &3.into(),
            &seeded.long.to_string().into()
        )
    );
    let summary = parsed(&lines[2]);
    assert_eq!(summary["type"], "compaction");
    assert_eq!(summary["summary"], conversations::BLOCK);
    assert_eq!(summary["parentId"], Value::Null);

    let entries: Vec<Value> = lines[3..].iter().map(|line| parsed(line)).collect();
    let ids: Vec<String> = seeded
        .after_cut
        .iter()
        .map(|id| format!("{id:08x}"))
        .collect();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ids,
        "exactly the rows after the cut, in order"
    );
    let mut parent = summary["id"].clone();
    for entry in &entries {
        assert_eq!(entry["parentId"], parent, "the chain breaks at {entry}");
        parent = entry["id"].clone();
    }
    let text = |entry: &Value| entry["message"]["content"][0]["text"].clone();
    assert_eq!(text(&entries[0]), seeded.first_after_cut);
    assert_eq!(text(entries.last().unwrap()), seeded.newest);
    // The call left unanswered by the interrupted turn is not carried, and its answered sibling is.
    let interrupted = &entries[5]["message"];
    assert_eq!(interrupted["content"].as_array().unwrap().len(), 1);
    assert_eq!(interrupted["content"][0]["id"], "call_8a");
    assert_eq!(interrupted["stopReason"], "toolUse");
    // Arguments are as the engine parses them, and those that are no JSON object go as one.
    assert_eq!(
        entries[1]["message"]["content"][1]["arguments"].to_string(),
        r#"{"2":"x","path":"deploy.log","lines":1}"#
    );
    assert_eq!(
        entries[9]["message"]["content"][0]["arguments"].to_string(),
        "{}"
    );

    let stale = conversations::lines(&seeded.owner, seeded.stale).await;
    assert_eq!(
        stale.len(),
        6,
        "every row from the start, no summary: {stale:#?}"
    );
    assert_eq!(parsed(&stale[2])["parentId"], Value::Null);
    assert_eq!(
        parsed(&stale[2])["message"]["content"][0]["text"],
        "Remember the parking spot B2-14."
    );
    assert_eq!(
        conversations::lines(&seeded.owner, seeded.goal).await.len(),
        2
    );
}

#[tokio::test]
async fn search_finds_each_agents_oldest_and_newest_message() {
    let database = support::database("backfill_search");
    let seeded = conversations::seed(&database).await;
    let store = Store::connect(&database.app_dsn(), 2).await.unwrap();
    for (agent, conversation) in [
        ("ko", seeded.short),
        ("long", seeded.long),
        ("stale", seeded.stale),
    ] {
        let said: Vec<(String, String)> = seeded
            .owner
            .query(
                "SELECT m.uid, m.content FROM memory.messages AS m JOIN memory.turns AS t USING (turn_id)
                 WHERE t.conversation_id = $1 AND m.content <> ''
                     AND (m.role = 'user' OR (m.role = 'assistant' AND t.state IN ('complete', 'interrupted')))
                 ORDER BY t.seq, m.message_id",
                &[&conversation],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        for (uid, text) in [said.first().unwrap(), said.last().unwrap()] {
            let found = store
                .scoped(&AgentId::new(agent), async |transaction| {
                    before::found(transaction, uid, text).await
                })
                .await
                .unwrap();
            assert!(found, "{agent}: {text:?} is not found by search");
        }
    }
}

#[tokio::test]
async fn a_report_around_the_backfill_shows_only_added_session_lines() {
    let database = support::database("backfill_report");
    conversations::seed(&database).await;
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("backfill-report");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let (before, after) = (dir.join("before.json"), dir.join("after.json"));
    let (before, after) = (before.to_str().unwrap(), after.to_str().unwrap());

    database.lina_core(&["data", "report", before]);
    database.lina_core(&["data", "lines"]);
    let printed = database.lina_core(&["data", "report", after, "--before", before]);

    let report: Value = serde_json::from_str(&fs::read_to_string(after).unwrap()).unwrap();
    let compared = &report["compared"];
    assert_eq!(compared["verdict"], "only additions", "{printed}");
    let grown: Vec<&str> = compared["added_rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|rows| rows["table"].as_str().unwrap())
        .collect();
    assert_eq!(grown, ["memory.session_lines"], "{printed}");
    for list in ["missing", "changed", "added_tables", "added_columns"] {
        assert_eq!(compared[list].as_array().unwrap().len(), 0, "{printed}");
    }
}
