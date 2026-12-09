//! A long tool result of an ended turn goes out cut in every later request of the conversation, the same bytes each
//! time, while its stored row and the turn that read it keep it whole (lina#322).

use std::fs;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;
use serde_json::{Value, json};

use super::{alpha, owner, post, requests, results, stored, workdir};

/// The tool results a request carries, in order.
fn carried(messages: &[Value]) -> Vec<String> {
    results(&json!({ "messages": messages }))
        .into_iter()
        .map(|(_, content)| content)
        .collect()
}

/// `whole` as the core cuts an ended turn's result (`wire::before`), and as a request carries it.
fn cut(whole: &str) -> String {
    let chars = whole.chars().count();
    assert!(chars > 3_000, "{chars}");
    let start: String = whole.chars().take(3_000).collect();
    let left = chars - 3_000;
    format!(
        "{start}\n[{left} more characters of this result were left out once its turn ended; run the tool again to read them]"
    )
}

fn read(id: &str, path: &str) -> Reply {
    Reply::Calls(vec![(id.into(), "read".into(), json!({"path": path}))])
}

#[tokio::test]
async fn an_ended_turns_result_goes_out_cut_and_the_same_every_time() {
    let database = support::database("talk_ended_result");
    alpha(&database);
    let workdir = workdir(&database, "talk_ended_result");
    // Three bytes to a character, so a cut that counts bytes or UTF-16 units lands at the wrong place.
    fs::write(workdir.join("long.txt"), "가나다라마바사\n".repeat(1_000)).unwrap();
    fs::write(workdir.join("other.txt"), "아자차카타파하\n".repeat(1_000)).unwrap();
    let magpie = Magpie::start(vec![
        read("call_read", "long.txt"),
        Reply::Stream(vec!["Read it.".into()], None),
        read("call_other", "other.txt"),
        Reply::Stream(vec!["Read the other.".into()], None),
        Reply::Stream(vec!["Third.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Read long.txt.").await;
    post(&core, "alpha", "Now other.txt.").await;
    post(&core, "alpha", "And then?").await;

    let sent = requests(&magpie);
    assert_eq!(sent.len(), 5);
    let earlier = carried(&sent[1]);
    let [first] = &earlier[..] else {
        panic!("{earlier:?}")
    };
    assert_eq!(carried(&sent[2]), [cut(first)]);
    // In the running turn's request, the ended turn's result goes out cut and the turn's own goes out whole.
    let running = carried(&sent[3]);
    assert_eq!(running.len(), 2, "{running:?}");
    assert_eq!(running[0], cut(first));
    let second = &running[1];
    assert!(second.starts_with("[other.txt#"), "{second}");
    assert!(second.chars().count() > 3_000);
    assert!(!second.contains("left out once its turn ended"), "{second}");
    assert_eq!(carried(&sent[4]), [cut(first), cut(second)]);
    // The third turn's request starts with the second turn's first, byte for byte: the cached start stays.
    assert_eq!(sent[4][..sent[2].len()], sent[2][..]);

    let (_, messages) = stored(&database).await;
    let tools: Vec<&str> = messages
        .iter()
        .filter(|(role, ..)| role == "tool")
        .map(|(_, content, ..)| content.as_str())
        .collect();
    assert_eq!(tools, [first.as_str(), second.as_str()]);
}

/// The lines the core writes for a shortened history hold an ended turn's long result already cut, with the count of
/// the original's characters. A later request carries that cut as it is, not cut again with a count of the note.
#[tokio::test]
async fn a_result_the_lines_hold_cut_goes_out_with_the_original_count() {
    let database = support::database("talk_ended_result_lines");
    alpha(&database);
    let workdir = workdir(&database, "talk_ended_result_lines");
    fs::write(workdir.join("long.txt"), "가나다라마바사\n".repeat(1_000)).unwrap();
    let magpie = Magpie::start(vec![
        read("call_read", "long.txt"),
        Reply::Stream(vec!["Read it.".into()], None),
        Reply::Stream(vec!["Second.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);

    post(&core, "alpha", "Read long.txt.").await;
    let read = carried(&requests(&magpie)[1]);
    let [whole] = &read[..] else {
        panic!("{read:?}")
    };
    let kept = cut(whole);
    // As a compaction leaves the line (`wire::before`): the result's text is the core's cut.
    let owner = owner(&database).await;
    let row = owner
        .query_one(
            "SELECT seq, line FROM memory.session_lines WHERE line LIKE '%\"role\":\"toolResult\"%'",
            &[],
        )
        .await
        .unwrap();
    let seq: i64 = row.get(0);
    let mut line: Value = serde_json::from_str(row.get(1)).unwrap();
    line["message"]["content"] = json!([{"type": "text", "text": kept}]);
    owner
        .execute(
            "UPDATE memory.session_lines SET line = $2 WHERE seq = $1",
            &[&seq, &line.to_string()],
        )
        .await
        .unwrap();

    post(&core, "alpha", "And now?").await;

    let sent = requests(&magpie);
    assert_eq!(sent.len(), 3);
    assert_eq!(carried(&sent[2]), [kept]);
}
