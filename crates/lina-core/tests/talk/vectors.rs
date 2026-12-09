//! The vector leg through the talk path (lina#1030): the refine loop embeds a turn's messages by itself, the search
//! finds a fact by meaning with no word shared, and with the embedding endpoint failing it answers from the words and
//! says the vector leg is missing. An edited brain page gets a new vector, also when the edit lands while its old text
//! is being embedded.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::magpie::{Embed, Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};

use super::{alpha, owner, post, results};

const FACT: &str = "우리 고양이 이름은 나비야";
const MODEL: &str = "qwen3-embedding-8b";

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

/// Returns the first value of page 7's vector once it has one that satisfies `wanted`.
async fn page_vector(database: &Database, wanted: impl Fn(f32) -> bool) {
    let owner = owner(database).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let first: Option<f32> = owner
            .query_opt(
                "SELECT (embedding::real[])[1] FROM vec.embeddings WHERE kind = 'page' AND item_id = 7 AND model = $1",
                &[&MODEL],
            )
            .await
            .unwrap()
            .map(|row| row.get(0));
        if first.is_some_and(&wanted) {
            return;
        }
        assert!(Instant::now() < deadline, "page 7's vector: {first:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_edited_page_gets_the_vector_of_its_new_text() {
    let database = support::database("talk_vectors_page_edit");
    alpha(&database);
    let magpie = Magpie::start(vec![said("네."), said("네.")]);
    magpie.embeddings(concept);
    owner(&database)
        .await
        .batch_execute(
            "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256)
             VALUES ('나비', 7, 'concepts/나비.md', 'concept', '나비', '봄에 나는 곤충.', 'x')",
        )
        .await
        .unwrap();
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "안녕").await;
    page_vector(&database, |first| first == 0.0).await;

    // As brain.index rewrites a page: the text changes, the file hash does not.
    owner(&database)
        .await
        .batch_execute(
            "UPDATE brain.pages SET compiled_truth = '우리 고양이 이름.' WHERE page_id = 7",
        )
        .await
        .unwrap();
    post(&core, "alpha", "고마워").await;

    page_vector(&database, |first| first == 1.0).await;
}

#[tokio::test]
async fn a_page_edited_while_its_text_is_embedded_gets_the_vector_of_its_new_text() {
    let database = support::database("talk_vectors_page_race");
    alpha(&database);
    // No turn: the loop runs once as the core starts, and the mock answers one request at a time.
    let magpie = Magpie::start(Vec::new());
    // The first call for the old text waits until the test has edited the page.
    let (called, on_call) = std::sync::mpsc::channel();
    let (go, on_go) = std::sync::mpsc::channel::<()>();
    let on_go = std::sync::Mutex::new(on_go);
    let held = std::sync::atomic::AtomicBool::new(false);
    magpie.embeddings(move |text| {
        if text.contains("곤충") && !held.swap(true, std::sync::atomic::Ordering::SeqCst) {
            called.send(()).unwrap();
            on_go.lock().unwrap().recv().unwrap();
        }
        concept(text)
    });
    owner(&database)
        .await
        .batch_execute(
            "INSERT INTO brain.pages (slug, page_id, path, type, title, compiled_truth, content_sha256)
             VALUES ('나비', 7, 'concepts/나비.md', 'concept', '나비', '봄에 나는 곤충.', 'x')",
        )
        .await
        .unwrap();
    let _core = Core::start(&database, &magpie);
    tokio::task::spawn_blocking(move || on_call.recv().unwrap())
        .await
        .unwrap();

    // Between the call and the write, as brain.index rewrites a page.
    owner(&database)
        .await
        .batch_execute(
            "UPDATE brain.pages SET compiled_truth = '우리 고양이 이름.' WHERE page_id = 7",
        )
        .await
        .unwrap();
    go.send(()).unwrap();

    page_vector(&database, |first| first == 1.0).await;
}

