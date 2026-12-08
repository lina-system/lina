//! On the core's own loop only: the rows of a round of record tools.

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support::{self, Database};
use serde_json::{Value, json};

use crate::{alpha, owner, post, results, states};

const FACT: &str = "제가 제일 좋아하는 간식은 복숭아통조림이에요.";

/// A message as the store has it: its uid, its date in the tool's format, its grade and its whole text.
struct Message {
    uid: String,
    content: String,
}

/// The message of this role whose text holds `text`, read as the owner, whom row-level security does not limit. A user
/// row holds its words behind the line that names who opened the turn.
async fn message(database: &Database, role: &str, text: &str) -> Message {
    let row = owner(database)
        .await
        .query_one(
            "SELECT uid::text, content
            FROM memory.messages WHERE role = $1 AND strpos(content, $2) > 0",
            &[&role, &text],
        )
        .await
        .unwrap();
    Message {
        uid: row.get(0),
        content: row.get(1),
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

/// lina#249.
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
