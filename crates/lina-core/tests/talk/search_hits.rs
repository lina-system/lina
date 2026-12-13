//! What `search` says of a line hit (lina#150): its state, the line a contested one disagrees with, and the passages
//! it cites; replaced and ended lines and a line whose source is forgotten are not among the hits.

use super::*;

const PAGE: &str = "page:person:owner";
const BODY: &str = "Marmot survey notes: the colony has eleven marmots this spring.";

async fn line(db: &Database, grade: &str, text: &str) -> i64 {
    q1(db, "INSERT INTO memory.lines (agent_id, page_slug, at, grade, text) VALUES ('*', 'person:owner', '2026-11-20', $1, $2) RETURNING line_id", &[&grade, &text]).await
}

async fn cites(db: &Database, line: i64, message: i64, span: Option<i64>) {
    db_exec(db, "INSERT INTO memory.line_sources (line_id, message_id, span_id, agent_id) VALUES ($1, $2, $3, 'alpha')", &[&line, &message, &span]).await;
}

#[tokio::test]
async fn a_line_hit_carries_its_state_and_passages_and_hidden_lines_stay_out() {
    let db = alpha_db("talk_search_hits");
    let (m, core) = run(
        &db,
        rs! { says("Noted."), rcall!("call_find", search {"query": "marmot"}), says("Found.") },
    );
    done(&say(&core, "Keep the marmot notes.").await);
    let said_row = qrow(
        &db,
        "SELECT turn_id, message_id FROM talk.messages WHERE speaker = 'owner'",
        &[],
    )
    .await;
    let (turn, said): (uuid::Uuid, i64) = (said_row.get(0), said_row.get(1));
    db_exec(&db, "INSERT INTO memory.pages (slug, agent_id, type, title, compiled_truth, person) VALUES ('person:owner', '*', 'person', 'owner', '', 'owner')", &[]).await;

    let current = line(&db, "agent", "The marmot colony lives on the east slope.").await;
    cites(&db, current, said, None).await;
    let (east, west) = (
        line(&db, "agent", "The marmot den is by the east rock.").await,
        line(&db, "agent", "The marmot den is by the west rock.").await,
    );
    db_batch(&db, &format!("UPDATE memory.lines SET state = 'contested', contested_with = {west} WHERE line_id = {east};
        UPDATE memory.lines SET state = 'contested', contested_with = {east} WHERE line_id = {west};")).await;
    let replaced = line(&db, "agent", "The marmot colony lives on the north slope.").await;
    let ended = line(&db, "agent", "The marmot pups are not weaned yet.").await;
    db_batch(&db, &format!("UPDATE memory.lines SET state = 'replaced', replaced_by = {current} WHERE line_id = {replaced};
        UPDATE memory.lines SET state = 'ended', ended_at = now(), end_reason = 'grown' WHERE line_id = {ended};")).await;
    // Its sources are the person's message and one that is then forgotten: one forgotten source is enough.
    let gone: i64 = q1(&db, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) VALUES ('alpha:gone', 'agent', 'alpha', 'user', 'agent', 'a note to forget', 'x', now()) RETURNING message_id", &[]).await;
    let forgotten = line(&db, "agent", "The marmot burrow has three exits.").await;
    cites(&db, forgotten, said, None).await;
    cites(&db, forgotten, gone, None).await;
    db_exec(
        &db,
        "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1",
        &[&gone],
    )
    .await;

    let source: i64 = q1(&db, "INSERT INTO memory.sources (agent_id, turn_id, message_id, kind, origin, sha256, bytes, body) VALUES ('alpha', $1, $2, 'web_page', 'https://example.org/marmots', encode(sha256(convert_to($3, 'UTF8')), 'hex'), octet_length($3), $3) RETURNING source_id", &[&turn, &said, &BODY]).await;
    let span: i64 = q1(&db, "INSERT INTO memory.spans (source_id, agent_id, start_char, end_char, sha256) SELECT source_id, agent_id, 0, 20, encode(sha256(convert_to(substr(body, 1, 20), 'UTF8')), 'hex') FROM memory.sources WHERE source_id = $1 RETURNING span_id", &[&source]).await;
    let quoted = line(&db, "external", "The marmot colony has eleven marmots.").await;
    cites(&db, quoted, said, Some(span)).await;

    done(&say(&core, "What do you know about the marmots?").await);
    let found = result_of(&m.requests()[2].body, "call_find");
    let hit = |id: i64| -> Value {
        let r = format!("line:{id}");
        found["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["ref"] == r)
            .cloned()
            .unwrap_or_else(|| panic!("{r} not in {found}"))
    };
    assert_eq!(
        hit(current),
        json!({"ref": format!("line:{current}"), "kind": "line", "date": "2026-11-20T00:00:00Z", "grade": "agent", "excerpt": "The marmot colony lives on the east slope.", "page": PAGE, "whose": "shared", "state": "current"})
    );
    for (one, other) in [(east, west), (west, east)] {
        let h = hit(one);
        assert!(
            h["state"] == "contested" && h["contested_with"] == format!("line:{other}"),
            "{h}"
        );
    }
    let external = vs(&found, "external");
    has! { external; &format!("source: line:{quoted} | date: 2026-11-20T00:00:00Z | from: line of {PAGE}, current, passages span:{span}") };
    let text = found.to_string();
    for id in [replaced, ended, forgotten] {
        lacks! { &text; &format!("\"line:{id}\""), &format!("source: line:{id} ") };
    }
}
