//! Images sent with a message, on the engine (lina#248): the model of the turn gets them, with the opening message and
//! with a steer, and a model that refuses them gets a line of text in their place.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use serde_json::{Value, json};

use crate::magpie::{Magpie, Reply};
use crate::server::{Core, TOKEN};
use crate::support;

use super::{alpha, client, events, frames, owner, post, read, stop, talk, text_of, whole};

/// A black 200x200 PNG with zero bytes after its end: within the sizes the engine sends as they are, and long enough
/// that the engine keeps it out of its session lines, in a file.
pub(super) fn url() -> String {
    format!(
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAMgAAADICAAAAACIM/FCAAAAPUlEQVR42u3BAQ0AAADCoPdPbQ8HFAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA8GadCAAB3hpU3AAAAABJRU5ErkJgggAA{}",
        "A".repeat(2000)
    )
}

/// The messages of each request magpie got.
fn requests(magpie: &Magpie) -> Vec<Vec<Value>> {
    magpie
        .requests()
        .iter()
        .map(|request| request.body["messages"].as_array().unwrap().clone())
        .collect()
}

/// The image URLs a request holds, in order.
pub(super) fn images(request: &[Value]) -> Vec<&str> {
    request
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter_map(|part| part["image_url"]["url"].as_str())
        .collect()
}

async fn show(core: &Core, message: &str) -> Vec<super::Frame> {
    let response = talk(
        core,
        "alpha",
        json!({"message": message, "images": [url()]}),
    )
    .await;
    frames(&whole(response).await)
}

fn answer(text: &str) -> Reply {
    Reply::Stream(vec![text.into()], None)
}

#[tokio::test]
async fn the_opening_message_carries_its_image_and_the_next_turn_sends_it_again_in_place() {
    let database = support::database("engine_images_opening");
    alpha(&database);
    let magpie = Magpie::start(vec![answer("A red dot."), answer("Still a red dot.")]);
    let core = Core::start(&database, &magpie);

    show(&core, "What is this?").await;
    post(&core, "alpha", "And now?").await;

    let sent = requests(&magpie);
    let first = sent[0].last().unwrap();
    assert_eq!(first["role"], "user");
    let text = first["content"][0]["text"].as_str().unwrap();
    assert!(text.ends_with(" UTC\n\nWhat is this?"), "{text:?}");
    assert_eq!(first["content"][1]["type"], "image_url");
    assert_eq!(first["content"][1]["image_url"]["url"], url());
    assert_eq!(sent[1][..sent[0].len()], sent[0][..]);
    assert_eq!(images(&sent[1]), [url()]);
}

#[tokio::test]
async fn the_cores_lines_hold_the_image_so_the_engines_files_are_not_needed() {
    let database = support::database("engine_images_stored");
    alpha(&database);
    let magpie = Magpie::start(vec![answer("A red dot."), answer("Still a red dot.")]);
    let core = Core::start(&database, &magpie);

    show(&core, "What is this?").await;
    fs::remove_dir_all(core.home.join("engine/blobs")).unwrap();
    post(&core, "alpha", "And now?").await;

    assert_eq!(images(&requests(&magpie)[1]), [url()]);
    let lines: Vec<String> = owner(&database)
        .await
        .query("SELECT line FROM memory.session_lines", &[])
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let data = url().split_once(',').unwrap().1.to_owned();
    assert!(lines.iter().any(|line| line.contains(&data)));
    assert!(!lines.iter().any(|line| line.contains("blob:sha256:")));
}

/// The files under `dir`, at any depth.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                files_under(&path)
            } else {
                vec![path]
            }
        })
        .collect()
}

#[tokio::test]
async fn the_engines_folder_holds_no_file_for_the_image_of_a_turn_that_has_ended() {
    let database = support::database("engine_images_no_files");
    alpha(&database);
    let magpie = Magpie::start(vec![answer("A red dot."), answer("Still a red dot.")]);
    let core = Core::start(&database, &magpie);

    show(&core, "What is this?").await;
    post(&core, "alpha", "And now?").await;

    // The engine of the turn removes its files as it exits, a moment after the turn's stream ends.
    let blobs = core.home.join("engine/blobs");
    let mut left = files_under(&blobs);
    for _ in 0..100 {
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        left = files_under(&blobs);
    }
    assert!(left.is_empty(), "{left:?}");
    assert_eq!(images(&requests(&magpie)[1]), [url()]);
}

