use lina_core::wire::before;
use serde_json::Value;
use tokio_postgres::Client;

use crate::{conversations, read_json, store, support, tmp_dir};

async fn rows(owner: &Client) -> Vec<String> {
    let mut all = Vec::new();
    for (t, k) in [
        ("memory.messages", "message_id"),
        ("memory.turns", "turn_id"),
        ("memory.conversations", "conversation_id"),
        ("memory.summaries", "summary_id"),
    ] {
        all.extend(rows! { owner, &format!("SELECT row_to_json(t)::text FROM {t} AS t ORDER BY {k}") => |r| r.get::<_, String>(0) });
    }
    all
}
async fn slines(o: &Client) -> Vec<String> {
    rows! { o, "SELECT conversation_id::text || ' ' || seq || ' ' || line FROM memory.session_lines ORDER BY conversation_id, seq" }
}
fn parsed(line: &str) -> Value {
    serde_json::from_str(line).unwrap()
}

#[tokio::test]
async fn lines_are_written_once_and_no_row_changes() {
    let db = support::database("backfill_once");
    let seeded = conversations::seed(&db).await;
    let before = rows(&seeded.owner).await;
    let printed = db.lina_core(&["data", "lines"]);
    eq! { rows(&seeded.owner).await, before, "a stored row changed" };
    for conv in [seeded.long, seeded.stale, seeded.short, seeded.goal] {
        assert!(
            printed.contains(&conv.to_string()),
            "{conv} missing:\n{printed}"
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
    let written = slines(&seeded.owner).await;
    eq! { db.lina_core(&["data", "lines"]), "0 conversations written, 0 of them with a stale summary block left out\n" };
    eq! { (slines(&seeded.owner).await, rows(&seeded.owner).await), (written, before) };
}

#[tokio::test]
async fn a_long_conversation_opens_from_its_summary_block() {
    let db = support::database("backfill_long");
    let seeded = conversations::seed(&db).await;
    db.lina_core(&["data", "lines"]);
    let lines = conversations::lines(&seeded.owner, seeded.long).await;
    eq! { lines[0].len(), 255, "the title slot is 256 bytes with its newline" };
    eq! { parsed(&lines[0])["type"], "title" };
    let (hdr, sum) = (parsed(&lines[1]), parsed(&lines[2]));
    eq! { (&hdr["type"], &hdr["version"], &hdr["id"]), (&"session".into(), &3.into(), &seeded.long.to_string().into()) };
    eq! { (&sum["type"], &sum["summary"], &sum["parentId"]), (&"compaction".into(), &conversations::BLOCK.into(), &Value::Null) };

    let entries: Vec<Value> = lines[3..].iter().map(|l| parsed(l)).collect();
    let ids: Vec<String> = seeded
        .after_cut
        .iter()
        .map(|id| format!("{id:08x}"))
        .collect();
    let got_ids: Vec<&str> = entries.iter().map(|e| e["id"].as_str().unwrap()).collect();
    eq! { got_ids, ids, "exactly the rows after the cut, in order" };
    let mut parent = sum["id"].clone();
    for entry in &entries {
        eq! { entry["parentId"], parent, "the chain breaks at {entry}" };
        parent = entry["id"].clone();
    }
    let text = |e: &Value| e["message"]["content"][0]["text"].clone();
    eq! { (text(&entries[0]), text(entries.last().unwrap())), (seeded.first_after_cut.into(), seeded.newest.into()) };
    let mid = &entries[5]["message"];
    eq! { (mid["content"].as_array().unwrap().len(), &mid["content"][0]["id"], &mid["stopReason"]), (1, &"call_8a".into(), &"toolUse".into()) };
    eq! { entries[1]["message"]["content"][1]["arguments"].to_string(), r#"{"2":"x","path":"deploy.log","lines":1}"# };
    eq! { entries[9]["message"]["content"][0]["arguments"].to_string(), "{}" };

    let stale = conversations::lines(&seeded.owner, seeded.stale).await;
    eq! { stale.len(), 6, "every row from the start, no summary: {stale:#?}" };
    let s2 = parsed(&stale[2]);
    eq! { (&s2["parentId"], &s2["message"]["content"][0]["text"]), (&Value::Null, &"Remember the parking spot B2-14.".into()) };
    eq! { conversations::lines(&seeded.owner, seeded.goal).await.len(), 2 };
}

#[tokio::test]
async fn search_finds_each_agents_oldest_and_newest_message() {
    let db = support::database("backfill_search");
    let seeded = conversations::seed(&db).await;
    let s = store(&db, 2).await;
    let sql = "SELECT m.uid, m.content FROM memory.messages AS m JOIN memory.turns AS t USING (turn_id) WHERE t.conversation_id = $1 AND m.content <> '' AND (m.role = 'user' OR (m.role = 'assistant' AND t.state IN ('complete', 'interrupted'))) ORDER BY t.seq, m.message_id";
    for (agent, conv) in [
        ("ko", seeded.short),
        ("long", seeded.long),
        ("stale", seeded.stale),
    ] {
        let said: Vec<(String, String)> =
            rows! { seeded.owner, sql, conv => |r| (r.get(0), r.get(1)) };
        for (uid, text) in [said.first().unwrap(), said.last().unwrap()] {
            assert!(
                sc! { &s, agent, |tx| before::found(tx, uid, text).await },
                "{agent}: {text:?} not found"
            );
        }
    }
}

#[tokio::test]
async fn a_report_around_the_backfill_shows_only_added_session_lines() {
    let db = support::database("backfill_report");
    conversations::seed(&db).await;
    let dir = tmp_dir("backfill-report");
    let (before, after) = (dir.join("before.json"), dir.join("after.json"));
    let (b, a) = (before.to_str().unwrap(), after.to_str().unwrap());
    db.lina_core(&["data", "report", b]);
    db.lina_core(&["data", "lines"]);
    let printed = db.lina_core(&["data", "report", a, "--before", b]);
    let cmp = &read_json(&after)["compared"];
    eq! { cmp["verdict"], "only additions", "{printed}" };
    let grown: Vec<&str> = cmp["added_rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["table"].as_str().unwrap())
        .collect();
    eq! { grown, ["memory.session_lines"], "{printed}" };
    for list in ["missing", "changed", "added_tables", "added_columns"] {
        eq! { cmp[list].as_array().unwrap().len(), 0, "{printed}" };
    }
}
