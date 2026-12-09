//! A tool result of an ended turn goes out cut, while its stored row and the running turn keep it whole (lina#1726).

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use lina_core::store::{AgentId, Store};
use serde_json::{Value, json};

use crate::{alpha, post, workdir};

/// The text of the one tool message of a request's messages.
fn result(messages: &[Value]) -> &str {
    let tools: Vec<&Value> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(tools.len(), 1, "{messages:?}");
    tools[0]["content"].as_str().unwrap()
}

/// lina#322: a turn on the engine sends an ended turn's result whole.
#[tokio::test]
async fn an_ended_turns_result_goes_out_cut_and_the_same_every_time() {
    let database = support::database("talk_ended_result");
    alpha(&database);
    let workdir = workdir(&database, "talk_ended_result");
    // Two bytes to a character, so a cut that counts bytes breaks a character or lands at the wrong place.
    fs::write(workdir.join("long.txt"), "가나다라마바사\n".repeat(1_000)).unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_read".into(),
            "read_file".into(),
            json!({"path": "long.txt"}),
        )]),
        Reply::Stream(vec!["Read it.".into()], None),
        Reply::Stream(vec!["Second.".into()], None),
        Reply::Stream(vec!["Third.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Read long.txt.").await;
    post(&core, "alpha", "And now?").await;
    post(&core, "alpha", "And then?").await;

    let sent: Vec<Vec<Value>> = magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect();
    assert_eq!(sent.len(), 4);
    let whole = result(&sent[1]);
    let chars = whole.chars().count();
    assert!(chars > 3_000, "{chars}");
    let start: String = whole.chars().take(3_000).collect();
    let left = chars - 3_000;
    assert_eq!(
        result(&sent[2]),
        format!(
            "{start}\n[{left} more characters of this result were left out once its turn ended; run the tool again to read them]"
        )
    );
    assert_eq!(sent[3][..sent[2].len()], sent[2][..]);

    let store = Store::connect(&database.app_dsn(), 1).await.unwrap();
    let stored: String = store
        .scoped(&AgentId::new("alpha"), async |transaction| {
            Ok(transaction
                .query_one(
                    "SELECT content FROM memory.messages WHERE role = 'tool'",
                    &[],
                )
                .await?
                .get(0))
        })
        .await
        .unwrap();
    assert_eq!(stored, whole);
}
