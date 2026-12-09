//! On the core's own loop only: a turn whose working folder is gone.

use std::fs;
use std::path::Path;

use crate::magpie::{Magpie, Reply};
use crate::server::Core;
use crate::support;

use crate::{alpha, events, post, workdir};

/// The content of the last message of magpie's only request.
fn sent(magpie: &Magpie) -> String {
    let requests = magpie.requests();
    assert_eq!(requests.len(), 1);
    let messages = requests[0].body["messages"].as_array().unwrap();
    messages.last().unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn answers(frames: &[crate::Frame]) {
    assert_eq!(
        events(frames),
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
}

/// lina#106: on the engine the turn starts in another folder and the reference is refused there
/// (`talk/engine_folder_gone.rs`); the test goes with the core's own loop.
#[tokio::test]
async fn a_working_folder_that_is_gone_refuses_a_file_reference() {
    let database = support::database("references_folder_gone");
    alpha(&database);
    let workdir = workdir(&database, "references_folder_gone");
    fs::remove_dir_all(&workdir).unwrap();
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("references_folder_gone.txt");
    fs::write(&file, "unchecked-marker-3318").unwrap();
    let magpie = Magpie::start(vec![Reply::Stream(vec!["Nothing.".into()], None)]);
    let core = Core::start(&database, &magpie);

    answers(&post(&core, "alpha", &format!("Read @file:{}", file.display())).await);

    let content = sent(&magpie);
    assert!(
        content.contains(&format!(
            "\n\n--- References not expanded ---\n- @file:{}: the working folder cannot be resolved",
            file.display()
        )),
        "{content:?}"
    );
    let body = magpie.requests()[0].body.to_string();
    assert!(!body.contains("unchecked-marker-3318"));
}
