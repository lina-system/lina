//! What the engine's `write` asks the person, and what it writes without asking (lina#117). A write that asks ends the
//! turn with a card, and runs only when the model calls it again in the turn the person's yes starts.

use std::fs;

use crate::magpie::{Magpie, Reply, Request};
use crate::support;
use serde_json::json;

use super::terminal::{answer, cards, ended};
use super::{alpha, core_at, data, folders, post, results, text_of};

/// What the model reads of a call that waits for the person's yes.
pub(super) const CARD: &str = "This call did not run: it needs the person's yes. A card now asks them, and their \
                               answer comes as a new message. Do not ask again, and do not try another way to the \
                               same end. End the turn now.";

fn write(path: &str, content: &str) -> Reply {
    Reply::Calls(vec![(
        "call_write".to_owned(),
        "write".to_owned(),
        json!({"path": path, "content": content}),
    )])
}

/// The last result the request `n` carries: the result of the call the request answers.
fn result(sent: &[Request], n: usize) -> String {
    results(&sent[n].body).pop().unwrap().1
}

/// The model writes AGENTS.md, an instruction file the write rules ask about: the turn ends with one card and the
/// file is as it was. The person answers the card with `decision`, and in the turn the answer starts the model writes
/// it again. The file, its path, and the requests the model was sent.
async fn decided(name: &str, decision: &str) -> (String, String, Vec<Request>) {
    let database = support::database(name);
    alpha(&database);
    let (workdir, home) = folders(&database, name);
    let file = workdir.join("AGENTS.md");
    fs::write(&file, "old\n").unwrap();
    let magpie = Magpie::start(vec![
        write("AGENTS.md", "new\n"),
        Reply::Stream(vec!["I asked.".into()], None),
        write("AGENTS.md", "new\n"),
        Reply::Stream(vec!["Answered.".into()], None),
    ]);
    let core = core_at(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Rewrite the rules.").await;

    assert!(data(&frames, "approval.request").is_empty());
    assert_eq!(result(&magpie.requests(), 1), CARD);
    assert_eq!(fs::read_to_string(&file).unwrap(), "old\n");
    let cards = cards(&core).await;
    assert_eq!(cards.len(), 1, "{cards:?}");
    assert_eq!(
        cards[0]["title"],
        format!("write: overwrite {}", file.display())
    );
    answer(&core, &cards[0], decision).await;
    assert_eq!(ended(&database, 2).await, ["complete", "complete"]);
    (
        fs::read_to_string(&file).unwrap(),
        file.display().to_string(),
        magpie.requests(),
    )
}

#[tokio::test]
async fn an_instruction_file_is_written_once_the_person_approves() {
    let (text, _, sent) = decided("talk_write_approve", "approve").await;

    assert_eq!(text, "new\n");
    assert_eq!(sent.len(), 4);
    let written = result(&sent, 3);
    assert!(
        written.starts_with("[AGENTS.md#")
            && written.ends_with("]\nSuccessfully wrote 4 bytes to AGENTS.md"),
        "{written}"
    );
}

#[tokio::test]
async fn a_rejected_write_leaves_the_file_and_the_model_reads_the_refusal() {
    let (text, path, sent) = decided("talk_write_reject", "reject").await;

    assert_eq!(text, "old\n");
    assert_eq!(sent.len(), 4);
    let heard = sent[2].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|message| message["role"] == "user")
        .map(text_of)
        .unwrap();
    assert!(
        heard.contains(&format!("My answer to \"write: overwrite {path}\": reject")),
        "{heard}"
    );
    // A refusal grants nothing: the same write asks again.
    assert_eq!(result(&sent, 3), CARD);
}

#[tokio::test]
async fn a_plain_file_is_created_without_asking() {
    let name = "talk_write_plain";
    let database = support::database(name);
    alpha(&database);
    let (workdir, home) = folders(&database, name);
    let magpie = Magpie::start(vec![
        write("notes.txt", "hello\n"),
        Reply::Stream(vec!["Written.".into()], None),
    ]);
    let core = core_at(&database, &magpie, &home);

    let frames = post(&core, "alpha", "Write the notes.").await;

    assert!(data(&frames, "approval.request").is_empty());
    assert!(cards(&core).await.is_empty());
    assert_eq!(
        fs::read_to_string(workdir.join("notes.txt")).unwrap(),
        "hello\n"
    );
    let written = result(&magpie.requests(), 1);
    assert!(
        written.ends_with("]\nSuccessfully wrote 6 bytes to notes.txt"),
        "{written}"
    );
}
