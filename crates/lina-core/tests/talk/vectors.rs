//! The vector leg through the talk path (lina#1030): the refine loop embeds a turn's messages by itself, the search
//! finds a fact by meaning with no word shared, and with the embedding endpoint failing it answers from the words and
//! says the vector leg is missing.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};

use super::{alpha, owner, post, results};

const FACT: &str = "우리 고양이 이름은 나비야";
const MODEL: &str = "hub/nous/qwen/qwen3-embedding-8b";

/// A vector by concept: a text about a cat or a pet lies on axis 0, any other on an axis of its own. It is wider than
/// the store's, so the core has to cut it.
fn concept(text: &str) -> Option<Vec<f32>> {
    let axis = if text.contains("고양이") || text.contains("반려동물") {
        0
    } else {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        1 + (hasher.finish() % 500) as usize
    };
    let mut vector = vec![0.0; 1536];
    vector[axis] = 2.0;
    Some(vector)
}

fn said(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

fn search(query: &str) -> Reply {
    Reply::Calls(vec![(
        "call_search".into(),
        "search".into(),
        json!({"query": query}),
    )])
}

/// Returns once every user and assistant message has its vector, alpha's own, with the number of them.
async fn embedded(database: &Database, messages: i64) {
    let owner = owner(database).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let count: i64 = owner
            .query_one(
                "SELECT count(*) FROM memory.messages AS m JOIN vec.embeddings AS e
                    ON e.kind = 'msg' AND e.item_id = m.message_id
                WHERE m.role IN ('user', 'assistant') AND e.agent_id = 'alpha' AND e.model = $1 AND e.dim = 1024",
                &[&MODEL],
            )
            .await
            .unwrap()
            .get(0);
        if count == messages {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{count} of {messages} messages got a vector"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The result of the search the second request of the turn carries.
fn found(magpie: &Magpie, request: usize) -> Value {
    let (_, content) = results(&magpie.requests()[request].body)
        .pop()
        .expect("a tool result");
    serde_json::from_str(&content).unwrap()
}

async fn uid(database: &Database) -> String {
    owner(database)
        .await
        .query_one(
            "SELECT uid::text FROM memory.messages WHERE role = 'user' AND strpos(content, $1) > 0",
            &[&FACT],
        )
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn a_turns_messages_get_vectors_and_the_search_finds_a_fact_by_meaning() {
    let database = support::database("talk_vectors_meaning");
    alpha(&database);
    let magpie = Magpie::start(vec![
        said("네, 기억해 둘게요."),
        search("반려동물"),
        said("찾았어요."),
    ]);
    magpie.embeddings(concept);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", FACT).await;
    // No manual run: the turn's end wakes the loop.
    embedded(&database, 2).await;

    post(&core, "alpha", "내가 뭘 키운다고 했지?").await;

    let found = found(&magpie, 2);
    assert!(found.get("vector_leg").is_none(), "{found}");
    assert_eq!(
        found["hits"][0]["ref"],
        format!("msg:{}", uid(&database).await),
        "{found}"
    );
}

#[tokio::test]
async fn a_failing_embedding_endpoint_leaves_the_words_and_the_answer_says_so() {
    let database = support::database("talk_vectors_missing");
    alpha(&database);
    let magpie = Magpie::start(vec![
        said("네, 기억해 둘게요."),
        search("나비"),
        said("찾았어요."),
    ]);
    magpie.embeddings(|_| None);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", FACT).await;

    post(&core, "alpha", "이름이 뭐였지?").await;

    let found = found(&magpie, 2);
    let fact = format!("msg:{}", uid(&database).await);
    assert!(
        found["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|hit| hit["ref"] == fact.as_str()),
        "{found}"
    );
    let missing = found["vector_leg"].as_str().unwrap_or_default();
    assert!(
        missing.starts_with("missing: magpie returned HTTP 500"),
        "{found}"
    );
}