#[tokio::test]
async fn a_steer_carries_its_image_to_the_next_request_of_the_turn() {
    let database = support::database("engine_images_steer");
    alpha(&database);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Gated(vec!["Looking.".into()], gate),
        answer("A red dot."),
    ]);
    let core = Core::start(&database, &magpie);
    let mut first = talk(&core, "alpha", json!({"message": "Wait for it."})).await;
    let mut first_body = String::new();
    read(&mut first, &mut first_body, Some("event: assistant.delta")).await;

    // The steer's own stream ends once the turn has taken it.
    show(&core, "What is this?").await;
    release.send(()).unwrap();
    read(&mut first, &mut first_body, None).await;

    let sent = requests(&magpie);
    assert_eq!(sent.len(), 2);
    assert!(images(&sent[0]).is_empty());
    let steer = sent[1].last().unwrap();
    assert!(
        steer["content"].to_string().contains("What is this?"),
        "{steer}"
    );
    assert_eq!(images(&sent[1]), [url()]);
}

#[tokio::test]
async fn a_message_with_an_entry_that_is_no_image_is_refused_and_nothing_is_stored() {
    let database = support::database("engine_images_invalid");
    alpha(&database);
    let magpie = Magpie::start(Vec::new());
    let core = Core::start(&database, &magpie);

    for entry in [
        "https://example.com/dot.png",
        "data:text/plain;base64,aGVsbG8=",
        "data:image/png,aGVsbG8=",
        "data:image/png;base64,",
    ] {
        let response = client()
            .post(format!("{}/alpha/talk", core.agents))
            .header("x-hermes-session-token", TOKEN)
            .json(&json!({"message": "What is this?", "images": [url(), entry]}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{entry}");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["error"]["code"], "invalid_image", "{entry}");
    }

    assert!(magpie.requests().is_empty());
    let stored = owner(&database)
        .await
        .query_one(
            "SELECT (SELECT count(*) FROM memory.turns) + (SELECT count(*) FROM memory.messages)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(stored.get::<_, i64>(0), 0);
}

#[tokio::test]
async fn a_model_that_refuses_images_is_asked_again_without_them_and_remembered() {
    let database = support::database("engine_images_refused");
    alpha(&database);
    let magpie = Magpie::start(vec![
        Reply::Status(
            400,
            json!({"error": {"message": "image input is not supported"}}).to_string(),
        ),
        answer("I cannot see it."),
        answer("Still not."),
        answer("Now I see it."),
    ]);
    let core = Core::start(&database, &magpie);

    let turn = show(&core, "What is this?").await;
    post(&core, "alpha", "And now?").await;
    // Another model takes the same session: it kept the image.
    database.lina_core(&["agent", "set", "alpha", "--model", "another-model"]);
    post(&core, "alpha", "Try again.").await;

    assert!(events(&turn).contains(&"run.completed"), "{turn:?}");
    let sent = requests(&magpie);
    assert_eq!(sent.len(), 4);
    assert_eq!(images(&sent[0]), [url()]);
    for without in &sent[1..3] {
        assert!(images(without).is_empty(), "{without:?}");
    }
    let asked = sent[1].last().unwrap();
    let text = text_of(asked);
    assert!(text.contains("What is this?"), "{text:?}");
    assert!(asked["content"].to_string().contains("mage"), "{asked}");
    assert_eq!(images(&sent[3]), [url()]);
}

#[tokio::test]
async fn a_stopped_retry_without_images_does_not_mark_the_model() {
    let database = support::database("engine_images_stopped");
    alpha(&database);
    let (release, gate) = mpsc::channel();
    let magpie = Magpie::start(vec![
        Reply::Status(
            400,
            json!({"error": {"message": "bad request"}}).to_string(),
        ),
        Reply::Gated(vec!["I cannot".into()], gate),
        answer("A red dot."),
    ]);
    let core = Core::start(&database, &magpie);
    let mut turn = talk(
        &core,
        "alpha",
        json!({"message": "What is this?", "images": [url()]}),
    )
    .await;
    let mut body = String::new();
    read(&mut turn, &mut body, Some("event: assistant.delta")).await;
    assert_eq!(stop(&core, "alpha", Some(TOKEN)).await.status(), 204);
    read(&mut turn, &mut body, None).await;
    drop(release);

    post(&core, "alpha", "And now?").await;

    assert_eq!(images(&requests(&magpie)[2]), [url()]);
}

#[tokio::test]
async fn a_conversation_whose_lines_the_core_writes_keeps_its_images() {
    let database = support::database("engine_images_lines");
    alpha(&database);
    let magpie = Magpie::start(vec![answer("A red dot."), answer("Still a red dot.")]);
    let core = Core::start(&database, &magpie);
    show(&core, "What is this?").await;

    let removed = owner(&database)
        .await
        .execute("DELETE FROM memory.session_lines", &[])
        .await
        .unwrap();
    assert!(removed > 0);
    database.lina_core(&["data", "lines"]);
    post(&core, "alpha", "And now?").await;

    assert_eq!(images(&requests(&magpie)[1]), [url()]);
}
