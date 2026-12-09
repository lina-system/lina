//! A long tool result of an ended turn goes out cut in every later request of the conversation, the same bytes each
//! time, while its stored row and the turn that read it keep it whole (lina#322).

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, post, requests, results, stored, workdir};

/// The one tool result a request carries.
fn result(messages: &[Value]) -> String {
    let body = json!({ "messages": messages });
    let results = results(&body);
    assert_eq!(results.len(), 1, "{messages:?}");
    results[0].1.clone()
}

#[tokio::test]
async fn an_ended_turns_result_goes_out_cut_and_the_same_every_time() {
    let database = support::database("talk_ended_result");
    alpha(&database);
    let workdir = workdir(&database, "talk_ended_result");
    // Three bytes to a character, so a cut that counts bytes or UTF-16 units lands at the wrong place.
    fs::write(workdir.join("long.txt"), "가나다라마바사\n".repeat(1_000)).unwrap();
    let magpie = Magpie::start(vec![
        Reply::Calls(vec![(
            "call_read".into(),
            "read".into(),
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

    let sent = requests(&magpie);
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
    // The third turn's request starts with the second's, byte for byte: the cached start stays.
    assert_eq!(sent[3][..sent[2].len()], sent[2][..]);

    let (_, messages) = stored(&database).await;
    let tools: Vec<&str> = messages
        .iter()
        .filter(|(role, ..)| role == "tool")
        .map(|(_, content, ..)| content.as_str())
        .collect();
    assert_eq!(tools, [whole.as_str()]);
}
