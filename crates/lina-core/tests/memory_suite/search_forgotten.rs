//! A line whose source is forgotten is not found by either leg of `memory.search` (lina#150).

use tokio_postgres::Client;

use crate::{db_init, owner, store};

const NEAR: &str = "('[1' || repeat(',0', 1023) || ']')::vector";
const FAR: &str = "('[1,1' || repeat(',0', 1022) || ']')::vector";

async fn said(o: &Client, uid: &str) -> i64 {
    q1! { o, "INSERT INTO talk.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) VALUES ($1, 'agent', 'a', 'user', 'agent', 'about the canoe', 'x', now()) RETURNING message_id", uid }
}

async fn line(o: &Client, text: &str, sources: &[i64]) -> i64 {
    let id: i64 = q1! { o, "INSERT INTO memory.lines (agent_id, who, at, grade, text) VALUES ('a', 'mina', current_date, 'agent', $1) RETURNING line_id", text };
    for &m in sources {
        ex! { o, "INSERT INTO memory.line_sources (line_id, message_id, agent_id) VALUES ($1, $2, 'a')", id, m };
    }
    id
}

#[tokio::test]
async fn a_line_with_a_forgotten_source_is_found_by_neither_leg_and_one_with_only_kept_sources_is()
{
    let db = db_init("search_forgotten_lines", &["a"]);
    let o = owner(&db).await;
    let (kept, gone) = (said(&o, "a:kept").await, said(&o, "a:gone").await);
    let live = line(&o, "the canoe is on the trailer", &[kept]).await;
    line(&o, "the canoe was moored at the lake", &[gone]).await;
    line(&o, "the canoe paddle is red", &[kept, gone]).await;
    // Nearer in meaning than the live line and more than the leg's 50: they must not take its place.
    batch! { o, &format!("INSERT INTO memory.lines (agent_id, who, at, grade, text) SELECT 'a', 'mina', current_date, 'agent', 'the canoe was at mooring ' || n FROM generate_series(1, 50) AS n;
    INSERT INTO memory.line_sources (line_id, message_id, agent_id) SELECT line_id, {gone}, 'a' FROM memory.lines WHERE text LIKE 'the canoe was at mooring %'") };
    let s = store(&db, 1).await;
    sc! { &s, "a", |tx| {
        tx.batch_execute(&format!("SELECT memory.put_vector('line', l.line_id, 'm', CASE WHEN l.line_id = {live} THEN {FAR} ELSE {NEAR} END, md5(l.text)) FROM memory.lines AS l")).await?;
        Ok(())
    } };
    let lines = async || {
        let lexical = srows! { &s, "a", "SELECT ref FROM memory.search(ARRAY['canoe'], NULL, NULL, 50) WHERE kind = 'line'" => |r| r.get::<_, String>(0) };
        let vector = srows! { &s, "a", &format!("SELECT ref FROM memory.search(ARRAY['nothing'], {NEAR}, 'm', 50)") => |r| r.get::<_, String>(0) };
        (lexical.len(), vector.len())
    };
    // Before anything is forgotten, both legs see every line.
    eq! { lines().await, (53, 50) };
    ex! { o, "UPDATE talk.messages SET forgotten_at = now() WHERE message_id = $1", gone };
    let want = vec![format!("line:{live}")];
    eq! { srows! { &s, "a", "SELECT ref FROM memory.search(ARRAY['canoe'], NULL, NULL, 50) WHERE kind = 'line'" => |r| r.get::<_, String>(0) }, want };
    eq! { srows! { &s, "a", &format!("SELECT ref FROM memory.search(ARRAY['nothing'], {NEAR}, 'm', 50)") => |r| r.get::<_, String>(0) }, want };
}
