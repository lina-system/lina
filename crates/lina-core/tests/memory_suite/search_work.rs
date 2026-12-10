use serde_json::Value;
use tokio_postgres::Client;
use uuid::Uuid;

use crate::{owner, set_agents, store, support};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Hit(String, String, String, String);

async fn hits(s: &lina_core::store::Store, agent: &str, q: &str) -> Vec<Hit> {
    sc! { s, agent, |tx| {
        let rows = tx.query("SELECT ref, kind, grade, text FROM memory.search(ARRAY[$1]::text[], NULL, NULL, 50)", &[&q]).await?;
        Ok(rows.iter().map(|r| Hit(r.get(0), r.get(1), r.get(2), r.get(3))).collect())
    } }
}

async fn shared_hits(s: &lina_core::store::Store, q: &str) -> Vec<Hit> {
    let (mut l, mut r) = (hits(s, "a", q).await, hits(s, "b", q).await);
    l.sort_by(|x, y| x.0.cmp(&y.0));
    r.sort_by(|x, y| x.0.cmp(&y.0));
    eq! { l, r, "{q}" };
    l
}

fn only<'a>(found: &'a [Hit], r: &str) -> (&'a str, &'a str, &'a str) {
    let hs: Vec<_> = found.iter().filter(|h| h.0 == r).collect();
    eq! { hs.len(), 1, "{r} in {found:?}" };
    (&hs[0].1, &hs[0].2, &hs[0].3)
}

#[tokio::test]
async fn work_search_returns_the_work_record_to_every_agent() {
    let db = support::database("search_work_record");
    set_agents(&db, &["a", "b"]);
    let o = owner(&db).await;
    let goal = async |o: &Client, t: &str, d: &str, st: &str| -> String {
        q1! { o, "WITH c AS (INSERT INTO memory.conversations (conversation_id, agent_id, kind, system_prompt) VALUES (gen_random_uuid(), 'a', 'goal', 'x') RETURNING conversation_id) INSERT INTO work.goals (goal_id, agent, conversation_id, title, direction, state) SELECT gen_random_uuid(), 'a', conversation_id, $1, $2, $3 FROM c RETURNING goal_id::text", t, d, st }
    };
    let todo = async |o: &Client, w: &str, by: &str, st: &str| -> String {
        let eb: Option<&str> = (st == "done").then_some(by);
        q1! { o, "INSERT INTO work.todos (todo_id, keeper, what, opened_by, state, ended_by) VALUES (gen_random_uuid(), 'a', $1, $2, $3, $4) RETURNING todo_id::text", w, by, st, eb }
    };
    let dec = async |o: &Client, g: &str, s: Option<&str>, d: Option<&str>, orig: &str| -> i64 {
        let (g, d) = (
            Uuid::parse_str(g).unwrap(),
            d.map(|t| serde_json::from_str::<Value>(t).unwrap()),
        );
        q1! { o, "INSERT INTO work.decisions (goal_id, agent, sentence, data, origin) VALUES ($1, 'a', $2, $3, $4) RETURNING decision_id", g, s, d, orig }
    };
    let folded = goal(&o, "Zephyrquill", "onward", "open").await;
    let compound = goal(&o, "복숭아통조림", "jar", "stopped").await;
    let (by_p, by_a) = (
        todo(&o, "quillmoth from the person", "person", "done").await,
        todo(&o, "quillmoth from the agent", "agent", "open").await,
    );
    let (dp, da, dd) = (
        dec(&o, &folded, Some("mothglass chosen"), None, "person").await,
        dec(&o, &folded, Some("mothglass assumed"), None, "agent").await,
        dec(
            &o,
            &folded,
            None,
            Some(r#"{"mark":"mothglass"}"#),
            "default",
        )
        .await,
    );
    ex! { o, "INSERT INTO memory.messages (uid, source, agent_id, role, scope, content, content_sha256, ts) VALUES ('a:privy', 'agent', 'a', 'user', 'agent', 'privyloom stays here', 'x', now())" };
    let s = store(&db, 1).await;

    let hits_z = shared_hits(&s, "zephyrquill").await;
    let h = only(&hits_z, &format!("goal:{folded}"));
    eq! { (h.0, h.1), ("goal", "agent") };
    let f = shared_hits(&s, "quillmoth").await;
    let (p, a) = (
        only(&f, &format!("todo:{by_p}")),
        only(&f, &format!("todo:{by_a}")),
    );
    eq! { (p.0, p.1, a.0, a.1), ("todo", "owner", "todo", "agent") };
    let f = shared_hits(&s, "mothglass").await;
    for (id, g, t) in [
        (dp, "owner", "mothglass chosen"),
        (da, "agent", "mothglass assumed"),
        (dd, "default", r#"{"mark": "mothglass"}"#),
    ] {
        eq! { only(&f, &format!("decision:{id}")), ("decision", g, t) };
    }
    let hits_p = shared_hits(&s, "복숭아를").await;
    let h = only(&hits_p, &format!("goal:{compound}"));
    eq! { (h.0, h.1), ("goal", "agent") };
    let (as_a, as_b) = (
        hits(&s, "a", "privyloom").await,
        hits(&s, "b", "privyloom").await,
    );
    assert!(as_a.iter().any(|h| h.0 == "msg:a:privy") && as_b.iter().all(|h| h.0 != "msg:a:privy"));
}
