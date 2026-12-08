//! On the core's own loop only: images in a turn.

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use crate::{alpha, data, events, frames, history, owner, post, said, talk, whole};

/// The base64 of a 1x1 PNG.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

fn url() -> String {
    format!("data:image/png;base64,{PNG}")
}

fn image() -> Value {
    json!({"type": "image_url", "image_url": {"url": url()}})
}

/// The messages of each request magpie got.
fn requests(magpie: &Magpie) -> Vec<Vec<Value>> {
    magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect()
}

/// lina#248.
#[tokio::test]
async fn a_message_with_an_image_is_sent_as_text_and_image_parts_and_kept() {
    let database = support::database("images_sent");
    alpha(&database);
    let magpie = Magpie::start(vec![Reply::Stream(vec!["A red dot.".into()], None)]);
    let core = Core::start(&database, &magpie);

    let response = talk(
        &core,
        "alpha",
        json!({"message": "What is this?", "images": [url()]}),
    )
    .await;
    let frames = frames(&whole(response).await);

    assert_eq!(
        events(&frames),
        [
            "talk.started",
            "run.started",
            "message.started",
            "assistant.delta",
            "assistant.completed",
            "run.completed",
            "done"
        ]
    );
    let summary = frames[1].data["user_message"]["content"].as_str().unwrap();
    let text = summary.strip_suffix("\n[image]").unwrap();
    assert!(text.ends_with(" UTC\n\nWhat is this?"), "{summary:?}");
    let parts = json!([{"type": "text", "text": text}, image()]);
    let sent = requests(&magpie);
    assert_eq!(
        sent[0].last(),
        Some(&json!({"role": "user", "content": parts}))
    );
    let row = owner(&database)
        .await
        .query_one(
            "SELECT content, native->'parts' FROM memory.messages WHERE role = 'user'",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (row.get::<_, String>(0), row.get::<_, Option<Value>>(1)),
        (summary.to_owned(), Some(parts))
    );
    let answer = data(&frames, "run.completed")[0]["message_id"].clone();
    assert_eq!(
        said(&history(&core, "alpha").await),
        [
            (
                frames[0].data["message_id"].clone(),
                json!("user"),
                json!(summary)
            ),
            (answer, json!("assistant"), json!("A red dot.")),
        ]
    );
}

/// lina#248.
#[tokio::test]
async fn the_next_turn_sends_the_earlier_image_again_in_place() {
    let database = support::database("images_again");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Stream(vec!["A red dot.".into()], None),
        Reply::Stream(vec!["Still a red dot.".into()], None),
    ]);
    let core = Core::start(&database, &magpie);
    let response = talk(
        &core,
        "alpha",
        json!({"message": "What is this?", "images": [url()]}),
    )
    .await;
    whole(response).await;

    post(&core, "alpha", "And now?").await;

    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    let (first, second) = (&sent[0], &sent[1]);
    assert_eq!(first.last().unwrap()["content"][1], image());
    assert_eq!(second.len(), first.len() + 2);
    assert_eq!(second[..first.len()], first[..]);
    assert_eq!(
        second[first.len()],
        json!({"role": "assistant", "content": "A red dot."})
    );
    let next = second[first.len() + 1]["content"].as_str().unwrap();
    assert!(next.ends_with(" UTC\n\nAnd now?"), "{next:?}");
}