/// A text the embedding model refuses as too long is recorded and left, and the other row of the batch gets a vector.
#[tokio::test]
async fn a_text_too_long_to_embed_is_passed_and_the_other_row_gets_its_vector() {
    const POISON: &str = "POISON 우리 고양이 이름은 나비야";
    let database = support::database("talk_vectors_too_long");
    alpha(&database);
    let magpie = Magpie::start(vec![said("네, 기억해 둘게요.")]);
    magpie.embeddings_each(|text| {
        if text.contains("POISON") {
            Embed::TooLong
        } else {
            Embed::Vector(concept(text).unwrap())
        }
    });
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", POISON).await;

    let owner = owner(&database).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let rows: Vec<(String, bool)> = owner
            .query(
                "SELECT m.content, e.item_id IS NOT NULL
                 FROM memory.messages AS m
                 LEFT JOIN vec.embeddings AS e
                    ON e.kind = 'msg' AND e.item_id = m.message_id AND e.model = $1
                 WHERE m.role IN ('user', 'assistant')
                 ORDER BY m.message_id",
                &[&MODEL],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        let poison = rows.iter().find(|(text, _)| text.contains("POISON"));
        let other = rows.iter().find(|(text, _)| !text.contains("POISON"));
        if poison.is_some_and(|(_, embedded)| !embedded)
            && other.is_some_and(|(_, embedded)| *embedded)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the other row did not get a vector: {rows:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let notes: Vec<(String, String)> = owner
        .query(
            "SELECT subject, reason FROM memory.refine_passed WHERE refiner = 'embed'",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    let [(subject, reason)] = &notes[..] else {
        panic!("{notes:?}");
    };
    assert!(subject.contains(&format!(":{MODEL}:")), "{subject}");
    assert_eq!(reason, "too long for the model");
    core.logged("the embed refiner passed over 1").await;
}

/// Counts each text the mock was asked to embed.
fn counting(calls: &Arc<AtomicUsize>) -> impl Fn(&str) -> Embed + Send + 'static {
    let calls = Arc::clone(calls);
    move |_| {
        calls.fetch_add(1, Ordering::SeqCst);
        Embed::Unknown
    }
}

fn lines_about(core: &Core, needle: &str) -> Vec<String> {
    core.stderr()
        .into_iter()
        .filter(|line| line.contains(needle))
        .collect()
}

/// Stays at `at` calls. A refiner that asks again trips this before the wait ends.
async fn stays(calls: &AtomicUsize, at: usize) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        assert_eq!(
            calls.load(Ordering::SeqCst),
            at,
            "the embed refiner asked the gateway again"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A gateway that lists only `other-model` but answers the embedding model's name (lina#385): embedding is on.
#[tokio::test]
async fn a_name_the_gateway_answers_but_does_not_list_embeds() {
    let database = support::database("talk_vectors_unlisted_answers");
    alpha(&database);
    let magpie = Magpie::start(vec![said("네, 기억해 둘게요.")]);
    magpie.models(["other-model"]);
    magpie.embeddings(concept);
    let core = Core::start(&database, &magpie);

    assert_eq!(
        lines_about(&core, "LINA_EMBEDDING_MODEL"),
        Vec::<String>::new()
    );
    post(&core, "alpha", FACT).await;
    embedded(&database, 2).await;
}

/// A gateway that does not list the name and refuses it: embedding is off with the gateway's own error, once, and the
/// search keeps the words.
#[tokio::test]
async fn a_name_the_gateway_refuses_does_not_embed_and_search_keeps_the_words() {
    let database = support::database("talk_vectors_unlisted");
    alpha(&database);
    let calls = Arc::new(AtomicUsize::new(0));
    let magpie = Magpie::start(vec![
        said("네, 기억해 둘게요."),
        search("나비"),
        said("찾았어요."),
    ]);
    magpie.models(["other-model"]);
    magpie.embeddings_each(counting(&calls));
    let core = Core::start(&database, &magpie);

    let refused = lines_about(&core, "does not know the embedding model");
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].contains("LINA_EMBEDDING_MODEL"),
        "{}",
        refused[0]
    );
    assert!(refused[0].contains("qwen3-embedding-8b"), "{}", refused[0]);
    assert!(
        refused[0].contains("magpie knows no model"),
        "{}",
        refused[0]
    );
    // The start-up call is the only one.
    stays(&calls, 1).await;

    post(&core, "alpha", FACT).await;
    stays(&calls, 1).await;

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
    // The search asks for its query's vector. The refiner does not ask for the rows.
    stays(&calls, 2).await;
    assert_eq!(
        lines_about(&core, "does not know the embedding model").len(),
        1
    );
}

/// A gateway that answers a vector narrower than the store's turns embedding off at start, with a message that says so.
#[tokio::test]
async fn a_name_that_answers_a_narrow_vector_does_not_embed() {
    let database = support::database("talk_vectors_narrow");
    alpha(&database);
    let calls = Arc::new(AtomicUsize::new(0));
    let magpie = Magpie::start(vec![said("네, 기억해 둘게요.")]);
    let seen = Arc::clone(&calls);
    magpie.embeddings(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Some(vec![1.0; 8])
    });
    let core = Core::start(&database, &magpie);

    let narrow = lines_about(&core, "narrower than");
    assert_eq!(narrow.len(), 1, "{narrow:?}");
    assert!(narrow[0].contains("LINA_EMBEDDING_MODEL"), "{}", narrow[0]);
    post(&core, "alpha", FACT).await;
    stays(&calls, 1).await;
}

/// A gateway that fails at start for another reason than the name leaves the refiner to try.
#[tokio::test]
async fn a_failed_start_up_call_leaves_the_refiner_to_try() {
    let database = support::database("talk_vectors_start_fails");
    alpha(&database);
    let magpie = Magpie::start(vec![said("네, 기억해 둘게요.")]);
    let first = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&first);
    magpie.embeddings(move |text| {
        if seen.fetch_add(1, Ordering::SeqCst) == 0 {
            None
        } else {
            concept(text)
        }
    });
    let core = Core::start(&database, &magpie);

    assert_eq!(
        lines_about(&core, "does not know the embedding model").len(),
        0
    );
    assert_eq!(lines_about(&core, "was not checked at start").len(), 1);
    post(&core, "alpha", FACT).await;
    embedded(&database, 2).await;
}

#[tokio::test]
async fn an_unknown_embedding_model_is_reported_once_and_not_asked_again() {
    let database = support::database("talk_vectors_unknown");
    alpha(&database);
    let calls = Arc::new(AtomicUsize::new(0));
    let magpie = Magpie::start(vec![said("네, 기억해 둘게요."), said("네.")]);
    magpie.embeddings_each(counting(&calls));
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", FACT).await;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let reported = lines_about(&core, "does not know the embedding model");
        if calls.load(Ordering::SeqCst) >= 1 && reported.len() == 1 {
            assert!(
                reported[0].contains("LINA_EMBEDDING_MODEL"),
                "{}",
                reported[0]
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "calls {} log {reported:?}",
            calls.load(Ordering::SeqCst)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    post(&core, "alpha", "다시 한번.").await;
    stays(&calls, 1).await;
    assert_eq!(
        lines_about(&core, "does not know the embedding model").len(),
        1
    );
}
