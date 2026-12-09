//! Images sent with a message (lina#1072): stored with the owner's message as text and image parts, sent to the model
//! as content parts in this turn and every later one, and refused over the limit before anything is stored.

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;

use super::engine_images::url;
use super::{
    alpha, client, data, events, frames, history, owner, post, said, talk, text_of, whole,
};

#[tokio::test]
async fn images_over_the_limit_are_refused_and_nothing_is_stored() {
    let database = support::database("images_too_large");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);
    // One byte over 20 MiB of data URL.
    let large = format!(
        "data:image/png;base64,{}",
        "A".repeat(20 * 1024 * 1024 - 21)
    );

    let response = client()
        .post(format!("{}/alpha/talk", core.agents))
        .header("x-hermes-session-token", TOKEN)
        .json(&json!({"message": "Look at this.", "images": [large]}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 413);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["error"]["code"], "image_too_large");
    assert!(magpie.requests().is_empty());
    let counts = owner(&database)
        .await
        .query_one(
            "SELECT (SELECT count(*) FROM memory.turns), (SELECT count(*) FROM memory.messages)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!((counts.get::<_, i64>(0), counts.get::<_, i64>(1)), (0, 0));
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
    // The model reads the stored text after the turn's notes, and the image as it was sent.
    let first = sent[0].last().unwrap();
    assert_eq!(first["role"], "user");
    let read = first["content"][0]["text"].as_str().unwrap();
    let notes = read
        .strip_suffix(text)
        .unwrap_or_else(|| panic!("{read:?}"));
    assert!(
        notes.starts_with("Today is ") && notes.ends_with("\n\n"),
        "{read:?}"
    );
    assert_eq!(first["content"].as_array().unwrap().len(), 2, "{first}");
    assert_eq!(first["content"][1], image());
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
    assert_eq!(second[first.len() + 1]["role"], "user");
    let next = text_of(&second[first.len() + 1]);
    assert!(next.ends_with(" UTC\n\nAnd now?"), "{next:?}");
}
