//! search and open in a turn (lina#1083): a fact said earlier is found again, Korean two-character terms inside a
//! compound word too, another agent's private rows never are, and a long text opens page by page.

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};
use serde_json::{Value, json};

use super::{NO_EMBEDDINGS, alpha, owner, post, results, states};

const FACT: &str = "제가 제일 좋아하는 간식은 복숭아통조림이에요.";

/// A message as the store has it: its uid, its date in the tool's format, its grade and its whole text.
struct Message {
    uid: String,
    date: String,
    grade: String,
    content: String,
}

/// The message of this role whose text holds `text`, read as the owner, whom row-level security does not limit. A user
/// row holds its words behind the line that names who opened the turn.
async fn message(database: &Database, role: &str, text: &str) -> Message {
    let row = owner(database)
        .await
        .query_one(
            "SELECT uid::text, to_char(ts AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"'), grade, content
            FROM memory.messages WHERE role = $1 AND strpos(content, $2) > 0",
            &[&role, &text],
        )
        .await
        .unwrap();
    Message {
        uid: row.get(0),
        date: row.get(1),
        grade: row.get(2),
        content: row.get(3),
    }
}

/// The tool results of a request body, `(tool_call_id, result)` in order.
fn parsed(body: &Value) -> Vec<(String, Value)> {
    results(body)
        .into_iter()
        .map(|(call, content)| (call, serde_json::from_str(&content).unwrap()))
        .collect()
}

fn search(id: &str, query: &str) -> (String, String, Value) {
    (id.to_owned(), "search".to_owned(), json!({"query": query}))
}

fn open(id: &str, arguments: Value) -> (String, String, Value) {
    (id.to_owned(), "open".to_owned(), arguments)
}

