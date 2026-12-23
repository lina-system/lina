//! A quarrel is kept as relationship memory and nowhere in World (lina#179), and the sentence of the right panel comes
//! from that memory alone.

use crate::magpie::{Magpie, Reply};
use crate::{db_init, open_conv, owner};
use lina_core::application::display_rule::Reading;
use lina_core::application::relationship_line;
use lina_core::memory::{Person, Refiner};
use lina_core::store::{AgentId, Store};
use serde_json::json;
use tokio_postgres::Client;
use uuid::Uuid;

const QUARREL: &str =
    "The person and the agent quarrelled over a skipped backup, and the person apologised for it.";
const LINE: &str = "We sorted out that skipped backup together.";

/// Everything the World schema holds, as text.
const WORLD: &str = "SELECT string_agg(query_to_xml(format('SELECT * FROM world.%I', table_name), true, false, '')::text, '')
    FROM information_schema.tables WHERE table_schema = 'world' AND table_type = 'BASE TABLE'";

fn text(said: &str) -> Reply {
    Reply::Stream(vec![said.to_owned()], None)
}

fn gateway(mock: &Magpie) -> lina_core::model::Magpie {
    lina_core::model::Magpie::new(&mock.base_url(), "synthetic-magpie-key").unwrap()
}

/// A quarrel in the conversation of agent `a` that ended, read by the person refiner.
async fn quarrel(o: &Client, s: &Store) {
    let conv = open_conv(o, "a", "app").await;
    for (n, said) in [
        "Stop going on about the backup.",
        "You were right about the backup. I'm sorry I skipped it.",
    ]
    .iter()
    .enumerate()
    {
        let turn: Uuid = q1!(
            o,
            "INSERT INTO talk.turns(turn_id, agent_id, conversation_id, state, model, reasoning_effort)
             VALUES(gen_random_uuid(), 'a', $1, 'complete', 'test-model', 'medium') RETURNING turn_id",
            conv
        );
        ex!(
            o,
            "INSERT INTO talk.messages(uid, source, agent_id, role, speaker, content, content_sha256, turn_id)
             VALUES($1, 'app', 'a', 'user', 'owner', $2, 'x', $3)",
            format!("quarrel-{n}"),
            format!("[LINA app] 2026-12-20 12:0{n} UTC\n\n{said}"),
            turn
        );
    }
    let batch = sc!(s, "a", |tx| Person::NIGHT.next(tx).await).expect("batch");
    let drawn = json!({"conclusions": [{"text": QUARREL, "messages": [1, 2], "about": "us"}]});
    let mock = Magpie::start(vec![
        text(&drawn.to_string()),
        text(r#"{"supported": [1]}"#),
    ]);
    let outcome = Person::NIGHT
        .refine(&gateway(&mock), &AgentId::new("a"), &batch)
        .await
        .expect("outcome");
    sc!(s, "a", |tx| Person::NIGHT.store(tx, batch, outcome).await);
}

#[tokio::test]
async fn an_ended_quarrel_is_one_line_of_the_pairs_memory_and_none_of_world() {
    let db = db_init("quarrel_memory", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    quarrel(&o, &s).await;
    let kept: Vec<String> = rows! { o, "SELECT l.text FROM memory.lines AS l JOIN memory.pages AS p ON p.slug = l.page_slug
    WHERE p.person = 'owner' AND p.agent_id = 'a' AND l.state = 'current'" };
    assert_eq!(kept, [QUARREL]);
    let world: String = q1!(o, WORLD);
    assert!(world.contains("agent_id"), "the dump reads World");
    assert!(!world.to_lowercase().contains("backup"));
}

#[tokio::test]
async fn the_relationship_sentence_rests_on_unchanged_relationship_memory_alone() {
    let db = db_init("relationship_line", &["a"]);
    let o = owner(&db).await;
    let s = crate::store(&db, 1).await;
    let a = AgentId::new("a");
    ex!(
        o,
        "UPDATE world.agents SET persona = 'Ada is brief.' WHERE agent_id = 'a'"
    );
    let mock = Magpie::start(vec![
        text("Two. Sentences."),
        text(LINE),
        text("We talk often."),
    ]);
    let model = gateway(&mock);
    let write = async || relationship_line::write(&s, &model, &a).await.unwrap();
    let shown = async || sc!(&s, "a", |tx| relationship_line::current(tx).await);

    ex!(o, "SELECT world.set_enabled(true, now())");
    assert_eq!(write().await, Reading::NotDue, "nothing is remembered yet");
    quarrel(&o, &s).await;
    assert!(matches!(write().await, Reading::Refused(_)));
    assert_eq!(shown().await, None);
    assert_eq!(write().await, Reading::Stored);
    assert_eq!(shown().await.as_deref(), Some(LINE));
    assert_eq!(write().await, Reading::NotDue);

    let asked = mock.requests();
    assert_eq!(asked.len(), 2);
    let sent: serde_json::Value =
        serde_json::from_str(asked[1].body["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(sent.as_object().unwrap().len(), 2);
    assert_eq!(sent["persona"], "Ada is brief.");
    assert!(sent["notes"].as_str().unwrap().contains(QUARREL));

    // A sentence never outlives the memory it was written from.
    ex!(
        o,
        "UPDATE memory.pages SET compiled_truth = 'They plan trips.' WHERE person = 'owner' AND agent_id = 'a'"
    );
    assert_eq!(shown().await, None);
    assert_eq!(write().await, Reading::Stored);
    assert_eq!(shown().await.as_deref(), Some("We talk often."));
}