fn said(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

#[tokio::test]
async fn a_fact_is_found_by_two_characters_of_a_word_and_again_after_a_restart() {
    let database = support::database("talk_memory_find");
    alpha(&database);
    let magpie = Magpie::start(vec![
        said("네, 기억해 둘게요."),
        Reply::Calls(vec![search("call_find", "숭아")]),
        said("그건 찾았어요."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", FACT).await;
    post(&core, "alpha", "그 간식이 뭐였죠?").await;
    let fact = message(&database, "user", FACT).await;
    let hit = json!({
        "ref": format!("msg:{}", fact.uid),
        "kind": "msg",
        "date": fact.date,
        "grade": "owner",
        // A short text is its own excerpt, its white space collapsed.
        "excerpt": fact.content.split_whitespace().collect::<Vec<_>>().join(" "),
    });
    assert_eq!(fact.grade, "owner");

    assert_eq!(
        parsed(&magpie.requests()[2].body),
        [(
            "call_find".into(),
            json!({"hits": [hit], "vector_leg": NO_EMBEDDINGS})
        )]
    );

    drop(core);
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![search("call_again", "숭아")]),
        said("그대로예요."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "다시 한번 찾아 주세요.").await;

    // The history carries the first search's result too.
    assert_eq!(
        parsed(&magpie.requests()[1].body).pop(),
        Some((
            "call_again".into(),
            json!({"hits": [hit], "vector_leg": NO_EMBEDDINGS})
        ))
    );
}

#[tokio::test]
async fn search_and_open_in_one_round_call_no_model_and_both_end_done() {
    let database = support::database("talk_memory_round");
    alpha(&database);
    let magpie = Magpie::start(vec![said("네, 기억해 둘게요.")]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", FACT).await;
    let fact = message(&database, "user", FACT).await;
    drop(core);

    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            search("call_search", "복숭아"),
            open("call_open", json!({"ref": format!("msg:{}", fact.uid)})),
        ]),
        said("찾아서 열어 봤어요."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "그 간식을 찾아서 열어 주세요.").await;

    // The mock answers a third request with an error, so a tool that called the model would fail the turn too.
    let sent = magpie.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(
        states(&database).await,
        [
            ("call_open".into(), "done".into()),
            ("call_search".into(), "done".into())
        ]
    );
    let results = parsed(&sent[1].body);
    let [(search_id, found), (open_id, opened)] = &results[..] else {
        panic!("{results:?}");
    };
    assert_eq!(
        (search_id.as_str(), open_id.as_str()),
        ("call_search", "call_open")
    );
    assert_eq!(found["hits"][0]["ref"], format!("msg:{}", fact.uid));
    assert_eq!(
        (&opened["text"], &opened["next"]),
        (&json!(fact.content), &Value::Null)
    );
}

#[tokio::test]
async fn another_agents_private_message_is_neither_found_nor_opened() {
    let database = support::database("talk_memory_private");
    alpha(&database);
    database.lina_core(&["agent", "set", "beta", "--model", "test-model"]);
    let magpie = Magpie::start(vec![said("네, 기억해 둘게요.")]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", FACT).await;
    let fact = message(&database, "user", FACT).await;
    drop(core);

    let magpie = Magpie::start(vec![
        Reply::Calls(vec![
            search("call_search", "숭아"),
            open("call_open", json!({"ref": format!("msg:{}", fact.uid)})),
        ]),
        said("아무것도 찾지 못했어요."),
    ]);
    let core = Core::start(&database, &magpie);
    post(&core, "beta", "알파가 들은 간식을 찾아 주세요.").await;

    let results = parsed(&magpie.requests()[1].body);
    let [(_, found), (_, opened)] = &results[..] else {
        panic!("{results:?}");
    };
    assert_eq!(*found, json!({"hits": [], "vector_leg": NO_EMBEDDINGS}));
    assert!(
        opened["error"].as_str().unwrap().contains("not readable"),
        "{opened}"
    );
    assert!(opened.get("text").is_none(), "{opened}");
}

#[tokio::test]
async fn a_long_message_opens_in_pages_that_join_to_the_whole_text() {
    const PAGE: usize = 25_000;
    let database = support::database("talk_memory_pages");
    alpha(&database);
    // The talk route takes 4,000 characters of a person's message, so the long text is the model's own reply. Korean
    // and ASCII mixed, so a page ends mid-text and in the middle of a line. More than two pages, and less than the
    // summary refiner's chunk, so no refine call takes a reply of this script.
    let long: String = (0..3_000)
        .map(|n| format!("{n} 오늘은 날씨가 좋아요, ok. "))
        .collect();
    let magpie = Magpie::start(vec![said(&long)]);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "긴 글을 써 주세요.").await;
    let stored = message(&database, "assistant", "2999 오늘은").await;
    drop(core);
    let length = stored.content.chars().count();
    assert!(length > 2 * PAGE, "{length}");
    let starts: Vec<usize> = (0..length).step_by(PAGE).collect();

    let mut replies: Vec<Reply> = starts
        .iter()
        .enumerate()
        .map(|(n, at)| {
            Reply::Calls(vec![open(
                &format!("call_page_{n}"),
                json!({"ref": format!("msg:{}", stored.uid), "at": at}),
            )])
        })
        .collect();
    replies.push(said("끝까지 읽었어요."));
    let magpie = Magpie::start(replies);
    let core = Core::start(&database, &magpie);
    post(&core, "alpha", "그 긴 글을 끝까지 열어 주세요.").await;

    let sent = magpie.requests();
    assert_eq!(sent.len(), starts.len() + 1);
    let pages = parsed(&sent[starts.len()].body);
    assert_eq!(pages.len(), starts.len());
    let mut joined = String::new();
    for (n, (_, page)) in pages.iter().enumerate() {
        let text = page["text"].as_str().unwrap();
        assert!(text.chars().count() <= PAGE, "page {n}");
        joined.push_str(text);
        let next = starts.get(n + 1).map_or(Value::Null, |next| json!(next));
        assert_eq!(page["next"], next, "page {n}");
    }
    assert_eq!(joined, stored.content);
}
